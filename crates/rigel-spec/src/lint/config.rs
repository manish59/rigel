//! `.rigel-lint.toml`: enable, disable and re-grade rules.
//!
//! ```toml
//! [rules]
//! operation-description = "off"            # shorthand: off|error|warn|info|hint
//! operation-summary = "error"
//!
//! [rules.path-case]                          # detailed form
//! enabled = true
//! severity = "warn"
//! style = "kebab"                            # kebab|camel|snake|pascal
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::rule;
use crate::diag::{Severity, SpecError};

/// File name looked up next to the spec (and in its ancestors).
pub const CONFIG_FILE: &str = ".rigel-lint.toml";

/// Per-rule overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleSetting {
    /// Explicit enable/disable.
    pub enabled: Option<bool>,
    /// Severity override.
    pub severity: Option<Severity>,
    /// Naming style for `*-case` rules.
    pub style: Option<String>,
}

/// Lint configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LintConfig {
    rules: BTreeMap<String, RuleSetting>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    #[serde(default)]
    rules: BTreeMap<String, RawRule>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawRule {
    Level(String),
    Detail(Detail),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Detail {
    enabled: Option<bool>,
    severity: Option<String>,
    style: Option<String>,
}

impl LintConfig {
    /// Parse configuration text. Unknown rule ids and bad values are errors,
    /// so typos do not silently disable checks.
    pub fn parse(text: &str) -> Result<LintConfig, SpecError> {
        let raw: Raw = toml::from_str(text).map_err(|e| SpecError::Invalid(e.to_string()))?;
        let mut rules = BTreeMap::new();
        for (id, r) in raw.rules {
            if rule(&id).is_none() {
                return Err(SpecError::Invalid(format!("unknown lint rule {id:?}")));
            }
            let setting = match r {
                RawRule::Level(l) if l == "off" => RuleSetting {
                    enabled: Some(false),
                    ..RuleSetting::default()
                },
                RawRule::Level(l) => RuleSetting {
                    enabled: Some(true),
                    severity: Some(parse_sev(&id, &l)?),
                    style: None,
                },
                RawRule::Detail(d) => {
                    if let Some(s) = &d.style
                        && !matches!(s.as_str(), "kebab" | "camel" | "snake" | "pascal")
                    {
                        return Err(SpecError::Invalid(format!(
                            "rule {id}: unknown style {s:?} (kebab, camel, snake, pascal)"
                        )));
                    }
                    RuleSetting {
                        // Setting a severity on a rule enables it.
                        enabled: d.enabled.or(d.severity.as_ref().map(|_| true)),
                        severity: d
                            .severity
                            .as_deref()
                            .map(|s| parse_sev(&id, s))
                            .transpose()?,
                        style: d.style,
                    }
                }
            };
            rules.insert(id, setting);
        }
        Ok(LintConfig { rules })
    }

    /// Read and parse a configuration file.
    pub fn load(path: &Path) -> Result<LintConfig, SpecError> {
        let text = std::fs::read_to_string(path).map_err(|e| SpecError::Io {
            path: path.display().to_string(),
            source: e,
        })?;
        LintConfig::parse(&text).map_err(|e| SpecError::Invalid(format!("{}: {e}", path.display())))
    }

    /// Override one rule programmatically.
    pub fn set(&mut self, id: &str, setting: RuleSetting) {
        self.rules.insert(id.to_owned(), setting);
    }

    /// Serialize the overrides as `.rigel-lint.toml` text (parses back to an equal config).
    pub fn to_toml(&self) -> String {
        let mut out = String::from("[rules]\n");
        let mut detail = String::new();
        for (id, s) in &self.rules {
            let sev = |v: Severity| match v {
                Severity::Warning => "warn",
                other => other.as_str(),
            };
            if s.style.is_some() {
                detail.push_str(&format!("\n[rules.{id}]\n"));
                if let Some(e) = s.enabled {
                    detail.push_str(&format!("enabled = {e}\n"));
                }
                if let Some(v) = s.severity {
                    detail.push_str(&format!("severity = \"{}\"\n", sev(v)));
                }
                if let Some(st) = &s.style {
                    detail.push_str(&format!("style = \"{st}\"\n"));
                }
            } else if s.enabled == Some(false) {
                out.push_str(&format!("{id} = \"off\"\n"));
            } else if let Some(v) = s.severity {
                out.push_str(&format!("{id} = \"{}\"\n", sev(v)));
            }
        }
        out.push_str(&detail);
        out
    }

    /// The raw override recorded for a rule.
    pub fn setting(&self, id: &str) -> Option<&RuleSetting> {
        self.rules.get(id)
    }

    /// The severity a rule reports at, or `None` when it is disabled.
    pub fn effective(&self, id: &str) -> Option<Severity> {
        let info = rule(id)?;
        let s = self.rules.get(id);
        let enabled = s.and_then(|s| s.enabled).unwrap_or(info.enabled);
        enabled.then(|| s.and_then(|s| s.severity).unwrap_or(info.severity))
    }

    /// The configured naming style for a rule, if any.
    pub fn style(&self, id: &str) -> Option<&str> {
        self.rules.get(id)?.style.as_deref()
    }
}

fn parse_sev(id: &str, s: &str) -> Result<Severity, SpecError> {
    Severity::parse(s).ok_or_else(|| {
        SpecError::Invalid(format!(
            "rule {id}: unknown severity {s:?} (off, error, warn, info, hint)"
        ))
    })
}

/// Find `.rigel-lint.toml` in `start` or any ancestor directory.
pub fn discover_config(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        let p = d.join(CONFIG_FILE);
        if p.is_file() {
            return Some(p);
        }
        dir = d.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_toml_round_trips() {
        let c = LintConfig::parse(
            "[rules]\noperation-summary = \"off\"\ninfo-contact = \"error\"\n[rules.path-case]\nseverity = \"warn\"\nstyle = \"snake\"\n",
        )
        .unwrap();
        let text = c.to_toml();
        assert_eq!(LintConfig::parse(&text).unwrap(), c, "{text}");
    }

    #[test]
    fn shorthand_and_detail_forms() {
        let c = LintConfig::parse(
            "[rules]\noperation-summary = \"off\"\ninfo-contact = \"error\"\n[rules.path-case]\nseverity = \"warn\"\nstyle = \"snake\"\n",
        )
        .unwrap();
        assert_eq!(c.effective("operation-summary"), None);
        assert_eq!(c.effective("info-contact"), Some(Severity::Error));
        assert_eq!(c.effective("path-case"), Some(Severity::Warning));
        assert_eq!(c.style("path-case"), Some("snake"));
        assert_eq!(c.effective("operation-id-case"), None);
        assert_eq!(
            c.effective("operation-description"),
            Some(Severity::Warning)
        );
    }

    #[test]
    fn typos_are_errors() {
        assert!(LintConfig::parse("[rules]\nnope = \"off\"\n").is_err());
        assert!(LintConfig::parse("[rules]\ninfo-contact = \"loud\"\n").is_err());
    }
}
