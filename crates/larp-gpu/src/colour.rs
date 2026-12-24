//! Natural-light scene colour filter, ported from PengVIn
//! (`crates/pengvin-vk/src/vk/compose/grade.rs` and `plane.frag`, GPL-3.0).
//!
//! Removes the title's warm yellow-green tint and lifts washed-out/pastel
//! colours on the 3D world plane strictly *before* the HUD/UI plane is
//! composited over it (`crate::planes`).
//!
//! Per pixel, in linear light:
//! 1. Luminance-preserving white balance (`WARMTH`, `TINT`) that smoothly fades
//!    out toward bright highlights (`FADE_FROM`..`1.0`) so skies and sun stay
//!    pure white.
//! 2. Saturation + vibrance (muted colours lifted more than vivid ones).
//! 3. sRGB contrast S-curve that keeps black (`0`), middle grey (`0.5`), and
//!    white (`1`) anchored in place.
//!
//! Enabled by default (`LARP_COLOUR_FILTER=0|off|false|no` disables it with
//! zero shader recompilation). Optional overrides can be placed in
//! `colour.toml` beside `vodka.exe` using `key = value` lines.

use std::sync::OnceLock;

/// Environment switch (`0`/`off`/`false`/`no` disables the colour filter).
pub(crate) const SWITCH: &str = "LARP_COLOUR_FILTER";

/// Rec. 709 luminance weights.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
/// Stops a channel moves per unit of `temperature` (red, green, blue).
const WARMTH: [f32; 3] = [-0.396, 0.0, 0.465];
/// Stops green moves per unit of `tint`.
const TINT: f32 = -0.4;
/// Encoded luminance where the white balance starts to fade, and over how much.
#[cfg(test)]
const FADE_FROM: f32 = 0.6;
#[cfg(test)]
const FADE_OVER: f32 = 0.4;
#[cfg(test)]
const FADE_GAMMA: f32 = 1.0 / 2.2;
/// Keeps the saturation measure finite for black.
#[cfg(test)]
const TINY: f32 = 1.0e-6;

/// Settings accepted from `colour.toml` or defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Asked {
    pub(crate) enabled: bool,
    pub(crate) temperature: f32,
    pub(crate) tint: f32,
    pub(crate) saturation: f32,
    pub(crate) vibrance: f32,
    pub(crate) contrast: f32,
    pub(crate) highlights: f32,
}

impl Asked {
    /// PengVIn's defaults, measured from gameplay asphalt, road paint, and sky.
    pub(crate) const DEFAULT: Self = Self {
        enabled: true,
        temperature: 1.0,
        tint: 0.0,
        saturation: 1.0,
        vibrance: 0.35,
        contrast: 1.12,
        highlights: 0.7,
    };

    const KEYS: [(&'static str, f32, f32); 6] = [
        ("temperature", -2.0, 2.0),
        ("tint", -1.0, 1.0),
        ("saturation", 0.0, 2.0),
        ("vibrance", -1.0, 1.0),
        ("contrast", 0.5, 1.5),
        ("highlights", 0.0, 1.0),
    ];

    fn slot(&mut self, key: &str) -> Option<&mut f32> {
        Some(match key {
            "temperature" => &mut self.temperature,
            "tint" => &mut self.tint,
            "saturation" => &mut self.saturation,
            "vibrance" => &mut self.vibrance,
            "contrast" => &mut self.contrast,
            "highlights" => &mut self.highlights,
            _ => return None,
        })
    }

    /// Parses `colour.toml` lines over [`Self::DEFAULT`].
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let mut asked = Self::DEFAULT;
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| format!("line {}: `{line}` is not `key = value`", n + 1))?;
            let key = key.trim();
            let raw = value.trim();
            if key == "enabled" {
                asked.enabled = match raw.to_ascii_lowercase().as_str() {
                    "1" | "true" | "on" | "yes" => true,
                    "0" | "false" | "off" | "no" => false,
                    _ => return Err(format!("line {}: `{raw}` is not a boolean", n + 1)),
                };
                continue;
            }
            let value: f32 = raw
                .parse()
                .map_err(|_| format!("line {}: `{raw}` is not a number", n + 1))?;
            let (_, low, high) = Self::KEYS
                .iter()
                .find(|(name, ..)| *name == key)
                .ok_or_else(|| format!("line {}: unknown key `{key}`", n + 1))?;
            if !(*low..=*high).contains(&value) {
                return Err(format!("line {}: {key} = {value} is outside {low} to {high}", n + 1));
            }
            *asked.slot(key).expect("every key in KEYS has a slot") = value;
        }
        Ok(asked)
    }
}

/// Resolved colour grading constants ready for `planes.rs` root constants.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Grade {
    pub(crate) gains: [f32; 3],
    pub(crate) highlights: f32,
    pub(crate) saturation: f32,
    pub(crate) vibrance: f32,
    pub(crate) contrast: f32,
}

impl Grade {
    /// Returns `None` when the filter is disabled or mathematically neutral.
    pub(crate) fn new(asked: Asked) -> Option<Self> {
        if !asked.enabled {
            return None;
        }
        let stops = [0, 1, 2].map(|k| {
            asked.temperature * WARMTH[k] + if k == 1 { asked.tint * TINT } else { 0.0 }
        });
        let raw = stops.map(f32::exp2);
        let luma: f32 = (0..3).map(|k| raw[k] * LUMA[k]).sum();
        let gains = raw.map(|g| g / luma);
        let neutral = gains.iter().all(|g| (g - 1.0).abs() < 1.0e-6)
            && asked.saturation == 1.0
            && asked.vibrance == 0.0
            && asked.contrast == 1.0;
        (!neutral).then_some(Self {
            gains,
            highlights: asked.highlights,
            saturation: asked.saturation,
            vibrance: asked.vibrance,
            contrast: asked.contrast,
        })
    }

    /// 7 dwords packed into `planes.rs` root constants (`r, g, b, highlights, saturation, vibrance, contrast`).
    pub(crate) fn constants(self) -> [u32; 7] {
        let [r, g, b] = self.gains;
        [r, g, b, self.highlights, self.saturation, self.vibrance, self.contrast].map(f32::to_bits)
    }

    #[cfg(test)]
    fn apply(&self, encoded: [f32; 3]) -> [f32; 3] {
        let linear = encoded.map(decode_srgb);
        let luma = |c: [f32; 3]| (0..3).map(|k| c[k] * LUMA[k]).sum::<f32>();
        let l = luma(linear).max(0.0);
        let fade = ((l.powf(FADE_GAMMA) - FADE_FROM) / FADE_OVER).clamp(0.0, 1.0);
        let kept = 1.0 - self.highlights * fade;
        let wb = [0, 1, 2].map(|k| linear[k] * (1.0 + (self.gains[k] - 1.0) * kept));
        let l2 = luma(wb);
        let (max, min) = (wb[0].max(wb[1]).max(wb[2]), wb[0].min(wb[1]).min(wb[2]));
        let s = (max - min) / max.max(TINY);
        let factor = self.saturation * (1.0 + self.vibrance * (1.0 - s));
        let sat = wb.map(|v| (l2 + (v - l2) * factor).clamp(0.0, 1.0));
        sat.map(|v| {
            let e = encode_srgb(v).clamp(0.0, 1.0);
            let a = e.powf(self.contrast);
            let b = (1.0 - e).powf(self.contrast);
            a / (a + b)
        })
    }
}

#[cfg(test)]
fn encode_srgb(v: f32) -> f32 {
    if v > 0.003_130_8 {
        v.powf(1.0 / 2.4) * 1.055 - 0.055
    } else {
        v * 12.92
    }
}

#[cfg(test)]
fn decode_srgb(v: f32) -> f32 {
    if v > 0.040_45 {
        ((v + 0.055) / 1.055).powf(2.4)
    } else {
        v / 12.92
    }
}

fn env_override(value: Option<&str>) -> Option<bool> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    if matches!(raw.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        Some(false)
    } else if matches!(raw.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes") {
        Some(true)
    } else {
        None
    }
}

fn config_path() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok()?.parent().map(|dir| dir.join("colour.toml"))
}

/// Active colour filter grade for this run, resolved once from `LARP_COLOUR_FILTER`
/// and optional `colour.toml` beside the executable.
pub(crate) fn grade() -> Option<Grade> {
    static GRADE: OnceLock<Option<Grade>> = OnceLock::new();
    *GRADE.get_or_init(|| {
        if cfg!(test) {
            return Grade::new(Asked::DEFAULT);
        }
        let mut asked = Asked::DEFAULT;
        let mut from_file = false;
        if let Some(path) = config_path()
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            match Asked::parse(&text) {
                Ok(parsed) => {
                    asked = parsed;
                    from_file = true;
                }
                Err(reason) => {
                    tracing::warn!(
                        path = %path.display(),
                        reason,
                        "colour filter: colour.toml refused; using defaults"
                    );
                }
            }
        }
        if let Some(flag) = env_override(std::env::var(SWITCH).ok().as_deref()) {
            asked.enabled = flag;
        }
        let resolved = Grade::new(asked);
        if let Some(g) = resolved {
            tracing::info!(
                from_file,
                temperature = asked.temperature,
                tint = asked.tint,
                saturation = asked.saturation,
                vibrance = asked.vibrance,
                contrast = asked.contrast,
                highlights = asked.highlights,
                gains = ?g.gains,
                "colour filter: active on world plane (PengVIn grade; LARP_COLOUR_FILTER=0 to disable)"
            );
        } else {
            tracing::info!("colour filter: disabled");
        }
        resolved
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_grade_preserves_luma_and_endpoints() {
        let g = Grade::new(Asked::DEFAULT).expect("default grade should be active");
        let luma = g.gains[0] * LUMA[0] + g.gains[1] * LUMA[1] + g.gains[2] * LUMA[2];
        assert!((luma - 1.0).abs() < 1e-5, "white-balance gains must preserve luma: {luma}");
        assert!(g.gains[2] > 1.0 && g.gains[0] < 1.0, "positive temperature cools warm tint");
        assert_eq!(g.apply([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
        // With default highlights=0.7, 30% of the cool WB still applies at white (red ~0.973).
        let white_default = g.apply([1.0, 1.0, 1.0]);
        assert!(white_default[0] > 0.95 && (white_default[1] - 1.0).abs() < 1e-5 && (white_default[2] - 1.0).abs() < 1e-5);
        // With highlights=1.0, white stays exact [1, 1, 1].
        let g_full_hl = Grade::new(Asked { highlights: 1.0, ..Asked::DEFAULT }).unwrap();
        let white_exact = g_full_hl.apply([1.0, 1.0, 1.0]);
        for c in white_exact {
            assert!((c - 1.0).abs() < 1e-5, "highlights=1.0 must pin white to 1.0: {white_exact:?}");
        }
    }

    #[test]
    fn neutral_or_disabled_returns_none() {
        let neutral = Asked {
            enabled: true,
            temperature: 0.0,
            tint: 0.0,
            saturation: 1.0,
            vibrance: 0.0,
            contrast: 1.0,
            highlights: 0.7,
        };
        assert!(Grade::new(neutral).is_none());
        let off = Asked { enabled: false, ..Asked::DEFAULT };
        assert!(Grade::new(off).is_none());
    }

    #[test]
    fn parse_valid_and_rejects_out_of_range() {
        let parsed = Asked::parse("# comment\ntemperature = 0.8\nvibrance = 0.5\nenabled = false\n").unwrap();
        assert!(!parsed.enabled);
        assert_eq!(parsed.temperature, 0.8);
        assert_eq!(parsed.vibrance, 0.5);
        assert_eq!(parsed.contrast, Asked::DEFAULT.contrast);
        assert!(Asked::parse("contrast = 2.0").is_err());
        assert!(Asked::parse("unknown = 1.0").is_err());
        assert!(Asked::parse("enabled = maybe").is_err());
    }

    #[test]
    fn env_override_parses_bool_words() {
        assert_eq!(env_override(None), None);
        assert_eq!(env_override(Some("0")), Some(false));
        assert_eq!(env_override(Some("off")), Some(false));
        assert_eq!(env_override(Some("FALSE")), Some(false));
        assert_eq!(env_override(Some("1")), Some(true));
        assert_eq!(env_override(Some("on")), Some(true));
        assert_eq!(env_override(Some("garbage")), None);
    }
}
