//! LOCAL FORK: a lasting record of how each run of the app ended.
//!
//! The app log is deleted after five days, and a process that is killed, crashes or
//! loses power writes nothing at all, so "it closed by itself" could not be checked
//! afterwards. Each run therefore leaves a marker file that only an orderly exit
//! removes. A start that finds a marker reports the run it belonged to.

use chrono::{DateTime, Local, SecondsFormat};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::SystemTime;

const LOG: &str = "app-runs.log";
const MARKER: &str = "app-run.json";
/// Room for hundreds of runs. One older file of the same size is kept.
const MAX_LOG_BYTES: u64 = 256 * 1024;

static CURRENT: OnceLock<RunRecord> = OnceLock::new();

/// Call once, as soon as this process is known to be the only one on its data folder.
pub fn start() {
    use sysinfo::SystemExt;
    let boot = SystemTime::UNIX_EPOCH
        + std::time::Duration::from_secs(sysinfo::System::new().boot_time());
    let record = RunRecord::of_this_process();
    record.start(boot);
    let _ = CURRENT.set(record);
}

/// For what happens before this process has the data folder to itself. Without this,
/// starting the app and seeing nothing happen could not be explained afterwards.
pub fn note_before_start(event: &str, detail: &str) {
    RunRecord::of_this_process().note(event, detail);
}

/// The process that has the data folder, unless it ended in an orderly way.
#[cfg(target_os = "windows")]
pub fn running_pid() -> Option<u32> {
    RunRecord::of_this_process().marker().map(|run| run.pid)
}

/// Proof of life. A run without an orderly end stopped shortly after the last one.
pub fn alive() {
    if let Some(record) = CURRENT.get() {
        record.alive();
    }
}

pub fn note(event: &str, detail: &str) {
    if let Some(record) = CURRENT.get() {
        record.note(event, detail);
    }
}

/// The open log, for a crash handler that may not open anything itself.
#[cfg(target_os = "windows")]
pub fn open_log() -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(screenpipe_core::paths::default_screenpipe_data_dir().join(LOG))
}

/// The process is about to exit in an orderly way.
pub fn end(status: i32) {
    if let Some(record) = CURRENT.get() {
        record.end(status);
    }
}

/// Where the last mouse click came from, to tell a person's quit from one that a
/// program clicked. Empty on platforms where that is not known.
pub fn last_click() -> String {
    #[cfg(target_os = "windows")]
    return match screenpipe_a11y::platform::windows::last_click() {
        Some((ago, by_program)) => format!(
            "; last click {:.1} s before, {}",
            ago.as_secs_f32(),
            if by_program {
                "sent by a program"
            } else {
                "from a mouse or touchpad"
            }
        ),
        None => "; no click seen in this run".into(),
    };
    #[cfg(not(target_os = "windows"))]
    String::new()
}

#[derive(Serialize, Deserialize)]
struct Marker {
    pid: u32,
    version: String,
    started: DateTime<Local>,
}

struct RunRecord {
    dir: PathBuf,
    pid: u32,
}

impl RunRecord {
    fn of_this_process() -> Self {
        Self {
            dir: screenpipe_core::paths::default_screenpipe_data_dir(),
            pid: std::process::id(),
        }
    }

    fn start(&self, boot: SystemTime) {
        let marker = self.dir.join(MARKER);
        if let Ok(last_alive) = std::fs::metadata(&marker).and_then(|m| m.modified()) {
            let run = match self.marker() {
                Some(run) => format!(
                    "pid {}, version {}, started {}",
                    run.pid,
                    run.version,
                    text(run.started)
                ),
                // Losing power can leave a file without its contents.
                None => "unknown run".into(),
            };
            self.note(
                "previous run ended without a record",
                &format!(
                    "{run}, last alive {}; the PC has been on since {}",
                    text(last_alive.into()),
                    text(boot.into())
                ),
            );
        }
        let run = Marker {
            pid: self.pid,
            version: env!("CARGO_PKG_VERSION").into(),
            started: Local::now(),
        };
        self.note(
            "started",
            &format!("pid {}, version {}", run.pid, run.version),
        );
        let written = serde_json::to_vec(&run)
            .map_err(std::io::Error::other)
            .and_then(|json| std::fs::write(&marker, json));
        if let Err(error) = written {
            eprintln!("screenpipe: could not record this run: {error}");
        }
    }

    fn marker(&self) -> Option<Marker> {
        serde_json::from_slice(&std::fs::read(self.dir.join(MARKER)).ok()?).ok()
    }

    fn alive(&self) {
        // The file time is the sign of life: nothing is rewritten, so nothing can tear.
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .open(self.dir.join(MARKER))
            .and_then(|marker| marker.set_modified(SystemTime::now()));
    }

    fn note(&self, event: &str, detail: &str) {
        let path = self.dir.join(LOG);
        if std::fs::metadata(&path).is_ok_and(|log| log.len() > MAX_LOG_BYTES) {
            let _ = std::fs::rename(&path, self.dir.join(format!("{LOG}.old")));
        }
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut log| {
                let line = format!(
                    "{} {event}: {}\n",
                    text(Local::now()),
                    without_user_name(detail).replace(['\r', '\n'], " ")
                );
                log.write_all(line.as_bytes())?;
                log.sync_data()
            });
        if let Err(error) = written {
            tracing::warn!(%error, "could not write to {LOG}");
        }
    }

    fn end(&self, status: i32) {
        self.note("ended", &format!("pid {}, exit code {status}", self.pid));
        // A second instance may have taken over the folder while this one was stuck.
        if self.marker().is_some_and(|run| run.pid == self.pid) {
            let _ = std::fs::remove_file(self.dir.join(MARKER));
        }
    }
}

/// Paths of programs and source files lead through the folder of the user, and this log may
/// be sent along with feedback.
fn without_user_name(detail: &str) -> String {
    match dirs::home_dir().as_deref().and_then(|home| home.to_str()) {
        Some(home) => detail.replace(home, "~"),
        None => detail.into(),
    }
}

fn text(time: DateTime<Local>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(dir: &tempfile::TempDir, pid: u32) -> RunRecord {
        RunRecord {
            dir: dir.path().into(),
            pid,
        }
    }

    fn log(dir: &tempfile::TempDir) -> String {
        std::fs::read_to_string(dir.path().join(LOG)).unwrap()
    }

    #[test]
    fn only_a_run_without_an_orderly_end_is_reported_by_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let boot = SystemTime::now();
        record(&dir, 1).start(boot);
        record(&dir, 1).end(0);
        record(&dir, 2).start(boot);
        assert!(!log(&dir).contains("without a record"));

        // Run 2 is gone without a word.
        record(&dir, 3).start(boot);
        let log = log(&dir);
        let report = log.lines().find(|l| l.contains("without a record")).unwrap();
        assert!(report.contains("pid 2,"), "{report}");
        assert!(report.contains("last alive"), "{report}");
    }

    #[test]
    fn a_marker_damaged_by_power_loss_still_counts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MARKER), [0; 64]).unwrap();
        record(&dir, 2).start(SystemTime::now());
        assert!(log(&dir).contains("without a record: unknown run, last alive"));
        assert_eq!(record(&dir, 2).marker().unwrap().pid, 2);
    }

    #[test]
    fn a_sign_of_life_moves_the_marker_time_and_keeps_its_contents() {
        let dir = tempfile::tempdir().unwrap();
        let run = record(&dir, 1);
        run.start(SystemTime::now());
        let marker = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join(MARKER))
            .unwrap();
        marker.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        run.alive();
        let modified = marker.metadata().unwrap().modified().unwrap();
        assert!(modified.elapsed().unwrap().as_secs() < 60);
        assert_eq!(run.marker().unwrap().pid, 1);
    }

    #[test]
    fn a_replaced_instance_leaves_the_marker_of_its_successor() {
        let dir = tempfile::tempdir().unwrap();
        record(&dir, 1).start(SystemTime::now());
        record(&dir, 2).start(SystemTime::now());
        record(&dir, 1).end(0);
        assert_eq!(record(&dir, 2).marker().unwrap().pid, 2);
    }

    #[test]
    fn the_log_stays_bounded_and_keeps_one_older_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LOG), vec![b'x'; MAX_LOG_BYTES as usize + 1]).unwrap();
        record(&dir, 1).note("frozen", "two\nlines");
        assert!(log(&dir).ends_with("frozen: two lines\n"));
        assert_eq!(log(&dir).lines().count(), 1);
        assert!(dir.path().join("app-runs.log.old").exists());
    }

    #[test]
    fn a_path_does_not_name_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let home = dirs::home_dir().unwrap();
        let program = home.join("screenpipe-app.exe");
        record(&dir, 1).note("relaunch failed", &format!("{}: denied", program.display()));
        let log = log(&dir);
        assert!(!log.contains(home.to_str().unwrap()), "{log}");
        assert!(log.contains("relaunch failed: ~"), "{log}");
    }
}
