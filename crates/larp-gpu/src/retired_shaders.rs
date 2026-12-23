/// Replacements that shipped broken and are no longer shipped. A launcher
/// update only adds and overwrites files, so their `.dxil` can still be in
/// an installed folder; skipping them by name keeps the translation in use.
/// Take a name out of this list when a fixed replacement comes back.
const RETIRED: &[&str] = &[
    // Issue #16: vertex explosions on palms, plants and ground cover (v0.4.6–v0.4.8).
    "adc5c689b0552cc2.mesh",
    "89a622617919c92a.mesh",
    "a6a6702e5c2a8ba9.mesh",
    "b7a81f5b96f4ca93.mesh",
    // Orphaned foliage pixel replacements (paired with the retired foliage mesh shaders above).
    "64ea0f3428db6a24.pixel",
    "6539386abadf88c7.pixel",
    // Replaced pixel/mesh shaders without quad-sample-mask support or with NVIDIA mesh-pipeline
    // artifacts (43e24028 logs "quad mask variant: none" -> flickering black/stippled LOD patches
    // on poles/world props). Keep zero-GS tiled-lighting VS (1d7b3021/23f70fe3/25ebc920/72c739b6)
    // and DoF tile shaders (e732a8b4/456f02b5) active.
    "43e24028d4a1faef.pixel",
    "43fc2af1f70920f1.pixel",
    "2d0cace65bc05bb2.pixel",
    "f841ad74ec6e7367.mesh",
    "5bd95fdec765c0d6.mesh",
    // #663, #675: the 0.6.0 local light march leaves bright blocks in nightclub fog.
    "6697dff15287e544.compute",
];
