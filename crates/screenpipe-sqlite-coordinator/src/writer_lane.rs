//! LOCAL FORK: names whoever holds the single writer lane.
//!
//! All writes to one database take turns. While somebody keeps the lane, nothing is
//! recorded, and until now neither the writers that gave up nor the log could say who
//! that was.

use std::panic::Location;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

/// A write takes milliseconds. Direct writers give up after ten seconds.
const LONG_HOLD: Duration = Duration::from_secs(5);

static HOLDERS: Mutex<Vec<Holder>> = Mutex::new(Vec::new());

/// Keep this for as long as the permit of the lane, and drop it first.
pub struct WriterNote(Holder);

#[derive(Clone, Copy, PartialEq)]
struct Holder {
    lane: usize,
    place: &'static Location<'static>,
    since: Instant,
}

/// Call right after getting the permit. The calling line becomes the holder's name.
#[track_caller]
pub fn note_writer(lane: &Arc<Semaphore>) -> WriterNote {
    note_writer_at(lane, Location::caller())
}

pub fn note_writer_at(lane: &Arc<Semaphore>, place: &'static Location<'static>) -> WriterNote {
    let holder = Holder {
        lane: Arc::as_ptr(lane) as usize,
        place,
        since: Instant::now(),
    };
    holders().push(holder);
    WriterNote(holder)
}

impl Drop for WriterNote {
    fn drop(&mut self) {
        holders().retain(|holder| *holder != self.0);
        let held = self.0.since.elapsed();
        if held >= LONG_HOLD {
            tracing::warn!("database writes were blocked {}", describe(&self.0, held));
        }
    }
}

/// Who holds this lane and for how long, for the message of a writer that gave up.
pub fn describe_writer(lane: &Arc<Semaphore>) -> String {
    let lane = Arc::as_ptr(lane) as usize;
    let holder = holders().iter().find(|holder| holder.lane == lane).copied();
    holder.map_or_else(
        || "by a writer without a name".into(),
        |holder| describe(&holder, holder.since.elapsed()),
    )
}

/// The longest hold that is still going on, over all databases of this process.
pub fn longest_write() -> Option<(Duration, String)> {
    let holder = holders()
        .iter()
        .min_by_key(|holder| holder.since)
        .copied()?;
    let held = holder.since.elapsed();
    Some((held, describe(&holder, held)))
}

fn describe(holder: &Holder, held: Duration) -> String {
    format!(
        "for {:.1} s by {}:{}",
        held.as_secs_f32(),
        holder.place.file(),
        holder.place.line()
    )
}

fn holders() -> std::sync::MutexGuard<'static, Vec<Holder>> {
    HOLDERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lane_names_its_holder_until_the_holder_is_done() {
        let lane = Arc::new(Semaphore::new(1));
        let other = Arc::new(Semaphore::new(1));
        let note = note_writer(&lane);
        let line = line!() - 1;
        assert!(describe_writer(&lane).ends_with(&format!("writer_lane.rs:{line}")));
        assert!(describe_writer(&other).contains("without a name"));
        assert!(longest_write().is_some());
        drop(note);
        assert!(describe_writer(&lane).contains("without a name"));
    }
}
