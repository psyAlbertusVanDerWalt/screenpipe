//! LOCAL FORK: names what a stop or a quit is waiting for.
//!
//! A quit has five seconds for about ten parts that run one after another. When that time
//! was up, the log only said so, and not which part had used it.

use std::future::Future;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

static OPEN: Mutex<Vec<Step>> = Mutex::new(Vec::new());

#[derive(Clone, Copy, PartialEq)]
struct Step {
    name: &'static str,
    since: Instant,
}

/// Runs one part of a stop under a name.
pub async fn step<T>(name: &'static str, part: impl Future<Output = T>) -> T {
    let open = OpenStep::new(name);
    let result = part.await;
    let took = open.0.since.elapsed().as_secs_f32();
    tracing::info!("stop: {name} took {took:.1} s");
    result
}

/// The parts that have not finished yet, for example "audio (4.3 s)".
pub fn unfinished() -> String {
    let open = open();
    if open.is_empty() {
        return "no part that has a name".into();
    }
    open.iter()
        .map(|step| format!("{} ({:.1} s)", step.name, step.since.elapsed().as_secs_f32()))
        .collect::<Vec<_>>()
        .join(", ")
}

struct OpenStep(Step);

impl OpenStep {
    fn new(name: &'static str) -> Self {
        let step = Step {
            name,
            since: Instant::now(),
        };
        open().push(step);
        Self(step)
    }
}

impl Drop for OpenStep {
    fn drop(&mut self) {
        open().retain(|step| *step != self.0);
    }
}

fn open() -> MutexGuard<'static, Vec<Step>> {
    OPEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn the_part_that_used_up_the_time_is_named() {
        {
            let stop = std::pin::pin!(async {
                step("finished", async {}).await;
                step("stuck", std::future::pending::<()>()).await;
                step("never started", async {}).await;
            });
            let limit = tokio::time::timeout(Duration::from_millis(50), stop);
            assert!(limit.await.is_err());
            let named = unfinished();
            assert!(named.contains("stuck ("), "{named}");
            assert!(!named.contains("finished ("), "{named}");
            assert!(!named.contains("never started"), "{named}");
        }
        assert!(!unfinished().contains("stuck"), "dropped with its stop");
    }
}
