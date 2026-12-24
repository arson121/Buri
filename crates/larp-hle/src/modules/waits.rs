//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`larp_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
//!
//! Includes high-resolution waitable timer support for title `Sleep(1..=2)`
//! polls (adapted from VIctory Bogdy V2.7.0, GPL-3.0), while keeping audio
//! producer threads and learned audio callsites on plain `Sleep`.
#![allow(non_snake_case)]

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{OnceLock, RwLock};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};

use super::apu::workers;
use crate::{HleModule, hle_export, runtime};

/// Longest title `Sleep` (ms) routed to the high-resolution waitable timer.
const HIRES_MOST_MS: u32 = 2;
const TIMER_NOT_MADE: usize = 0;
const TIMER_FAILED: usize = usize::MAX;
const MAX_LEARNED_PLACES: usize = 256;

static HIRES_ACTIVE: AtomicBool = AtomicBool::new(false);
static AUDIO_PLACES: OnceLock<RwLock<HashSet<usize>>> = OnceLock::new();

fn audio_places() -> &'static RwLock<HashSet<usize>> {
    AUDIO_PLACES.get_or_init(|| RwLock::new(HashSet::new()))
}

fn hires_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let off = std::env::var("LARP_HIRES_SLEEP")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        let on = !off;
        HIRES_ACTIVE.store(on, Relaxed);
        if on {
            tracing::info!(
                "high-resolution sleeps: active for title Sleep(1..={HIRES_MOST_MS}) (audio threads & callsites excluded)"
            );
        } else {
            tracing::info!("high-resolution sleeps: disabled by LARP_HIRES_SLEEP=0");
        }
        on
    })
}

thread_local! {
    /// Set once a thread feeds the audio workers (`apu::workers::Workers::send`).
    static AUDIO_THREAD: Cell<bool> = const { Cell::new(false) };
    /// Per-thread high-resolution waitable timer handle, created lazily.
    static TIMER: HiresTimer = const { HiresTimer(Cell::new(TIMER_NOT_MADE)) };
}

/// Marks the calling thread as an audio producer so its `Sleep` calls stay on
/// plain `Sleep` and its return addresses are learned to protect other threads
/// executing the same audio callsites.
#[inline]
pub(crate) fn note_audio_thread() {
    if HIRES_ACTIVE.load(Relaxed) {
        AUDIO_THREAD.set(true);
    }
}

struct HiresTimer(Cell<usize>);

impl HiresTimer {
    fn sleep(&self, ms: u32) -> bool {
        let mut handle = self.0.get();
        if handle == TIMER_NOT_MADE {
            // SAFETY: null attributes/name; handle is private to this thread.
            let made = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
            handle = if made.is_null() { TIMER_FAILED } else { made as usize };
            self.0.set(handle);
        }
        if handle == TIMER_FAILED {
            return false;
        }
        let timer = handle as HANDLE;
        // Relative due time in 100 ns units (negative = relative).
        let due = -i64::from(ms) * 10_000;
        // SAFETY: live waitable timer owned by this thread; no completion routine.
        if unsafe { SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0) } == 0 {
            return false;
        }
        // SAFETY: live waitable timer; non-alertable wait matching `Sleep`.
        unsafe { WaitForSingleObject(timer, INFINITE) == WAIT_OBJECT_0 }
    }
}

impl Drop for HiresTimer {
    fn drop(&mut self) {
        let handle = self.0.get();
        if handle != TIMER_NOT_MADE && handle != TIMER_FAILED {
            // SAFETY: thread-owned handle closed once when the thread exits.
            unsafe { CloseHandle(handle as HANDLE) };
        }
    }
}

fn hires_wanted(ms: u32) -> bool {
    (1..=HIRES_MOST_MS).contains(&ms)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SleepWay {
    Timer,
    AudioThread,
    AudioPlace,
}

fn sleep_way(audio_thread: bool, audio_place: bool) -> SleepWay {
    if audio_thread {
        SleepWay::AudioThread
    } else if audio_place {
        SleepWay::AudioPlace
    } else {
        SleepWay::Timer
    }
}

fn place_is_audio(place: usize) -> bool {
    place != 0
        && audio_places()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&place)
}

fn learn_audio_place(place: usize) {
    if place == 0 {
        return;
    }
    if place_is_audio(place) {
        return;
    }
    let mut set = audio_places().write().unwrap_or_else(|e| e.into_inner());
    if set.len() < MAX_LEARNED_PLACES {
        set.insert(place);
    }
}

fn perform_sleep(place: usize, ms: u32) {
    let plain = || {
        // SAFETY: plain wait.
        unsafe { windows_sys::Win32::System::Threading::Sleep(ms) };
    };
    if !HIRES_ACTIVE.load(Relaxed) || !hires_wanted(ms) {
        plain();
        return;
    }
    let audio_thread = AUDIO_THREAD.get();
    match sleep_way(audio_thread, !audio_thread && place_is_audio(place)) {
        SleepWay::AudioThread => {
            learn_audio_place(place);
            plain();
        }
        SleepWay::AudioPlace => {
            plain();
        }
        SleepWay::Timer => {
            if !TIMER.with(|t| t.sleep(ms)) {
                plain();
            }
        }
    }
}

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from::<false>)
}

// Choose the entry point when registering imports. Regular Sleep calls
// have no audio bookkeeping, TLS lookups or extra timing checks.
#[unsafe(naked)]
extern "system" fn timed_Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from::<true>)
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from<const TIMED: bool>(ms: u32, caller: usize) {
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image()
        .and_then(|base| caller.checked_sub(base))
        .unwrap_or(0);
    let sleep = || perform_sleep(place, ms);
    larp_gpu::framewaits::title_sleep(place, ms, || {
        if TIMED {
            workers::timed_sleep(place, ms, sleep);
        } else {
            sleep();
        }
    });
}

pub(crate) fn module() -> HleModule {
    let _ = hires_enabled();
    let mut export = hle_export!(Sleep);
    if workers::timing_enabled() {
        export.address = timed_Sleep as *const () as usize;
    }
    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports: vec![export],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hires_targets_only_1_and_2_ms_sleeps() {
        assert!(!hires_wanted(0));
        assert!(hires_wanted(1));
        assert!(hires_wanted(2));
        assert!(!hires_wanted(3));
        assert!(!hires_wanted(4));
        assert!(!hires_wanted(16));
    }

    #[test]
    fn audio_threads_and_learned_places_bypass_hires_timer() {
        assert_eq!(sleep_way(false, false), SleepWay::Timer);
        assert_eq!(sleep_way(true, false), SleepWay::AudioThread);
        assert_eq!(sleep_way(true, true), SleepWay::AudioThread);
        assert_eq!(sleep_way(false, true), SleepWay::AudioPlace);
    }

    #[test]
    fn hires_waitable_timer_sleeps_cleanly() {
        let timer = HiresTimer(Cell::new(TIMER_NOT_MADE));
        assert!(timer.sleep(1));
    }
}
