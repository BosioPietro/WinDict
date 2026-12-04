//! Minimal HTTPS GET on top of WinHTTP.
//!
//! WinHTTP ships with Windows, uses the system TLS stack and proxy settings,
//! and costs nothing in binary size compared to pulling in a Rust HTTP/TLS stack.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation};
use windows::Win32::Networking::WinHttp::*;

use crate::i18n::tr;

/// How long each step may take, in ms: resolving the name, connecting,
/// sending, and receiving.
const TIMEOUTS_MS: [i32; 4] = [4000, 4000, 4000, 8000];
/// Responses are read this much at a time, and given up on past `MAX_BODY`.
const CHUNK: usize = 16 * 1024;
const MAX_BODY: usize = 4 * 1024 * 1024;

/// How long a request may take in all, on top of `TIMEOUTS_MS`, which only
/// bound each step: a server trickling bytes in never trips those.
#[derive(Clone, Copy, Debug)]
enum Limit {
    /// The whole request, for small API calls.
    Total(Duration),
    /// `grace`, plus whatever it takes to get what has come so far at
    /// `bytes_per_sec`: big downloads may take long, but must keep moving.
    Rate { grace: Duration, bytes_per_sec: u64 },
}

/// `get` reads at most `MAX_BODY`, so it gets a fixed time.
const GET_LIMIT: Limit = Limit::Total(Duration::from_secs(30));
/// `fetch` serves dictionaries of 100 MB and more, which a slow line may
/// need many minutes for: it only has to average 8 KB/s, about a 64 kbit/s
/// line, after a minute's start.
const FETCH_LIMIT: Limit = Limit::Rate {
    grace: Duration::from_secs(60),
    bytes_per_sec: 8 * 1024,
};

impl Limit {
    /// Whether a request `elapsed` into it, with `received` bytes of body so
    /// far, has run out of time.
    fn exceeded(self, elapsed: Duration, received: u64) -> bool {
        let allowed = match self {
            Limit::Total(total) => total,
            Limit::Rate {
                grace,
                bytes_per_sec,
            } => grace.saturating_add(Duration::from_secs_f64(
                received as f64 / bytes_per_sec.max(1) as f64,
            )),
        };
        elapsed > allowed
    }
}

/// A WinHTTP handle that is closed on drop.
struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

// WinHTTP session handles are thread-safe.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

fn session() -> Result<&'static Handle, String> {
    static SESSION: OnceLock<Handle> = OnceLock::new();
    let session = SESSION.get_or_init(|| unsafe {
        let user_agent = HSTRING::from(concat!(
            "WinDict/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/BosioPietro/WinDict)"
        ));
        let h = WinHttpOpen(
            &user_agent,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if !h.is_null() {
            let [resolve, connect, send, receive] = TIMEOUTS_MS;
            let _ = WinHttpSetTimeouts(h, resolve, connect, send, receive);
            // Asks for gzip or deflate, and undoes it if a server uses it:
            // pages shrink several times. Bodies sent as they are, such as
            // release downloads, pass through untouched. Windows 8.1 and
            // later; without it, bodies just come in whole.
            let flags = (WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE)
                .to_ne_bytes();
            let _ = WinHttpSetOption(Some(h), WINHTTP_OPTION_DECOMPRESSION, Some(&flags));
        }
        Handle(h)
    });
    if session.0.is_null() {
        Err(tr().network_init_failed.into())
    } else {
        Ok(session)
    }
}

/// Whether Windows knows of no way to the internet: only when it says
/// there's no connection at all, or has no profile for one. Behind a VPN
/// or a proxy it often reports only local or constrained access while the
/// internet works fine, and asking can fail outright, as on a thread WinRT
/// isn't set up on (`CO_E_NOTINITIALIZED`, which `wd`'s and the worker
/// threads are), which is no sign of being offline either.
pub fn offline() -> bool {
    let level = NetworkInformation::GetInternetConnectionProfile()
        .and_then(|profile| profile.GetNetworkConnectivityLevel());
    says_offline(level)
}

/// Whether a connectivity level Windows gave, or failed to, is that of a
/// machine without a connection. No profile at all comes as an error
/// with no code, from the null Windows answers with.
fn says_offline(level: windows::core::Result<NetworkConnectivityLevel>) -> bool {
    match level {
        Ok(level) => level == NetworkConnectivityLevel::None,
        Err(e) => e.code().is_ok(),
    }
}

/// Performs `GET https://{host}{path}` and returns the status code and body.
pub fn get(host: &str, path: &str) -> Result<(u32, Vec<u8>), String> {
    let response = Response::open(host, path)?;
    let mut body = Vec::new();
    response.read(GET_LIMIT, |chunk| {
        body.extend_from_slice(chunk);
        if body.len() > MAX_BODY {
            return Err(tr().response_too_large.into());
        }
        Ok(())
    })?;
    Ok((response.status, body))
}

/// Performs `GET https://{host}{path}`, following redirects, and, if it
/// succeeds (200), hands the body to `sink` as it arrives, which can stop
/// it with an error. Returns the status code: the body of any other, such
/// as an error page, is never read, so `sink` only ever sees the file
/// asked for. Meant for big downloads: it may take long, so long as the
/// body keeps coming at a fair pace.
pub fn fetch(
    host: &str,
    path: &str,
    sink: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<u32, String> {
    let response = Response::open(host, path)?;
    if response.status == 200 {
        response.read(FETCH_LIMIT, sink)?;
    }
    Ok(response.status)
}

fn unreachable() -> String {
    tr().network_unavailable.to_string()
}

/// A request sent, whose status has come back and whose body is yet to be
/// read.
struct Response {
    request: Handle,
    // Closed after `request`, which is made through it.
    _connect: Handle,
    status: u32,
    start: Instant,
}

impl Response {
    /// Sends `GET https://{host}{path}` and waits for the status.
    fn open(host: &str, path: &str) -> Result<Self, String> {
        let start = Instant::now();
        let session = session()?;
        let connect = Handle(unsafe {
            WinHttpConnect(
                session.0,
                &HSTRING::from(host),
                INTERNET_DEFAULT_HTTPS_PORT,
                0,
            )
        });
        if connect.0.is_null() {
            return Err(unreachable());
        }
        let request = Handle(unsafe {
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                &HSTRING::from(path),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        });
        if request.0.is_null() {
            return Err(unreachable());
        }
        unsafe {
            WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|_| unreachable())?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| unreachable())?;
        }

        let mut status: u32 = 0;
        let mut len = std::mem::size_of::<u32>() as u32;
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut c_void),
                &mut len,
                std::ptr::null_mut(),
            )
        }
        .map_err(|_| unreachable())?;
        Ok(Self {
            request,
            _connect: connect,
            status,
            start,
        })
    }

    /// Hands the body to `sink` as it arrives, giving up once the request,
    /// from when it was sent, runs past `limit`.
    fn read(
        &self,
        limit: Limit,
        mut sink: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut chunk = vec![0u8; CHUNK];
        let mut received = 0u64;
        loop {
            // Checked between reads, each bounded by the receive timeout, so
            // a request ends at most that much past its limit.
            if limit.exceeded(self.start.elapsed(), received) {
                return Err(unreachable());
            }
            let mut read = 0u32;
            // SAFETY: WinHTTP writes at most `chunk.len()` bytes, and says
            // how many in `read`.
            unsafe {
                WinHttpReadData(
                    self.request.0,
                    chunk.as_mut_ptr() as *mut c_void,
                    chunk.len() as u32,
                    &mut read,
                )
            }
            .map_err(|_| unreachable())?;
            if read == 0 {
                return Ok(());
            }
            received += u64::from(read);
            sink(&chunk[..read as usize])?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_offline_only_when_windows_says_so() {
        use windows::Win32::Foundation::{CO_E_NOTINITIALIZED, E_FAIL};
        assert!(says_offline(Ok(NetworkConnectivityLevel::None)));
        // No internet profile: Windows answers with nothing.
        assert!(says_offline(Err(windows::core::Error::empty())));
        // VPNs and proxies are often taken for local or constrained access.
        assert!(!says_offline(Ok(NetworkConnectivityLevel::LocalAccess)));
        assert!(!says_offline(Ok(
            NetworkConnectivityLevel::ConstrainedInternetAccess
        )));
        assert!(!says_offline(Ok(NetworkConnectivityLevel::InternetAccess)));
        // Not knowing isn't being offline.
        assert!(!says_offline(Err(CO_E_NOTINITIALIZED.into())));
        assert!(!says_offline(Err(E_FAIL.into())));
    }

    const fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn total_limit_ignores_how_much_came() {
        let limit = Limit::Total(secs(30));
        assert!(!limit.exceeded(secs(30), 0));
        assert!(limit.exceeded(secs(31), 0));
        assert!(limit.exceeded(secs(31), u64::MAX));
    }

    #[test]
    fn rate_limit_grows_with_what_came() {
        let limit = Limit::Rate {
            grace: secs(60),
            bytes_per_sec: 1000,
        };
        assert!(!limit.exceeded(secs(60), 0));
        assert!(limit.exceeded(secs(61), 0));
        // 120 s in, 60 s of grace plus 60 000 bytes at 1000 B/s.
        assert!(!limit.exceeded(secs(120), 60_000));
        assert!(limit.exceeded(secs(121), 60_000));
    }

    #[test]
    fn fetch_limit_lets_a_slow_line_finish_a_big_dictionary() {
        // 150 MB at 16 KB/s, twice the floor, takes about 2 hours 40 minutes.
        let size = 150 * 1024 * 1024u64;
        let elapsed = Duration::from_secs(size / (16 * 1024));
        assert!(!FETCH_LIMIT.exceeded(elapsed, size));
        // A server trickling 1 KB/s is cut off.
        assert!(FETCH_LIMIT.exceeded(secs(600), 600 * 1024));
    }

    #[test]
    fn get_limit_is_fixed() {
        assert!(!GET_LIMIT.exceeded(secs(10), MAX_BODY as u64));
        assert!(GET_LIMIT.exceeded(secs(31), 0));
    }

    #[test]
    fn rate_limit_with_zero_rate_does_not_panic() {
        let limit = Limit::Rate {
            grace: secs(1),
            bytes_per_sec: 0,
        };
        assert!(!limit.exceeded(secs(1), 0));
    }
}
