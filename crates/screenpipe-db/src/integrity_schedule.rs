//! LOCAL FORK: decides whether a start needs the full `PRAGMA quick_check`.
//!
//! The check reads every page. On a database of about 100 GB that takes 40 minutes of
//! random reads, during which its read snapshot keeps the WAL from being checkpointed.
//! Repeating that at every start costs far more than it finds, so a long check is good
//! for a week, and one that did not finish is not tried again before the next day. A
//! quick one still runs at every start.

use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

const FILE: &str = "sqlite-integrity-check.json";
/// Below this the check is cheap enough to repeat at every start.
pub(crate) const QUICK_ENOUGH: Duration = Duration::from_secs(60);

/// The last check that found no damage.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct LastCheck {
    /// False when its time limit or the end of the app came first.
    pub complete: bool,
    pub finished_at: chrono::DateTime<chrono::Utc>,
    pub duration_secs: u64,
    /// A database file only grows while it is in use. A smaller one was restored from a
    /// backup, rebuilt or vacuumed, and has to be checked again.
    pub database_bytes: u64,
}

impl LastCheck {
    pub fn new(database: &Path, took: Duration, complete: bool) -> Self {
        Self {
            complete,
            finished_at: chrono::Utc::now(),
            duration_secs: took.as_secs(),
            database_bytes: size(database),
        }
    }

    /// Awaits `check`. If that takes longer than `quick`, the next start gets to know it
    /// right away: most runs on a large database end before their check does, and many
    /// without a chance to save anything.
    pub async fn note_a_long_one<T>(
        database: &Path,
        quick: Duration,
        check: impl Future<Output = T>,
    ) -> T {
        let mut check = std::pin::pin!(check);
        match tokio::time::timeout(quick, &mut check).await {
            Ok(result) => result,
            Err(_) => {
                Self::new(database, quick, false).save(database);
                check.await
            }
        }
    }

    pub fn load(database: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(file(database)?).ok()?).ok()
    }

    /// Best effort: without the file the next start only checks once more.
    pub fn save(&self, database: &Path) {
        let Some(file) = file(database) else { return };
        if let Err(error) = crate::storage::durable_json(&file, self) {
            tracing::warn!(%error, "startup integrity check: could not save the result");
        }
    }

    /// For a start that skips the check. From now on also a backup made between the check
    /// and this start is recognised by its size.
    pub fn keep(mut self, database: &Path) {
        self.database_bytes = size(database);
        self.save(database);
    }

    pub fn forget(database: &Path) {
        if let Some(file) = file(database) {
            let _ = std::fs::remove_file(file);
        }
    }

    /// Whether this result still stands for `database`, so the check can be skipped.
    pub fn covers(&self, database: &Path, now: chrono::DateTime<chrono::Utc>) -> bool {
        let valid_for = if !self.complete {
            chrono::Duration::days(1)
        } else if self.duration_secs >= QUICK_ENOUGH.as_secs() {
            chrono::Duration::days(7)
        } else {
            return false;
        };
        // A clock that was set back must not postpone the next check for ever.
        self.finished_at <= now
            && now - self.finished_at < valid_for
            && size(database) >= self.database_bytes
    }
}

/// `None` for a database in memory.
fn file(database: &Path) -> Option<PathBuf> {
    let folder = database.parent().filter(|folder| folder.is_dir())?;
    Some(folder.join(FILE))
}

fn size(database: &Path) -> u64 {
    std::fs::metadata(database).map_or(0, |metadata| metadata.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_long_and_recent_check_is_reused() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("db.sqlite");
        std::fs::write(&database, b"twelve bytes").unwrap();
        assert_eq!(LastCheck::load(&database), None);

        let passed = LastCheck::new(&database, Duration::from_secs(2_400), true);
        passed.save(&database);
        assert_eq!(LastCheck::load(&database).as_ref(), Some(&passed));

        let at = passed.finished_at;
        assert!(passed.covers(&database, at + chrono::Duration::days(6)));
        assert!(!passed.covers(&database, at + chrono::Duration::days(7)));
        assert!(!passed.covers(&database, at - chrono::Duration::hours(1)));

        let quick = LastCheck {
            duration_secs: 59,
            ..passed.clone()
        };
        assert!(!quick.covers(&database, at));

        std::fs::write(&database, b"now it is longer").unwrap();
        assert!(passed.covers(&database, at));
        std::fs::write(&database, b"restored").unwrap();
        assert!(!passed.covers(&database, at));
        assert_eq!(file(Path::new("sqlite::memory:")), None);
    }

    #[tokio::test]
    async fn a_check_cut_short_by_the_end_of_the_app_waits_until_the_next_day() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("db.sqlite");
        let endless =
            LastCheck::note_a_long_one(&database, Duration::ZERO, std::future::pending::<()>());
        let _ = tokio::time::timeout(Duration::from_millis(100), endless).await;

        let cut_short = LastCheck::load(&database).expect("known without an orderly end");
        let at = cut_short.finished_at;
        assert!(cut_short.covers(&database, at + chrono::Duration::hours(23)));
        assert!(!cut_short.covers(&database, at + chrono::Duration::hours(24)));
    }
}
