# Buri

**Buri** (by **[kindurik](https://github.com/kindurik)**) is a GPL-3.0-or-later Windows x64 fork of **VODKA** (`skuza`) and **larp**, purpose-built to make **NVIDIA GeForce GTX 16-series (Turing TU116, 6 GB VRAM)** and other **non-DXR / 6–8 GB GPUs** run smoothly with natural lighting, clean shadows, hardware VRS, and tight VRAM stability — while keeping full RTX and experimental AMD compatibility.

> **Disclaimer:** This repository and any release archive contain **no original game files, game code, game assets, saves, caches, or proprietary SDK binaries**. Supply your own legally owned copy of the Xbox Series title. Buri is an independent open-source compatibility layer with no affiliation to any game developer or publisher. Replacement HLSL shaders in `shaders/replace/` are hand-written or adapted from the layer's own translation output (see [shaders/replace/README.md](shaders/replace/README.md)).

---

## Why Buri?

Stock builds assume 8–12+ GB VRAM and hardware DXR 1.1 inline ray tracing. On a **GTX 1650 / 1660 / 1660 SUPER / 1660 Ti (6 GB, no DXR 1.1)**, that leads to:
- Flat, washed-out indoor and outdoor lighting without inline RT
- Boiling/speckled sun shadows and clipped daylight highlights
- Constant VRAM spilling (`5.5–5.9 GB` against Windows' `~4.8 GB` WDDM budget) causing severe stutters and blurry near textures
- Unused ray-tracing and Depth-of-Field passes burning `10+ ms/frame` on Turing shaders

**Buri** addresses each of these directly in the runtime and replacement shaders, paired with the modern **VODKA v0.9.1 Dawn launcher UI** (rebranded for Buri with safe `kindurik/Buri` update routing).

---

## Key Features & Optimizations

### Non-DXR / GTX 16-Series Lighting, Colour & Shadows
- **Natural-Light World Colour Filter (PengVIn):** Luminance-preserving linear white balance with highlight protection, vibrance, and subtle sRGB contrast S-curve running strictly on the 3D world plane before the HUD is composited (works in SDR & HDR10, ~0 ms GPU cost; disable with `LARP_COLOUR_FILTER=0` or customize via `colour.toml`).
- **Hybrid Indoor SSGI (`no_rt_ssr`):** 6-ray cosine-hemisphere screen-space bounce stored in a native `R32_UINT` packed diffuse GI UAV + `1×1` Room-Bounce temporal EMA over a `0.45 MB` L2-resident HDR capture. Dark unlit interiors stay dark; rooms with windows, doorways, and real lamps get natural bounced light instead of flat fake ambient fill.
- **Natural Daytime Contrast & Unclipped Highlights:** Removed the absolute `8.0` linear HDR highlight ceiling in the firefly suppressor (switching to relative-only spike clamping) so sunlit buildings, clouds, and sky retain crisp dynamic range instead of turning pastel/washed out, paired with balanced outdoor sky-map occlusion and specular reflections.
- **NVIDIA `16×16` Blocky Shadow Fix & Smooth PCSS Sun Shadows:** Ports upstream `larpcity/larp` PR `#4426` (`ROUNDED_POINT_SAMPLES` for `CS_MinMaxGenerateMipMaps`, `0x52a86f2c41d1882b`) so sun-shadow min/max mips no longer shift one texel off on NVIDIA, restores `NO_RT_DEFAULTS` for non-DXR GPUs, and pairs with smooth 12-tap hardware-PCF PCSS shadows (`191ecaed`) with `48 m` contact-shadow range.
- **Glossy Reflections & Dead-RT Skipping:** Polished 360° outdoor specular reflections (deeper ground tint, cleaner horizon glow, sharper glossy gain & sun glint), Lagarde specular occlusion, and automatic skipping of dead all-miss RT passes (`CS_IrradianceCache`, etc.) on non-inline-RT GPUs.

### 6 GB VRAM Architecture & Sharp Near Textures
- **4 MiB Geometry Tile Heaps (`<= 6 GiB`):** Shrinks `Kind::CardGeometryTiles` heap blocks from `16 MiB` to `4 MiB` on 6 GB GPUs, eliminating internal heap fragmentation.
- **Over-Budget `texheap` Compaction & Sparse Thinning Fix:** Fixes the over-budget compaction deadzone (`80 MiB` threshold when over budget) and tightens `SPARSE_MILLI_AT_BUDGET`, bringing live GTX 1660 SUPER VRAM from `5.5–5.7 GB` down to **`4.7–4.8 GB`** right at Windows' WDDM budget.
- **Hero-Zone Close-Range Texture Protection:** Protects immediate-foreground (`band == 3`, `x < t0 * 0.55`) player, active vehicle, and close-up textures at full resolution (`drop = 0`) whenever `drop >= 1` (covering `Half`, `Quarter`, and emergency level-4 pressure spikes).
- **Small-Card Memory Pipeline:** Non-ReBAR `DEFAULT` smallslab sub-allocator, kept-mip SLRU/2Q protection, inline graphics-queue buffer uploads on `<= 6 GiB` GPUs (avoiding WDDM copy-queue fence stalls), low-RAM near-texture protection, and arena recovery.

### Performance & Frame Pacing
- **Real Hardware Variable Rate Shading (`RSSetShadingRate`):** Wires Xbox VRS command translation to native D3D12 Tier 2 VRS (`GTX 16-series` Turing TU116, RTX, RDNA2+), with automatic `1×1` reset before internal depth-plane passes.
- **Dead DoF Pass Skipping (`depth_of_field = off`):** Skips `PS_DownsampleColorAndCoC` (`f987c56098b9faff`, ~5.1 ms/f), DoF prefilter/blur (`44fdeb707f882b7d`, ~5.0–5.9 ms/f), and bokeh gather (`03c01507`) when Depth of Field is turned off.
- **High-Throughput CPU & GPU Paths:** `16×` anisotropic filtering + 1-tap point fix, automatic `LARP_MIP_BIAS=auto-soft` texture sharpening under upscaling, AVX2+FMA DSP audio convolution, null-event CPU fence wait fix (`20 µs` spin), disjoint upload priority-queue bypass, empty command-list submit short-path, high-resolution (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) title `Sleep(1..=2)` pacing (audio-thread safe), idle scratch & command-allocator reclamation under memory pressure, async `XGameSave` FIFO worker for reads/quota/deletes, DirectStorage panic isolation, suspend-safe GPU wait / stuck `ResizeBuffers` recovery, PengVIn `xmem` 9-minute small-texture leak fix, double-precision near-detail frustum culling (`cull_area`), and in-place streaming bit/prefetch rewrites (`tupdate`).
These experimental settings are off by default. Restart the game after changing them. The sampler policy follows [Tequila v0.6.0](https://github.com/recompdev/tequila/tree/1ef00cb203e1b918b7c07902dafdaf17db357c89) (GPL-3.0-or-later). The memory and timing settings use Buri's own maintenance and presentation code.

- **Stable texture filtering** (`LARP_STABLE_TEXTURES=1`) avoids stacking negative sampler biases and suppresses automatic console sharpening with external upscalers. Explicit numeric mip bias takes precedence.
- **Adaptive VRAM cleanup** (`LARP_ADAPTIVE_VRAM=1`) starts releasing spare memory at 88% of the local budget and stops below 80%. It can increase allocation frequency.
- **Driver cache RAM trimming** selects Buri's existing `LARP_DRIVER_CACHE_TRIM=pressure` schedule on NVIDIA. Off preserves automatic behavior and any external override.
- **Precise FSR frame pacing** (`LARP_FSR_PRECISE_PACING=1`) splits the final two milliseconds of the frame generation wait into a sleep and up to 200 microseconds of busy waiting. This can increase CPU use.
- **Selective shader preload (NVIDIA)** is off by default. Under **Advanced > Performance**, enable it to preload only previously used fade variants. Base pipelines still preload as usual. New fades may briefly stutter. For direct launches, set `LARP_NV_EXACT_QUADS=1`. On-demand compilation and active prediction take precedence.
- **NVIDIA Lean PSO Preload (`LARP_NV_PSO_LEAN=1`):** Bounds non-AMD startup PSO preload (`LARP_NV_PSO_LEAN_MAX`, default `6000`) and defers `no-depth` PSO preloads to cut driver `"Other"` VRAM overhead (~300 MB saved on 6 GB NVIDIA GPUs), enabled by default in `Play-Buri.bat` alongside expanded `shader-profiles.txt`.

### Modern Launcher & Quality of Life
- **Modern Dawn Launcher UI (from VODKA v0.9.1):** Clean top-bar navigation, 4 themes (`VODKA/Ember`, `Vice`, `Ocean`, `Leonida`), VRAM fit bar, PC Setup diagnostics, save backup/import, and safe updates pointed at `kindurik/Buri`.
- **Translucent F9/F10 Overlay:** Live in-game performance overlay (`F9`) and mouse-navigable settings menu (`F10`).
- **Daylight Phone Emissive Curve & Auto Photo Export:** Legible in-game phone screen in bright sunlight without blowing out indoor TVs/ATMs (with daylight exposure fix by **[arson121](https://github.com/arson121)**, PR `#1`), plus automatic JPG export of in-game phone photos to `Pictures\VodkaPhotos`.
- **Mission-Safe Weather & Lighting Sync Fixes:** Guarded weather controller and 4-way lighting / aim-vignette fixes.

---

## Requirements

- **OS:** Windows 10 or 11 x64
- **CPU:** x86-64-v3 (AVX2)
- **GPU:** Direct3D 12 GPU with Shader Model 6.6, Resource Binding Tier 3, Enhanced Barriers, and 32-lane wave support:
  - **Primary target:** NVIDIA GeForce **GTX 16-series** (GTX 1650 / 1650 SUPER / 1660 / 1660 SUPER / 1660 Ti — Turing TU116/TU117, 4–6 GB VRAM, no DXR 1.1)
  - **Also supported:** NVIDIA GeForce RTX 20/30/40/50 series (with DXR + DLSS + MFG-Unlocker) and experimental AMD Radeon RDNA 2+ (with FSR)
- **Runtimes:** Microsoft Direct3D 12 Agility SDK (`1.620.2`), plus optional FSR / XeSS / DLSS / Streamline / SDL3 installed via the launcher's **Runtimes** tab or `scripts/get-runtimes.ps1`
- **Launcher:** Microsoft Edge WebView2 Runtime (already included on Windows 11 and updated Windows 10; CLI `vodka.exe` does not need WebView2)

---

## Recommended Settings for GTX 16-Series (6 GB VRAM)

| Setting | Recommended Value | Why |
| --- | --- | --- |
| **Console Profile** | `series-s` | Matches 6 GB VRAM & Turing shader throughput |
| **Upscaler** | `FSR` (Quality at 1080p, Performance at 1440p) | Best crispness/FPS ratio on non-Tensor GPUs |
| **Variable Rate Shading (`vrs_enabled`)** | `on` | Uses real Turing Tier 2 hardware `RSSetShadingRate` |
| **Depth of Field (`depth_of_field`)** | `off` | Unlocks ~10 ms/frame skip of dead DoF compute/pixel passes |
| **Texture Detail** | `Full` or `Half` (`1 level down`) | Near `band 3` textures stay sharp via `#2766` + Hero-Zone |
| **Ped / Ped Prop Textures** | `low` | Saves significant VRAM in dense streets without hurting player clarity |
| **Streaming Budget** | `1500 MB` (never below `1200 MB`) | Avoids world/road streaming stalls while staying within 6 GB VRAM |
| **Frame Generation** | Optional (`FSR` or `XeSS` 2×) | Works on GTX 16-series; leave off if VRAM is tight at 1440p |

> **Tip:** Do **not** set `LARP_NEAR_THIN_OVER_BUDGET=1` unless you specifically want near textures thinned under budget pressure. With Buri's 6 GB VRAM fixes, leaving it unset keeps near textures at full resolution while still thinning distant city bands automatically.

---

## Quick Start

### 1-Click Portable Setup (Recommended)
1. Download `vodka-win64.zip` (and `SHA256SUMS.txt`) from the **[Releases](https://github.com/kindurik/Buri/releases)** page and extract the entire ZIP into a writable folder outside your game directory.
2. Double-click **`Setup-Runtimes-Buri.bat`** to download SHA-256 verified runtimes automatically via PowerShell (bypasses Windows script execution policy):
   - Option **1**: **GTX 16-Series / Non-RTX Recommended** (`D3D12 + FSR + XeSS + SDL3`)
   - Option **2**: **NVIDIA RTX Full Pack** (`D3D12 + DLSS + Streamline + MFG-Unlocker + FSR + XeSS + SDL3`)
   - Option **5**: Direct command-line launch without WebView2
3. Double-click **`Play-Buri.bat`** — it loads Buri's validated `shader-profiles.txt`, clears stale overrides, and opens the Buri launcher (`vodka-launcher.exe`).
4. Pick your game folder, configure graphics options, and click **Play**. Press **F9** for the live telemetry overlay and **F10** for live in-game settings.

### Command Line (PowerShell)
```powershell
.\scripts\get-runtimes.ps1 -Components D3D12,FSR,SDL3
$env:LARP_FSR_PATH = Join-Path $PWD.Path 'fsr'
$env:LARP_RESOLUTION = '1920x1080'
$env:LARP_FRAME_RATE = '60'
.\vodka.exe run 'F:\Games\Xbox Series Title\game_scarlett_master.exe' --execute --console series-s
```

To pre-translate and warm the shader cache ahead of play:
```powershell
.\vodka.exe prepare-shaders 'F:\Games\Xbox Series Title' --pipelines
```

---

## Build From Source

### Prerequisites
- Rust toolchain (pinned in [rust-toolchain.toml](rust-toolchain.toml)) via `rustup`
- Visual Studio Build Tools (C++ x64 workload + Windows SDK)
- DirectX Shader Compiler (`dxc.exe` x64 — set `DXC` if not on `PATH`)
- Node.js 22/24 + `npm` / `pnpm` (for the Tauri launcher UI)

### Build Runtime & Shaders
```powershell
cargo build --release -p larp --bin vodka
```
Compiled replacement shaders (including `no-rt\*.dxil`) are staged under `target\shader-replace\` (copy `shader-replace\` beside `vodka.exe` when deploying).

### Build Launcher
```powershell
cd launcher
npm install
npm run build
cd src-tauri
cargo build --release
```
The compiled launcher binary is at `launcher\src-tauri\target\release\larp-launcher.exe` (rename to `vodka-launcher.exe` beside `vodka.exe`).

### Full Portable Release Package
```powershell
.\scripts\build-release.ps1 -SkipInstaller
```

---

## License & Credits

**Buri** is licensed under **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**. See [LICENSE](LICENSE). Every binary distribution must provide equivalent access to the exact corresponding source code (runtime, shader sources, build scripts, and launcher) under GPLv3 Section 6.

Buri stands on the shoulders of an incredible open-source community. Full credit to every upstream project and contributor whose work made Buri possible:

### Direct Upstream & Cherry-Picked Projects
- **VODKA** by **[skuza](https://git.vodka.build/skuza/vodka)** (`GPL-3.0-or-later`) — Direct fork base (`v0.7.6`), `v0.8.0`/`v0.9.0`/`v0.9.1` cherry-picked fixes (`16×` anisotropic filtering & 1-tap point fix `951d032`, translucent F9/F10 overlay & mouse menu, hairtables `#4932`, Reflex flip end, descriptor read yield, XMem reservation cleanup, frame batch pool `#4882`, low-RAM near-texture protection, arena recovery, shadow pruning, 16 ms idle SDL, lazy depth twins, pool/pieces VRAM improvements), and the **`v0.9.1` Dawn Tauri launcher UI**.
- **LarpCity (`larpcity/larp`)** (`GPL-3.0-or-later`) — Upstream compatibility layer and ported fixes including `#708` (pressure backoff expiry), `#989` (placed render targets), `#1025` (finals `Held` range/batch), `#2264` (AVX2+FMA DSP convolution), `#2811` (NVIDIA `USER_ZERO` fix), `#4426` (`aptenstudio` — NVIDIA sun-shadow min/max mip `ROUNDED_POINT_SAMPLES` fix for dark `16×16` squares), `#5691` (adaptive streaming pressure), and `#6865` / `#6885` / `#6889` / `#6911` (thinning recovery & streaming optimizations), plus dozens of earlier CPU/GPU/DXR/shader improvements.
- **larp-more-better (LMB)** (`GPL-3.0-or-later`) — Ported `v0.6.3` `weather.rs` (default-on weather controller with `weather_mutex` & scripted/mission guards), `#245` 4-way lighting Part C→A1 sync, and `#234`/`#242` aim-vignette fallback.
- **PascalVODKA** by **[CheatoOfficial](https://github.com/CheatoOfficial/pascalvodka)** (`GPL-3.0-or-later`) — Ported `v0.9.11` `Cache: NONE` performance wins and small-card memory/streaming improvements (`copyslab`, `card_pool`, `wide_small`, `viking_drop`, `poolfix`/`poolfull`).
- **Tequila** by **[recompdev](https://github.com/recompdev/tequila)** (`GPL-3.0-or-later`) — Commit `115680e` null-event CPU fence wait fix & `20 µs` `cardwait` spin, plus scheduling, pipeline retention, and long-frame diagnostics inherited via VODKA.
- **VIctory Bogdy** by **ByBogdy** (`rad:zAcnoYcDAjaT2pVwiEwrtdHZ2DRk`, `GPL-3.0-or-later`) — Cherry-picked V2.7.0 `Cache: NONE` runtime wins: idle list-scratch & command-allocator reclamation (`idlefree.rs`), high-resolution `Sleep(1..=2)` timer with audio-thread exclusion, empty command-list submission short-path, async `XGameSave` FIFO worker for `read_async`/`quota_async`/`delete_async`, DirectStorage worker `catch_unwind` recovery, suspend/resume `cardwait` stopwatch tolerance, stuck `ResizeBuffers` swapchain cap, opt-in NVIDIA lean PSO preload (`nvlean.rs` / `LARP_NV_PSO_LEAN=1`), and opt-in NVIDIA committed texture residency priorities (`residency.rs` / `LARP_NV_RESIDENCY_PRIORITY=1`).
- **PengVIn** (`rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b`, `GPL-3.0-or-later`) — Ported `0.3.1`/`0.3.2` natural-light scene Colour Filter (`colour.rs` & `planes.rs`: luminance-preserving linear white balance with highlight fade, vibrance, and sRGB contrast S-curve applied strictly to the 3D world plane before HUD, tunable via `colour.toml` and `LARP_COLOUR_FILTER`), the `xmem.rs` 9-minute small-texture `2 MiB` page leak fix (`small_texture_commit`), the double-precision near-detail frustum fix (`cull_area.rs`), and the in-place `vic_MarkStreamingBitRaw` test-before-lock & pre-render bucket prefetch rewrites (`tupdate.rs`).

### Foundational Projects & Upstream Contributors (via VODKA / larp)
- **VIctory** by Marvisak and contributors — Original Xbox Series compatibility layer.
- **XCL** by ivall and contributors — Title behavior reference.
- **Darner** by TrustNo1 and contributors (with VIda & ZiZc3's VI-Patch) — Mouse/keyboard bindings, 1:1 mouse look, map/menu hooks, and post-processing toggles (`depth_of_field`, `vignette`, `aim_vignette`, `dark_edges`).
- **OceanDrive** by SpaYco and contributors (`GPL-3.0`) — Async PSO compilation, slow PSO stall diagnostics, Series S native TAAU fallback, and NVIDIA shader-heap profile setup.
- **GIMZZY** (`GimzzyLarpSrcV3.0.0`, `GPL-3.0-or-later`) — Audio crackling fix suite (MMCSS `"Pro Audio"`, MXCSR FTZ+DAZ, XMA/Opus pooling), NVIDIA DXCache working-set trimmer, `sweepfree`, `cardwait`, `sendprep`, `placeline`, `cullfirst`, and `larp-shader` passes.
- **Community Enhanced larp** (`gamingwithhomie/larp`) — Save recovery, indirect-record validation, BC7 dictionary decoding, GPU buffer sync/readback, and screen-effect wiring.
- **VI-Ultrawide** by outcome — Ultrawide and arbitrary-resolution HUD scaling (`crates/larp-ultrawide`).
- **Universal MFG-Unlocker** by [dashdogy](https://github.com/dashdogy/MFG-Unlocker) — Optional runtime download for RTX 20/30/40 native DLSS Frame Generation.
- **DropItLikeItsHot** (`RicerBoy`), **MiniXS** (`Androtim`), **Boxon** (`CaullenOmdahl`), **Whiskey** (`nerofrizzy`), and individual VODKA/LarpCity contributors (`oVolkra`, `wh0am-i`, `borxR`, `YCX81`, `CreativeNa`, `VGLALALA`, `geektechniquestudios`, `rinsrevenge`).
