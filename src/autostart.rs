//! "Start with Windows" via the per-user Run key.
//!
//! There's one entry for every copy, the installed one and those run from
//! a download: each sees and changes it only while it names that copy.

use std::path::Path;

use windows::core::{w, Owned, HSTRING, PCWSTR};
use windows::Win32::System::Registry::*;

use crate::installed::{self, same_path};
use crate::win;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: PCWSTR = w!("WinDict");

/// Whether this copy starts with Windows.
pub fn is_enabled() -> bool {
    registered().is_some_and(|current| names_this_copy(&current))
}

pub fn set(enabled: bool) {
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyW(HKEY_CURRENT_USER, RUN_KEY, &mut key).is_err() {
            return;
        }
        let key = Owned::new(key);
        if enabled {
            if let Some(command) = command() {
                let command = HSTRING::from(&command);
                let bytes = std::slice::from_raw_parts(
                    command.as_ptr() as *const u8,
                    (command.len() + 1) * 2,
                );
                let _ = RegSetValueExW(*key, VALUE, None, REG_SZ, Some(bytes));
            }
        } else if is_enabled() {
            let _ = RegDeleteValueW(*key, VALUE);
        }
    }
}

/// Points this copy's Run entry at the running executable. Release files
/// carry the version in their name, so after an update the entry still
/// names the old (possibly deleted) file.
pub fn sync() {
    let Some(command) = command() else { return };
    if registered().is_some_and(|current| current != command && names_this_copy(&current)) {
        set(true);
    }
}

fn command() -> Option<String> {
    Some(format!("\"{}\"", installed::launcher()?.display()))
}

/// Whether the Run entry's command line starts this copy: the installed
/// one names its launcher; one from a download, any WinDict executable in
/// its folder, as another version of it is named.
fn names_this_copy(command: &str) -> bool {
    let registered = Path::new(command.trim().trim_matches('"'));
    if let Some(dir) = installed::dir() {
        return same_path(registered, &dir.join(installed::LAUNCHER));
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    installed::is_windict_exe(registered)
        && registered
            .parent()
            .zip(exe.parent())
            .is_some_and(|(a, b)| same_path(a, b))
}

/// The Run entry's command line, if the entry exists.
fn registered() -> Option<String> {
    win::reg_string(HKEY_CURRENT_USER, RUN_KEY, VALUE)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WinDict executable named `name` in the folder this test runs from,
    /// as a Run entry from a download would name it.
    fn beside_me(name: &str) -> String {
        let exe = std::env::current_exe().unwrap();
        exe.parent().unwrap().join(name).display().to_string()
    }

    /// The tests read the Run entry as a downloaded copy does; the
    /// installed copy only ever answers to its own launcher.
    fn downloaded() -> bool {
        installed::dir().is_none()
    }

    #[test]
    fn names_this_copy_with_or_without_quotes() {
        if !downloaded() {
            return;
        }
        let path = beside_me("WinDict.exe");
        assert!(names_this_copy(&path));
        assert!(names_this_copy(&format!("\"{path}\"")));
        assert!(names_this_copy(&format!("  \"{path}\"  ")));
    }

    #[test]
    fn names_this_copy_as_windows_reads_paths() {
        if !downloaded() {
            return;
        }
        let path = beside_me("WinDict.exe");
        assert!(names_this_copy(&path.to_uppercase()));
        assert!(names_this_copy(&path.to_lowercase()));
        assert!(names_this_copy(&path.replace('\\', "/")));
        // Any version of it in the same folder is this copy, updated.
        assert!(names_this_copy(&format!(
            "\"{}\"",
            beside_me("WinDict-0.39.0.exe")
        )));
        assert!(names_this_copy(&beside_me("windict-uiaccess.EXE")));
    }

    #[test]
    fn names_this_copy_not_elsewhere_or_otherwise() {
        if !downloaded() {
            return;
        }
        // Another folder: another copy.
        let exe = std::env::current_exe().unwrap();
        let elsewhere = exe.parent().unwrap().join("other").join("WinDict.exe");
        assert!(!names_this_copy(&elsewhere.display().to_string()));
        assert!(!names_this_copy(r#""C:\Somewhere Else\WinDict.exe""#));
        // Not WinDict.
        assert!(!names_this_copy(&beside_me("Notepad.exe")));
        assert!(!names_this_copy(&beside_me("WinDict.txt")));
        // WinDict never writes arguments, so an entry with them isn't its.
        assert!(!names_this_copy(&format!(
            "\"{}\" --quiet",
            beside_me("WinDict.exe")
        )));
        assert!(!names_this_copy(""));
    }
}
