# Why the title does not fit a 6 GB card (GTX 1660 SUPER)

Measured on a native Windows GTX 1660 SUPER (6 GB, `vram_mib=5966`, no
inline ray tracing), Series S profile, FSR Quality at 1280x720 internal
upscaled to 1920x1080, FSR frame generation, Reflex on.

This document records the measurements so the same investigation is not
repeated. It does not describe a bug in the layer: it describes a budget
the title exceeds.

## Summary

The title's working set is about **7.0-7.6 GB**. The card has **5.9 GB**
of its own memory, and Windows hands the process a DXGI budget of about
**4.95-5.15 GB**. Roughly **1.4-1.8 GB** therefore lives in system memory
and is read over PCIe, which is what shows up as stutter and a collapsing
frame rate after 15-30 minutes.

No quality-neutral change closes a gap that size. The layer already applies
every structural saving available; what remains is the title's own
geometry, textures, render targets and required copies.

## The budget

| figure | value |
|---|---:|
| dedicated memory reported by the adapter | 5966 MiB |
| DXGI budget (`budget_mb`) | 4990-5198 MB, drifts down during a run |
| layer target (`target_mb`) = budget - budget/12 | 4539-4668 MB |
| observed `card_mb` | 4773-5861 MB |
| observed `shared_mb` (system memory) | 1335-1816 MB |

`min_headroom_mb` was negative on every sample of both sessions
(-63 to -1101 MB), so the layer ran past its target the whole time.

## Measured breakdown

Last summary of a 25-minute run (`card memory summary`):

| pool | MB | class | contents |
|---|---:|---|---|
| Geometry | 908 | title demand | the title's vertex/index buffers |
| Streamed | 891 (peak 1306) | title demand | streamed textures |
| Copies | 816 | placeable | cached host copies of GPU-written buffers |
| Textures | 755 | required | the title's own textures |
| AliasPool | 506 | required | aliased render targets and depth |
| FedHeap | 174 | required | write-combined shadow heap |
| Bind | 108 | placeable | descriptor tables and scratch |
| placed render targets | ~491 | required | 123 RTs in their own heaps |
| unnamed driver/runtime | ~700-850 | - | 6119 PSOs, heaps, swapchain, FG history |

The first seven are the layer's own accounting. The last two come from DXGI
and cannot be attributed further without a debugger.

## What is already saved (do not redo)

- Alias pool: 642 title render targets, 2365 MB if each had its own memory,
  held in 506 MB by tiling and overlap.
- Render targets placed in heaps of their own instead of committed
  (`LARP_COMMITTED_RT_PLACED_TEST`): the NVIDIA driver takes about three
  times the requested size for a committed RT.
- 32 MiB card heaps on cards at or under 6 GiB (`TIGHT_CARD_HEAP`).
- 4 MiB owned-copy slabs with a 48 MiB dead-space cap on cards at or under
  6 GiB.
- Alias-pool heaps held at `D3D12_RESIDENCY_PRIORITY_HIGH` (the upstream
  "8 GB FPS collapse after 15-20 minutes" fix).
- Asynchronous residency, dead all-miss RT compute passes skipped, and the
  five upstream CPU/GPU PRs merged into this branch.

`streamBudget` is not a lever here: the streamed pool uses about 1300 MB of
its 3977 MB budget, so lowering the stream budget changes nothing.

## Tried: no-RT shadow defaults clamp (commit `64d0ec0`)

The layer used to force `directional_shadow_quality = high` on cards without
inline ray tracing even when the title itself chose medium. It now only
lowers a setting, never raises it above the title's value.

Measured outcome: **no VRAM change.** `AliasPool` 499 -> 506 MB, `Copies`
739 -> 840 MB across comparable runs. The setting does not drive those
pools. The change is kept because it is correct (it restores the title's own
choice), not for memory.

## Why the obvious remaining ideas do not work

- **Demote the `Copies` cache.** It is a cache, admitted at load up to
  `CARD_MOST = 1 GiB` and never demoted. Reclaiming it moves those buffers
  to system memory, which is where the stutter already comes from. It trades
  VRAM for more PCIe traffic, not for less demand.
- **Skip render targets used only by RT passes.** The no-RT replacement
  shaders read the GI, bent-normal and reflection targets, so most of the
  ~1000 MB of RT memory is live. Identifying the genuinely dead ones needs
  descriptor-table-to-texture resolution in the hottest path in the
  renderer; the yield is unknown and the risk of dropping a live target is
  real.
- **Smaller card heaps.** Tried and reverted earlier; it trades heap churn
  for VRAM.
- **PSO deduplication.** 6119 pipelines, but the materials are unique.
  Negligible yield.

## What actually moves the number

1. **Texture detail -1** (or -2, which upstream's PC Setup recommends for
   6 GB cards). This is the only lever that reliably frees 300-500 MB, from
   `Streamed`. Visible as softer far and mid textures.
2. **Global illumination medium -> low, pedestrian textures high -> medium,
   hair budget medium -> low.** 100-300 MB combined, each with a visible
   cost.
3. **Fewer pedestrians or vehicles** (65% -> 50%). Shrinks Geometry and the
   textures that go with it.
4. **System side, free:** with about 8.2 GB of RAM free and a 19.9 GB commit
   charge, Windows shrank the VRAM budget from 5.09 to 4.95 GB during a run.
   Closing background GPU/RAM users can recover part of that and reduce
   pagefile churn. No quality cost.

## Recommendation

On this hardware the title does not fit at full texture quality. Choose
between the visible trade in (1) and accepting the stutter; there is no
third option that preserves the image and the frame rate at once.