//! Per-environment color and the production guard.

use gpui::Hsla;

use crate::theme::Palette;

/// Environment color. Mapped to palette tokens, never raw hex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnvColor {
    /// Production: window bar and send confirmation.
    Red,
    /// Staging-like.
    Orange,
    /// Development-like.
    Green,
    /// Neutral blue.
    Blue,
    /// Purple.
    Purple,
    /// Gray.
    Gray,
}

impl EnvColor {
    /// All choices, in picker order.
    pub const ALL: [EnvColor; 6] = [
        EnvColor::Red,
        EnvColor::Orange,
        EnvColor::Green,
        EnvColor::Blue,
        EnvColor::Purple,
        EnvColor::Gray,
    ];

    /// Lower-case name used in files.
    pub fn name(self) -> &'static str {
        match self {
            EnvColor::Red => "red",
            EnvColor::Orange => "orange",
            EnvColor::Green => "green",
            EnvColor::Blue => "blue",
            EnvColor::Purple => "purple",
            EnvColor::Gray => "gray",
        }
    }

    /// Parse a stored name (case-insensitive).
    #[allow(dead_code)] // for the model to store colors
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|c| c.name().eq_ignore_ascii_case(s.trim()))
    }

    /// Color from the palette.
    pub fn hsla(self, p: Palette) -> Hsla {
        p.c(match self {
            EnvColor::Red => p.err,
            EnvColor::Orange => p.warn,
            EnvColor::Green => p.ok,
            EnvColor::Blue => p.info,
            EnvColor::Purple => p.violet,
            EnvColor::Gray => p.faint,
        })
    }
}

/// A color implied by the environment's name, used until one is chosen.
pub fn suggest(name: &str) -> Option<EnvColor> {
    let n = name.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|w| n.contains(w));
    if has(&["prod", "live"]) && !has(&["preprod", "pre-prod", "non-prod", "nonprod"]) {
        Some(EnvColor::Red)
    } else if has(&["stag", "uat", "preprod", "pre-prod", "qa"]) {
        Some(EnvColor::Orange)
    } else if has(&["dev", "local", "sandbox"]) {
        Some(EnvColor::Green)
    } else {
        None
    }
}

/// The color to show: the chosen one, else the name's suggestion.
pub fn effective(name: &str, chosen: Option<EnvColor>) -> Option<EnvColor> {
    chosen.or_else(|| suggest(name))
}

/// Whether sending in this environment needs an explicit confirmation.
pub fn needs_confirm(name: &str, chosen: Option<EnvColor>) -> bool {
    effective(name, chosen) == Some(EnvColor::Red)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_follow_names() {
        assert_eq!(suggest("Production"), Some(EnvColor::Red));
        assert_eq!(suggest("prod-eu"), Some(EnvColor::Red));
        assert_eq!(suggest("Staging"), Some(EnvColor::Orange));
        assert_eq!(suggest("preprod"), Some(EnvColor::Orange));
        assert_eq!(suggest("local"), Some(EnvColor::Green));
        assert_eq!(suggest("customer-x"), None);
    }

    #[test]
    fn chosen_color_overrides_the_name() {
        assert!(needs_confirm("Production", None));
        assert!(!needs_confirm("Production", Some(EnvColor::Gray)));
        assert!(needs_confirm("eu-1", Some(EnvColor::Red)));
        assert!(!needs_confirm("dev", None));
    }

    #[test]
    fn parse_round_trip() {
        for c in EnvColor::ALL {
            assert_eq!(EnvColor::parse(c.name()), Some(c));
        }
        assert_eq!(EnvColor::parse(" RED "), Some(EnvColor::Red));
        assert_eq!(EnvColor::parse("teal"), None);
    }
}
