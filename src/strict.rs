//! Strict mode: refuse rules that could let a request smuggle in extra
//! arguments or characters the config author didn't intend.
//!
//! - An `allow` glob may hold only exact text: no glob metacharacter at all.
//! - An `allow_args` regex may not be able to match any whitespace or control
//!   character.
//!
//! Both checks are conservative: they may refuse a rule that is in fact safe,
//! but never accept one that is not.

use regex_syntax::hir::{Class, ClassUnicode, Hir, HirKind};

use crate::rules::{ArgPattern, ArgRule};

/// Characters that give a glob any meaning beyond exact text. A backslash is
/// included because it only ever escapes one of the others.
const GLOB_METACHARACTERS: [char; 7] = ['*', '?', '[', ']', '{', '}', '\\'];

/// The characters an argument regex must not be able to match: Unicode
/// whitespace (`\s`, the same set as `char::is_whitespace`) and the control
/// characters (`\p{Cc}`, the same set as `char::is_control`), which include
/// newline and NUL.
const FORBIDDEN_CLASS: &str = r"[\s\p{Cc}]";

fn is_forbidden(c: char) -> bool {
    c.is_whitespace() || c.is_control()
}

/// Every strict-mode violation in one command's rules, as messages naming the
/// command and the offending rule.
pub fn violations(command: &str, globs: &[String], arg_patterns: &[ArgPattern]) -> Vec<String> {
    let glob_violations = globs.iter().filter_map(|glob| {
        glob_violation(glob)
            .map(|c| format!("command '{command}': allow glob '{glob}' contains '{c}'"))
    });

    let regex_violations = arg_patterns.iter().enumerate().flat_map(|(index, pattern)| {
        pattern.rules().iter().enumerate().filter_map(move |(position, rule)| {
            let ArgRule::Regex { source, .. } = rule else { return None };
            regex_violation(source).map(|problem| {
                format!(
                    "command '{command}': allow_args[{index}] argument {}: regex '{source}' {problem}",
                    position + 1
                )
            })
        })
    });

    glob_violations.chain(regex_violations).collect()
}

/// The first glob metacharacter in `glob`, if any.
fn glob_violation(glob: &str) -> Option<char> {
    glob.chars().find(|c| GLOB_METACHARACTERS.contains(c))
}

/// Why `source` is refused, if it is: usually a forbidden character it could
/// match.
///
/// Works on the regex's HIR (high-level intermediate representation, the
/// parsed and simplified form the regex crate compiles from). Every character
/// a match consumes comes from a literal or a character class in the HIR, so
/// if no literal and no class contains a forbidden character, no match can.
/// `.` and negated classes appear as classes, and case-insensitive flags are
/// already expanded into them, so they need no special handling.
///
/// A regex that fails to parse is refused too, though the config loader has
/// already rejected any regex the regex crate can't compile.
fn regex_violation(source: &str) -> Option<String> {
    let hir = match regex_syntax::parse(source) {
        Ok(hir) => hir,
        Err(e) => return Some(format!("could not be checked: {e}")),
    };
    first_forbidden_in(&hir, &forbidden_class())
        .map(|c| format!("can match {c:?} (whitespace or control character)"))
}

fn forbidden_class() -> ClassUnicode {
    let hir = regex_syntax::parse(FORBIDDEN_CLASS).expect("FORBIDDEN_CLASS is a valid regex");
    match hir.into_kind() {
        HirKind::Class(Class::Unicode(class)) => class,
        other => unreachable!("FORBIDDEN_CLASS parsed to {other:?}"),
    }
}

fn first_forbidden_in(hir: &Hir, forbidden: &ClassUnicode) -> Option<char> {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => None,
        HirKind::Literal(literal) => first_forbidden_in_literal(&literal.0),
        HirKind::Class(Class::Unicode(class)) => first_forbidden_in_class(class, forbidden),
        HirKind::Class(Class::Bytes(class)) => class
            .ranges()
            .iter()
            .find_map(|range| (range.start()..=range.end()).find_map(forbidden_byte)),
        HirKind::Repetition(repetition) => first_forbidden_in(&repetition.sub, forbidden),
        HirKind::Capture(capture) => first_forbidden_in(&capture.sub, forbidden),
        HirKind::Concat(parts) | HirKind::Alternation(parts) => {
            parts.iter().find_map(|part| first_forbidden_in(part, forbidden))
        }
    }
}

fn first_forbidden_in_literal(bytes: &[u8]) -> Option<char> {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.chars().find(|&c| is_forbidden(c)),
        Err(_) => bytes.iter().copied().find_map(forbidden_byte),
    }
}

fn first_forbidden_in_class(class: &ClassUnicode, forbidden: &ClassUnicode) -> Option<char> {
    let mut overlap = class.clone();
    overlap.intersect(forbidden);
    overlap.ranges().first().map(|range| range.start())
}

/// A byte (from a `(?-u)` byte class or literal) that could be, or be part of,
/// a forbidden character. Bytes from 0x80 up are refused because they can be
/// part of the UTF-8 encoding of a non-ASCII whitespace character such as
/// U+00A0 (no-break space).
fn forbidden_byte(byte: u8) -> Option<char> {
    let c = char::from(byte);
    (byte >= 0x80 || is_forbidden(c)).then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_class_agrees_with_char_predicates() {
        let class = forbidden_class();
        let in_class = |c: char| class.ranges().iter().any(|r| r.start() <= c && c <= r.end());
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            assert_eq!(in_class(c), is_forbidden(c), "disagreement on {c:?}");
        }
    }

    #[test]
    fn exact_globs_pass() {
        for glob in ["status", "events 2019-07", "", "--version", "a/b.c"] {
            assert_eq!(glob_violation(glob), None, "{glob}");
        }
    }

    #[test]
    fn globs_with_metacharacters_are_refused() {
        for glob in ["list*", "?", "[0-9]", "a]", "{a,b}", "b}", r"\*"] {
            assert!(glob_violation(glob).is_some(), "{glob}");
        }
    }

    #[test]
    fn safe_regexes_pass() {
        for source in [
            r"\d{4}(-\d{2})?",
            r"[0-9]{4}",
            r"[a-z]+",
            r"\w+",
            r"(?i)[a-z]+",
            r"^\d+$",
            r"2019|2020",
            r"[[:alnum:]]+",
            r"\p{L}+",
            r"",
        ] {
            assert_eq!(regex_violation(source), None, "{source}");
        }
    }

    #[test]
    fn regexes_that_can_match_forbidden_characters_are_refused() {
        for source in [
            r".",
            r".+",
            r"(?s).",
            r"\S+",
            r"\s",
            r"[^a]",
            r"[^\s]",
            r"a b",
            r"a\nb",
            r"\x00",
            r"[\t]",
            r"[ -~]",
            r"\p{Any}",
            r"\d+|.",
            r"(?-u:\x85)",
            r"(?-u:[\x00-\x7F])",
            r"\u{2028}",
            r"\u{A0}",
            r"(?x) a \  b",
        ] {
            assert!(regex_violation(source).is_some(), "{source}");
        }
    }

    #[test]
    fn violation_messages_name_the_command_and_rule() {
        let pattern = crate::rules::compile_for_test(&[r"\d+", r".*"]);
        let messages = violations("cal", &["events *".to_string()], &[pattern]);
        assert_eq!(messages.len(), 2, "{messages:?}");
        assert!(messages[0].contains("command 'cal'") && messages[0].contains("'events *'"));
        assert!(messages[1].contains("allow_args[0] argument 2") && messages[1].contains("'.*'"));
    }
}
