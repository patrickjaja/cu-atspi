//! The IsEnabled guard: pure decisions plus the bus-free screen-reader probes.
//!
//! Rules (spec #306):
//! - `ScreenReaderEnabled` is never written.
//! - `IsEnabled` is never touched while a screen reader is active.
//! - `restore(previous)` turns IsEnabled off again only when we turned it on
//!   (`previous == false`) and it still holds the value we set (`true`).

use std::path::Path;

/// Everything we could learn about a running screen reader. `None` = that
/// source could not answer (property dropped in at-spi2-core 2.62, no portal, ...).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScreenReaderSignals {
    /// `org.a11y.Status.ScreenReaderEnabled`.
    pub property: Option<bool>,
    /// `org.gnome.desktop.a11y.applications screen-reader-enabled`, read through
    /// the settings portal.
    pub desktop_setting: Option<bool>,
    /// Name of a running screen-reader process of this user.
    pub process: Option<String>,
}

impl ScreenReaderSignals {
    /// Any positive signal counts. A missing signal never counts as "off".
    pub fn active(&self) -> bool {
        self.property == Some(true) || self.desktop_setting == Some(true) || self.process.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnableDecision {
    /// A screen reader is active: leave everything alone.
    SkipScreenReader,
    /// IsEnabled is already true: nothing to do, nothing to restore later.
    AlreadyEnabled,
    /// Set IsEnabled to true; the caller must restore `previous = false` later.
    Enable,
}

pub fn decide_enable(is_enabled: bool, screen_reader: bool) -> EnableDecision {
    if screen_reader {
        EnableDecision::SkipScreenReader
    } else if is_enabled {
        EnableDecision::AlreadyEnabled
    } else {
        EnableDecision::Enable
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreDecision {
    /// `previous` was true: we never changed anything.
    NothingToRestore,
    /// IsEnabled is already false: someone else changed it after us; not ours to touch.
    NotOurs,
    /// A screen reader started meanwhile and needs the bus on.
    SkipScreenReader,
    /// Set IsEnabled back to false.
    Restore,
}

impl RestoreDecision {
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            RestoreDecision::NothingToRestore => Some("nothing_to_restore"),
            RestoreDecision::NotOurs => Some("not_ours"),
            RestoreDecision::SkipScreenReader => Some("screen_reader_active"),
            RestoreDecision::Restore => None,
        }
    }
}

pub fn decide_restore(previous: bool, current: bool, screen_reader: bool) -> RestoreDecision {
    if previous {
        RestoreDecision::NothingToRestore
    } else if !current {
        RestoreDecision::NotOurs
    } else if screen_reader {
        RestoreDecision::SkipScreenReader
    } else {
        RestoreDecision::Restore
    }
}

const SCREEN_READERS: &[&str] = &["orca", "odilia"];

/// Is this process a screen reader? `comm` is `/proc/<pid>/comm`; `cmdline` the
/// NUL-separated `/proc/<pid>/cmdline` (Orca is a Python script, so `comm`
/// can be `python3` with the script as argv[1]).
pub fn is_screen_reader_process(comm: &str, cmdline: &[u8]) -> Option<&'static str> {
    let comm = comm.trim();
    if let Some(name) = SCREEN_READERS.iter().find(|n| **n == comm) {
        return Some(name);
    }
    let mut args = cmdline.split(|b| *b == 0).filter(|a| !a.is_empty());
    let argv0 = args.next()?;
    let base = |arg: &[u8]| -> String {
        let s = String::from_utf8_lossy(arg);
        s.rsplit('/').next().unwrap_or_default().to_string()
    };
    let first = base(argv0);
    if let Some(name) = SCREEN_READERS.iter().find(|n| **n == first) {
        return Some(name);
    }
    if first.starts_with("python") {
        // Skip interpreter flags (`python3 -O /usr/bin/orca`).
        let script = args.find(|a| !a.starts_with(b"-"))?;
        let script = base(script);
        return SCREEN_READERS.iter().find(|n| **n == script).copied();
    }
    None
}

/// Scan `proc_root` (normally `/proc`) for a screen reader owned by `uid`.
/// Reads only `comm` and `cmdline`; never signals anything.
pub fn find_screen_reader_process(proc_root: &Path, uid: u32) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let entries = std::fs::read_dir(proc_root).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let dir = entry.path();
        match std::fs::metadata(&dir) {
            Ok(meta) if meta.uid() == uid => {}
            _ => continue,
        }
        let comm = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
        let cmdline = std::fs::read(dir.join("cmdline")).unwrap_or_default();
        if let Some(found) = is_screen_reader_process(&comm, &cmdline) {
            return Some(found.to_string());
        }
    }
    None
}

/// Our own uid, from `/proc/self` (no libc call needed).
pub(crate) fn own_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_decisions() {
        assert_eq!(decide_enable(false, true), EnableDecision::SkipScreenReader);
        assert_eq!(decide_enable(true, true), EnableDecision::SkipScreenReader);
        assert_eq!(decide_enable(true, false), EnableDecision::AlreadyEnabled);
        assert_eq!(decide_enable(false, false), EnableDecision::Enable);
    }

    #[test]
    fn restore_only_if_ours() {
        // previous true: we never changed it, whatever it is now.
        assert_eq!(
            decide_restore(true, true, false),
            RestoreDecision::NothingToRestore
        );
        assert_eq!(
            decide_restore(true, false, false),
            RestoreDecision::NothingToRestore
        );
        // previous false, still true (our value): restore.
        assert_eq!(decide_restore(false, true, false), RestoreDecision::Restore);
        // previous false, already false: someone else did it.
        assert_eq!(
            decide_restore(false, false, false),
            RestoreDecision::NotOurs
        );
        assert_eq!(decide_restore(false, false, true), RestoreDecision::NotOurs);
        // a screen reader started meanwhile: leave it on.
        assert_eq!(
            decide_restore(false, true, true),
            RestoreDecision::SkipScreenReader
        );
    }

    #[test]
    fn missing_signals_do_not_count_as_off_or_on() {
        assert!(!ScreenReaderSignals::default().active());
        let s = ScreenReaderSignals {
            property: None,
            desktop_setting: None,
            process: Some("orca".into()),
        };
        assert!(s.active());
        let s = ScreenReaderSignals {
            property: Some(false),
            desktop_setting: Some(true),
            process: None,
        };
        assert!(s.active());
        let s = ScreenReaderSignals {
            property: Some(true),
            ..Default::default()
        };
        assert!(s.active());
        let s = ScreenReaderSignals {
            property: Some(false),
            desktop_setting: Some(false),
            process: None,
        };
        assert!(!s.active());
    }

    #[test]
    fn screen_reader_process_detection() {
        assert_eq!(is_screen_reader_process("orca\n", b""), Some("orca"));
        assert_eq!(
            is_screen_reader_process(
                "python3",
                b"/usr/bin/python3\0-O\0/usr/bin/orca\0--replace\0"
            ),
            Some("orca")
        );
        assert_eq!(
            is_screen_reader_process("odilia", b"/usr/bin/odilia\0"),
            Some("odilia")
        );
        assert_eq!(
            is_screen_reader_process("python3", b"/usr/bin/python3\0/home/u/orca-notes.py\0"),
            None
        );
        assert_eq!(
            is_screen_reader_process("bash", b"/bin/bash\0-c\0orca\0"),
            None
        );
        assert_eq!(is_screen_reader_process("mousepad", b""), None);
    }

    #[test]
    fn proc_scan_filters_by_uid_and_name() {
        let dir = std::env::temp_dir().join(format!("cu-atspi-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (pid, comm) in [("100", "bash"), ("200", "orca"), ("self", "orca")] {
            std::fs::create_dir_all(dir.join(pid)).unwrap();
            std::fs::write(dir.join(pid).join("comm"), format!("{comm}\n")).unwrap();
            std::fs::write(dir.join(pid).join("cmdline"), b"").unwrap();
        }
        let uid = own_uid().unwrap();
        assert_eq!(
            find_screen_reader_process(&dir, uid).as_deref(),
            Some("orca")
        );
        assert_eq!(find_screen_reader_process(&dir, uid.wrapping_add(1)), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
