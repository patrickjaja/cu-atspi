//! The IsEnabled lease.
//!
//! at-spi-bus-launcher persists `IsEnabled` into the GSettings key
//! `org.gnome.desktop.interface toolkit-accessibility`, so a value we set
//! outlives our process. The lease file records that *we* turned it on and
//! which processes ("holders", e.g. each Claude main process) still need it:
//!
//! - `enable(holder)`: if a lease exists and IsEnabled is still true, join it;
//!   otherwise apply the guard (screen reader / already enabled / enable) and,
//!   when we flip it on, create the lease *before* writing.
//! - `release(holder)`: drop the holder (and dead ones); when no live holder is
//!   left and the value is still our `true`, write `false` and delete the lease.
//! - `sweep()` (doctor): same as a release without a holder, so a crash is
//!   healed by the next doctor/enable.
//!
//! Holders are `(pid, start time)` from `/proc/<pid>/stat`, which defeats pid
//! reuse. The file lives in `$XDG_STATE_HOME/cu-atspi/` (fallback
//! `~/.local/state/cu-atspi/`) and every read-modify-write runs under an
//! exclusive lock on `lease.lock`.
//!
//! Restoring writes an explicit `false`. Where `toolkit-accessibility` was
//! unset before, it is now set to its default value; resetting the key to
//! "unset" would need the dconf writer protocol (or the dconf CLI), which we do
//! not use. The effective value is the same.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::bus::CallError;
use crate::guard::{EnableDecision, RestoreDecision, decide_enable, decide_restore};
use crate::types::{EnableResult, RestoreResult};

const LOCK_WAIT: Duration = Duration::from_secs(3);
const LEASE_FILE: &str = "is-enabled-lease.json";
const LOCK_FILE: &str = "lease.lock";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub pid: u32,
    /// `starttime` (field 22 of `/proc/<pid>/stat`, clock ticks since boot).
    pub start: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    /// IsEnabled before we turned it on (always false today; kept for the record).
    pub original: bool,
    pub holders: Vec<Holder>,
}

/// `starttime` from a `/proc/<pid>/stat` line. The comm field may contain
/// spaces and parentheses, so fields are counted after the last `)`.
pub fn parse_start_time(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // After ")": field 3 (state) is index 0, so field 22 is index 19.
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// The holder identity of a running process, `None` when it is not running.
pub fn holder_for(pid: u32) -> Option<Holder> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(Holder {
        pid,
        start: parse_start_time(&stat)?,
    })
}

/// Same pid *and* same start time: a reused pid is a dead holder.
pub fn holder_alive(h: &Holder) -> bool {
    holder_for(h.pid) == Some(*h)
}

/// Stable key for the session bus this lease belongs to: the address with
/// its `guid=` dropped, hashed (FNV-1a). The systemd user bus
/// (`unix:path=/run/user/<uid>/bus`) keeps one key across logins; a nested or
/// private bus (dbus-run-session, test sessions) gets its own, so it can never
/// void the real session's lease.
pub fn bus_key(address: &str) -> String {
    let stable = address
        .split(';')
        .map(|a| {
            a.split(',')
                .filter(|kv| !kv.starts_with("guid="))
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect::<Vec<_>>()
        .join(";");
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in stable.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("bus-{h:016x}")
}

/// The session bus address zbus will use.
pub(crate) fn session_bus_address() -> Option<String> {
    std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .ok()
        .filter(|a| !a.is_empty())
        .or_else(|| {
            std::env::var("XDG_RUNTIME_DIR")
                .ok()
                .filter(|d| !d.is_empty())
                .map(|d| format!("unix:path={d}/bus"))
        })
}

pub(crate) fn default_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".local/state"))
        })?;
    Some(base.join("cu-atspi").join(bus_key(&session_bus_address()?)))
}

/// The lease directory plus its lock.
pub struct LeaseStore {
    dir: PathBuf,
}

pub(crate) struct Locked {
    _file: File,
}

impl LeaseStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub(crate) fn default_store() -> Option<Self> {
        default_dir().map(Self::new)
    }

    pub(crate) fn exists(&self) -> bool {
        self.dir.join(LEASE_FILE).exists()
    }

    pub(crate) fn lock(&self) -> Result<Locked, String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("lease dir {}: {e}", self.dir.display()))?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(LOCK_FILE))
            .map_err(|e| format!("lease lock: {e}"))?;
        let end = Instant::now() + LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Locked { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(format!("lease lock: {e}")),
            }
        }
    }

    pub(crate) fn load(&self, _lock: &Locked) -> Option<Lease> {
        let mut text = String::new();
        File::open(self.dir.join(LEASE_FILE))
            .ok()?
            .read_to_string(&mut text)
            .ok()?;
        // A corrupt file still means "we turned it on": keep a lease with no holders.
        Some(serde_json::from_str(&text).unwrap_or_default())
    }

    pub(crate) fn save(&self, _lock: &Locked, lease: Option<&Lease>) -> Result<(), String> {
        let path = self.dir.join(LEASE_FILE);
        let Some(lease) = lease else {
            return match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("remove lease: {e}")),
            };
        };
        let tmp = self.dir.join(format!("{LEASE_FILE}.tmp"));
        let body = serde_json::to_vec(lease).map_err(|e| e.to_string())?;
        File::create(&tmp)
            .and_then(|mut f| f.write_all(&body).and_then(|_| f.sync_all()))
            .and_then(|_| std::fs::rename(&tmp, &path))
            .map_err(|e| format!("write lease: {e}"))
    }

    #[cfg(test)]
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

/// Access to `org.a11y.Status.IsEnabled` and the screen-reader state.
#[allow(async_fn_in_trait)]
pub(crate) trait StatusOps {
    async fn read(&self) -> Result<bool, CallError>;
    async fn write(&self, value: bool) -> Result<(), CallError>;
    async fn screen_reader(&self) -> bool;
}

#[derive(Debug)]
pub(crate) enum LeaseError {
    Bus(CallError),
    Other(String),
}

impl From<CallError> for LeaseError {
    fn from(e: CallError) -> Self {
        LeaseError::Bus(e)
    }
}

impl From<String> for LeaseError {
    fn from(e: String) -> Self {
        LeaseError::Other(e)
    }
}

pub(crate) async fn lease_enable<S: StatusOps>(
    store: &LeaseStore,
    holder: Holder,
    st: &S,
    alive: impl Fn(&Holder) -> bool,
) -> Result<EnableResult, LeaseError> {
    let lock = store.lock()?;
    let mut lease = store.load(&lock);
    if let Some(l) = lease.as_mut() {
        l.holders.retain(|h| alive(h) && h.pid != holder.pid);
    }
    let current = st.read().await?;
    let screen_reader = st.screen_reader().await;

    if let Some(mut l) = lease.take() {
        if current {
            // Still our `true`: join (a lease whose holders all died is adopted).
            l.holders.push(holder);
            let holders = l.holders.len();
            store.save(&lock, Some(&l))?;
            return Ok(EnableResult {
                previous: l.original,
                changed: false,
                screen_reader,
                reason: Some("joined".into()),
                holders,
            });
        }
        // Someone turned it off after us: the lease is void.
        store.save(&lock, None)?;
    }

    match decide_enable(current, screen_reader) {
        EnableDecision::SkipScreenReader => Ok(EnableResult {
            previous: current,
            changed: false,
            screen_reader: true,
            reason: Some("screen_reader_active".into()),
            holders: 0,
        }),
        EnableDecision::AlreadyEnabled => Ok(EnableResult {
            previous: true,
            changed: false,
            screen_reader: false,
            reason: Some("already_enabled".into()),
            holders: 0,
        }),
        EnableDecision::Enable => {
            // Lease first: a crash right after the write is then still healed.
            let l = Lease {
                original: false,
                holders: vec![holder],
            };
            store.save(&lock, Some(&l))?;
            let written = async {
                st.write(true).await?;
                if st.read().await? {
                    Ok(())
                } else {
                    Err(LeaseError::Other("IsEnabled did not change to true".into()))
                }
            }
            .await;
            // On failure the lease stays: the Set may still land later (a cold
            // dconf-service can take longer than the call timeout). The next
            // restore or doctor sweep resolves it (restore if still our `true`,
            // else `not_ours`).
            written?;
            Ok(EnableResult {
                previous: false,
                changed: true,
                screen_reader: false,
                reason: None,
                holders: 1,
            })
        }
    }
}

/// Drop `holder` (None = only sweep dead holders). Restores when no live holder is left.
pub(crate) async fn lease_release<S: StatusOps>(
    store: &LeaseStore,
    holder: Option<u32>,
    st: &S,
    alive: impl Fn(&Holder) -> bool,
) -> Result<RestoreResult, LeaseError> {
    let lock = store.lock()?;
    let Some(mut lease) = store.load(&lock) else {
        return Ok(RestoreResult {
            restored: false,
            is_enabled: st.read().await.unwrap_or(false),
            reason: Some("nothing_to_restore".into()),
            holders_left: 0,
        });
    };
    lease.holders.retain(|h| alive(h) && Some(h.pid) != holder);
    if !lease.holders.is_empty() {
        let left = lease.holders.len();
        store.save(&lock, Some(&lease))?;
        return Ok(RestoreResult {
            restored: false,
            is_enabled: st.read().await.unwrap_or(true),
            reason: Some("other_holders".into()),
            holders_left: left,
        });
    }
    let current = st.read().await?;
    let screen_reader = st.screen_reader().await;
    let decision = decide_restore(false, current, screen_reader);
    if decision == RestoreDecision::Restore {
        st.write(false).await?;
    }
    // Restored, not ours any more, or now needed by a screen reader: the lease ends.
    store.save(&lock, None)?;
    let is_enabled = if decision == RestoreDecision::Restore {
        st.read().await.unwrap_or(true)
    } else {
        current
    };
    Ok(RestoreResult {
        restored: decision == RestoreDecision::Restore && !is_enabled,
        is_enabled,
        reason: decision.reason().map(Into::into),
        holders_left: 0,
    })
}

/// Live holders without changing anything (for doctor).
pub(crate) fn live_holders(store: &LeaseStore, alive: impl Fn(&Holder) -> bool) -> Option<usize> {
    let lock = store.lock().ok()?;
    store
        .load(&lock)
        .map(|l| l.holders.iter().filter(|h| alive(h)).count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashSet;

    struct Mock {
        enabled: Cell<bool>,
        sr: Cell<bool>,
        writes: RefCell<Vec<bool>>,
    }

    impl Mock {
        fn new(enabled: bool) -> Self {
            Mock {
                enabled: Cell::new(enabled),
                sr: Cell::new(false),
                writes: RefCell::new(Vec::new()),
            }
        }
    }

    impl StatusOps for Mock {
        async fn read(&self) -> Result<bool, CallError> {
            Ok(self.enabled.get())
        }
        async fn write(&self, value: bool) -> Result<(), CallError> {
            self.writes.borrow_mut().push(value);
            self.enabled.set(value);
            Ok(())
        }
        async fn screen_reader(&self) -> bool {
            self.sr.get()
        }
    }

    fn store(tag: &str) -> LeaseStore {
        let dir = std::env::temp_dir().join(format!("cu-atspi-lease-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        LeaseStore::new(dir)
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    }

    const A: Holder = Holder { pid: 100, start: 1 };
    const B: Holder = Holder { pid: 200, start: 2 };

    #[test]
    fn start_time_parsing_survives_odd_comm() {
        let stat = "4242 (we ird) proc)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 777 19 20";
        assert_eq!(parse_start_time(stat), Some(777));
        assert_eq!(parse_start_time("garbage"), None);
        let me = holder_for(std::process::id()).unwrap();
        assert!(holder_alive(&me));
        assert!(!holder_alive(&Holder {
            start: me.start + 1,
            ..me
        }));
    }

    #[test]
    fn two_holders_last_one_restores() {
        let s = store("multi");
        let m = Mock::new(false);
        let all = |_: &Holder| true;
        rt().block_on(async {
            let a = lease_enable(&s, A, &m, all).await.unwrap();
            assert!(a.changed && !a.previous && a.holders == 1);
            let b = lease_enable(&s, B, &m, all).await.unwrap();
            assert!(!b.changed && !b.previous);
            assert_eq!(b.reason.as_deref(), Some("joined"));
            assert_eq!(b.holders, 2);

            let ra = lease_release(&s, Some(A.pid), &m, all).await.unwrap();
            assert!(!ra.restored && ra.is_enabled);
            assert_eq!(ra.reason.as_deref(), Some("other_holders"));
            assert!(m.enabled.get(), "B still needs it");

            let rb = lease_release(&s, Some(B.pid), &m, all).await.unwrap();
            assert!(rb.restored && !rb.is_enabled);
            assert!(!s.exists());
            assert_eq!(*m.writes.borrow(), vec![true, false]);

            let again = lease_release(&s, Some(B.pid), &m, all).await.unwrap();
            assert_eq!(again.reason.as_deref(), Some("nothing_to_restore"));
        });
        let _ = std::fs::remove_dir_all(s.dir());
    }

    struct SlowWrite {
        inner: Mock,
    }

    impl StatusOps for SlowWrite {
        async fn read(&self) -> Result<bool, CallError> {
            self.inner.read().await
        }
        async fn write(&self, value: bool) -> Result<(), CallError> {
            // The Set lands, but the reply times out.
            self.inner.write(value).await?;
            Err(CallError::Timeout("Set timed out".into()))
        }
        async fn screen_reader(&self) -> bool {
            false
        }
    }

    #[test]
    fn write_timeout_keeps_the_lease() {
        let s = store("timeout");
        let st = SlowWrite {
            inner: Mock::new(false),
        };
        rt().block_on(async {
            assert!(lease_enable(&s, A, &st, |_| true).await.is_err());
            assert!(s.exists(), "lease must survive a write that may still land");
            assert!(st.inner.enabled.get());
            // The holder's restore (or a later sweep) resolves it.
            let m = &st.inner;
            let r = lease_release(&s, Some(A.pid), m, |_| true).await.unwrap();
            assert!(r.restored && !m.enabled.get());
            assert!(!s.exists());
        });
        let _ = std::fs::remove_dir_all(s.dir());
    }

    #[test]
    fn bus_key_ignores_guid_and_separates_buses() {
        let a = bus_key("unix:path=/run/user/1000/bus");
        assert_eq!(a, bus_key("unix:path=/run/user/1000/bus,guid=abc"));
        assert_ne!(a, bus_key("unix:path=/tmp/dbus-XYZ,guid=abc"));
        assert!(a.starts_with("bus-") && a.len() == 20);
    }

    #[test]
    fn already_enabled_creates_no_lease_and_never_restores() {
        let s = store("already");
        let m = Mock::new(true);
        rt().block_on(async {
            let e = lease_enable(&s, A, &m, |_| true).await.unwrap();
            assert_eq!(e.reason.as_deref(), Some("already_enabled"));
            assert!(!s.exists());
            let r = lease_release(&s, Some(A.pid), &m, |_| true).await.unwrap();
            assert!(!r.restored);
            assert!(m.enabled.get());
            assert!(m.writes.borrow().is_empty());
        });
        let _ = std::fs::remove_dir_all(s.dir());
    }

    #[test]
    fn crash_is_healed_by_sweep() {
        let s = store("crash");
        let m = Mock::new(false);
        let dead: HashSet<u32> = [A.pid].into();
        rt().block_on(async {
            lease_enable(&s, A, &m, |_| true).await.unwrap();
            // A crashes without restoring; the next doctor sweeps.
            assert_eq!(live_holders(&s, |h| !dead.contains(&h.pid)), Some(0));
            let r = lease_release(&s, None, &m, |h| !dead.contains(&h.pid))
                .await
                .unwrap();
            assert!(r.restored && !m.enabled.get());
            assert!(!s.exists());
        });
        let _ = std::fs::remove_dir_all(s.dir());
    }

    #[test]
    fn dead_lease_is_adopted_by_next_enable() {
        let s = store("adopt");
        let m = Mock::new(false);
        rt().block_on(async {
            lease_enable(&s, A, &m, |_| true).await.unwrap();
            let b = lease_enable(&s, B, &m, |h| h.pid != A.pid).await.unwrap();
            assert_eq!(b.reason.as_deref(), Some("joined"));
            assert_eq!(b.holders, 1);
            // No off/on flicker.
            assert_eq!(*m.writes.borrow(), vec![true]);
            let r = lease_release(&s, Some(B.pid), &m, |h| h.pid != A.pid)
                .await
                .unwrap();
            assert!(r.restored);
        });
        let _ = std::fs::remove_dir_all(s.dir());
    }

    #[test]
    fn external_change_voids_the_lease() {
        let s = store("void");
        let m = Mock::new(false);
        rt().block_on(async {
            lease_enable(&s, A, &m, |_| true).await.unwrap();
            m.enabled.set(false); // the user turned it off
            let r = lease_release(&s, Some(A.pid), &m, |_| true).await.unwrap();
            assert!(!r.restored);
            assert_eq!(r.reason.as_deref(), Some("not_ours"));
            assert!(!s.exists());
            assert_eq!(*m.writes.borrow(), vec![true]);
        });
        let _ = std::fs::remove_dir_all(s.dir());
    }

    #[test]
    fn screen_reader_blocks_enable_and_restore() {
        let s = store("sr");
        let m = Mock::new(false);
        m.sr.set(true);
        rt().block_on(async {
            let e = lease_enable(&s, A, &m, |_| true).await.unwrap();
            assert_eq!(e.reason.as_deref(), Some("screen_reader_active"));
            assert!(!s.exists() && m.writes.borrow().is_empty());

            m.sr.set(false);
            lease_enable(&s, A, &m, |_| true).await.unwrap();
            m.sr.set(true); // Orca started mid-session
            let r = lease_release(&s, Some(A.pid), &m, |_| true).await.unwrap();
            assert!(!r.restored && r.is_enabled);
            assert_eq!(r.reason.as_deref(), Some("screen_reader_active"));
            assert!(!s.exists());
        });
        let _ = std::fs::remove_dir_all(s.dir());
    }

    #[test]
    fn corrupt_lease_file_still_counts_as_ours() {
        let s = store("corrupt");
        let m = Mock::new(true);
        std::fs::create_dir_all(s.dir()).unwrap();
        std::fs::write(s.dir().join(LEASE_FILE), b"{not json").unwrap();
        rt().block_on(async {
            let r = lease_release(&s, None, &m, |_| true).await.unwrap();
            assert!(r.restored);
        });
        let _ = std::fs::remove_dir_all(s.dir());
    }
}
