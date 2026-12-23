//! LOCAL FORK: records when the app stands still, and what it is stuck in.
//!
//! Windows, menus and the tray all live on the main thread, so the app looks frozen
//! while anything blocks it. Nothing is recorded either while one writer keeps the
//! database to itself. This only writes to the record of the run. It never ends or
//! restarts the app.

use crate::run_record;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Seconds without an answer after which the stack is recorded.
const REPORT_AT: [u32; 3] = [5, 30, 120];
/// Seconds after which other writers give up, so that what they had is lost.
const WRITES_BLOCKED: u32 = 10;
const SIGN_OF_LIFE_EVERY: u32 = 30;

/// Call on the main thread, as early as there is an app handle.
pub fn start(app: tauri::AppHandle) {
    let main_thread = thread_stack::Thread::current();
    let recorder = std::thread::Builder::new()
        .name("freeze-recorder".into())
        .spawn(move || {
            watch(
                Duration::from_secs(1),
                |answered| {
                    app.run_on_main_thread(move || answered.store(true, Ordering::SeqCst))
                        .is_ok()
                },
                || main_thread.describe(),
                screenpipe_db::longest_write,
                |event, detail| {
                    // The app log comes second: it may be what everything hangs on.
                    run_record::note(event, &detail);
                    tracing::warn!("{event}: {detail}");
                },
            )
        });
    if let Err(error) = recorder {
        tracing::warn!(%error, "freeze recorder could not start");
    }
}

/// Asks the main thread for an answer once per `second` until `ask` fails, which means
/// that the event loop is gone.
///
/// Time is counted in rounds of this loop. A PC that slept, or one too busy to run this
/// thread either, therefore does not count as a frozen app.
fn watch(
    second: Duration,
    ask: impl Fn(Arc<AtomicBool>) -> bool,
    stack: impl Fn() -> String,
    longest_write: impl Fn() -> Option<(Duration, String)>,
    report: impl Fn(&str, String),
) {
    let answered = Arc::new(AtomicBool::new(true));
    let mut silent = 0;
    let mut writing = 0;
    let mut writes_blocked = false;
    for round in 0u32.. {
        if round % SIGN_OF_LIFE_EVERY == 0 {
            run_record::alive();
        }
        // A write takes milliseconds, so hardly any is still there a second later.
        if let Some((held, writer)) = longest_write().filter(|(held, _)| *held >= second) {
            writing += 1;
            if !writes_blocked && writing >= WRITES_BLOCKED && held >= second * WRITES_BLOCKED {
                writes_blocked = true;
                report("database writes blocked", writer);
            }
        } else {
            if std::mem::take(&mut writes_blocked) {
                report("database writes go on", format!("after {writing} s"));
            }
            writing = 0;
        }
        if answered.swap(false, Ordering::SeqCst) {
            if silent >= REPORT_AT[0] {
                report("main thread answers again", format!("after {silent} s"));
            }
            silent = 0;
            if !ask(answered.clone()) {
                return;
            }
        } else {
            silent += 1;
            if REPORT_AT.contains(&silent) {
                report(
                    "main thread frozen",
                    format!("for {silent} s, stuck in: {}", stack()),
                );
            }
        }
        std::thread::sleep(second);
    }
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub(crate) mod thread_stack {
    //! Reads another thread's stack while it is stuck.
    //!
    //! The thread is stopped only while its registers and stack are copied. Following the
    //! copy, instead of the thread itself, matters: looking up functions and names takes
    //! locks, and the stopped thread may be the one holding them.

    use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
    use windows::Win32::System::Diagnostics::Debug::{
        GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, CONTEXT, CONTEXT_FULL_AMD64,
        UNW_FLAG_NHANDLER,
    };
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows::Win32::System::Threading::{
        GetCurrentThreadId, GetCurrentThreadStackLimits, OpenThread, ResumeThread, SuspendThread,
        THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
    };

    const MAX_FRAMES: usize = 64;
    const MAX_COPY: usize = 1 << 20;
    /// Zeroes behind the copy, so that following it past its end finds a return address
    /// of zero and stops.
    const PADDING: usize = 1 << 16;

    pub struct Thread {
        handle: Option<HANDLE>,
        /// Highest address of its stack, where the outermost function starts.
        top: usize,
    }
    // A thread handle may be used from any thread.
    unsafe impl Send for Thread {}

    impl Drop for Thread {
        fn drop(&mut self) {
            if let Some(handle) = self.handle {
                let _ = unsafe { CloseHandle(handle) };
            }
        }
    }

    /// Windows wants this structure at a multiple of 16, which the binding leaves out.
    #[repr(align(16))]
    pub(crate) struct Registers(pub CONTEXT);

    impl Thread {
        pub fn current() -> Self {
            let (mut bottom, mut top) = (0, 0);
            unsafe {
                GetCurrentThreadStackLimits(&mut bottom, &mut top);
                let access = THREAD_GET_CONTEXT | THREAD_SUSPEND_RESUME;
                Self {
                    handle: OpenThread(access, false, GetCurrentThreadId()).ok(),
                    top,
                }
            }
        }

        /// The functions the thread is in, innermost first.
        pub fn describe(&self) -> String {
            let frames = self.frames();
            if frames.is_empty() {
                return "unknown (its stack could not be read)".into();
            }
            frames.into_iter().map(name).collect::<Vec<_>>().join(" < ")
        }

        fn frames(&self) -> Vec<u64> {
            let Some(handle) = self.handle else {
                return Vec::new();
            };
            let mut copy = vec![0u128; (MAX_COPY + PADDING) / 16];
            let mut registers = Registers(CONTEXT::default());
            let registers = &mut registers.0;
            registers.ContextFlags = CONTEXT_FULL_AMD64;

            let mut from = 0;
            let mut length = 0;
            // SAFETY: from its stack pointer up to `top`, a thread's stack is readable for
            // as long as the thread is stopped. No allocation, lock or log until it runs
            // again.
            unsafe {
                if SuspendThread(handle) == u32::MAX {
                    return Vec::new();
                }
                if GetThreadContext(handle, registers).is_ok() {
                    from = registers.Rsp as usize & !15;
                    length = self.top.saturating_sub(from).min(MAX_COPY) / 16;
                    std::ptr::copy_nonoverlapping(from as *const u128, copy.as_mut_ptr(), length);
                }
                ResumeThread(handle);
            }
            if length == 0 {
                return Vec::new();
            }

            // Pointers into the stack have to point into the copy instead.
            let old = from as u64..(from + length * 16) as u64;
            let start = copy.as_ptr() as u64;
            let shift = start.wrapping_sub(old.start);
            let moved = |value: &mut u64| {
                if old.contains(value) {
                    *value = value.wrapping_add(shift);
                }
            };
            // SAFETY: a u128 is two u64 in a row.
            unsafe { std::slice::from_raw_parts_mut(copy.as_mut_ptr().cast::<u64>(), length * 2) }
                .iter_mut()
                .for_each(moved);
            [
                &mut registers.Rsp,
                &mut registers.Rbp,
                &mut registers.Rbx,
                &mut registers.Rsi,
                &mut registers.Rdi,
                &mut registers.R12,
                &mut registers.R13,
                &mut registers.R14,
                &mut registers.R15,
            ]
            .into_iter()
            .for_each(moved);

            let copied = start..start + (length * 16) as u64;
            let mut frames = vec![0; MAX_FRAMES];
            // SAFETY: the registers and the stack they point to are the copy above.
            let found = unsafe { walk(registers, copied, &mut frames) };
            frames.truncate(found);
            frames
        }
    }

    /// Puts the addresses the registers lead to into `frames`, innermost first, and
    /// returns how many there are. Allocates nothing, so a crashing thread can use it.
    ///
    /// # Safety
    /// `stack` has to be readable and to hold what the registers point to.
    pub(crate) unsafe fn walk(
        registers: &mut CONTEXT,
        stack: std::ops::Range<u64>,
        frames: &mut [u64],
    ) -> usize {
        let mut found = 0;
        while registers.Rip != 0 && found < frames.len() && stack.contains(&registers.Rsp) {
            frames[found] = registers.Rip;
            found += 1;
            let mut module = 0;
            let function = RtlLookupFunctionEntry(registers.Rip, &mut module, None);
            if !function.is_null() {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    module,
                    registers.Rip,
                    function,
                    registers,
                    &mut std::ptr::null_mut(),
                    &mut 0,
                    None,
                );
            } else if found == 1 {
                // A function that keeps nothing on the stack has no entry.
                registers.Rip = *(registers.Rsp as *const u64);
                registers.Rsp += 8;
            } else {
                break;
            }
        }
        found
    }

    fn name(address: u64) -> String {
        let mut name = None;
        backtrace::resolve(address as *mut _, |symbol| {
            // The innermost inlined function comes first; that is the exact place.
            if name.is_none() {
                name = symbol.name().map(|found| match symbol.lineno() {
                    Some(line) => format!("{found:#}:{line}"),
                    None => format!("{found:#}"),
                });
            }
        });
        name.unwrap_or_else(|| {
            let mut module = 0;
            let mut path = [0u16; 260];
            let length = unsafe {
                RtlLookupFunctionEntry(address, &mut module, None);
                GetModuleFileNameW(HMODULE(module as *mut _), &mut path)
            };
            let path = String::from_utf16_lossy(&path[..length as usize]);
            let file = path.rsplit('\\').next().unwrap_or_default();
            format!("{file}+{:#x}", address.wrapping_sub(module))
        })
    }
}

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
mod thread_stack {
    pub struct Thread;

    impl Thread {
        pub fn current() -> Self {
            Self
        }

        pub fn describe(&self) -> String {
            "unknown (stacks are only read on 64-bit Windows)".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::sync::{mpsc, Mutex};

    #[inline(never)]
    fn stuck_on_purpose(until: &mpsc::Receiver<()>) {
        let _ = until.recv();
        std::hint::black_box(());
    }

    #[test]
    fn a_freeze_is_recorded_once_with_its_place_and_its_length() {
        let (ask, asked) = mpsc::channel::<Arc<AtomicBool>>();
        let (release, released) = mpsc::channel();
        let (ready, thread) = mpsc::channel();
        let (answer, has_answered) = mpsc::channel();
        // Stands in for the main thread: it is stuck, answers late, and ends.
        let main_thread = std::thread::spawn(move || {
            ready.send(thread_stack::Thread::current()).unwrap();
            stuck_on_purpose(&released);
            let question = asked.recv().unwrap();
            drop(asked);
            question.store(true, Ordering::SeqCst);
            answer.send(()).unwrap();
        });
        let main_thread_stack = thread.recv().unwrap();
        let reports = Mutex::new(Vec::new());
        let rounds = Cell::new(0);
        watch(
            Duration::from_millis(20),
            |answered| ask.send(answered).is_ok(),
            || main_thread_stack.describe(),
            || {
                rounds.set(rounds.get() + 1);
                assert!(rounds.get() < 1_000, "the freeze was not recorded");
                None
            },
            |event, detail| {
                if event == "main thread frozen" {
                    release.send(()).unwrap();
                    has_answered.recv().unwrap();
                }
                reports.lock().unwrap().push(format!("{event}: {detail}"));
            },
        );
        main_thread.join().unwrap();

        let reports = reports.into_inner().unwrap();
        assert_eq!(reports.len(), 2, "{reports:#?}");
        assert!(reports[0].starts_with("main thread frozen: for 5 s"));
        assert!(reports[1].starts_with("main thread answers again: after "));
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        assert!(reports[0].contains("stuck_on_purpose"), "{}", reports[0]);
    }

    #[test]
    fn a_blocked_database_is_recorded_once_and_so_is_its_end() {
        let round = Cell::new(0);
        let reports = RefCell::new(Vec::new());
        watch(
            Duration::from_millis(1),
            |answered| {
                answered.store(true, Ordering::SeqCst);
                round.set(round.get() + 1);
                round.get() < 60
            },
            || unreachable!("the main thread always answers"),
            || match round.get() {
                // Long, but over by the next look, as after the PC slept.
                10 => Some((Duration::from_secs(3600), "sleeper".into())),
                20..=39 => Some((Duration::from_secs(60), "culprit".into())),
                _ => None,
            },
            |event, detail| reports.borrow_mut().push(format!("{event}: {detail}")),
        );
        assert_eq!(
            reports.into_inner(),
            [
                "database writes blocked: culprit",
                "database writes go on: after 20 s"
            ]
        );
    }
}
