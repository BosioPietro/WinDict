//! The dictionaries other than English, which are downloaded when they're
//! chosen. They're kept in the `dictionaries` release on GitHub, named after
//! what's in them, and only the very files listed here are taken: a new
//! version of one comes with a new version of the app.
//!
//! [`save`], which fetches them, also fetches updates (`update`).

use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use windows::Win32::Security::Cryptography::{
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, BCRYPT_HASH_HANDLE,
    BCRYPT_SHA256_ALG_HANDLE,
};

use crate::http;
use crate::i18n::{fill, tr};
use crate::offline;

pub struct Download {
    /// As the `language` setting names it.
    pub language: &'static str,
    /// As the settings show it, in the language itself.
    pub name: &'static str,
    file: &'static str,
    size: u64,
    sha256: &'static str,
}

pub const DOWNLOADS: &[Download] = &[
    Download {
        language: "it",
        name: "Italiano",
        file: "it-8dfb3b1735d4.wdict",
        size: 10_280_756,
        sha256: "8dfb3b1735d4b56a3e0644ba8cbd83a330b5400ee2cacbdb6d77de80ce82aa9a",
    },
    Download {
        language: "es",
        name: "Espa\u{F1}ol",
        file: "es-ba542ddaabb8.wdict",
        size: 19_585_095,
        sha256: "ba542ddaabb82b34795ff49318944eee2b657f2daf98d5c281b2ea152bee841a",
    },
    Download {
        language: "fr",
        name: "Fran\u{E7}ais",
        file: "fr-2a2278120dfb.wdict",
        size: 103_622_036,
        sha256: "2a2278120dfb3effeecc05ce7608c4fbd52003d2d0e5ecb375642bd690619cb9",
    },
    Download {
        language: "de",
        name: "Deutsch",
        file: "de-34bd1ebb2742.wdict",
        size: 58_673_276,
        sha256: "34bd1ebb27422789ad25eed97c8c877483f4293856ee0b40b4e5e2498732a842",
    },
    Download {
        language: "pt",
        name: "Portugu\u{EA}s",
        file: "pt-9afbb4d12647.wdict",
        size: 11_320_225,
        sha256: "9afbb4d12647259ec5cff0af0a9efc9c3d36e6bc32d9aec3a26b70e67634df2f",
    },
];

const HOST: &str = "github.com";
const RELEASES: &str = "/BosioPietro/WinDict/releases/download/";
const DICTIONARIES: &str = "dictionaries";

pub fn find(language: &str) -> Option<&'static Download> {
    DOWNLOADS.iter().find(|d| d.language == language)
}

/// Every language words can be looked up in, as code and name: English,
/// which is built in, then those that are downloaded.
pub fn languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    std::iter::once(("en", "English")).chain(DOWNLOADS.iter().map(|d| (d.language, d.name)))
}

/// Where `language` comes in the order of preference: that of
/// [`languages`], then any it doesn't know.
pub fn rank(language: &str) -> usize {
    languages()
        .position(|(code, _)| code == language)
        .unwrap_or(usize::MAX)
}

/// What `language` is called, in itself ("Italiano"), or its code, in
/// capitals, if it isn't one WinDict knows.
pub fn name(language: &str) -> String {
    languages()
        .find(|(code, _)| *code == language)
        .map_or_else(|| language.to_uppercase(), |(_, name)| name.to_string())
}

/// Makes sure `download` is in its place, as it should be: if it isn't,
/// it's downloaded, telling `progress` how far it's got, in percent.
/// Returns whether it had to be. Errors are short, to fit under the
/// setting.
pub fn install(download: &Download, mut progress: impl FnMut(u32)) -> Result<bool, String> {
    let dir = offline::dicts_dir();
    let path = download.path();
    let file = download.file();
    if in_place(&file, &path) {
        return Ok(false);
    }
    std::fs::create_dir_all(&dir).map_err(unsaved)?;
    save(&file, &path, &mut progress)?;
    // It was checked as it was fetched.
    let _ = std::fs::write(checked(&path), file.sha256);
    Ok(true)
}

/// Whether `download` has been downloaded: its file is in its place. It
/// may be another version's, which [`install`] would fetch again.
pub fn installed(download: &Download) -> bool {
    download.path().is_file()
}

/// Deletes `download`'s file, and the note that it was checked. Returns
/// whether there was one to delete.
pub fn remove(download: &Download) -> Result<bool, String> {
    let path = download.path();
    match std::fs::remove_file(&path) {
        Ok(()) => {
            let _ = std::fs::remove_file(checked(&path));
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// Whether the file at `path` is `file`. It's read through and hashed
/// only once: that it was is noted beside it, and from then on it's told
/// by its size and the note, which takes no time at each start. A file
/// of another size, as another version's is, isn't read at all.
fn in_place(file: &File, path: &Path) -> bool {
    if !std::fs::metadata(path).is_ok_and(|m| m.len() == file.size) {
        return false;
    }
    let note = checked(path);
    if std::fs::read_to_string(&note).is_ok_and(|hash| hash.trim() == file.sha256) {
        return true;
    }
    let right = std::fs::File::open(path).is_ok_and(|f| file.matches_read(f).unwrap_or(false));
    if right {
        let _ = std::fs::write(&note, file.sha256);
    }
    right
}

/// Where it's noted which file the one at `path` was checked to be: its
/// hash, in a file beside it ("it.wdict.sha256").
fn checked(path: &Path) -> PathBuf {
    let mut note = path.as_os_str().to_owned();
    note.push(".sha256");
    PathBuf::from(note)
}

/// A file attached to a release on GitHub, and what it must be.
pub struct File<'a> {
    /// The release's tag.
    pub release: &'a str,
    pub name: &'a str,
    pub size: u64,
    /// In lowercase hex.
    pub sha256: &'a str,
}

/// Downloads `file` to `path`, telling `progress` how far it's got, in
/// percent, if it's what it should be. Errors are short, to fit under a
/// setting.
pub fn save(file: &File, path: &Path, progress: &mut impl FnMut(u32)) -> Result<(), String> {
    // Fetched beside it, and moved in place once it's all there and right:
    // the one in use, if any, keeps working until then.
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let result =
        fetch(file, &part, progress).and_then(|()| std::fs::rename(&part, path).map_err(unsaved));
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

fn fetch(file: &File, part: &Path, progress: &mut impl FnMut(u32)) -> Result<(), String> {
    let out = std::fs::File::create(part).map_err(unsaved)?;
    let mut receiving = Receiving::new(file, BufWriter::with_capacity(WRITE_BUFFER, out))?;
    let mut shown = 0;
    let path = format!("{RELEASES}{}/{}", file.release, file.name);
    // Why the sink stopped, if it did: what to say is picked below, once
    // the fetch has returned, so the sink needs no words.
    let mut stopped = None;
    let status = http::fetch(HOST, &path, |chunk| {
        receiving.take(chunk).map_err(|e| {
            stopped = Some(e);
            String::new()
        })?;
        let percent = (receiving.received * 100 / file.size.max(1)) as u32;
        if percent != shown {
            shown = percent;
            progress(percent);
        }
        Ok(())
    })
    .map_err(|_| stopped.take().map_or_else(unreachable, Stop::message))?;
    if status != 200 {
        return Err(fill(tr().download_status, &[("status", &status)]));
    }
    let out = receiving.finish()?;
    out.into_inner()
        .map_err(|e| unsaved(e.into_error()))?
        .sync_all()
        .map_err(unsaved)
}

/// How much is written to the file being downloaded at a time.
const WRITE_BUFFER: usize = 256 * 1024;
/// How much of a file is read at a time to check it.
const READ_CHUNK: usize = 64 * 1024;

/// A file coming in: each piece is hashed and written to `out` as it
/// arrives, so not even the biggest is ever held whole.
struct Receiving<'a, W: Write> {
    file: &'a File<'a>,
    out: W,
    hash: Sha256,
    received: u64,
}

/// Why a [`Receiving`] gave up.
#[derive(Debug)]
enum Stop {
    /// More came than the file is: it isn't the one asked for.
    Oversized,
    /// The hash couldn't be computed.
    Hash,
    Write(std::io::Error),
}

impl Stop {
    fn message(self) -> String {
        match self {
            Stop::Oversized | Stop::Hash => damaged(),
            Stop::Write(e) => unsaved(e),
        }
    }
}

impl<'a, W: Write> Receiving<'a, W> {
    fn new(file: &'a File<'a>, out: W) -> Result<Self, String> {
        Ok(Self {
            file,
            out,
            hash: Sha256::new().ok_or_else(damaged)?,
            received: 0,
        })
    }

    fn take(&mut self, chunk: &[u8]) -> Result<(), Stop> {
        self.received += chunk.len() as u64;
        if self.received > self.file.size {
            return Err(Stop::Oversized);
        }
        if !self.hash.update(chunk) {
            return Err(Stop::Hash);
        }
        self.out.write_all(chunk).map_err(Stop::Write)
    }

    /// `out`, with all that came written to it, if it was the whole file
    /// and nothing else.
    fn finish(self) -> Result<W, String> {
        let right = self.received == self.file.size
            && self
                .hash
                .finish()
                .is_some_and(|h| hex(&h) == self.file.sha256);
        if right {
            Ok(self.out)
        } else {
            Err(damaged())
        }
    }
}

fn unreachable() -> String {
    tr().download_unreachable.into()
}

fn damaged() -> String {
    tr().download_damaged.into()
}

fn unsaved(e: std::io::Error) -> String {
    fill(tr().save_failed, &[("reason", &e.kind())])
}

impl Download {
    /// How big it is to download, in whole megabytes.
    pub fn megabytes(&self) -> u64 {
        (self.size + 500_000) / 1_000_000
    }

    /// Where it's kept once it's downloaded.
    fn path(&self) -> PathBuf {
        offline::dicts_dir().join(format!("{}.wdict", self.language))
    }

    /// The file it's downloaded from, as it must be.
    fn file(&self) -> File<'_> {
        File {
            release: DICTIONARIES,
            name: self.file,
            size: self.size,
            sha256: self.sha256,
        }
    }
}

impl File<'_> {
    /// Whether what `source` reads is the file, whole and as released. It's
    /// read a piece at a time, and no further than the file is long.
    fn matches_read(&self, mut source: impl Read) -> std::io::Result<bool> {
        let Some(mut hash) = Sha256::new() else {
            return Ok(false);
        };
        let mut chunk = vec![0u8; READ_CHUNK];
        let mut read = 0u64;
        loop {
            let n = match source.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            read += n as u64;
            if read > self.size || !hash.update(&chunk[..n]) {
                return Ok(false);
            }
        }
        Ok(read == self.size && hash.finish().is_some_and(|h| hex(&h) == self.sha256))
    }

    /// Whether `bytes` are the file, whole and as released.
    #[cfg(test)]
    fn matches(&self, bytes: &[u8]) -> bool {
        self.matches_read(bytes).unwrap_or(false)
    }
}

/// SHA-256 computed a piece at a time, by Windows (CNG).
struct Sha256(BCRYPT_HASH_HANDLE);

impl Sha256 {
    fn new() -> Option<Self> {
        let mut handle = BCRYPT_HASH_HANDLE::default();
        // SAFETY: the SHA-256 pseudo-handle needs no provider to be opened
        // (Windows 10 and later), and CNG keeps the hash object itself when
        // none is given.
        unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut handle, None, None, 0) }
            .is_ok()
            .then_some(Self(handle))
    }

    /// Adds `bytes` to what's hashed; false if it couldn't be.
    fn update(&mut self, bytes: &[u8]) -> bool {
        // Fed in pieces CNG can take the length of.
        bytes
            .chunks(u32::MAX as usize)
            .all(|piece| unsafe { BCryptHashData(self.0, piece, 0) }.is_ok())
    }

    fn finish(self) -> Option<[u8; 32]> {
        let mut hash = [0u8; 32];
        unsafe { BCryptFinishHash(self.0, &mut hash, 0) }
            .is_ok()
            .then_some(hash)
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        // SAFETY: the handle was made by `BCryptCreateHash` and is only
        // destroyed here.
        unsafe {
            let _ = BCryptDestroyHash(self.0);
        }
    }
}

/// The SHA-256 of `bytes`, all at once.
#[cfg(test)]
fn sha256(bytes: &[u8]) -> Option<[u8; 32]> {
    let mut hash = Sha256::new()?;
    hash.update(bytes).then_some(())?;
    hash.finish()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes() {
        let empty = sha256(b"").map(|h| hex(&h));
        assert_eq!(
            empty.as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
        let abc = sha256(b"abc").map(|h| hex(&h));
        assert_eq!(
            abc.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    /// The SHA-256 of a million "a"s, from FIPS 180-2.
    const MILLION_A: &str = "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0";
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn hashes_known_vectors() {
        let two_blocks =
            sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq").map(|h| hex(&h));
        assert_eq!(
            two_blocks.as_deref(),
            Some("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1")
        );
        let million = sha256(&vec![b'a'; 1_000_000]).map(|h| hex(&h));
        assert_eq!(million.as_deref(), Some(MILLION_A));
    }

    #[test]
    fn hashes_the_same_however_it_is_cut() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let whole = sha256(&data).unwrap();
        // Around SHA-256's 64-byte blocks and its 55/56-byte padding edge.
        for size in [1, 55, 56, 63, 64, 65, 127, 128, 4096, 9_999] {
            let mut hash = Sha256::new().unwrap();
            for piece in data.chunks(size) {
                assert!(hash.update(piece));
            }
            assert_eq!(hash.finish().unwrap(), whole, "pieces of {size}");
        }
        // Empty pieces change nothing.
        let mut hash = Sha256::new().unwrap();
        assert!(hash.update(b""));
        assert!(hash.update(b"abc"));
        assert!(hash.update(b""));
        assert_eq!(hex(&hash.finish().unwrap()), ABC);
    }

    #[test]
    fn hashes_left_unfinished_are_let_go() {
        for _ in 0..1000 {
            let mut hash = Sha256::new().unwrap();
            assert!(hash.update(b"abc"));
        }
    }

    fn abc() -> File<'static> {
        File {
            release: DICTIONARIES,
            name: "xx.wdict",
            size: 3,
            sha256: ABC,
        }
    }

    #[test]
    fn writes_what_comes_while_hashing_it() {
        let file = abc();
        let mut receiving = Receiving::new(&file, Vec::new()).unwrap();
        for piece in [&b"a"[..], b"", b"bc"] {
            receiving.take(piece).unwrap();
        }
        assert_eq!(receiving.received, 3);
        assert_eq!(receiving.finish().unwrap(), b"abc");
    }

    #[test]
    fn refuses_what_is_not_the_file() {
        let file = abc();
        // Too much: stopped as soon as it's past the size.
        let mut receiving = Receiving::new(&file, Vec::new()).unwrap();
        receiving.take(b"ab").unwrap();
        assert!(matches!(receiving.take(b"cd"), Err(Stop::Oversized)));
        // Too little, or something else of the same size.
        let mut receiving = Receiving::new(&file, Vec::new()).unwrap();
        receiving.take(b"ab").unwrap();
        assert!(receiving.finish().is_err());
        let mut receiving = Receiving::new(&file, Vec::new()).unwrap();
        receiving.take(b"abd").unwrap();
        assert!(receiving.finish().is_err());
    }

    #[test]
    fn says_why_writing_failed() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let file = abc();
        let mut receiving = Receiving::new(&file, Full).unwrap();
        match receiving.take(b"abc") {
            Err(Stop::Write(e)) => assert_eq!(e.kind(), std::io::ErrorKind::StorageFull),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn checks_what_is_read_a_piece_at_a_time() {
        let file = File {
            release: DICTIONARIES,
            name: "xx.wdict",
            size: 1_000_000,
            sha256: MILLION_A,
        };
        let mut a = vec![b'a'; 1_000_001];
        assert!(file.matches_read(&a[..1_000_000]).unwrap());
        assert!(!file.matches_read(&a[..]).unwrap());
        assert!(!file.matches_read(&a[..999_999]).unwrap());
        a[READ_CHUNK] = b'b';
        assert!(!file.matches_read(&a[..1_000_000]).unwrap());
    }

    #[test]
    fn lists_files_by_what_is_in_them() {
        for d in DOWNLOADS {
            assert_eq!(d.sha256.len(), 64, "{}", d.language);
            assert_eq!(d.file, format!("{}-{}.wdict", d.language, &d.sha256[..12]));
            assert_ne!(d.language, "en");
        }
        assert!(find("it").is_some());
        assert!(find("es").is_some());
        assert!(find("fr").is_some());
        assert!(find("de").is_some());
        assert!(find("pt").is_some());
        assert!(find("en").is_none());
    }

    #[test]
    fn takes_only_the_file_listed() {
        let d = Download {
            language: "xx",
            name: "X",
            file: "xx.wdict",
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        assert!(d.file().matches(b"abc"));
        assert!(!d.file().matches(b"abd"));
        assert!(!d.file().matches(b"abcd"));
    }

    #[test]
    fn checks_a_file_in_place_once() {
        let dir = std::env::temp_dir().join(format!("windict-dicts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("xx.wdict");
        let file = File {
            release: DICTIONARIES,
            name: "xx.wdict",
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        // Missing, of another size or with something else in it, it isn't
        // the file, and nothing is noted.
        assert!(!in_place(&file, &path));
        std::fs::write(&path, b"abcd").unwrap();
        assert!(!in_place(&file, &path));
        std::fs::write(&path, b"abd").unwrap();
        assert!(!in_place(&file, &path));
        assert!(!checked(&path).exists());
        // The file is, and that's noted, not to read it through again.
        std::fs::write(&path, b"abc").unwrap();
        assert!(in_place(&file, &path));
        assert_eq!(
            std::fs::read_to_string(checked(&path)).unwrap(),
            file.sha256
        );
        assert!(in_place(&file, &path));
        // A note of another file, as an older version leaves, says nothing
        // of this one: it's read through again.
        std::fs::write(checked(&path), "0000").unwrap();
        assert!(in_place(&file, &path));
        std::fs::write(checked(&path), "0000").unwrap();
        std::fs::write(&path, b"abd").unwrap();
        assert!(!in_place(&file, &path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checks_a_big_file_in_place() {
        let dir = std::env::temp_dir().join(format!("windict-dicts-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("xx.wdict");
        let file = File {
            release: DICTIONARIES,
            name: "xx.wdict",
            size: 1_000_000,
            sha256: MILLION_A,
        };
        // Many chunks long, with the change in the last one.
        let mut a = vec![b'a'; 1_000_000];
        a[999_999] = b'b';
        std::fs::write(&path, &a).unwrap();
        assert!(!in_place(&file, &path));
        a[999_999] = b'a';
        std::fs::write(&path, &a).unwrap();
        assert!(in_place(&file, &path));
        assert_eq!(std::fs::read_to_string(checked(&path)).unwrap(), MILLION_A);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
