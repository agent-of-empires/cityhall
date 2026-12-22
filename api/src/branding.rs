//! Operator branding and theme, read from environment variables at runtime.
//!
//! Defaults reproduce the stock CityHall look exactly. Every value is served
//! to the web app through `GET /api/branding`, so one static bundle can be
//! white-labeled per deployment without rebuilding the frontend.

use serde::Serialize;

const DEFAULT_NAME: &str = "CityHall";
const DEFAULT_LOGO_URL: &str = "/logo.svg";
const DEFAULT_ACCENT: &str = "#d08609";
const DEFAULT_ACCENT_HOVER: &str = "#f59e0b";
const DEFAULT_ACCENT_BRIGHT: &str = "#f7b13c";

/// Public branding configuration. `accent_*` are validated `#rrggbb` colors;
/// `support_url` is `None` unless configured with an http(s) URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Branding {
    pub name: String,
    pub logo_url: String,
    pub accent_color: String,
    pub accent_hover_color: String,
    pub accent_bright_color: String,
    pub support_url: Option<String>,
    pub show_attribution: bool,
}

impl Branding {
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let get = |key: &str| {
            lookup(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let name = get("CITYHALL_BRAND_NAME").unwrap_or_else(|| DEFAULT_NAME.to_string());

        let logo_url = match get("CITYHALL_BRAND_LOGO_URL") {
            Some(url) => safe_logo_url(&url).unwrap_or_else(|| {
                tracing::warn!(
                    "ignoring CITYHALL_BRAND_LOGO_URL '{url}': expected a path starting with / or an http(s) URL"
                );
                DEFAULT_LOGO_URL.to_string()
            }),
            None => DEFAULT_LOGO_URL.to_string(),
        };

        // The stock accent keeps its hand-tuned companion shades when no
        // override is set. A custom accent derives hover/bright from it unless
        // the operator supplied those explicitly.
        let custom_accent = get("CITYHALL_BRAND_ACCENT").and_then(|raw| {
            parse_hex_color(&raw).or_else(|| {
                tracing::warn!("ignoring CITYHALL_BRAND_ACCENT '{raw}': expected #rgb or #rrggbb");
                None
            })
        });
        let accent = custom_accent.unwrap_or_else(|| parse_hex_color(DEFAULT_ACCENT).unwrap());
        let accent_color = format_hex(accent);

        let explicit = |key: &str| {
            get(key).and_then(|raw| {
                let parsed = parse_hex_color(&raw);
                if parsed.is_none() {
                    tracing::warn!("ignoring {key} '{raw}': expected #rgb or #rrggbb");
                }
                parsed
            })
        };

        let (accent_hover_color, accent_bright_color) = if custom_accent.is_some() {
            let hover = explicit("CITYHALL_BRAND_ACCENT_HOVER")
                .unwrap_or_else(|| mix_toward_white(accent, 0.18));
            let bright = explicit("CITYHALL_BRAND_ACCENT_BRIGHT")
                .unwrap_or_else(|| mix_toward_white(accent, 0.34));
            (format_hex(hover), format_hex(bright))
        } else {
            let hover = explicit("CITYHALL_BRAND_ACCENT_HOVER")
                .unwrap_or_else(|| parse_hex_color(DEFAULT_ACCENT_HOVER).unwrap());
            let bright = explicit("CITYHALL_BRAND_ACCENT_BRIGHT")
                .unwrap_or_else(|| parse_hex_color(DEFAULT_ACCENT_BRIGHT).unwrap());
            (format_hex(hover), format_hex(bright))
        };

        let support_url = get("CITYHALL_BRAND_SUPPORT_URL").and_then(|raw| {
            let safe = is_http_url(&raw);
            if !safe {
                tracing::warn!(
                    "ignoring CITYHALL_BRAND_SUPPORT_URL '{raw}': expected an http:// or https:// URL"
                );
            }
            safe.then_some(raw)
        });

        let show_attribution = match get("CITYHALL_BRAND_SHOW_ATTRIBUTION") {
            Some(raw) => !matches!(
                raw.to_ascii_lowercase().as_str(),
                "false" | "0" | "no" | "off"
            ),
            None => true,
        };

        Self {
            name,
            logo_url,
            accent_color,
            accent_hover_color,
            accent_bright_color,
            support_url,
            show_attribution,
        }
    }
}

fn is_http_url(value: &str) -> bool {
    value.starts_with("https://") || value.starts_with("http://")
}

/// A logo may be a site-local path or a remote http(s) asset. Protocol-relative
/// (`//host`) is rejected so it cannot silently point at another origin.
fn safe_logo_url(value: &str) -> Option<String> {
    if value.starts_with('/') && !value.starts_with("//") {
        return Some(value.to_string());
    }
    is_http_url(value).then(|| value.to_string())
}

fn parse_hex_color(raw: &str) -> Option<[u8; 3]> {
    let hex = raw.strip_prefix('#')?;
    match hex.len() {
        3 => {
            let mut out = [0u8; 3];
            for (i, ch) in hex.chars().enumerate() {
                let digit = ch.to_digit(16)? as u8;
                out[i] = digit * 17;
            }
            Some(out)
        }
        6 => {
            let mut out = [0u8; 3];
            let (chunks, _) = hex.as_bytes().as_chunks::<2>();
            for (i, chunk) in chunks.iter().enumerate() {
                let s = std::str::from_utf8(chunk).ok()?;
                out[i] = u8::from_str_radix(s, 16).ok()?;
            }
            Some(out)
        }
        _ => None,
    }
}

fn format_hex(color: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])
}

fn mix_toward_white(color: [u8; 3], ratio: f32) -> [u8; 3] {
    let channel = |c: u8| {
        let mixed = f32::from(c) + (255.0 - f32::from(c)) * ratio;
        mixed.round().clamp(0.0, 255.0) as u8
    };
    [channel(color[0]), channel(color[1]), channel(color[2])]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn brand(vars: &[(&str, &str)]) -> Branding {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        Branding::from_lookup(|key| map.get(key).cloned())
    }

    #[test]
    fn defaults_match_the_stock_theme() {
        let b = brand(&[]);
        assert_eq!(b.name, "CityHall");
        assert_eq!(b.logo_url, "/logo.svg");
        assert_eq!(b.accent_color, "#d08609");
        assert_eq!(b.accent_hover_color, "#f59e0b");
        assert_eq!(b.accent_bright_color, "#f7b13c");
        assert_eq!(b.support_url, None);
        assert!(b.show_attribution);
    }

    #[test]
    fn operator_overrides_apply() {
        let b = brand(&[
            ("CITYHALL_BRAND_NAME", "  Odin  "),
            (
                "CITYHALL_BRAND_LOGO_URL",
                "https://cdn.example.test/logo.png",
            ),
            ("CITYHALL_BRAND_ACCENT", "#0d9488"),
            ("CITYHALL_BRAND_SUPPORT_URL", "https://support.example.test"),
            ("CITYHALL_BRAND_SHOW_ATTRIBUTION", "false"),
        ]);
        assert_eq!(b.name, "Odin");
        assert_eq!(b.logo_url, "https://cdn.example.test/logo.png");
        assert_eq!(b.accent_color, "#0d9488");
        // Derived from the custom accent, not the stock amber.
        assert_ne!(b.accent_hover_color, "#f59e0b");
        assert_ne!(b.accent_bright_color, "#f7b13c");
        assert_eq!(
            b.support_url.as_deref(),
            Some("https://support.example.test")
        );
        assert!(!b.show_attribution);
    }

    #[test]
    fn explicit_companion_accents_and_short_hex_are_accepted() {
        let b = brand(&[
            ("CITYHALL_BRAND_ACCENT", "#f0a"),
            ("CITYHALL_BRAND_ACCENT_HOVER", "#123456"),
            ("CITYHALL_BRAND_ACCENT_BRIGHT", "#ABCDEF"),
        ]);
        assert_eq!(b.accent_color, "#ff00aa");
        assert_eq!(b.accent_hover_color, "#123456");
        assert_eq!(b.accent_bright_color, "#abcdef");
    }

    #[test]
    fn invalid_urls_and_colors_fall_back_to_defaults() {
        let b = brand(&[
            ("CITYHALL_BRAND_LOGO_URL", "//evil.example/logo.svg"),
            ("CITYHALL_BRAND_ACCENT", "not-a-color"),
            ("CITYHALL_BRAND_SUPPORT_URL", "javascript:alert(1)"),
        ]);
        assert_eq!(b.logo_url, "/logo.svg");
        assert_eq!(b.accent_color, "#d08609");
        assert_eq!(b.accent_hover_color, "#f59e0b");
        assert_eq!(b.support_url, None);
    }

    #[test]
    fn attribution_toggle_accepts_boolean_spellings() {
        for off in ["false", "FALSE", "0", "no", "off"] {
            assert!(!brand(&[("CITYHALL_BRAND_SHOW_ATTRIBUTION", off)]).show_attribution);
        }
        assert!(brand(&[("CITYHALL_BRAND_SHOW_ATTRIBUTION", "true")]).show_attribution);
    }
}
