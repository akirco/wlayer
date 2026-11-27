//! Configuration file parsing and validation.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::Deserialize;

/// Line height relative to font size
pub const LINE_RATIO: f32 = 1.35;
/// Vertical padding relative to font size
pub const PAD_Y_RATIO: f32 = 0.73;
/// Horizontal padding (logical pixels)
pub const PAD_X: f32 = 64.0;

#[derive(Deserialize)]
#[serde(default)]
pub struct Config {
    pub font_family: String,
    pub font_size: f32,
    pub font_color: String,
    pub bar_color: String,
    pub opacity: f32,
    pub blur: bool,
    /// auto = fit text; "50%" = percentage of screen width; number = logical pixels
    pub width: Dim,
    /// auto = fit text lines; "20%" = percentage of screen height; number = logical pixels
    pub height: Dim,
    /// How long each subtitle stays visible when not in hold mode (ms)
    pub duration: u64,
    /// Fade duration in ms; 0 = disabled
    pub fade_ms: u64,
    /// Background effect: none / paper / glass
    pub effect: Effect,
    /// Effect strength (1.0 = default, 0 = off, higher = stronger)
    pub effect_strength: f32,
    pub position: Position,
    /// Distance from the top/bottom screen edge
    pub margin: i32,
    /// Distance from the left/right screen edge
    pub margin_x: i32,
    /// Corner radius (logical pixels)
    pub radius: u32,
    /// Maximum height when height = "auto"; auto/0 = no extra limit
    pub max_height: Dim,
    /// Draw a scrollbar when content exceeds the height
    pub scrollbar: bool,
    /// Start in typewriter mode
    pub typewriter: bool,
    /// Typewriter delay per character (ms; 0 = show all immediately)
    pub type_speed: u64,
    /// --hold overrides this; it can also be set in the config file
    pub hold: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_family: String::new(), // empty = default sans-serif
            font_size: 34.0,
            font_color: "#FFFFFF".into(),
            bar_color: "#000000".into(),
            opacity: 0.7,
            blur: true,
            width: Dim::Auto,
            height: Dim::Auto,
            duration: 3000,
            fade_ms: 150,
            effect: Effect::None,
            effect_strength: 1.0,
            position: Position::Bottom,
            margin: 40,
            margin_x: 0,
            radius: 16,
            max_height: Dim::Percent(80.0),
            scrollbar: true,
            typewriter: false,
            type_speed: 40,
            hold: false,
        }
    }
}

#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Position {
    Top,
    #[default]
    Bottom,
}

/// Background effects (CPU-rendered).
#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    /// Solid background
    #[default]
    None,
    /// Paper: fine grain + fibers + a slight warm tint
    Paper,
    /// Glass: top highlight + soft sheen band + bright rim + dark bottom edge
    Glass,
}

/// Size setting: auto / percentage (of screen) / logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dim {
    Auto,
    Px(u32),
    Percent(f32),
}

impl<'de> Deserialize<'de> for Dim {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Int(u32),
            Str(String),
        }

        match Raw::deserialize(d)? {
            Raw::Int(0) => Ok(Dim::Auto),
            Raw::Int(n) => Ok(Dim::Px(n)),
            Raw::Str(s) => {
                let s = s.trim();
                if s.eq_ignore_ascii_case("auto") {
                    Ok(Dim::Auto)
                } else if let Some(p) = s.strip_suffix('%') {
                    let v: f32 = p.trim().parse().map_err(D::Error::custom)?;
                    if !(0.0..=100.0).contains(&v) {
                        return Err(D::Error::custom("百分比需在 0~100 之间"));
                    }
                    Ok(Dim::Percent(v))
                } else if let Ok(n) = s.parse::<u32>() {
                    Ok(if n == 0 { Dim::Auto } else { Dim::Px(n) })
                } else {
                    Err(D::Error::custom(format!(
                        "无法解析尺寸 {s:?}（可用 auto / 50% / 800）"
                    )))
                }
            }
        }
    }
}

impl Config {
    /// Load the config file, falling back to defaults when the default path is absent.
    ///
    /// # Errors
    ///
    /// Returns an error if a config file was found but could not be read or parsed, or if
    /// `WLAYER_CONFIG` points to a file that does not exist.
    pub fn load() -> anyhow::Result<Self> {
        let Some(path) = config_path() else {
            return Ok(Self::default());
        };
        if !path.exists() {
            // An explicit WLAYER_CONFIG that points nowhere is almost certainly a typo.
            if std::env::var_os("WLAYER_CONFIG").is_some() {
                anyhow::bail!("配置文件 {} 不存在", path.display());
            }
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("读取配置 {}", path.display()))?;
        let mut cfg: Self =
            toml::from_str(&text).with_context(|| format!("解析配置 {}", path.display()))?;
        eprintln!("[overlay] 配置: {}", path.display());
        cfg.font_size = cfg.font_size.clamp(1.0, 1024.0);
        cfg.margin = cfg.margin.max(0);
        cfg.margin_x = cfg.margin_x.max(0);
        cfg.duration = cfg.duration.clamp(100, 600_000);
        cfg.fade_ms = cfg.fade_ms.min(2000);
        cfg.type_speed = cfg.type_speed.min(2000);
        cfg.effect_strength = if cfg.effect_strength.is_finite() {
            cfg.effect_strength.clamp(0.0, 3.0)
        } else {
            1.0
        };
        Ok(cfg)
    }
}

pub fn config_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("WLAYER_CONFIG") {
        return Some(PathBuf::from(path));
    }
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| Path::new(&h).join(".config"))
        })?;
    Some(base.join("wlayer/config.toml"))
}

pub fn hex_rgb(s: &str) -> Option<(u8, u8, u8)> {
    let s = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if s.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some((
        ((v >> 16) & 0xFF) as u8,
        ((v >> 8) & 0xFF) as u8,
        (v & 0xFF) as u8,
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn hex_rgb_accepts_with_and_without_hash() {
        assert_eq!(hex_rgb("#FF8000"), Some((255, 128, 0)));
        assert_eq!(hex_rgb("00ff00"), Some((0, 255, 0)));
        assert_eq!(hex_rgb("  #000000  "), Some((0, 0, 0)));
    }

    #[test]
    fn hex_rgb_rejects_bad_input() {
        assert_eq!(hex_rgb("#FFF"), None);
        assert_eq!(hex_rgb("#GGGGGG"), None);
        assert_eq!(hex_rgb(""), None);
    }

    #[derive(Deserialize)]
    struct Wrapper {
        v: Dim,
    }

    fn parse_dim(s: &str) -> Result<Dim, toml::de::Error> {
        toml::from_str::<Wrapper>(&format!("v = {s}")).map(|w| w.v)
    }

    #[test]
    fn dim_parses_auto_percent_and_pixels() {
        assert_eq!(parse_dim("\"auto\"").unwrap(), Dim::Auto);
        assert_eq!(parse_dim("0").unwrap(), Dim::Auto);
        assert_eq!(parse_dim("800").unwrap(), Dim::Px(800));
        assert_eq!(parse_dim("\"50%\"").unwrap(), Dim::Percent(50.0));
        assert_eq!(parse_dim("\"0%\"").unwrap(), Dim::Percent(0.0));
    }

    #[test]
    fn dim_rejects_out_of_range_and_garbage() {
        assert!(parse_dim("\"101%\"").is_err());
        assert!(parse_dim("\"-1%\"").is_err());
        assert!(parse_dim("\"huge\"").is_err());
    }
}
