use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Report,
    Watchdog,
}

pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(
        || match std::env::var("LARP_CARD_WAIT").as_deref().map(str::trim) {
            Ok("0" | "off") => Mode::Off,
            Ok("report") => Mode::Report,
            _ => Mode::Watchdog,
        },
    )
}

fn bound() -> Option<Duration> {
    static SECONDS: OnceLock<u64> = OnceLock::new();
    let seconds = *SECONDS.get_or_init(|| {
        std::env::var("LARP_CARD_WAIT_BOUND_S")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(30)
    });
    (seconds != 0).then(|| Duration::from_secs(seconds))
}

/// How long a card wait polls its event before it blocks: a flight or a
/// readback that is about to finish (the relay landing the flight a CPU
/// fence wait stands behind) costs no sleep and wake of the waiting thread.
const SPIN: Duration = Duration::from_micros(20);

/// Whether `event` is set now; an auto-reset event is taken by the look,
/// as by the wait it stands for.
fn set_now(event: HANDLE) -> bool {
    // SAFETY: the caller owns this event for the duration of the wait.
    unsafe { WaitForSingleObject(event, 0) == WAIT_OBJECT_0 }
}

/// One gap between two 1-second watchdog slices longer than this is treated as
/// a PC suspend/resume rather than a stuck GPU (once per wait).
const RESUME_GAP: Duration = Duration::from_secs(5);

/// Tracks elapsed card-wait time across 1-second slices with one-shot
/// suspend/resume tolerance (adapted from VIctory Bogdy V2.7.0, GPL-3.0).
struct Stopwatch {
    start: Instant,
    last: Instant,
    restarted: bool,
}

impl Stopwatch {
    fn new(now: Instant) -> Self {
        Self {
            start: now,
            last: now,
            restarted: false,
        }
    }

    fn look(&mut self, now: Instant, resume: Option<Duration>) -> (Duration, bool) {
        let gap = now.saturating_duration_since(self.last);
        self.last = now;
        if !self.restarted && resume.is_some_and(|r| gap > r) {
            self.restarted = true;
            self.start = now;
            return (Duration::ZERO, true);
        }
        (now.saturating_duration_since(self.start), false)
    }
}

/// Waits in one-second slices so removal and a stuck GPU are recognized
/// before the title's own watchdog times out, after a short spin
/// ([`SPIN`]) that ends the waits the card is about to meet.
pub(super) fn wait(event: HANDLE, what: &str, on_slow: impl FnOnce()) {
    if crate::fence::spin_until(|| set_now(event), SPIN) {
        return;
    }
    let mode = mode();
    let start = Instant::now();
    let mut watch = Stopwatch::new(start);
    let bound = bound();
    let mut on_slow = Some(on_slow);
    loop {
        let slice = if mode == Mode::Watchdog {
            1000
        } else {
            INFINITE
        };
        // SAFETY: the caller owns this event for the duration of the wait.
        let result = unsafe { WaitForSingleObject(event, slice) };
        if result == WAIT_OBJECT_0 {
            let elapsed = start.elapsed();
            if elapsed >= Duration::from_secs(1) {
                tracing::warn!(what, ms = elapsed.as_millis() as u64, "card wait ended");
            }
            return;
        }
        if result != WAIT_TIMEOUT {
            super::fail(format_args!(
                "card wait for {what} failed ({:#x})",
                result.0
            ));
        }
        // SAFETY: a plain query on the live device.
        if let Some(host) = super::host()
            && unsafe { host.device.GetDeviceRemovedReason() }.is_err()
        {
            super::fail(format_args!(
                "host GPU device removed while waiting for {what}"
            ));
        }
        let (elapsed, resumed) = watch.look(Instant::now(), Some(RESUME_GAP));
        if resumed {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    what,
                    seconds = RESUME_GAP.as_secs(),
                    "card wait: wait slice exceeded {} s (PC suspend/resume?); restarting watchdog elapsed count once",
                    RESUME_GAP.as_secs()
                );
            }
        }
        if bound.is_some_and(|bound| elapsed >= bound) {
            let context = format!(
                "card wait for {what} exceeded LARP_CARD_WAIT_BOUND_S after {} s, submissions started {}, finished {}",
                elapsed.as_secs(),
                super::started(),
                super::finished(),
            );
            crate::stall::say(&context);
            super::fail(format_args!("{context}"));
        }
        if elapsed >= Duration::from_secs(5)
            && let Some(on_slow) = on_slow.take()
        {
            on_slow();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{CreateEventW, SetEvent};

    struct Event(HANDLE);
    // SAFETY: a Win32 event handle may be used from any thread.
    unsafe impl Send for Event {}
    unsafe impl Sync for Event {}
    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: our own event.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    fn auto_reset() -> Event {
        // SAFETY: an unnamed auto-reset event.
        Event(unsafe { CreateEventW(None, false, false, None) }.unwrap())
    }

    #[test]
    fn cardwait_set_event_ends_in_the_spin_and_is_taken() {
        let event = auto_reset();
        // SAFETY: our own event.
        unsafe { SetEvent(event.0) }.unwrap();
        let began = Instant::now();
        wait(event.0, "a test", || panic!("slow"));
        assert!(began.elapsed() < Duration::from_millis(500));
        // Taken by the spin's look, as an auto-reset wait takes it.
        assert!(!set_now(event.0));
    }

    #[test]
    fn cardwait_spin_gives_up_and_blocks_until_the_event_is_set() {
        let event = std::sync::Arc::new(auto_reset());
        assert!(!crate::fence::spin_until(|| set_now(event.0), SPIN));
        let setter = {
            let event = std::sync::Arc::clone(&event);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                // SAFETY: our own event, alive until both threads are done.
                unsafe { SetEvent(event.0) }.unwrap();
            })
        };
        let began = Instant::now();
        wait(event.0, "a test", || panic!("slow"));
        let took = began.elapsed();
        assert!(took >= Duration::from_millis(20) && took < Duration::from_secs(1), "{took:?}");
        setter.join().unwrap();
    }

    #[test]
    fn stopwatch_restarts_once_after_suspend_and_still_catches_stuck_gpu() {
        let t0 = Instant::now();
        let resume = Some(Duration::from_secs(5));
        let mut w = Stopwatch::new(t0);
        assert_eq!(w.look(t0 + Duration::from_secs(2), resume), (Duration::from_secs(2), false));
        // 10-minute PC suspend gap resets the elapsed count once.
        let woke = t0 + Duration::from_secs(602);
        assert_eq!(w.look(woke, resume), (Duration::ZERO, true));
        assert_eq!(w.look(woke + Duration::from_secs(1), resume), (Duration::from_secs(1), false));
        // Second long gap in the same wait is NOT treated as another suspend.
        assert_eq!(w.look(woke + Duration::from_secs(31), resume), (Duration::from_secs(31), false));

        // A stuck GPU with repeated 6s looks still reaches the 30s bound.
        let mut slow = Stopwatch::new(t0);
        let mut restarts = 0;
        let mut last = Duration::ZERO;
        for n in 1..=7u64 {
            let (elapsed, resumed) = slow.look(t0 + Duration::from_secs(6 * n), resume);
            restarts += u32::from(resumed);
            last = elapsed;
        }
        assert_eq!(restarts, 1);
        assert!(last >= Duration::from_secs(30));
    }
}
