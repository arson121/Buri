//! Non-ReBAR `D3D12_HEAP_TYPE_DEFAULT` sub-allocator for small `Pool::Copies` buffers.
//!
//! D3D12 committed buffers and placed buffer resources are rounded up to 64 KiB.
//! In dense scenes, the title holds 6,000+ small buffer objects (`Shadow::uploaded_copy`)
//! and write-combined taken buffers (`Shadow::owned_copy`) averaging ~2–8 KiB each,
//! wasting ~250–350 MiB of 64 KiB alignment padding zeroes inside `Pool::Copies`.
//!
//! Adapted from `larp-more-better`'s `directslab.rs` to work on **non-ReBAR**
//! GPUs (such as GTX 1660 SUPER with a 256 MiB BAR and no `GPU_UPLOAD` heap):
//!
//! - Packs eligible buffers (`<= MAX_SLICE`, non-readback, non-alias-pool) into
//!   shared `4 MiB` `D3D12_HEAP_TYPE_DEFAULT` (`ALLOW_UNORDERED_ACCESS`, `COMMON`)
//!   slabs aligned to `ALIGN = 1536` bytes (`LCM(512, 256, 16, 12, 8, 4, 2, 1)`).
//! - Separates `PoolKind::Uploaded` and `PoolKind::Taken` slabs so mismatched
//!   lifetimes do not pin each other's `4 MiB` slabs.
//! - Preserves D3D12's zero-initialized buffer invariant without CPU access to
//!   VRAM via a fence-gated 3-stage lifecycle:
//!   1. **Fresh bump slices** come from a newly created `DEFAULT` buffer
//!      (guaranteed zero-initialized by D3D12) and are handed out immediately.
//!   2. **Retired slices** wait until `host::finished() >= retired_at`. If the
//!      entire `4 MiB` slab becomes empty (`live == 0 && retiring == 0 && zeroing == 0`),
//!      the slab is dropped immediately outside the lock with zero GPU copy work.
//!      Otherwise, the slice is queued for a VRAM-to-VRAM `CopyBufferRegion`
//!      zero-fill from a single shared `48 KiB` zeroed `DEFAULT` source buffer on
//!      `Host::small_send` (100% disjoint from all live slices and uploads).
//!   3. **Zeroed slices** enter `FreeRuns` (with coalescing) once the zero-fill
//!      submission finishes (`host::finished() >= ready_at`), ready for instant
//!      zero-cost reuse by future allocations.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// Alignment of every slice base offset and length:
/// `LCM(512, 256, 16, 12, 8, 4, 2, 1) = 1536` bytes.
pub(crate) const ALIGN: u64 = 1536;

/// Size of each backing `DEFAULT` committed buffer (`4 MiB`, multiple of 64 KiB).
const SLAB_SIZE: u64 = 4 << 20;

/// Largest usable extent inside a slab that is an exact multiple of [`ALIGN`].
const USABLE: u64 = (SLAB_SIZE / ALIGN) * ALIGN;

/// Largest title buffer eligible for sub-allocation (`48 KiB = 32 * 1536`).
/// Larger buffers already achieve >= 75% efficiency in 64 KiB allocations.
pub(crate) const MAX_SLICE: u64 = 48 << 10;

// memory.rs builds page-wide views with resource and copy bases both at zero.
const _: () = assert!(MAX_SLICE < crate::pager::PAGE as u64);

/// Lifetime-separated pool tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PoolKind {
    Uploaded,
    Taken,
}

/// Statistics: `[live_slabs, slab_bytes, live_slices, slice_bytes]`.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Lock-free wake indicators for `Host::small_send`.
static HAS_PENDING_ZERO: AtomicBool = AtomicBool::new(false);
static NEXT_RETIRE_AT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Single shared `48 KiB` zeroed `DEFAULT` source buffer for VRAM-to-VRAM zero fills.
static ZERO_SRC: OnceLock<Option<ID3D12Resource>> = OnceLock::new();

#[allow(dead_code)]
pub(crate) fn stats() -> [u64; 4] {
    std::array::from_fn(|i| STATS[i].load(Ordering::Relaxed))
}

/// Pure free-span tracker for a single slab (coalesces adjacent spans).
#[derive(Default)]
struct FreeRuns {
    /// Offset -> length, strictly disjoint and non-adjacent.
    spans: BTreeMap<u64, u64>,
    bytes: u64,
}

impl FreeRuns {
    fn take(&mut self, len: u64) -> Option<u64> {
        let (&at, &span_len) = self.spans.iter().find(|&(_, &n)| n >= len)?;
        self.spans.remove(&at);
        if span_len > len {
            self.spans.insert(at + len, span_len - len);
        }
        self.bytes -= len;
        Some(at)
    }

    fn give(&mut self, mut at: u64, mut len: u64) {
        let added = len;
        if let Some((&prev_at, &prev_len)) = self.spans.range(..at).next_back()
            && prev_at + prev_len == at
        {
            self.spans.remove(&prev_at);
            at = prev_at;
            len += prev_len;
        }
        if let Some(&next_len) = self.spans.get(&(at + len)) {
            self.spans.remove(&(at + len));
            len += next_len;
        }
        self.spans.insert(at, len);
        self.bytes += added;
    }
}

struct Slab {
    buffer: ID3D12Resource,
    gpu: u64,
    ranges: SlabRanges,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Slab {}

#[derive(Default)]
struct SlabRanges {
    /// Bytes past this offset have never been used (still zeroed from creation).
    bump: u64,
    /// Already-zeroed reusable spans.
    free: FreeRuns,
    live: u32,
    retiring: u32,
    zeroing: u32,
}

impl SlabRanges {
    fn take(&mut self, len: u64) -> Option<u64> {
        let at = if let Some(at) = self.free.take(len) {
            at
        } else if self.bump + len <= USABLE {
            let at = self.bump;
            self.bump += len;
            at
        } else {
            return None;
        };
        self.live += 1;
        Some(at)
    }

    fn retire(&mut self) {
        self.live -= 1;
        self.retiring += 1;
    }

    /// Moves a fence-retired slice out of `retiring`. Returns `true` if the
    /// slab is now completely empty and can be dropped without zeroing;
    /// otherwise increments `zeroing` so the caller queues a GPU zero-fill.
    fn finish_retire(&mut self) -> bool {
        self.retiring -= 1;
        if self.is_empty() {
            true
        } else {
            self.zeroing += 1;
            false
        }
    }

    /// Completes a GPU zero-fill, returning `true` if the slab is now empty.
    fn finish_zero(&mut self, offset: u64, len: u64) -> bool {
        self.zeroing -= 1;
        self.free.give(offset, len);
        self.is_empty()
    }

    fn is_empty(&self) -> bool {
        self.live == 0 && self.retiring == 0 && self.zeroing == 0
    }
}

struct Retired {
    slab_id: u64,
    offset: u64,
    len: u64,
    retired_at: u64,
}

impl Retired {
    fn ready(&self, finished: u64) -> bool {
        self.retired_at <= finished
    }
}

struct PendingZero {
    slab_id: u64,
    offset: u64,
    len: u64,
}

struct InFlightZero {
    slab_id: u64,
    offset: u64,
    len: u64,
    ready_at: u64,
}

/// A GPU zero-fill copy to execute on the copy queue before the slice is reused.
pub(crate) struct ZeroFill {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) len: u64,
}

struct SlabPool {
    next_id: u64,
    slabs: BTreeMap<u64, Slab>,
    retired: VecDeque<Retired>,
    pending_zero: VecDeque<PendingZero>,
    in_flight_zero: VecDeque<InFlightZero>,
}

impl SlabPool {
    const fn new() -> Self {
        Self {
            next_id: 1,
            slabs: BTreeMap::new(),
            retired: VecDeque::new(),
            pending_zero: VecDeque::new(),
            in_flight_zero: VecDeque::new(),
        }
    }

    /// Advances fence-completed retirements and zero-fills, extracting any
    /// completely empty `4 MiB` slabs to drop outside the lock.
    /// Returns `(min_remaining_retired_at, has_pending_zero)`.
    fn advance(&mut self, finished: u64, dropped: &mut Vec<Slab>) -> (u64, bool) {
        // 1. Complete finished GPU zero-fills first so slices become free or
        //    allow their slab to empty before we decide whether retired slices
        //    even need zeroing.
        for _ in 0..self.in_flight_zero.len() {
            let item = self.in_flight_zero.pop_front().expect("queued zero fill");
            if item.ready_at > finished {
                self.in_flight_zero.push_back(item);
                continue;
            }
            let empty = self
                .slabs
                .get_mut(&item.slab_id)
                .is_some_and(|slab| slab.ranges.finish_zero(item.offset, item.len));
            if empty && let Some(slab) = self.slabs.remove(&item.slab_id) {
                STATS[0].fetch_sub(1, Ordering::Relaxed);
                STATS[1].fetch_sub(SLAB_SIZE, Ordering::Relaxed);
                dropped.push(slab);
            }
        }

        // 2. Drain fence-completed retirements: either drop the empty slab
        //    immediately or queue a GPU zero-fill.
        let mut min_retire = u64::MAX;
        for _ in 0..self.retired.len() {
            let item = self.retired.pop_front().expect("queued retired slice");
            if !item.ready(finished) {
                min_retire = min_retire.min(item.retired_at);
                self.retired.push_back(item);
                continue;
            }
            let empty = self
                .slabs
                .get_mut(&item.slab_id)
                .is_some_and(|slab| slab.ranges.finish_retire());
            if empty {
                if let Some(slab) = self.slabs.remove(&item.slab_id) {
                    STATS[0].fetch_sub(1, Ordering::Relaxed);
                    STATS[1].fetch_sub(SLAB_SIZE, Ordering::Relaxed);
                    dropped.push(slab);
                }
            } else if self.slabs.contains_key(&item.slab_id) {
                self.pending_zero.push_back(PendingZero {
                    slab_id: item.slab_id,
                    offset: item.offset,
                    len: item.len,
                });
            }
        }
        (min_retire, !self.pending_zero.is_empty())
    }

    /// Pops all pending zero-fills for submission `number`, recording them as
    /// in-flight until `finished() >= number`.
    fn take_zeros(&mut self, number: u64, out: &mut Vec<ZeroFill>) {
        while let Some(item) = self.pending_zero.pop_front() {
            let Some(slab) = self.slabs.get(&item.slab_id) else {
                continue;
            };
            out.push(ZeroFill {
                buffer: slab.buffer.clone(),
                offset: item.offset,
                len: item.len,
            });
            self.in_flight_zero.push_back(InFlightZero {
                slab_id: item.slab_id,
                offset: item.offset,
                len: item.len,
                ready_at: number,
            });
        }
    }

    /// Allocates an already-zeroed `alloc_len` slice from an existing slab
    /// (oldest first so newer slabs drain and return to WDDM sooner).
    fn try_take(&mut self, alloc_len: u64) -> Option<(u64, u64, ID3D12Resource, u64)> {
        for (&slab_id, slab) in &mut self.slabs {
            if let Some(offset) = slab.ranges.take(alloc_len) {
                return Some((slab_id, offset, slab.buffer.clone(), slab.gpu + offset));
            }
        }
        None
    }
}

static UPLOADED: Mutex<SlabPool> = Mutex::new(SlabPool::new());
static TAKEN: Mutex<SlabPool> = Mutex::new(SlabPool::new());

fn pool_for(kind: PoolKind) -> &'static Mutex<SlabPool> {
    match kind {
        PoolKind::Uploaded => &UPLOADED,
        PoolKind::Taken => &TAKEN,
    }
}

/// Owned lease for a slice inside a `DEFAULT`-heap slab. When dropped, retires
/// the slice behind `host::started() + 1` so no recording or in-flight command
/// list can alias the memory before GPU zero-fill and reuse.
pub(crate) struct SmallLease {
    kind: PoolKind,
    slab_id: u64,
    offset: u64,
    alloc_len: u64,
}

impl SmallLease {
    fn retire(&self, retired_at: u64) {
        STATS[2].fetch_sub(1, Ordering::Relaxed);
        STATS[3].fetch_sub(self.alloc_len, Ordering::Relaxed);
        {
            let mut pool = pool_for(self.kind).lock().unwrap_or_else(|e| e.into_inner());
            let slab = pool.slabs.get_mut(&self.slab_id).expect("live small slab");
            slab.ranges.retire();
            pool.retired.push_back(Retired {
                slab_id: self.slab_id,
                offset: self.offset,
                len: self.alloc_len,
                retired_at,
            });
        }
        NEXT_RETIRE_AT.fetch_min(retired_at, Ordering::Release);
    }
}

impl Drop for SmallLease {
    fn drop(&mut self) {
        self.retire(crate::host::started().saturating_add(1));
    }
}

/// Result of a successful sub-allocation from [`alloc`].
pub(crate) struct SmallAlloc {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) gpu: u64,
    pub(crate) base_offset: u64,
    pub(crate) alloc_len: u64,
    pub(crate) lease: Arc<SmallLease>,
}

// A staged descriptor can outlive its Shadow. Capture the exact lease used
// to form the GPU address/offset, even if resolving the view again finds a new copy.
thread_local! {
    static VIEW_LEASE: RefCell<Option<Option<Arc<SmallLease>>>> = const { RefCell::new(None) };
}

struct ViewLeaseScope(Option<Option<Arc<SmallLease>>>);

impl Drop for ViewLeaseScope {
    fn drop(&mut self) {
        VIEW_LEASE.replace(self.0.take());
    }
}

pub(crate) fn capture_view_lease<R>(make: impl FnOnce() -> R) -> (R, Option<Arc<SmallLease>>) {
    if !enabled() {
        return (make(), None);
    }
    let _scope = ViewLeaseScope(VIEW_LEASE.replace(Some(None)));
    let result = make();
    (result, VIEW_LEASE.take().flatten())
}

pub(crate) fn note_view_lease(lease: &Arc<SmallLease>) {
    VIEW_LEASE.with_borrow_mut(|capture| {
        if let Some(held) = capture {
            if let Some(held) = held {
                assert!(Arc::ptr_eq(held, lease), "a buffer descriptor refers to one small slab slice");
            } else {
                *held = Some(lease.clone());
            }
        }
    });
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&on) = ON.get() {
        return on;
    }
    let asked = match std::env::var("LARP_SMALL_SLAB").as_deref() {
        Ok("1") => Some(true),
        Ok("0") => Some(false),
        _ => None,
    };
    if asked.is_none() && crate::cardmem::figures().is_none() {
        return false;
    }
    let tight = crate::cardmem::tight_budget();
    *ON.get_or_init(|| {
        let on = enabled_for(asked, tight);
        if on {
            tracing::info!(
                "small-buffer sub-allocator enabled: packing <= {} KiB Pool::Copies buffers at {} B alignment in 4 MiB DEFAULT slabs",
                MAX_SLICE >> 10,
                ALIGN,
            );
        }
        on
    })
}

fn enabled_for(asked: Option<bool>, tight: bool) -> bool {
    asked.unwrap_or(tight)
}

/// Rounded slice length for a title buffer of `len` bytes, or `None` if it
/// exceeds [`MAX_SLICE`] and should use a standalone / 64 KiB allocation.
#[inline]
pub(crate) fn slice_len(len: u64) -> Option<u64> {
    if len > MAX_SLICE {
        return None;
    }
    Some(len.max(1).next_multiple_of(ALIGN))
}

fn eligible_slice(len: u64, readback: bool) -> Option<u64> {
    (!readback).then(|| slice_len(len)).flatten()
}

fn zero_source(host: &crate::host::Host) -> Option<ID3D12Resource> {
    ZERO_SRC
        .get_or_init(|| {
            let buf = host.uav_buffer(crate::hostmem::Pool::Copies, MAX_SLICE)?;
            crate::host::name(&buf, || "small slab: zero source (48 KiB)".into());
            Some(buf)
        })
        .clone()
}

/// Sub-allocates an already-zeroed `DEFAULT`-heap VRAM slice for a small title
/// buffer (`len <= MAX_SLICE`).
pub(crate) fn alloc(kind: PoolKind, len: u64, readback: bool) -> Option<SmallAlloc> {
    let alloc_len = eligible_slice(len, readback)?;
    if !enabled() {
        return None;
    }
    let host = crate::host::host()?;
    // Ensure the single 48 KiB zero source exists before handing out slices
    // that will later need GPU zero-fills on retirement.
    zero_source(host)?;
    alloc_slice(host, kind, alloc_len)
}

fn alloc_slice(host: &crate::host::Host, kind: PoolKind, alloc_len: u64) -> Option<SmallAlloc> {
    let finished = crate::host::finished();
    let mut dropped = Vec::new();
    let hit = {
        let mut pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
        let (_, has_pending) = pool.advance(finished, &mut dropped);
        if has_pending {
            HAS_PENDING_ZERO.store(true, Ordering::Release);
        }
        pool.try_take(alloc_len)
    };
    drop(dropped);

    let (slab_id, offset, buffer, gpu) = match hit {
        Some(h) => h,
        None => {
            // Allocate a fresh 4 MiB DEFAULT UAV buffer outside the pool lock.
            // D3D12 guarantees newly created DEFAULT committed buffers are zeroed.
            let buf = host.uav_buffer(crate::hostmem::Pool::Copies, SLAB_SIZE)?;
            crate::host::name(&buf, || match kind {
                PoolKind::Uploaded => "small slab: uploaded buffer objects (4 MiB)".into(),
                PoolKind::Taken => "small slab: taken WC buffers (4 MiB)".into(),
            });
            // SAFETY: a live buffer.
            let base_gpu = unsafe { buf.GetGPUVirtualAddress() };
            let mut pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
            let slab_id = pool.next_id;
            pool.next_id += 1;
            let ret_buf = buf.clone();
            pool.slabs.insert(
                slab_id,
                Slab {
                    buffer: buf,
                    gpu: base_gpu,
                    ranges: SlabRanges { bump: alloc_len, live: 1, ..SlabRanges::default() },
                },
            );
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(SLAB_SIZE, Ordering::Relaxed);
            (slab_id, 0, ret_buf, base_gpu)
        }
    };

    STATS[2].fetch_add(1, Ordering::Relaxed);
    STATS[3].fetch_add(alloc_len, Ordering::Relaxed);

    Some(SmallAlloc {
        buffer,
        gpu,
        base_offset: offset,
        alloc_len,
        lease: Arc::new(SmallLease {
            kind,
            slab_id,
            offset,
            alloc_len,
        }),
    })
}

/// Fast lock-free check used by submission prelude to see whether any retired
/// slices are ready for GPU zero-fill.
pub(crate) fn zeros_waiting() -> bool {
    HAS_PENDING_ZERO.load(Ordering::Acquire) || crate::host::finished() >= NEXT_RETIRE_AT.load(Ordering::Acquire)
}

/// Drains all fence-completed retired slices across both pools and returns the
/// GPU zero-fill copies to execute in submission `number`.
pub(crate) fn take_zero_fills(host: &crate::host::Host, number: u64) -> Option<(ID3D12Resource, Vec<ZeroFill>)> {
    if !zeros_waiting() {
        return None;
    }
    let finished = crate::host::finished();
    let mut dropped = Vec::new();
    let mut fills = Vec::new();
    let mut min_retire = u64::MAX;
    for kind in [PoolKind::Uploaded, PoolKind::Taken] {
        let mut pool = pool_for(kind).lock().unwrap_or_else(|e| e.into_inner());
        let (retire_at, _) = pool.advance(finished, &mut dropped);
        min_retire = min_retire.min(retire_at);
        pool.take_zeros(number, &mut fills);
    }
    NEXT_RETIRE_AT.store(min_retire, Ordering::Release);
    HAS_PENDING_ZERO.store(false, Ordering::Release);
    drop(dropped);
    if fills.is_empty() {
        return None;
    }
    let src = zero_source(host)?;
    Some((src, fills))
}

/// Advances completed zero-fills and drops completely empty `4 MiB` slabs
/// (called periodically from submission trim).
pub(crate) fn reclaim() {
    let finished = crate::host::finished();
    let mut dropped = Vec::new();
    for kind in [PoolKind::Uploaded, PoolKind::Taken] {
        if let Ok(mut pool) = pool_for(kind).try_lock() {
            let (_, has_pending) = pool.advance(finished, &mut dropped);
            if has_pending {
                HAS_PENDING_ZERO.store(true, Ordering::Release);
            }
        }
    }
    drop(dropped);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_satisfies_all_d3d12_view_and_footprint_requirements() {
        for req in [512u64, 256, 16, 12, 8, 4, 2, 1] {
            assert_eq!(ALIGN % req, 0, "ALIGN={ALIGN} must divide {req}");
        }
        assert_eq!(MAX_SLICE % ALIGN, 0);
        assert_eq!(USABLE % ALIGN, 0);
        assert!(USABLE <= SLAB_SIZE);
        assert!(SLAB_SIZE - USABLE < ALIGN);
    }

    #[test]
    fn slice_len_rounds_up_and_rejects_oversized_and_readback_buffers() {
        assert_eq!(eligible_slice(0, false), Some(ALIGN));
        assert_eq!(eligible_slice(1, false), Some(ALIGN));
        assert_eq!(eligible_slice(ALIGN, false), Some(ALIGN));
        assert_eq!(eligible_slice(ALIGN + 1, false), Some(2 * ALIGN));
        assert_eq!(eligible_slice(MAX_SLICE, false), Some(MAX_SLICE));
        assert_eq!(eligible_slice(MAX_SLICE + 1, false), None);
        assert_eq!(eligible_slice(MAX_SLICE, true), None);
    }

    #[test]
    fn free_runs_coalesce_left_right_and_both_neighbors() {
        let mut f = FreeRuns::default();
        f.give(0, ALIGN);
        f.give(2 * ALIGN, ALIGN);
        assert_eq!(f.spans.len(), 2);
        assert_eq!(f.bytes, 2 * ALIGN);

        f.give(ALIGN, ALIGN);
        assert_eq!(f.spans.len(), 1);
        assert_eq!(f.spans.get(&0), Some(&(3 * ALIGN)));
        assert_eq!(f.bytes, 3 * ALIGN);

        assert_eq!(f.take(2 * ALIGN), Some(0));
        assert_eq!(f.spans.get(&(2 * ALIGN)), Some(&ALIGN));
        assert_eq!(f.take(ALIGN), Some(2 * ALIGN));
        assert!(f.spans.is_empty());
        assert_eq!(f.take(ALIGN), None);
    }

    #[test]
    fn three_stage_retire_zero_free_lifecycle_prevents_premature_reuse_and_skips_zeroing_empty_slabs() {
        let mut ranges = SlabRanges::default();
        assert_eq!(ranges.take(ALIGN), Some(0));
        assert_eq!(ranges.take(ALIGN), Some(ALIGN));

        // Retire slice 0 while slice 1 is still live: needs GPU zero-fill.
        ranges.retire();
        assert!(!ranges.finish_retire(), "slab still has live slice 1");
        assert_eq!(ranges.zeroing, 1);
        // While zero-fill is in flight, slice 0 cannot be reused yet.
        assert_eq!(ranges.take(ALIGN), Some(2 * ALIGN));
        // Once GPU zero-fill finishes, slice 0 returns to free list and is reused.
        assert!(!ranges.finish_zero(0, ALIGN));
        assert_eq!(ranges.take(ALIGN), Some(0));

        // Retire all three live slices: when the last finishes retiring, slab is
        // immediately empty without needing a zero-fill.
        ranges.retire();
        ranges.retire();
        ranges.retire();
        assert!(!ranges.finish_retire());
        assert!(!ranges.finish_retire());
        assert!(!ranges.finish_retire(), "two earlier slices still in zeroing");
        assert!(!ranges.finish_zero(ALIGN, ALIGN));
        assert!(ranges.finish_zero(2 * ALIGN, ALIGN) == false);
        assert!(ranges.finish_zero(0, ALIGN), "slab empty once all zeroing completes");
    }

    #[test]
    fn empty_slab_skips_zeroing_on_last_retirement() {
        let mut ranges = SlabRanges::default();
        assert_eq!(ranges.take(ALIGN), Some(0));
        ranges.retire();
        assert!(ranges.finish_retire(), "last slice in slab drops slab immediately with no zero-fill");
        assert_eq!(ranges.zeroing, 0);
    }

    #[test]
    fn default_policy_enables_on_tight_budget_cards_with_override() {
        assert!(enabled_for(None, true));
        assert!(!enabled_for(None, false));
        assert!(enabled_for(Some(true), false));
        assert!(!enabled_for(Some(false), true));
    }
}
