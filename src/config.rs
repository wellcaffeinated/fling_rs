use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use anyhow::{anyhow, bail, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Deserialize;

use crate::rules::{ArgPattern, RawArgPattern};

/// Runtime configuration: command name → resolved command config.
#[derive(Clone, Debug)]
pub struct Config {
    pub commands: HashMap<String, CommandConfig>,
    /// Warn at startup when `bwrap` isn't on `PATH` but commands are sandboxed.
    pub warn_missing_bwrap: bool,
    /// Whether the config was loaded under strict mode (see `strict.rs`).
    pub strict: bool,
}

impl Config {
    /// True if any command will be launched through `bwrap`.
    pub fn uses_sandbox(&self) -> bool {
        self.commands.values().any(|c| c.sandbox.is_some())
    }
}

/// A single relayable command with its compiled access rules.
#[derive(Clone, Debug)]
pub struct CommandConfig {
    pub executable: String,
    pub working_dir: Option<String>,
    /// The allow globs as written, in the same order as the compiled set.
    allow_globs: Vec<String>,
    /// Compiled allow globs, matched against the space-joined arguments.
    allow: GlobSet,
    /// Per-argument rules: one rule per argument position.
    allow_args: Vec<ArgPattern>,
    /// Optional bubblewrap sandbox restricting the command's filesystem view.
    pub sandbox: Option<Sandbox>,
}

/// Filesystem sandbox applied to a command via `bwrap` (bubblewrap).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sandbox {
    /// Paths bind-mounted read-only into the sandbox.
    #[serde(default)]
    pub ro_bind: Vec<String>,
    /// Paths bind-mounted read-write into the sandbox.
    #[serde(default)]
    pub rw_bind: Vec<String>,
    /// Mount a fresh private `/proc` (default true). Disable for commands that
    /// don't need it; mounting a fresh procfs requires privileges that some
    /// nested/locked-down environments (e.g. Docker's masked `/proc`) withhold.
    #[serde(default = "default_true")]
    pub proc: bool,
    /// Mount a minimal `/dev` with the standard device nodes (default true).
    #[serde(default = "default_true")]
    pub dev: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Sandbox {
    /// The implicit sandbox for a command that doesn't configure one: no host
    /// paths granted at all.
    fn default() -> Self {
        Sandbox {
            ro_bind: Vec::new(),
            rw_bind: Vec::new(),
            proc: true,
            dev: true,
        }
    }
}

/// The rule that permitted an invocation.
#[derive(Debug)]
pub enum MatchedRule<'a> {
    /// An `allow` glob, matched against the space-joined arguments.
    AllowGlob(&'a str),
    /// An `allow_args` entry, by its position in the list.
    AllowArgs { index: usize, pattern: &'a ArgPattern },
}

impl fmt::Display for MatchedRule<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MatchedRule::AllowGlob(glob) => write!(f, "allow glob '{glob}'"),
            MatchedRule::AllowArgs { index, pattern } => {
                write!(f, "allow_args[{index}] = {pattern}")
            }
        }
    }
}

/// A permitted invocation: the command to run and the rule that allowed it.
#[derive(Debug)]
pub struct Authorization<'a> {
    pub command: &'a CommandConfig,
    pub rule: MatchedRule<'a>,
}

impl CommandConfig {
    /// The first rule that permits `args`, or `None` if none does.
    ///
    /// `allow` globs see the arguments joined with single spaces; `allow_args`
    /// entries see them one by one. A match against any one rule permits the
    /// invocation. With no rules configured, nothing is permitted.
    pub fn matching_rule(&self, args: &[String]) -> Option<MatchedRule<'_>> {
        self.matching_glob(args).or_else(|| self.matching_arg_pattern(args))
    }

    fn matching_glob(&self, args: &[String]) -> Option<MatchedRule<'_>> {
        let index = *self.allow.matches(args.join(" ")).first()?;
        Some(MatchedRule::AllowGlob(&self.allow_globs[index]))
    }

    fn matching_arg_pattern(&self, args: &[String]) -> Option<MatchedRule<'_>> {
        self.allow_args
            .iter()
            .enumerate()
            .find(|(_, pattern)| pattern.matches(args))
            .map(|(index, pattern)| MatchedRule::AllowArgs { index, pattern })
    }
}

impl Config {
    /// Authorizes a relayed invocation under the default-deny policy.
    ///
    /// Returns the matching command config and rule, or an error message (for
    /// server-side logging and `fling check`) when the command is unknown or
    /// its arguments are not permitted by any rule. The message returned to the
    /// *client* is deliberately uniform — see `server.rs`.
    pub fn authorize(&self, cmd: &str, args: &[String]) -> Result<Authorization<'_>, String> {
        let command = self
            .commands
            .get(cmd)
            .ok_or_else(|| format!("command '{cmd}' is not configured"))?;

        match command.matching_rule(args) {
            Some(rule) => Ok(Authorization { command, rule }),
            None => Err(format!("arguments not permitted by access rules: {cmd} {args:?}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Deserialization: raw TOML shapes compiled into the runtime `Config`.
// ---------------------------------------------------------------------------

/// Unknown keys are refused at every level rather than ignored: a misplaced
/// `strict = true` under a command table would otherwise silently leave strict
/// mode off.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default = "default_true")]
    warn_missing_bwrap: bool,
    /// Refuse to load rules that aren't exact or that could match whitespace
    /// or control characters. See `strict.rs`.
    #[serde(default)]
    strict: bool,
    commands: HashMap<String, RawCommand>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCommand {
    executable: String,
    working_dir: Option<String>,
    /// Glob patterns matched against the space-joined arguments. The default is
    /// an empty list, which denies every invocation (default-deny).
    #[serde(default)]
    allow: Vec<String>,
    /// Per-argument rules. Empty by default, which adds no permissions.
    #[serde(default)]
    allow_args: Vec<RawArgPattern>,
    sandbox: Option<RawSandbox>,
}

/// The `sandbox` key accepts either a table of settings or `false` to opt out.
/// Absent means sandboxed with defaults — confinement is not opt-in.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawSandbox {
    Toggle(bool),
    Settings(Box<Sandbox>),
}

impl RawSandbox {
    fn resolve(value: Option<RawSandbox>) -> Option<Sandbox> {
        match value {
            None | Some(RawSandbox::Toggle(true)) => Some(Sandbox::default()),
            Some(RawSandbox::Toggle(false)) => None,
            Some(RawSandbox::Settings(s)) => Some(*s),
        }
    }
}

pub fn load(path: &Path) -> Result<Config> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow!("failed to read config {}: {}", path.display(), e))?;
    parse(&content).map_err(|e| anyhow!("failed to load config {}: {}", path.display(), e))
}

/// Parses config text and compiles each command's rules, validating them at
/// startup so a bad glob or regex fails fast rather than at request time.
fn parse(content: &str) -> Result<Config> {
    let raw: RawConfig = toml::from_str(content)?;

    let commands = raw
        .commands
        .into_iter()
        .map(|(name, rc)| {
            let command = compile_command(&name, rc)?;
            Ok((name, command))
        })
        .collect::<Result<HashMap<_, _>>>()?;

    if raw.strict {
        refuse_strict_violations(&commands)?;
    }

    Ok(Config { commands, warn_missing_bwrap: raw.warn_missing_bwrap, strict: raw.strict })
}

fn compile_command(name: &str, rc: RawCommand) -> Result<CommandConfig> {
    let allow = compile_globs(&rc.allow).map_err(|e| anyhow!("command '{name}': {e}"))?;
    let allow_args = rc
        .allow_args
        .into_iter()
        .enumerate()
        .map(|(index, pattern)| {
            pattern.compile().map_err(|e| anyhow!("command '{name}': allow_args[{index}]: {e}"))
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(CommandConfig {
        executable: rc.executable,
        working_dir: rc.working_dir,
        allow_globs: rc.allow,
        allow,
        allow_args,
        sandbox: RawSandbox::resolve(rc.sandbox),
    })
}

fn compile_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = Glob::new(pattern).map_err(|e| anyhow!("invalid allow glob '{pattern}': {e}"))?;
        builder.add(glob);
    }
    Ok(builder.build()?)
}

/// Fails with every strict-mode violation, sorted by command so the message is
/// stable across runs.
fn refuse_strict_violations(commands: &HashMap<String, CommandConfig>) -> Result<()> {
    let mut names: Vec<&String> = commands.keys().collect();
    names.sort();
    let violations: Vec<String> = names
        .into_iter()
        .flat_map(|name| {
            let command = &commands[name];
            crate::strict::violations(name, &command.allow_globs, &command.allow_args)
        })
        .collect();

    if violations.is_empty() {
        return Ok(());
    }
    bail!("strict mode refused {} rule(s):\n  {}", violations.len(), violations.join("\n  "))
}

/// Parse config text, panicking on error. For use by tests in sibling modules.
#[cfg(test)]
pub fn parse_for_test(content: &str) -> Config {
    parse(content).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        let toml = r#"
            [commands.foo]
            executable = "/bin/echo"
            allow = ["list*", "status", "get {a,b}/config"]

            [commands.open]
            executable = "/bin/cat"
            allow = ["*"]

            [commands.locked]
            executable = "/bin/echo"
        "#;
        parse(toml).unwrap()
    }

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn allows_matching_subcommand() {
        let c = config();
        assert!(c.authorize("foo", &argv(&["list"])).is_ok());
        assert!(c.authorize("foo", &argv(&["list", "--all"])).is_ok());
        assert!(c.authorize("foo", &argv(&["status"])).is_ok());
    }

    #[test]
    fn supports_real_glob_syntax() {
        // Brace alternation comes from globset, not a hand-rolled matcher.
        let c = config();
        assert!(c.authorize("foo", &argv(&["get", "a/config"])).is_ok());
        assert!(c.authorize("foo", &argv(&["get", "b/config"])).is_ok());
        assert!(c.authorize("foo", &argv(&["get", "c/config"])).is_err());
    }

    #[test]
    fn denies_unlisted_subcommand() {
        let c = config();
        assert!(c.authorize("foo", &argv(&["create"])).is_err());
        // `status` is exact-match only; trailing args are not permitted.
        assert!(c.authorize("foo", &argv(&["status", "--force"])).is_err());
    }

    #[test]
    fn denies_unknown_command() {
        let c = config();
        let err = c.authorize("nope", &argv(&["list"])).unwrap_err();
        assert!(err.contains("not configured"), "got: {err}");
    }

    #[test]
    fn wildcard_allows_everything_including_no_args() {
        let c = config();
        assert!(c.authorize("open", &argv(&[])).is_ok());
        assert!(c.authorize("open", &argv(&["whatever", "-x"])).is_ok());
        assert!(c.authorize("open", &argv(&["/some/path"])).is_ok());
    }

    #[test]
    fn missing_allow_denies_by_default() {
        let c = config();
        assert!(c.authorize("locked", &argv(&[])).is_err());
        assert!(c.authorize("locked", &argv(&["anything"])).is_err());
    }

    fn calendar() -> Config {
        let toml = r#"
            [commands.cal]
            executable = "/bin/echo"
            allow_args = [
                { args = [] },
                { args = ["today"] },
                { args = ["month", { regex = '\d{4}(-\d{2})?' }] },
                { args = [{ regex = '\d{4}(-\d{2})?' }] },
            ]
        "#;
        parse(toml).unwrap()
    }

    #[test]
    fn allow_args_regex_matches_whole_argument() {
        let c = calendar();
        assert!(c.authorize("cal", &argv(&["2019"])).is_ok());
        assert!(c.authorize("cal", &argv(&["2019-07"])).is_ok());
        assert!(c.authorize("cal", &argv(&["x2019"])).is_err());
        assert!(c.authorize("cal", &argv(&["2019x"])).is_err());
        assert!(c.authorize("cal", &argv(&["2019\n"])).is_err());
        assert!(c.authorize("cal", &argv(&["2019-7"])).is_err());
    }

    #[test]
    fn allow_args_rule_cannot_span_an_argument_boundary() {
        let c = calendar();
        // One argument containing a space and a flag.
        assert!(c.authorize("cal", &argv(&["2019 --x"])).is_err());
        // The same text as two arguments.
        assert!(c.authorize("cal", &argv(&["2019", "--x"])).is_err());
        // Exact values are per-argument too.
        assert!(c.authorize("cal", &argv(&["month 2019"])).is_err());
    }

    #[test]
    fn allow_args_count_must_equal_rule_count() {
        let c = calendar();
        assert!(c.authorize("cal", &argv(&["month", "2019-07"])).is_ok());
        assert!(c.authorize("cal", &argv(&["month"])).is_err());
        assert!(c.authorize("cal", &argv(&["month", "2019", "2020"])).is_err());
        assert!(c.authorize("cal", &argv(&["today", "--x"])).is_err());
    }

    #[test]
    fn allow_args_exact_value() {
        let c = calendar();
        assert!(c.authorize("cal", &argv(&["today"])).is_ok());
        assert!(c.authorize("cal", &argv(&["Today"])).is_err());
        assert!(c.authorize("cal", &argv(&["today "])).is_err());
    }

    #[test]
    fn allow_args_empty_list_permits_zero_arguments() {
        let c = calendar();
        assert!(c.authorize("cal", &argv(&[])).is_ok());
        assert!(c.authorize("cal", &argv(&[""])).is_err());
    }

    #[test]
    fn authorization_names_the_matching_rule() {
        let c = calendar();
        let rule = c.authorize("cal", &argv(&["2019"])).unwrap().rule.to_string();
        assert_eq!(rule, r#"allow_args[3] = [{ regex = '\d{4}(-\d{2})?' }]"#);
        let rule = config().authorize("foo", &argv(&["list"])).unwrap().rule.to_string();
        assert_eq!(rule, "allow glob 'list*'");
    }

    #[test]
    fn allow_and_allow_args_combine() {
        let toml = r#"
            [commands.git]
            executable = "/usr/bin/git"
            allow = ["status"]
            allow_args = [{ args = ["log", { regex = '[0-9a-f]{7,40}' }] }]
        "#;
        let c = parse(toml).unwrap();
        assert!(c.authorize("git", &argv(&["status"])).is_ok());
        assert!(c.authorize("git", &argv(&["log", "abc1234"])).is_ok());
        assert!(c.authorize("git", &argv(&["log", "HEAD"])).is_err());
    }

    #[test]
    fn invalid_allow_args_regex_is_rejected_at_load() {
        let toml = r#"
            [commands.bad]
            executable = "/bin/echo"
            allow_args = [{ args = [{ regex = '(' }] }]
        "#;
        let err = parse(toml).unwrap_err().to_string();
        assert!(err.contains("command 'bad'") && err.contains("allow_args[0]"), "{err}");
    }

    #[test]
    fn unknown_keys_in_allow_args_are_rejected() {
        for entry in [r#"{ arg = ["x"] }"#, r#"{ args = [{ regx = 'x' }] }"#] {
            let toml = format!(
                "[commands.bad]\nexecutable = \"/bin/echo\"\nallow_args = [{entry}]\n"
            );
            assert!(parse(&toml).is_err(), "{entry}");
        }
    }

    #[test]
    fn misplaced_strict_is_rejected_not_ignored() {
        // Under a command table `strict` is an unknown key. Ignoring it would
        // leave strict mode silently off, so it must fail to load instead.
        let toml = "[commands.ls]\nexecutable = \"/bin/ls\"\nallow = [\"*\"]\nstrict = true\n";
        let err = parse(toml).unwrap_err().to_string();
        assert!(err.contains("unknown field `strict`"), "{err}");
    }

    #[test]
    fn unknown_keys_are_rejected_at_every_level() {
        for toml in [
            "stict = true\n[commands.ls]\nexecutable = \"/bin/ls\"\n",
            "[commands.ls]\nexecutable = \"/bin/ls\"\nallow_arg = []\n",
            "[commands.ls]\nexecutable = \"/bin/ls\"\n[commands.ls.sandbox]\nro_bnd = [\"/etc\"]\n",
        ] {
            assert!(parse(toml).is_err(), "{toml}");
        }
    }

    fn strict_config(rules: &str) -> Result<Config> {
        parse(&format!("strict = true\n[commands.cal]\nexecutable = \"/bin/echo\"\n{rules}\n"))
    }

    #[test]
    fn strict_mode_accepts_exact_globs_and_safe_regexes() {
        let c = strict_config(
            r#"
            allow = ["", "today", "events 2019-07"]
            allow_args = [{ args = ["month", { regex = '\d{4}(-\d{2})?' }] }]
            "#,
        )
        .unwrap();
        assert!(c.strict);
        assert!(c.authorize("cal", &argv(&["month", "2019-07"])).is_ok());
    }

    #[test]
    fn strict_mode_refuses_glob_wildcards() {
        for glob in ["list*", "?", "[0-9][0-9]", "{a,b}"] {
            let err = strict_config(&format!("allow = ['{glob}']")).unwrap_err().to_string();
            assert!(err.contains("command 'cal'") && err.contains(glob), "{glob}: {err}");
        }
    }

    #[test]
    fn strict_mode_refuses_regexes_that_can_match_whitespace_or_control() {
        for regex in [r".+", r"\S+", r"[^-]+", r"\d+\s\d+", r"[\x00-\x7f]"] {
            let rules = format!("allow_args = [{{ args = [{{ regex = '{regex}' }}] }}]");
            let err = strict_config(&rules).unwrap_err().to_string();
            assert!(err.contains("command 'cal'") && err.contains(regex), "{regex}: {err}");
        }
    }

    #[test]
    fn strict_mode_reports_every_violation() {
        let err = strict_config(
            r#"
            allow = ["a*", "b?"]
            allow_args = [{ args = [{ regex = '.' }] }]
            "#,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("refused 3 rule(s)"), "{err}");
    }

    #[test]
    fn strict_mode_is_off_by_default() {
        assert!(!config().strict);
    }

    #[test]
    fn invalid_glob_is_rejected_at_load() {
        let toml = r#"
            [commands.bad]
            executable = "/bin/echo"
            allow = ["["]
        "#;
        assert!(parse(toml).is_err());
    }
}
