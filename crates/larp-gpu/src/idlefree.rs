//! Idle list-scratch and command-allocator reclamation under memory pressure.
//!
//! Adapted from VIctory Bogdy V2.7.0 (`idlefree.rs`, GPL-3.0, idea from
//! `vodka-rdna` #260) and enabled cross-vendor for tight-VRAM GPUs:
//! - Reclaims unused list scratch chunks kept in `host::SPARE` (up to 128 MiB)
//! - Reclaims reset command allocators kept in `allocators::FREE`
//!
//! Only items unused for at least [`IDLE_MS`] whose GPU fences on all three
//! host queues (graphics, compute, copy) have already completed are reclaimed.
//! COM objects are dropped on a below-normal background thread with no lock
//! held so title threads never block on driver frees.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// How long a kept chunk or allocator must sit unused before reclamation.
pub(crate) const IDLE_MS: u64 = 10_000;
/// How often the background worker checks memory pressure.
const LOOK_MS: u64 = 1_000;

/// Timestamp and host fence values signalled when an item was returned to a
/// free pool: `[graphics, compute, copy]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) ms: u64,
    pub(crate) fences: [u64; 3],
}

/// Whether idle reclamation is active (enabled by default; disable with
/// `LARP_IDLE_SCRATCH_FREE=0`). Spawns the worker once the host is created.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&on) = ON.get() {
        return on;
    }
    if crate::host::existing_host().is_none() {
        return false;
    }
    *ON.get_or_init(|| {
        let disabled = std::env::var("LARP_IDLE_SCRATCH_FREE")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if disabled {
            tracing::info!("idle scratch free: disabled by LARP_IDLE_SCRATCH_FREE=0");
            return false;
        }
        match std::thread::Builder::new().name("larp-idle-free".into()).spawn(worker) {
            Ok(_) => {
                tracing::info!(
                    idle_s = IDLE_MS / 1000,
                    "idle scratch free: active (under memory pressure, idle list scratch and reset allocators \
                     past all host fences are released on a background thread)"
                );
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "idle scratch free: failed to spawn worker; disabled");
                false
            }
        }
    })
}

/// Ensures the background worker is started once the gameplay host exists.
pub(crate) fn ensure_started() {
    let _ = on();
}

/// Captures the current timestamp and signalled host fence values.
pub(crate) fn stamp() -> Stamp {
    Stamp {
        ms: crate::host::now_ms(),
        fences: crate::host::existing_host().map_or([u64::MAX; 3], |h| h.fence_stamp()),
    }
}

/// Returns true iff `stamp` has waited at least [`IDLE_MS`] and every host
/// queue fence has reached or passed the value signalled at return time.
pub(crate) fn may_go(stamp: &Stamp, now_ms: u64, completed: &[u64; 3]) -> bool {
    now_ms.saturating_sub(stamp.ms) >= IDLE_MS
        && stamp
            .fences
            .iter()
            .zip(completed)
            .all(|(sent, done)| done >= sent)
}

static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const LOOKS: usize = 0;
const PRESSED: usize = 1;
const PASSES: usize = 2;
const CHUNKS: usize = 3;
const CHUNK_BYTES: usize = 4;
const ALLOCATORS: usize = 5;

fn pressed() -> bool {
    crate::cardmem::pressure_level() >= 1
        || crate::cardmem::figures().is_some_and(|f| f.budget != 0 && f.used > f.target())
}

fn worker() {
    crate::host::background_thread(true);
    // SAFETY: lowers only this background thread's priority so driver releases
    // never preempt gameplay threads.
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    loop {
        std::thread::sleep(std::time::Duration::from_millis(LOOK_MS));
        STATS[LOOKS].fetch_add(1, Relaxed);
        if !pressed() {
            continue;
        }
        STATS[PRESSED].fetch_add(1, Relaxed);
        let Some(host) = crate::host::existing_host() else {
            continue;
        };
        // Read completed fences before the clock so any stamp recorded after
        // this snapshot is strictly younger than `now`.
        let completed = host.fence_completed();
        let now = crate::host::now_ms();
        let go = |s: &Stamp| may_go(s, now, &completed);
        let (chunks, bytes, chunk_items) = crate::host::take_idle_scratch(&go);
        let (allocators, allocator_items) = crate::allocators::take_idle(&go);
        // Drop COM resources outside all layer locks.
        drop(chunk_items);
        drop(allocator_items);
        if chunks == 0 && allocators == 0 {
            continue;
        }
        let passes = STATS[PASSES].fetch_add(1, Relaxed) + 1;
        STATS[CHUNKS].fetch_add(chunks, Relaxed);
        STATS[CHUNK_BYTES].fetch_add(bytes, Relaxed);
        STATS[ALLOCATORS].fetch_add(allocators, Relaxed);
        if passes <= 8 || passes.is_power_of_two() {
            tracing::info!(
                chunks,
                mb = bytes >> 20,
                allocators,
                passes,
                "idle scratch free: reclaimed idle list scratch and command allocators under memory pressure"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{IDLE_MS, Stamp, may_go};

    #[test]
    fn frees_only_after_idle_window_and_every_host_fence() {
        let s = Stamp {
            ms: 1_000,
            fences: [10, 20, 30],
        };
        let done = [10, 20, 30];
        assert!(!may_go(&s, 1_000 + IDLE_MS - 1, &done));
        assert!(may_go(&s, 1_000 + IDLE_MS, &done));
        for behind in 0..3 {
            let mut late = done;
            late[behind] -= 1;
            assert!(!may_go(&s, u64::MAX, &late), "queue {behind} still in flight");
        }
        // A clock read before the stamp must never free.
        assert!(!may_go(&s, 0, &[u64::MAX; 3]));
        // On device removal all fences read u64::MAX so idle items can free.
        assert!(may_go(&s, 1_000 + IDLE_MS, &[u64::MAX; 3]));
    }
}
