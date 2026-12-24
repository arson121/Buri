//! Asynchronous paging for committed, read-only textures.
//! Adapted from iPixzl/larp, a0267cf.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

// Committed read-only textures can be created before paging completes.
// Submitted lists wait on the GPU. A descriptor rewritten in place may
// already be visible to an earlier list, so its writer waits on the CPU.
// Placed resources stay under their heap's existing residency policy.

struct PagingFence {
    fence: ID3D12Fence,
    value: u64,
}

/// Keep the resource alive until its fence signals. Record a wait only
/// once per queue, even across concurrent command list submissions.
struct Pending {
    resource: ID3D12Resource,
    fence: ID3D12Fence,
    value: u64,
    waited: Vec<usize>,
}

struct Paging {
    /// Fences whose last signal came, for the next enqueue (one fence per
    /// enqueue in flight: the paging queue need not signal them in order).
    free: Vec<PagingFence>,
    pending: Vec<Pending>,
}

// VODKA owns one device for the lifetime of the process.
static DEVICE: OnceLock<Option<ID3D12Device3>> = OnceLock::new();
static PAGING: Mutex<Paging> = Mutex::new(Paging {
    free: Vec::new(),
    pending: Vec::new(),
});

/// Entries in [`Paging::pending`]: 0 lets [`gate`] and [`settle`] go by
/// without the lock.
static PENDING: AtomicU64 = AtomicU64::new(0);

/// Textures made resident asynchronously, enqueues refused, CPU waits in
/// [`settle`], queue waits put by [`gate`].
static ASYNC_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn paging() -> std::sync::MutexGuard<'static, Paging> {
    PAGING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A resource created with CREATE_NOT_RESIDENT must be enqueued before
/// publication. Older drivers keep the resident creation path.
pub(crate) fn texture_heap_flag(device: &ID3D12Device) -> D3D12_HEAP_FLAGS {
    let paging = DEVICE.get_or_init(|| {
        if !crate::perf_flags::async_resident() {
            return None;
        }
        device
            .cast::<ID3D12Device3>()
            .map_err(|err| {
                tracing::info!(%err, "ID3D12Device3 unavailable, using synchronous texture residency");
            })
            .ok()
    });
    if paging.is_some() {
        D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT
    } else {
        D3D12_HEAP_FLAG_NONE
    }
}

/// Hands `resource`, created not resident ([`texture_heap_flag`]), to the
/// paging queue. `false` where that was refused: the caller lets it go and
/// creates it resident, as before.
pub(crate) fn enqueue(device: &ID3D12Device, resource: &ID3D12Resource) -> bool {
    let Ok(pageable) = resource.cast::<ID3D12Pageable>() else {
        return false;
    };
    let Some(Some(paging_device)) = DEVICE.get() else {
        return false;
    };
    // Creation and enqueue can enter the driver. Keep them out of the lock
    // used by queue submission. The caller has yet to publish the texture.
    let free = paging().free.pop();
    let mut f = match free {
        Some(f) => f,
        // SAFETY: a plain creation.
        None => match unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) } {
            Ok(fence) => PagingFence { fence, value: 0 },
            Err(_) => {
                ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
                return false;
            }
        },
    };
    let value = f.value + 1;
    // SAFETY: a live pageable of the device and a fence of ours, used by
    // this enqueue alone; the paging queue signals `value` once it is resident.
    let asked = unsafe { paging_device.EnqueueMakeResident(D3D12_RESIDENCY_FLAG_NONE, &[Some(pageable)], &f.fence, value) };
    let mut p = paging();
    if let Err(e) = asked {
        p.free.push(f);
        ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!(error = %e, "residency: EnqueueMakeResident refused; that texture made resident at its creation (said once)");
        }
        return false;
    }
    f.value = value;
    p.pending.push(Pending {
        resource: resource.clone(),
        fence: f.fence,
        value,
        waited: Vec::new(),
    });
    PENDING.store(p.pending.len() as u64, Ordering::Release);
    ASYNC_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    true
}

/// Takes the entries whose fence came out of the table, their fences back
/// for the next enqueues.
fn prune(p: &mut Paging, retired: &mut Vec<ID3D12Resource>) {
    let mut i = 0;
    while i < p.pending.len() {
        // SAFETY: a plain query (`u64::MAX` once the device is removed).
        if unsafe { p.pending[i].fence.GetCompletedValue() } >= p.pending[i].value {
            let done = p.pending.swap_remove(i);
            retired.push(done.resource);
            p.free.push(PagingFence {
                fence: done.fence,
                value: done.value,
            });
        } else {
            i += 1;
        }
    }
    PENDING.store(p.pending.len() as u64, Ordering::Release);
}

/// Submit a host command list batch behind pending texture paging work.
///
/// # Safety
/// The lists must be closed, valid for this queue, and their resources
/// kept alive until the GPU completes the batch.
pub(crate) unsafe fn execute(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    gate(queue);
    // SAFETY: the caller meets ExecuteCommandLists' requirements.
    unsafe { queue.ExecuteCommandLists(lists) };
}

fn gate(queue: &ID3D12CommandQueue) {
    if PENDING.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut retired = Vec::new(); // Release COM references outside the paging lock.
    let key = queue.as_raw() as usize;
    let mut p = paging();
    prune(&mut p, &mut retired);
    let mut fallback = Vec::new();
    for e in &mut p.pending {
        if e.waited.contains(&key) {
            continue;
        }
        // SAFETY: our queue and a fence of ours.
        match unsafe { queue.Wait(&e.fence, e.value) } {
            Ok(()) => {
                e.waited.push(key);
                ASYNC_COUNTS[3].fetch_add(1, Ordering::Relaxed);
            }
            Err(err) => {
                // Never submit a reference to memory that is still being paged in.
                fallback.push((e.fence.clone(), e.value));
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %err, "residency: a queue could not be told to wait for a texture's residency (said once)");
                }
            }
        }
    }
    drop(p);
    for (fence, value) in fallback {
        wait_for(&fence, value);
    }
}

/// Before a view of `resource` is written where a list already sent may
/// read it: waits (on this thread) until the resource is resident, if its
/// residency is still pending.
pub(crate) fn settle(resource: &ID3D12Resource) {
    if PENDING.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut retired = Vec::new();
    let key = resource.as_raw() as usize;
    let wait = {
        let mut p = paging();
        prune(&mut p, &mut retired);
        p.pending
            .iter()
            .find(|e| e.resource.as_raw() as usize == key)
            .map(|e| (e.fence.clone(), e.value))
    };
    if let Some((fence, value)) = wait {
        ASYNC_COUNTS[2].fetch_add(1, Ordering::Relaxed);
        let _zone = larp_tracy::zone!("residency: a view waits for its texture");
        wait_for(&fence, value);
    }
}

fn wait_for(fence: &ID3D12Fence, value: u64) {
    // SAFETY: a null event waits synchronously. On failure, poll until
    // completion or device removal (GetCompletedValue returns u64::MAX).
    unsafe {
        if fence
            .SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default())
            .is_err()
        {
            while fence.GetCompletedValue() < value {
                std::thread::yield_now();
            }
        }
    }
}

/// For the line of `crate::made`: textures made resident asynchronously,
/// enqueues refused, views that waited, queue waits.
pub(crate) fn async_counts() -> [u64; 4] {
    ASYNC_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed))
}

// Opt-in NVIDIA VRAM residency priorities (`LARP_NV_RESIDENCY_PRIORITY=1`),
// adapted from VIctory Bogdy V2.5/V2.7 (`crates/bogdy-gpu/src/residency.rs`, GPL-3.0).
//
// Under memory pressure on a 6–12 GB NVIDIA card, WDDM ranks all committed
// textures equally and may evict active render targets or depth buffers over
// PCIe before cold streamed textures. Assigning HIGH to render targets/depth
// and Elevated to UAV textures keeps hot frame targets resident first with
// zero quality impact and zero overhead when within budget.

/// Opt-in environment variable for NVIDIA texture residency priorities.
pub(crate) const NV_PRIORITY_SWITCH: &str = "LARP_NV_RESIDENCY_PRIORITY";

/// Residency tier for a committed card texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tier {
    Critical,
    Elevated,
}

impl Tier {
    /// `HIGH` for render targets/depth, midpoint between `NORMAL` and `HIGH` for UAVs.
    pub(crate) const fn raw(self) -> D3D12_RESIDENCY_PRIORITY {
        match self {
            Tier::Critical => D3D12_RESIDENCY_PRIORITY_HIGH,
            Tier::Elevated => D3D12_RESIDENCY_PRIORITY(0x9000_0000_u32 as i32),
        }
    }
}

/// Maps `D3D12_RESOURCE_FLAGS` to a residency tier (`None` leaves read-only streamed
/// textures at the default `NORMAL` priority so WDDM trims them first).
pub(crate) const fn tier_for_flags(flags: u32) -> Option<Tier> {
    const ALLOW_RENDER_TARGET: u32 = 1;
    const ALLOW_DEPTH_STENCIL: u32 = 2;
    const ALLOW_UNORDERED_ACCESS: u32 = 4;
    if flags & (ALLOW_RENDER_TARGET | ALLOW_DEPTH_STENCIL) != 0 {
        Some(Tier::Critical)
    } else if flags & ALLOW_UNORDERED_ACCESS != 0 {
        Some(Tier::Elevated)
    } else {
        None
    }
}

fn nv_priority_asked(nvidia: bool, value: Option<&str>) -> bool {
    nvidia
        && value.is_some_and(|v| {
            let v = v.trim();
            v == "1"
                || ["on", "true", "yes"]
                    .iter()
                    .any(|w| v.eq_ignore_ascii_case(w))
        })
}

fn nv_priority_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let active = nv_priority_asked(
            larp_shader::emit::host_nvidia(),
            std::env::var(NV_PRIORITY_SWITCH).ok().as_deref(),
        );
        if active {
            tracing::info!(
                "residency: NVIDIA texture residency priorities active (LARP_NV_RESIDENCY_PRIORITY=1): RT/DS=HIGH, UAV=ELEVATED"
            );
        }
        active
    })
}

static PRIORITIZED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Assigns a residency priority to committed card `texture` based on its
/// `D3D12_RESOURCE_FLAGS`, when `LARP_NV_RESIDENCY_PRIORITY=1` is active on NVIDIA.
pub(crate) fn prioritize_texture(device: &ID3D12Device, texture: &ID3D12Resource, flags: u32) {
    let Some(tier) = tier_for_flags(flags) else { return };
    if !nv_priority_on() {
        return;
    }
    let (Ok(device1), Ok(pageable)) = (device.cast::<ID3D12Device1>(), texture.cast::<ID3D12Pageable>()) else {
        return;
    };
    let objects = [Some(pageable)];
    let priorities = [tier.raw()];
    // SAFETY: one live pageable and one priority, in arrays of one.
    match unsafe { device1.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) } {
        Ok(()) => {
            PRIORITIZED[0].fetch_add(1, Ordering::Relaxed);
        }
        Err(e) => {
            PRIORITIZED[1].fetch_add(1, Ordering::Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::info!(error = %e, "residency: SetResidencyPriority refused for a texture (said once)");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_and_depth_come_first_shader_written_second_and_streamed_stay_default() {
        assert_eq!(tier_for_flags(0), None);
        assert_eq!(tier_for_flags(1), Some(Tier::Critical));
        assert_eq!(tier_for_flags(2), Some(Tier::Critical));
        assert_eq!(tier_for_flags(1 | 4), Some(Tier::Critical));
        assert_eq!(tier_for_flags(2 | 4), Some(Tier::Critical));
        assert_eq!(tier_for_flags(4), Some(Tier::Elevated));
        assert_eq!(tier_for_flags(8), None);
    }

    #[test]
    fn the_tiers_lie_between_default_and_high() {
        let normal = D3D12_RESIDENCY_PRIORITY_NORMAL.0 as u32;
        let (elevated, critical) = (Tier::Elevated.raw().0 as u32, Tier::Critical.raw().0 as u32);
        assert!(normal < elevated && elevated < critical);
        assert_eq!(critical, D3D12_RESIDENCY_PRIORITY_HIGH.0 as u32);
        assert!(critical < D3D12_RESIDENCY_PRIORITY_MAXIMUM.0 as u32);
    }

    #[test]
    fn nv_priority_gates_strictly_to_nvidia_opt_in() {
        assert!(!nv_priority_asked(false, Some("1")));
        assert!(!nv_priority_asked(true, None));
        assert!(!nv_priority_asked(true, Some("0")));
        assert!(nv_priority_asked(true, Some("1")));
        assert!(nv_priority_asked(true, Some("on")));
    }
}
