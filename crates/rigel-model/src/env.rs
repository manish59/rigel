//! Environment rules shared by every surface (CLI, desktop, databases, messaging, storage).

use crate::Environment;

/// Whether an environment is production: a red environment, or a name containing `prod`
/// (but not `preprod`, `pre-prod`, `non-prod` or `nonprod`). Case-insensitive.
pub fn is_production(name: &str, red: bool) -> bool {
    let n = name.to_lowercase();
    red || (n.contains("prod")
        && !["preprod", "pre-prod", "non-prod", "nonprod"]
            .iter()
            .any(|x| n.contains(x)))
}

/// [`is_production`] for a saved environment: `color = "red"` in its file counts as red.
pub fn is_production_env(env: &Environment) -> bool {
    let red = env
        .color
        .as_deref()
        .is_some_and(|c| c.trim().eq_ignore_ascii_case("red"));
    is_production(&env.name, red)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_rule() {
        assert!(is_production("Production", false));
        assert!(is_production("eu-prod", false));
        assert!(is_production("anything", true));
        assert!(!is_production("staging", false));
        assert!(!is_production("preprod", false));
        assert!(!is_production("Pre-Prod", false));
        assert!(!is_production("non-prod", false));
        assert!(!is_production("nonprod-eu", false));
    }

    #[test]
    fn red_colour_in_the_file_counts() {
        let mut e = Environment {
            name: "live".into(),
            color: None,
            variables: vec![],
        };
        assert!(!is_production_env(&e));
        e.color = Some(" Red ".into());
        assert!(is_production_env(&e));
        e.color = Some("#ff0000".into());
        assert!(!is_production_env(&e));
    }
}
