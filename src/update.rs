//! Updates. Once a day the latest release on GitHub is looked up; when it's
//! newer, the tray icon and menu say so, and "Update app" installs it.
//!
//! The portable edition downloads the new executable next to itself, starts
//! it and quits; the new one waits for it to exit and deletes it. The
//! installed edition can't write to Program Files: it runs the scheduled
//! task its installer registered (installer/update.ps1), which runs the
//! installed WinDict.exe elevated, without asking, with [`APPLY`]: see
//! [`Task`].

use std::ffi::{c_void, OsString};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;
use windows::core::{Owned, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};

use crate::dicts;
use crate::http;
use crate::i18n::{fill, tr};
use crate::installed;
use crate::win;

const API_HOST: &str = "api.github.com";
const LATEST: &str = "/repos/BosioPietro/WinDict/releases/latest";
/// Opened when the installed edition can't update itself.
pub const RELEASES_PAGE: &str = "https://github.com/BosioPietro/WinDict/releases/latest";
/// The scheduled task that installs the new version.
const TASK: &str = "WinDict Update";
/// What the new executable is started with: `--replace <pid> <path>`.
const REPLACE: &str = "--replace";
/// Anything bigger isn't a WinDict executable.
const MAX_SIZE: u64 = 64 * 1024 * 1024;
/// How long the new executable waits for the old one to exit.
const EXIT_WAIT_MS: u32 = 30_000;
/// What the update task runs the installed WinDict.exe with.
const APPLY: &str = "--apply-update";
/// What that one starts its copy with, once the setup is downloaded:
/// `--run-setup <setup>`.
const RUN_SETUP: &str = "--run-setup";
/// The copy's name, beside the setup.
const RUNNER: &str = "WinDict-update.exe";
/// What the update did, and why it failed, in the installed folder: nobody
/// sees the task run.
const LOG: &str = "update.log";
/// A log bigger than this starts again.
const LOG_MAX: u64 = 256 * 1024;
/// How long WinDict is given to quit by itself before the setup runs, which
/// would end it without taking its icon off the notification area.
const CLOSE_WAIT_MS: u64 = 5_000;
/// The switches the setup is run with.
const SETUP_SWITCHES: [&str; 3] = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"];

/// A newer version than this one, and its executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Like "v0.21.0".
    pub tag: String,
    exe: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Latest {
    tag_name: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    /// "sha256:<hex>", which GitHub computes on upload.
    #[serde(default)]
    digest: Option<String>,
}

/// Looks up the latest release: `Some` if it's newer than this version.
pub fn check() -> Result<Option<Release>, String> {
    latest(Edition::current(), Arch::current())
}

/// Looks up the latest release: `Some` if it's newer than this version and
/// has the file that updates `edition` on `arch`.
fn latest(edition: Edition, arch: Arch) -> Result<Option<Release>, String> {
    let (status, body) = http::get(API_HOST, LATEST)?;
    if status != 200 {
        return Err(fill(tr().download_status, &[("status", &status)]));
    }
    parse(&body, env!("CARGO_PKG_VERSION"), edition, arch)
}

/// The processor this copy was built for, which decides which of a
/// release's files update it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Arch {
    X64,
    Arm64,
}

impl Arch {
    fn current() -> Arch {
        if cfg!(target_arch = "aarch64") {
            Arch::Arm64
        } else {
            Arch::X64
        }
    }

    /// What a release's files for it are marked with, before their
    /// extension: nothing for x64, whose files came first.
    fn mark(self) -> &'static str {
        match self {
            Arch::X64 => "",
            Arch::Arm64 => "-arm64",
        }
    }
}

/// How this copy of WinDict was installed, which decides what updates it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Edition {
    /// An executable run from wherever it was downloaded.
    Portable,
    /// By the setup, in Program Files.
    Installed,
}

impl Edition {
    fn current() -> Edition {
        if installed::dir().is_some() {
            Edition::Installed
        } else {
            Edition::Portable
        }
    }

    /// The release file that updates it, built for `arch`.
    fn file(self, tag: &str, arch: Arch) -> String {
        let mark = arch.mark();
        match self {
            Edition::Portable => format!("WinDict-{tag}{mark}.exe"),
            Edition::Installed => format!("WinDict-{tag}{mark}-setup.exe"),
        }
    }
}

/// Whether "Update app" runs the update task, rather than replacing this
/// executable itself.
pub fn by_task() -> bool {
    Edition::current() != Edition::Portable
}

/// The release in the GitHub API's `json`, if it's newer than `current` and
/// has the file that updates `edition` on `arch`, with a digest to check it
/// by.
fn parse(
    json: &[u8],
    current: &str,
    edition: Edition,
    arch: Arch,
) -> Result<Option<Release>, String> {
    let latest: Latest =
        serde_json::from_slice(json).map_err(|_| tr().download_damaged.to_string())?;
    let (Some(latest_version), Some(current)) = (version(&latest.tag_name), version(current))
    else {
        return Ok(None);
    };
    if latest_version <= current {
        return Ok(None);
    }
    let tag = latest.tag_name;
    let exe = edition.file(&tag, arch);
    let release = latest.assets.into_iter().find_map(|asset| {
        let sha256 = asset.digest?.strip_prefix("sha256:")?.to_ascii_lowercase();
        let hex = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        (asset.name == exe && hex && asset.size <= MAX_SIZE).then_some(Release {
            tag: tag.clone(),
            exe: asset.name,
            size: asset.size,
            sha256,
        })
    });
    Ok(release)
}

/// "v1.2.3" or "1.2.3", as numbers. Nothing else is a version, so a tag
/// that is one is safe in a URL.
fn version(tag: &str) -> Option<(u32, u32, u32)> {
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
    let mut next = || -> Option<u32> {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

/// Installs `release`. The portable edition downloads it, starts it and
/// returns, for this one to quit; the others start the task that installs
/// it, which closes this one.
pub fn install(release: &Release) -> Result<(), String> {
    if by_task() {
        return run_task();
    }
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = current
        .parent()
        .ok_or_else(|| tr().update_failed.to_string())?;
    let path = dir.join(&release.exe);
    let file = dicts::File {
        release: &release.tag,
        name: &release.exe,
        size: release.size,
        sha256: &release.sha256,
    };
    dicts::save(&file, &path, &mut |_| {})?;
    std::process::Command::new(&path)
        .arg(REPLACE)
        .arg(std::process::id().to_string())
        .arg(&current)
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

fn run_task() -> Result<(), String> {
    let schtasks = crate::win::windows_dir().join("System32\\schtasks.exe");
    let ran = std::process::Command::new(schtasks)
        .args(["/Run", "/TN", TASK])
        .creation_flags(CREATE_NO_WINDOW.0)
        .status()
        .is_ok_and(|s| s.success());
    if ran {
        Ok(())
    } else {
        Err(tr().update_task_missing.into())
    }
}

/// Whether `old`, the executable `current` replaces, may be deleted: a
/// WinDict one, in the same folder, but not `current` itself. The paths are
/// compared as Windows reads them (`installed::same_path`).
fn removable(old: &Path, current: &Path) -> bool {
    installed::is_windict_exe(old)
        && !installed::same_path(old, current)
        && match (old.parent(), current.parent()) {
            (Some(a), Some(b)) => installed::same_path(a, b),
            _ => false,
        }
}

/// This executable was started by the version it replaces, to take its place.
pub struct Replacing {
    old: PathBuf,
}

impl Replacing {
    /// From the command line, if it says so.
    pub fn from_args() -> Option<Replacing> {
        let mut args = std::env::args_os().skip(1);
        if args.next()? != REPLACE {
            return None;
        }
        // Its process id, which can be another's by the time it's read:
        // the instance mutex is waited on instead.
        let _pid: u32 = args.next()?.to_str()?.parse().ok()?;
        let old = PathBuf::from(args.next()?);
        Some(Replacing { old })
    }

    /// Waits, for a while, for the old version to exit and let go of
    /// `instance`, the mutex the running WinDict holds. Returns whether it
    /// did, which makes this one the running WinDict.
    pub fn wait(&self, instance: HANDLE) -> bool {
        let waited = unsafe { WaitForSingleObject(instance, EXIT_WAIT_MS) };
        waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED
    }

    /// Deletes the old executable, if it's a WinDict one beside this one.
    /// Windows may hold on to it for a moment after it exits.
    pub fn remove_old(&self) {
        let Ok(current) = std::env::current_exe() else {
            return;
        };
        if !removable(&self.old, &current) {
            return;
        }
        for _ in 0..20 {
            if std::fs::remove_file(&self.old).is_ok() || !self.old.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// What the update task asks of WinDict.exe: never the app, as it runs
/// elevated.
///
/// The installed WinDict.exe, started by the task, checks for the latest
/// release and downloads its setup to a folder only administrators can
/// change. It can't run the setup and wait for it: the setup replaces
/// WinDict.exe, and stops whatever runs from the installed folder. So it
/// copies itself beside the setup and starts the copy, which closes the
/// running WinDict, runs the setup, logs how it went and cleans up.
#[derive(Debug, PartialEq)]
pub enum Task {
    /// Download the latest setup and hand it over ([`APPLY`]).
    Fetch,
    /// Run the setup at this path, from the copy beside it ([`RUN_SETUP`]).
    Install(PathBuf),
    /// One of those, but not as they're given: nothing is done.
    Malformed,
}

impl Task {
    /// From the command line, if it's the task's.
    pub fn from_args() -> Option<Task> {
        Task::parse(std::env::args_os().skip(1))
    }

    fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Task> {
        let first = args.next()?;
        let task = if first == APPLY {
            Task::Fetch
        } else if first == RUN_SETUP {
            match args.next() {
                Some(setup) => Task::Install(PathBuf::from(setup)),
                None => return Some(Task::Malformed),
            }
        } else {
            return None;
        };
        Some(if args.next().is_none() {
            task
        } else {
            Task::Malformed
        })
    }

    /// Does it, and returns the exit code: Task Scheduler shows it.
    pub fn run(self) -> i32 {
        match self {
            Task::Fetch => fetch(),
            Task::Install(setup) => install_setup(&setup),
            Task::Malformed => 1,
        }
    }
}

/// [`Task::Fetch`], from the installed folder.
fn fetch() -> i32 {
    // Not the installed copy: there's nowhere safe to log to either.
    let Some(dir) = installed::dir() else {
        return 1;
    };
    let log = dir.join(LOG);
    match fetch_in(&dir) {
        Ok(done) => {
            write_log(&log, &done);
            0
        }
        Err(e) => {
            write_log(&log, &format!("Update failed: {e}"));
            restart(&dir, &log);
            1
        }
    }
}

/// Downloads the setup that updates WinDict installed in `dir` and starts a
/// copy of this executable to run it. Returns what it did.
fn fetch_in(dir: &Path) -> Result<String, String> {
    trusted(dir)?;
    let Some(release) = latest(Edition::Installed, Arch::current())? else {
        return Ok(format!(
            "WinDict {} is up to date",
            env!("CARGO_PKG_VERSION")
        ));
    };
    let work = win::admin_temp_dir("WinDict-update")
        .map_err(|e| format!("No folder to download to: {e}"))?;
    let handed = hand_over(&work, &release);
    if handed.is_err() {
        remove_dir(&work);
    }
    handed.map(|()| {
        format!(
            "Downloaded {}, installing it over WinDict {}",
            release.exe,
            env!("CARGO_PKG_VERSION")
        )
    })
}

/// Downloads `release`'s setup into `work` and starts a copy of this
/// executable there to run it.
fn hand_over(work: &Path, release: &Release) -> Result<(), String> {
    let setup = work.join(&release.exe);
    let file = dicts::File {
        release: &release.tag,
        name: &release.exe,
        size: release.size,
        sha256: &release.sha256,
    };
    dicts::save(&file, &setup, &mut |_| {})?;
    let runner = work.join(RUNNER);
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    std::fs::copy(&current, &runner).map_err(|e| format!("{RUNNER} couldn't be made: {e}"))?;
    Command::new(&runner)
        .arg(RUN_SETUP)
        .arg(&setup)
        .spawn()
        .map(drop)
        .map_err(|e| format!("{RUNNER} couldn't be started: {e}"))
}

/// [`Task::Install`], from the copy beside `setup`.
fn install_setup(setup: &Path) -> i32 {
    let Some(dir) = installed::install_dir() else {
        return 1;
    };
    let log = dir.join(LOG);
    // Started any other way, nothing is run, nor deleted.
    if let Err(e) = runner_of(setup) {
        write_log(&log, &format!("Update failed: {e}"));
        return 1;
    }
    let mut closed = false;
    let result = trusted(&dir).and_then(|()| {
        closed = close_windict(&dir);
        run_setup(setup)
    });
    let name = setup.file_name().unwrap_or_default().to_string_lossy();
    match &result {
        Ok(()) => write_log(&log, &format!("Installed {name}")),
        Err(e) => write_log(&log, &format!("Update failed: {e}")),
    }
    // The setup starts WinDict again only if it was the one to stop it.
    if result.is_err() || closed {
        restart(&dir, &log);
    }
    clean_up(setup);
    i32::from(result.is_err())
}

/// Whether this is the copy [`hand_over`] made, beside `setup`.
fn runner_of(setup: &Path) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    if is_runner_of(&current, setup) {
        Ok(())
    } else {
        Err(format!("{} isn't a setup beside {RUNNER}", setup.display()))
    }
}

/// Whether `current` is the copy [`hand_over`] made, and `setup` a setup
/// beside it.
fn is_runner_of(current: &Path, setup: &Path) -> bool {
    let is_runner = current
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(RUNNER));
    let beside = match (current.parent(), setup.parent()) {
        (Some(a), Some(b)) => installed::same_path(a, b),
        _ => false,
    };
    let is_setup = installed::is_windict_exe(setup)
        && setup
            .to_string_lossy()
            .to_lowercase()
            .ends_with("-setup.exe");
    is_runner && beside && is_setup
}

/// Whether what runs elevated may: this process is, and WinDict is in
/// Program Files\WinDict, where installer/windict.iss allows it, and only
/// administrators can change it.
fn trusted(dir: &Path) -> Result<(), String> {
    if !elevated() {
        return Err("The update task isn't running elevated".into());
    }
    match program_files() {
        Some(program_files) if in_program_files(dir, &program_files) => Ok(()),
        _ => Err(format!("{} isn't Program Files\\WinDict", dir.display())),
    }
}

/// Whether `dir` is `program_files`' WinDict folder.
fn in_program_files(dir: &Path, program_files: &Path) -> bool {
    installed::same_path(dir, &program_files.join("WinDict"))
}

/// Program Files, from Windows, not from %ProgramFiles%, which the user
/// can set.
fn program_files() -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None).ok()?;
        let read = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const c_void));
        read.map(PathBuf::from)
    }
}

/// Whether this process runs with administrator rights.
fn elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let token = Owned::new(token);
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        GetTokenInformation(
            *token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok()
            && elevation.TokenIsElevated != 0
    }
}

/// Runs `setup` silently and waits for it.
fn run_setup(setup: &Path) -> Result<(), String> {
    let name = setup.file_name().unwrap_or_default().to_string_lossy();
    let status = Command::new(setup)
        .args(SETUP_SWITCHES)
        .status()
        .map_err(|e| format!("{name} couldn't be started: {e}"))?;
    match status.code() {
        Some(0) => Ok(()),
        Some(code) => Err(format!("{name} failed ({code})")),
        None => Err(format!("{name} failed")),
    }
}

/// The main windows of WinDict installed in `dir` running in this session,
/// either build, with their processes.
fn windict_windows(dir: &Path) -> Vec<(HWND, Owned<HANDLE>)> {
    let exes = [dir.join(installed::LAUNCHER), dir.join(installed::UIACCESS)];
    let mut found = Vec::new();
    let mut after = None;
    unsafe {
        // Only the windows of this session's desktop are found.
        while let Ok(hwnd) = FindWindowExW(None, after, crate::app::MAIN_CLASS, PCWSTR::null()) {
            if hwnd.is_invalid() {
                break;
            }
            after = Some(hwnd);
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
            let Ok(process) = OpenProcess(access, false, pid) else {
                continue;
            };
            let process = Owned::new(process);
            if image(*process)
                .is_some_and(|image| exes.iter().any(|exe| installed::same_path(&image, exe)))
            {
                found.push((hwnd, process));
            }
        }
    }
    found
}

/// The executable `process` runs.
fn image(process: HANDLE) -> Option<PathBuf> {
    let mut buffer = [0u16; 1024];
    let mut len = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }
    Some(PathBuf::from(String::from_utf16_lossy(
        &buffer[..len as usize],
    )))
}

/// Asks WinDict installed in `dir` to quit, as Quit in its menu does, so its
/// icon leaves the notification area with it, and waits a while for it.
/// Returns whether it was running.
fn close_windict(dir: &Path) -> bool {
    let found = windict_windows(dir);
    for (hwnd, _) in &found {
        unsafe {
            let _ = PostMessageW(Some(*hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let deadline = win::now_ms() + CLOSE_WAIT_MS;
    for (_, process) in &found {
        let left = deadline.saturating_sub(win::now_ms());
        unsafe {
            WaitForSingleObject(**process, left as u32);
        }
    }
    !found.is_empty()
}

/// Starts WinDict installed in `dir` again, unless it's running: nobody
/// sees an update fail, and WinDict should be there after it. Through
/// Explorer, so it runs as the user, not elevated.
fn restart(dir: &Path, log: &Path) {
    let launcher = dir.join(installed::LAUNCHER);
    if !launcher.exists() || !windict_windows(dir).is_empty() {
        return;
    }
    let explorer = win::windows_dir().join("explorer.exe");
    if let Err(e) = Command::new(explorer).arg(&launcher).spawn() {
        write_log(log, &format!("WinDict couldn't be started again: {e}"));
    }
}

/// Deletes `setup`, which may be held for a moment by an antivirus, and
/// the copy running this, with the folder they're in, once Windows starts
/// again: it can't be deleted while it runs.
fn clean_up(setup: &Path) {
    for _ in 0..20 {
        if std::fs::remove_file(setup).is_ok() || !setup.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let Ok(current) = std::env::current_exe() else {
        return;
    };
    for path in [Some(current.as_path()), current.parent()]
        .into_iter()
        .flatten()
    {
        unsafe {
            let _ = MoveFileExW(
                &HSTRING::from(path.as_os_str()),
                PCWSTR::null(),
                MOVEFILE_DELAY_UNTIL_REBOOT,
            );
        }
    }
}

/// Deletes the folder `dir` and what's in it, which may be held for a
/// moment by an antivirus.
fn remove_dir(dir: &Path) {
    for _ in 0..20 {
        if std::fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Adds `message` to the log at `path`, starting it again once it's grown
/// big. Never fails.
fn write_log(path: &Path, message: &str) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_MAX) {
        let _ = std::fs::remove_file(path);
    }
    let line = log_line(&now(), message);
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()));
}

/// A line of the log: when, and what, on one line.
fn log_line(stamp: &str, message: &str) -> String {
    let message = message.replace("\r\n", " ").replace(['\r', '\n'], " ");
    format!("{stamp} {message}\r\n")
}

/// The local time, as the log has it.
fn now() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "880316e20297068fd9a2a449ed89c4cd5d53eb4a658c506ce63f0144c6571572";

    fn latest(tag: &str) -> String {
        format!(
            r#"{{"tag_name": "{tag}", "assets": [
                {{"name": "WinDict-{tag}.exe", "size": 8441344, "digest": "sha256:{DIGEST}"}},
                {{"name": "WinDict-{tag}-setup.exe", "size": 8441344, "digest": "sha256:{DIGEST}"}},
                {{"name": "WinDict-{tag}-arm64.exe", "size": 8441345, "digest": "sha256:{DIGEST}"}},
                {{"name": "WinDict-{tag}-arm64-setup.exe", "size": 8441346, "digest": "sha256:{DIGEST}"}},
                {{"name": "notes.txt", "size": 2404}}
            ]}}"#
        )
    }

    fn parse(json: &str, current: &str, edition: Edition) -> Result<Option<Release>, String> {
        super::parse(json.as_bytes(), current, edition, Arch::X64)
    }

    #[test]
    fn reads_versions() {
        assert_eq!(version("v0.20.3"), Some((0, 20, 3)));
        assert_eq!(version("1.2.10"), Some((1, 2, 10)));
        for tag in [
            "v1.2",
            "v1.2.3.4",
            "v1.2.x",
            "v1..3",
            "dictionaries",
            "v1.2.3-rc1",
            "",
        ] {
            assert_eq!(version(tag), None, "{tag}");
        }
        assert!(version("v0.20.10") > version("v0.20.9"));
    }

    #[test]
    fn finds_newer_releases() {
        let json = latest("v0.21.0");
        let release = parse(&json, "0.20.3", Edition::Portable).unwrap().unwrap();
        assert_eq!(release.tag, "v0.21.0");
        assert_eq!(release.exe, "WinDict-v0.21.0.exe");
        assert_eq!(release.size, 8441344);
        assert_eq!(release.sha256, DIGEST);
        let release = parse(&json, "0.20.3", Edition::Installed).unwrap().unwrap();
        assert_eq!(release.exe, "WinDict-v0.21.0-setup.exe");
        // On ARM, the files marked for it.
        let arm = |edition| super::parse(json.as_bytes(), "0.20.3", edition, Arch::Arm64);
        let release = arm(Edition::Portable).unwrap().unwrap();
        assert_eq!(
            (release.exe.as_str(), release.size),
            ("WinDict-v0.21.0-arm64.exe", 8441345)
        );
        let release = arm(Edition::Installed).unwrap().unwrap();
        assert_eq!(release.exe, "WinDict-v0.21.0-arm64-setup.exe");
        // Not newer.
        assert_eq!(parse(&json, "0.21.0", Edition::Portable), Ok(None));
        assert_eq!(parse(&json, "0.22.0", Edition::Portable), Ok(None));
    }

    #[test]
    fn removes_only_an_old_windict_beside_this_one() {
        // In place of this one, C:\Apps\WinDict-v0.21.0.exe.
        let removable =
            |old: &str| removable(Path::new(old), Path::new(r"C:\Apps\WinDict-v0.21.0.exe"));
        assert!(removable(r"C:\Apps\WinDict-v0.20.3.exe"));
        // The same folder, written another way.
        assert!(removable(r"c:\APPS\WinDict-v0.20.3.exe"));
        assert!(removable("C:/Apps/WinDict-v0.20.3.exe"));
        assert!(removable(r"\\?\C:\Apps\WinDict-v0.20.3.exe"));
        // Never this one, however it's written.
        assert!(!removable(r"C:\Apps\WinDict-v0.21.0.exe"));
        assert!(!removable(r"c:\apps\windict-V0.21.0.EXE"));
        assert!(!removable(r"\\?\C:\Apps\WinDict-v0.21.0.exe"));
        assert!(!removable("C:/Apps/WinDict-v0.21.0.exe"));
        // Nor one elsewhere, nor one that isn't WinDict.
        assert!(!removable(r"C:\Downloads\WinDict-v0.20.3.exe"));
        assert!(!removable(r"C:\Apps\notepad.exe"));
        assert!(!removable("WinDict-v0.20.3.exe"));
    }

    #[test]
    fn needs_an_executable_to_check() {
        let without_digest =
            r#"{"tag_name": "v1.0.0", "assets": [{"name": "WinDict-v1.0.0.exe", "size": 5}]}"#;
        assert_eq!(parse(without_digest, "0.1.0", Edition::Portable), Ok(None));
        let bad_digest = r#"{"tag_name": "v1.0.0", "assets": [
            {"name": "WinDict-v1.0.0.exe", "size": 5, "digest": "md5:abc"}]}"#;
        assert_eq!(parse(bad_digest, "0.1.0", Edition::Portable), Ok(None));
        let no_assets = r#"{"tag_name": "v1.0.0"}"#;
        assert_eq!(parse(no_assets, "0.1.0", Edition::Portable), Ok(None));
        assert!(parse("not json", "0.1.0", Edition::Portable).is_err());
    }

    fn task(args: &[&str]) -> Option<Task> {
        Task::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn reads_the_task_from_the_command_line() {
        assert_eq!(task(&["--apply-update"]), Some(Task::Fetch));
        assert_eq!(
            task(&["--run-setup", r"C:\Windows\Temp\x\WinDict-v1.0.0-setup.exe"]),
            Some(Task::Install(PathBuf::from(
                r"C:\Windows\Temp\x\WinDict-v1.0.0-setup.exe"
            )))
        );
        // Never the app instead, as it runs elevated.
        assert_eq!(task(&["--apply-update", "x"]), Some(Task::Malformed));
        assert_eq!(task(&["--run-setup"]), Some(Task::Malformed));
        assert_eq!(task(&["--run-setup", "a", "b"]), Some(Task::Malformed));
        // Not the task's.
        assert_eq!(task(&[]), None);
        assert_eq!(task(&["--replace", "1", "x"]), None);
        assert_eq!(task(&["--APPLY-UPDATE"]), None);
    }

    #[test]
    fn trusts_only_program_files_windict() {
        let program_files = Path::new(r"C:\Program Files");
        assert!(in_program_files(
            Path::new(r"C:\Program Files\WinDict"),
            program_files
        ));
        assert!(in_program_files(
            Path::new(r"c:\program files\windict\"),
            program_files
        ));
        assert!(!in_program_files(Path::new(r"C:\WinDict"), program_files));
        assert!(!in_program_files(
            Path::new(r"C:\Program Files\WinDict\sub"),
            program_files
        ));
        assert!(!in_program_files(
            Path::new(r"C:\Program Files (x86)\WinDict"),
            program_files
        ));
    }

    #[test]
    fn logs_one_line_per_message() {
        assert_eq!(
            log_line("2026-12-04 10:00:00", "Update failed: a\r\nb\nc"),
            "2026-12-04 10:00:00 Update failed: a b c\r\n"
        );
        let stamp = now();
        assert_eq!(stamp.len(), "2026-12-04 10:00:00".len());
    }

    #[test]
    fn starts_the_log_again_once_big() {
        let dir = std::env::temp_dir().join(format!("windict-log-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join(LOG);
        let _ = std::fs::remove_file(&log);
        write_log(&log, "first");
        write_log(&log, "second");
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains(" first\r\n") && text.ends_with(" second\r\n"));
        std::fs::write(&log, vec![b'x'; LOG_MAX as usize + 1]).unwrap();
        write_log(&log, "third");
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.len() < 100 && text.ends_with(" third\r\n"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runs_only_a_setup_beside_itself() {
        let dir = Path::new(r"C:\Windows\Temp\WinDict-update-0123456789abcdef");
        let runner = dir.join(RUNNER);
        let runs = |setup: &Path| is_runner_of(&runner, setup);
        assert!(runs(&dir.join("WinDict-v1.0.0-setup.exe")));
        assert!(runs(&dir.join("WinDict-v1.0.0-arm64-setup.exe")));
        assert!(!runs(&dir.join("WinDict-v1.0.0.exe")));
        assert!(!runs(&dir.join("evil-setup.exe")));
        assert!(!runs(Path::new(r"C:\Users\x\WinDict-v1.0.0-setup.exe")));
        // Never the installed WinDict.exe, started with the copy's switch.
        let installed = Path::new(r"C:\Program Files\WinDict\WinDict.exe");
        let setup = Path::new(r"C:\Program Files\WinDict\WinDict-v1.0.0-setup.exe");
        assert!(!is_runner_of(installed, setup));
        // Nor this test, wherever it runs.
        let here = std::env::current_exe().unwrap();
        assert!(runner_of(&here.with_file_name("WinDict-v1.0.0-setup.exe")).is_err());
    }
}
