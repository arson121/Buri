//! Opt-in NVIDIA lean PSO preload mode (`LARP_NV_PSO_LEAN=1`).
//!
//! Adapted from VIctory Bogdy V2.6/V2.7 (`nvlean.rs`, GPL-3.0): caps the
//! number of graphics PSOs retained by startup preloading (default 6,000,
//! configurable via `LARP_NV_PSO_LEAN_MAX`, floor 2,000) and defaults
//! `LARP_PRELOAD_NO_DEPTH` to `drawn` when unset so tight-VRAM NVIDIA GPUs
//! (such as 6 GB GTX 16-series) can test reducing driver shader-heap VRAM
//! ("Other"). Any PSO later requested by a draw is still created on demand.

use std::sync::OnceLock;

/// Environment switch to enable lean PSO retention on NVIDIA GPUs.
pub(crate) const SWITCH: &str = "LARP_NV_PSO_LEAN";
/// Maximum number of preloaded graphics PSOs retained when lean mode is active.
pub(crate) const MAX_VAR: &str = "LARP_NV_PSO_LEAN_MAX";
pub(crate) const DEFAULT_MAX: u64 = 6_000;
pub(crate) const LEAST_MAX: u64 = 2_000;

fn opt_in(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        v == "1"
            || ["on", "true", "yes"]
                .iter()
                .any(|w| v.eq_ignore_ascii_case(w))
    })
}

pub(crate) fn effective(lean: bool, explicit: Option<String>, lean_value: &str) -> Option<String> {
    match explicit {
        Some(v) if !v.trim().is_empty() => Some(v),
        _ if lean => Some(lean_value.to_owned()),
        other => other,
    }
}

pub(crate) fn parse_max(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(DEFAULT_MAX, |n| n.max(LEAST_MAX))
}

pub(crate) fn preload_admits(lean: bool, kept_preloaded: u64, max: u64) -> bool {
    !lean || kept_preloaded < max
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = opt_in(std::env::var(SWITCH).ok().as_deref());
        let active = asked && crate::host::host().is_some_and(|h| !h.is_amd());
        if active {
            tracing::info!(
                max = max(),
                "pipelines: NVIDIA lean mode (LARP_NV_PSO_LEAN=1): preload drawn only, cap {} resident preloaded PSOs",
                max()
            );
        }
        active
    })
}

pub(crate) fn env(name: &str, lean_value: &str) -> Option<String> {
    let explicit = std::env::var(name).ok();
    if explicit.as_deref().is_some_and(|v| !v.trim().is_empty()) {
        return explicit;
    }
    effective(on(), explicit, lean_value)
}

pub(crate) fn max() -> u64 {
    static MAX: OnceLock<u64> = OnceLock::new();
    *MAX.get_or_init(|| parse_max(std::env::var(MAX_VAR).ok().as_deref()))
}

pub(crate) fn admits(kept_preloaded: u64) -> bool {
    preload_admits(on(), kept_preloaded, max())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_player_setting_wins_over_lean_mode() {
        assert_eq!(effective(true, Some("auto".into()), "drawn").as_deref(), Some("auto"));
        assert_eq!(effective(true, None, "drawn").as_deref(), Some("drawn"));
        assert_eq!(effective(false, None, "drawn"), None);
    }

    #[test]
    fn max_parses_with_floor_and_admits_enforces_cap() {
        assert_eq!(parse_max(None), DEFAULT_MAX);
        assert_eq!(parse_max(Some("500")), LEAST_MAX);
        assert_eq!(parse_max(Some("4500")), 4500);
        assert_eq!(parse_max(Some("bad")), DEFAULT_MAX);
        assert!(preload_admits(false, 99_999, 6_000));
        assert!(preload_admits(true, 5_999, 6_000));
        assert!(!preload_admits(true, 6_000, 6_000));
    }
}
