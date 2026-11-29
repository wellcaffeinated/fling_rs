//! Per-argument allow rules (`allow_args`).
//!
//! Unlike an `allow` glob, which sees the arguments joined into one string, an
//! `allow_args` entry has one rule per argument position. The argument count
//! must equal the rule count, so no rule can reach across an argument boundary.

use std::fmt;

use anyhow::{anyhow, Result};
use regex::Regex;
use serde::Deserialize;

/// One `allow_args` entry: permits exactly `rules.len()` arguments, each
/// matched by the rule in the same position.
#[derive(Clone, Debug)]
pub struct ArgPattern {
    rules: Vec<ArgRule>,
}

/// The rule for a single argument position.
#[derive(Clone, Debug)]
pub enum ArgRule {
    /// The argument must equal this string exactly.
    Exact(String),
    /// The whole argument must match the regex. `source` is what the config
    /// author wrote; `anchored` is the compiled `\A(?:source)\z`.
    Regex { source: String, anchored: Regex },
}

impl ArgPattern {
    /// True if `args` has one argument per rule and every argument matches the
    /// rule in its position.
    pub fn matches(&self, args: &[String]) -> bool {
        self.rules.len() == args.len()
            && self.rules.iter().zip(args).all(|(rule, arg)| rule.matches(arg))
    }

    pub fn rules(&self) -> &[ArgRule] {
        &self.rules
    }
}

impl ArgRule {
    fn matches(&self, arg: &str) -> bool {
        match self {
            ArgRule::Exact(expected) => arg == expected,
            ArgRule::Regex { anchored, .. } => anchored.is_match(arg),
        }
    }
}

impl fmt::Display for ArgPattern {
    /// Renders the entry roughly as it appears in TOML, e.g.
    /// `["events", { regex = '\d{4}' }]`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rendered: Vec<String> = self.rules.iter().map(ArgRule::to_string).collect();
        write!(f, "[{}]", rendered.join(", "))
    }
}

impl fmt::Display for ArgRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgRule::Exact(value) => write!(f, "{value:?}"),
            ArgRule::Regex { source, .. } => write!(f, "{{ regex = '{source}' }}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Deserialization
// ---------------------------------------------------------------------------

/// `{ args = [...] }` as written in the config.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawArgPattern {
    args: Vec<RawArgRule>,
}

/// A plain string is an exact value; a `{ regex = "..." }` table is a regex.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawArgRule {
    Exact(String),
    Regex(RawRegexRule),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegexRule {
    regex: String,
}

impl RawArgPattern {
    /// Compiles every rule, failing on the first invalid regex.
    pub fn compile(self) -> Result<ArgPattern> {
        let rules = self
            .args
            .into_iter()
            .map(RawArgRule::compile)
            .collect::<Result<Vec<_>>>()?;
        Ok(ArgPattern { rules })
    }
}

impl RawArgRule {
    fn compile(self) -> Result<ArgRule> {
        match self {
            RawArgRule::Exact(value) => Ok(ArgRule::Exact(value)),
            RawArgRule::Regex(RawRegexRule { regex }) => compile_anchored(regex),
        }
    }
}

/// Compiles `source` so that it must match the whole argument.
///
/// The source is compiled on its own first. Only a regex that parses by itself
/// is a balanced expression, so only then is wrapping it in `\A(?:…)\z` sound:
/// without that check, a source such as `x)|(.*` would close the group early
/// and leave `.*` unanchored.
fn compile_anchored(source: String) -> Result<ArgRule> {
    Regex::new(&source).map_err(|e| anyhow!("invalid regex '{source}': {e}"))?;
    let anchored = Regex::new(&format!(r"\A(?:{source})\z"))
        .map_err(|e| anyhow!("invalid regex '{source}': {e}"))?;
    Ok(ArgRule::Regex { source, anchored })
}

/// Compiles an entry whose rules are all regexes, panicking on error. For use
/// by tests in sibling modules.
#[cfg(test)]
pub fn compile_for_test(regexes: &[&str]) -> ArgPattern {
    let rules = regexes
        .iter()
        .map(|source| compile_anchored(source.to_string()).unwrap())
        .collect();
    ArgPattern { rules }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn regex_is_anchored_even_without_caret_or_dollar() {
        let pattern = compile_for_test(&["[0-9]+"]);
        assert!(pattern.matches(&argv(&["2019"])));
        assert!(!pattern.matches(&argv(&["x2019"])));
        assert!(!pattern.matches(&argv(&["2019x"])));
    }

    #[test]
    fn source_that_closes_the_anchor_group_is_rejected() {
        // Wrapped naively this would become `\A(?:x)|(.*)\z`, matching anything.
        assert!(compile_anchored("x)|(.*".to_string()).is_err());
    }

    #[test]
    fn alternation_is_anchored_as_a_whole() {
        let pattern = compile_for_test(&["a|b"]);
        assert!(pattern.matches(&argv(&["a"])));
        assert!(!pattern.matches(&argv(&["ab"])));
        assert!(!pattern.matches(&argv(&["xa"])));
        assert!(!pattern.matches(&argv(&["bx"])));
    }

    #[test]
    fn multiline_flag_cannot_unanchor() {
        // `(?m)` makes `^`/`$` match at line breaks, but `\A`/`\z` stay absolute.
        let pattern = compile_for_test(&["(?m)^2019$"]);
        assert!(pattern.matches(&argv(&["2019"])));
        assert!(!pattern.matches(&argv(&["2019\n--x"])));
    }
}
