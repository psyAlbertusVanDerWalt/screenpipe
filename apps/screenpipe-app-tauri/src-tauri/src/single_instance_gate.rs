//! LOCAL FORK: atomic "one consumer app per data directory" gate for Windows.
//!
//! The `/focus` hand-off treats a failed request as "nobody else is running". Two
//! launches at logon both fail it, because neither has bound its port yet, and the
//! single-instance plugin misses the same window: it looks for the winner's hidden
//! window, which may not exist yet. `CreateMutexW` creates the object or reports
//! `ERROR_ALREADY_EXISTS` in one call. The kernel releases it when the process ends,
//! crashes included, so it cannot go stale like a lock file.

use std::path::Path;
use std::sync::OnceLock;
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

struct Gate(HANDLE);
// Only kept open, never used again.
unsafe impl Send for Gate {}
unsafe impl Sync for Gate {}

impl Drop for Gate {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

static GATE: OnceLock<Option<Gate>> = OnceLock::new();

/// Keyed on the data directory because that is what two instances corrupt. Isolated
/// dev and E2E profiles therefore never contend with a real install.
fn mutex_name(data_dir: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    data_dir.to_string_lossy().to_lowercase().hash(&mut hasher);
    format!("Local\\screenpipe-instance-{:016x}", hasher.finish())
}

/// `Ok(None)` when another live process holds the gate.
fn try_create(name: &str) -> windows::core::Result<Option<Gate>> {
    let name = HSTRING::from(name);
    unsafe {
        // Nothing may run between these two calls, or the error code could be lost.
        let handle = CreateMutexW(None, false, &name)?;
        let already_exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let gate = Gate(handle);
        Ok((!already_exists).then_some(gate))
    }
}

/// Whether this process owns the gate; safe to call again. Fails open: a broken gate
/// must never keep the app from starting.
pub fn claim() -> bool {
    if GATE.get().is_some() {
        return true;
    }
    match try_create(&mutex_name(
        &screenpipe_core::paths::default_screenpipe_data_dir(),
    )) {
        Ok(None) => false,
        Ok(gate) => {
            let _ = GATE.set(gate);
            true
        }
        Err(error) => {
            eprintln!("screenpipe: single-instance gate unavailable ({error}); continuing");
            let _ = GATE.set(None);
            true
        }
    }
}

/// Whether the answer to a `/focus` request (`None`: no answer) comes from an instance
/// that hangs. Any other answer, a refusal included, comes from a healthy one.
pub fn is_hung(answer: Option<u16>) -> bool {
    matches!(answer, None | Some(503))
}

/// Whether this start may end an instance that hangs. Only a person's start may: two starts
/// at sign-in can meet while the first one is merely slow.
pub fn may_replace<S: AsRef<str>>(args: &[S]) -> bool {
    !crate::should_suppress_startup_handoff(args)
}

/// Whether another edition keeps this one from starting. The check also fails when
/// Windows does not let it look at a process, which says nothing about other editions.
/// Ending the start over that would leave the person without Screenpipe and without a
/// message.
pub fn is_blocked_by_other_edition(check: Result<bool, String>) -> bool {
    check.unwrap_or_else(|error| {
        eprintln!("screenpipe: Enterprise presence check failed: {error}; starting anyway");
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_instance_without_an_answer_is_replaced() {
        assert!(is_hung(None));
        assert!(is_hung(Some(503)));
        for healthy in [200, 204, 400, 409, 500] {
            assert!(!is_hung(Some(healthy)), "{healthy}");
        }
        assert!(may_replace(&["screenpipe-app.exe"]));
        assert!(!may_replace(&["screenpipe-app.exe", "--autostart"]));
    }

    #[test]
    fn a_failed_check_for_another_edition_does_not_end_the_start() {
        assert!(is_blocked_by_other_edition(Ok(true)));
        assert!(!is_blocked_by_other_edition(Ok(false)));
        assert!(!is_blocked_by_other_edition(Err("netstat failed".into())));
    }

    #[test]
    fn second_claim_fails_until_the_first_owner_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let name = mutex_name(dir.path());
        let owner = try_create(&name).unwrap().expect("first claim wins");
        assert!(try_create(&name).unwrap().is_none());
        drop(owner);
        assert!(try_create(&name).unwrap().is_some());
    }

    #[test]
    fn exactly_one_simultaneous_claim_wins() {
        let dir = tempfile::tempdir().unwrap();
        let name = mutex_name(dir.path());
        let start = std::sync::Barrier::new(8);
        // Hold every result until all threads have tried.
        let gates: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        try_create(&name).unwrap()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(gates.iter().flatten().count(), 1);
    }

    #[test]
    fn different_data_dirs_do_not_contend() {
        assert_ne!(
            mutex_name(Path::new(r"C:\a\.screenpipe")),
            mutex_name(Path::new(r"C:\a\.screenpipe-dev"))
        );
        assert_eq!(
            mutex_name(Path::new(r"C:\A\.screenpipe")),
            mutex_name(Path::new(r"c:\a\.screenpipe"))
        );
    }
}
