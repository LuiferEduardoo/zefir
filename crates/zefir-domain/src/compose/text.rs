//! Interpolation of variables that remembers where credentials went.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use zeroize::Zeroizing;

use crate::migration::looks_like_secret;

/// How deep defaults may nest (`${A:-${B:-${C}}}` nests twice).
pub const MAX_NESTED_DEFAULTS: usize = 8;

/// A value after interpolation. `Debug` never prints it.
#[derive(Clone, Default)]
pub struct Text {
    value: Zeroizing<String>,
    sensitive: bool,
    sources: BTreeSet<String>,
}

impl Text {
    /// Text that no variable went into.
    #[must_use]
    pub fn literal(value: impl Into<String>) -> Self {
        Self {
            value: Zeroizing::new(value.into()),
            ..Self::default()
        }
    }

    /// The value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.value
    }

    /// Whether a variable that looks like a credential went into it.
    #[must_use]
    pub const fn is_sensitive(&self) -> bool {
        self.sensitive
    }

    /// The names of the variables that went into it.
    #[must_use]
    pub const fn sources(&self) -> &BTreeSet<String> {
        &self.sources
    }

    fn append(&mut self, other: &Self) {
        self.value.push_str(&other.value);
        self.sensitive |= other.sensitive;
        self.sources.extend(other.sources.iter().cloned());
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Text")
            .field("len", &self.value.len())
            .field("sensitive", &self.sensitive)
            .field("sources", &self.sources)
            .finish()
    }
}

/// The variables interpolation can use.
#[derive(Debug, Clone, Default)]
pub struct Variables(BTreeMap<String, Text>);

impl Variables {
    /// No variable.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets a variable. It is sensitive if its value already was, or if its
    /// name or its value looks like a credential.
    pub fn insert(&mut self, name: impl Into<String>, mut value: Text) {
        let name = name.into();
        value.sensitive |= looks_like_secret(&name, value.as_str());
        self.0.insert(name, value);
    }

    /// The value of a variable, if it is set.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Text> {
        self.0.get(name)
    }

    /// Marks a variable as sensitive, if it is set and not empty.
    pub fn mark_sensitive(&mut self, name: &str) {
        if let Some(text) = self.0.get_mut(name) {
            text.sensitive |= !text.value.is_empty();
        }
    }
}

/// How much text interpolation may still produce. A small file can repeat a
/// long variable many times over.
#[derive(Debug)]
pub struct Budget(usize);

impl Budget {
    /// Allows `bytes` of text.
    #[must_use]
    pub const fn new(bytes: usize) -> Self {
        Self(bytes)
    }

    /// Spends `bytes` on text that is taken as it is.
    pub(super) fn take_text(&mut self, bytes: usize) -> Result<(), TextError> {
        self.take(bytes)
    }

    fn take(&mut self, bytes: usize) -> Result<(), TextError> {
        self.0 = self.0.checked_sub(bytes).ok_or(TextError::TooLong)?;
        Ok(())
    }
}

/// Why a value could not be interpolated. It names variables, never values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TextError {
    /// `${` without a name or an end, or an operator Compose does not know.
    #[error("the `$` expression is malformed; write `$$` for a dollar sign")]
    Malformed,
    /// The variable is not set and has no default.
    #[error("variable `{0}` is not set and has no default")]
    Unset(String),
    /// `${NAME:?message}` without a value.
    #[error("variable `{name}` is required: {message}")]
    Required {
        /// The variable.
        name: String,
        /// The message, as written in the file.
        message: String,
    },
    /// More than [`MAX_NESTED_DEFAULTS`] nested defaults.
    #[error("defaults nest too deeply")]
    TooDeep,
    /// The [`Budget`] is spent.
    #[error("the file grows too large once its variables are replaced")]
    TooLong,
}

/// Replaces `$NAME`, `${NAME}` and the forms with `:-`, `-`, `:+`, `+`, `:?` and
/// `?` in `text`; `$$` is a dollar sign.
///
/// Unlike Compose, a variable that is not set and has no default is an error
/// rather than an empty string.
///
/// # Errors
///
/// A [`TextError`].
pub fn interpolate(
    text: &str,
    variables: &Variables,
    budget: &mut Budget,
) -> Result<Text, TextError> {
    expand(text, variables, budget, 0)
}

fn expand(
    text: &str,
    variables: &Variables,
    budget: &mut Budget,
    depth: usize,
) -> Result<Text, TextError> {
    if depth > MAX_NESTED_DEFAULTS {
        return Err(TextError::TooDeep);
    }
    let mut out = Text::default();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        push(&mut out, &rest[..at], budget)?;
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('$') {
            push(&mut out, "$", budget)?;
            rest = after;
        } else if let Some(after) = rest.strip_prefix('{') {
            let end = closing_brace(after).ok_or(TextError::Malformed)?;
            let value = expression(&after[..end], variables, budget, depth)?;
            budget.take(value.as_str().len())?;
            out.append(&value);
            rest = &after[end + 1..];
        } else {
            let name = &rest[..name_len(rest)];
            if name.is_empty() {
                // `$1`, `$-` or a final `$`: kept as it is.
                push(&mut out, "$", budget)?;
            } else {
                let value = variables
                    .get(name)
                    .ok_or_else(|| TextError::Unset(name.to_owned()))?;
                budget.take(value.as_str().len())?;
                out.append(value);
                out.sources.insert(name.to_owned());
                rest = &rest[name.len()..];
            }
        }
    }
    push(&mut out, rest, budget)?;
    Ok(out)
}

fn push(out: &mut Text, text: &str, budget: &mut Budget) -> Result<(), TextError> {
    budget.take(text.len())?;
    out.value.push_str(text);
    Ok(())
}

/// The inside of `${…}`.
fn expression(
    inside: &str,
    variables: &Variables,
    budget: &mut Budget,
    depth: usize,
) -> Result<Text, TextError> {
    let (name, rest) = inside.split_at(name_len(inside));
    if name.is_empty() {
        return Err(TextError::Malformed);
    }
    let set = variables.get(name);
    let filled = set.filter(|value| !value.as_str().is_empty());
    let nested = |text: &str, budget: &mut Budget| expand(text, variables, budget, depth + 1);
    let mut out = Text::default();
    let used = |value: &Text| {
        let mut value = value.clone();
        value.sources.insert(name.to_owned());
        value
    };
    if rest.is_empty() {
        return set
            .map(used)
            .ok_or_else(|| TextError::Unset(name.to_owned()));
    }
    let (value, operator, argument) = if let Some(rest) = rest.strip_prefix(':') {
        let operator = rest.chars().next().ok_or(TextError::Malformed)?;
        (filled, operator, &rest[operator.len_utf8()..])
    } else {
        let operator = rest.chars().next().ok_or(TextError::Malformed)?;
        (set, operator, &rest[operator.len_utf8()..])
    };
    match (operator, value) {
        ('-' | '?', Some(value)) => Ok(used(value)),
        ('-', None) => {
            out.append(&nested(argument, budget)?);
            // `${DB_PASSWORD:-changeme}` is a password too.
            out.sensitive |= looks_like_secret(name, out.as_str());
            Ok(out)
        }
        ('?', None) => Err(TextError::Required {
            name: name.to_owned(),
            message: argument.to_owned(),
        }),
        ('+', Some(_)) => nested(argument, budget),
        ('+', None) => Ok(out),
        _ => Err(TextError::Malformed),
    }
}

/// The length of the variable name `text` starts with.
fn name_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    if bytes.first().is_none_or(u8::is_ascii_digit) {
        return 0;
    }
    bytes
        .iter()
        .position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .unwrap_or(bytes.len())
}

/// Where the `}` is that closes a brace opened just before `text`.
fn closing_brace(text: &str) -> Option<usize> {
    let mut open = 0_usize;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'{' => open += 1,
            b'}' if open == 0 => return Some(at),
            b'}' => open -= 1,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn variables() -> Variables {
        let mut variables = Variables::new();
        for (name, value) in [
            ("SET", "val"),
            ("EMP", ""),
            ("DB_PASS", "hunter2"),
            ("USER", "app"),
        ] {
            variables.insert(name, Text::literal(value));
        }
        variables
    }

    fn eval(text: &str) -> Result<Text, TextError> {
        interpolate(text, &variables(), &mut Budget::new(10_000))
    }

    #[test]
    fn matches_what_docker_compose_does() {
        // Recorded from `docker compose config` 5.1.3.
        for (text, expected) in [
            ("${SET}.x$SET-y", "val.xval-y"),
            ("a$1b$ c", "a$1b$ c"),
            ("$$HOME", "$HOME"),
            ("$SET$SET ${SET}x $-x $ $$$SET", "valval valx $-x $ $val"),
            (r#"${NOPE:-{"x":1}}"#, r#"{"x":1}"#),
            ("${NOPE:-a}b}", "ab}"),
            ("${NOPE:-$$x}", "$x"),
            ("${NOPE:-${EMP:-deep}}", "deep"),
            ("${EMP-notused}|${EMP:-used}", "|used"),
            ("${SET:+${EMP:-alt}}|${NOPE+x}|", "alt||"),
            ("${NOPE-}", ""),
            ("${NOPE:-a:-b}", "a:-b"),
            ("${NOPE:-with space ? and + }", "with space ? and + "),
            ("ñ${SET}ñ$", "ñvalñ$"),
        ] {
            assert_eq!(eval(text).unwrap().as_str(), expected, "{text}");
        }
        for bad in [
            "${}",
            "${1X}",
            "${NOPE:=z}",
            "${ SET }",
            "${SET",
            "${SET/a/b}",
            "${SET:}",
            "${SET:ñ}",
        ] {
            assert_eq!(eval(bad).unwrap_err(), TextError::Malformed, "{bad}");
        }
    }

    #[test]
    fn a_variable_without_a_value_is_an_error() {
        assert_eq!(eval("$NOPE").unwrap_err(), TextError::Unset("NOPE".into()));
        assert_eq!(
            eval("${NOPE}").unwrap_err(),
            TextError::Unset("NOPE".into())
        );
        assert_eq!(eval("[${EMP}]").unwrap().as_str(), "[]");
        // The message is shown as written: interpolating it could reveal a value.
        let required = TextError::Required {
            name: "EMP".into(),
            message: "set $DB_PASS".into(),
        };
        assert_eq!(eval("${EMP:?set $DB_PASS}").unwrap_err(), required);
        assert_eq!(eval("${EMP?unused}").unwrap().as_str(), "");
    }

    #[test]
    fn credentials_are_followed() {
        for text in [
            "$DB_PASS",
            "postgres://$USER:${DB_PASS}@db/app",
            "${NOPE:-$DB_PASS}",
            "${SET:+$DB_PASS}",
            "${API_TOKEN:-changeme}",
        ] {
            assert!(eval(text).unwrap().is_sensitive(), "{text}");
        }
        for text in ["$USER", "${API_TOKEN:-}", "${DB_PASS:+yes}", "$$DB_PASS"] {
            assert!(!eval(text).unwrap().is_sensitive(), "{text}");
        }
        let sources = eval("${SET}${NOPE:-$USER}").unwrap();
        assert_eq!(
            sources.sources().iter().collect::<Vec<_>>(),
            ["SET", "USER"]
        );
    }

    #[test]
    fn a_marked_variable_is_sensitive_wherever_it_goes() {
        let mut variables = variables();
        assert!(!variables.get("USER").unwrap().is_sensitive());
        variables.mark_sensitive("USER");
        variables.mark_sensitive("NOPE");
        let text = interpolate("x$USER", &variables, &mut Budget::new(100)).unwrap();
        assert!(text.is_sensitive());
    }

    #[test]
    fn growth_and_nesting_are_bounded() {
        let mut variables = Variables::new();
        variables.insert("BIG", Text::literal("x".repeat(1_000)));
        let text = "$BIG".repeat(100);
        assert_eq!(
            interpolate(&text, &variables, &mut Budget::new(50_000)).unwrap_err(),
            TextError::TooLong
        );
        let nested = |depth: usize| format!("{}x{}", "${A:-".repeat(depth), "}".repeat(depth));
        assert_eq!(eval(&nested(MAX_NESTED_DEFAULTS)).unwrap().as_str(), "x");
        assert_eq!(
            eval(&nested(MAX_NESTED_DEFAULTS + 1)).unwrap_err(),
            TextError::TooDeep
        );
        assert_eq!(eval(&nested(20_000)).unwrap_err(), TextError::TooDeep);
    }

    proptest! {
        #[test]
        fn never_panics_nor_prints_a_value(text in r"[${}:?+\-A-Z_a-zñ ]{0,40}") {
            let outcome = eval(&text);
            let printed = format!("{outcome:?}");
            prop_assert!(!printed.contains("hunter2"));
            if let Err(err) = outcome {
                prop_assert!(!err.to_string().contains("hunter2"));
            }
        }

        #[test]
        fn text_without_dollars_is_unchanged(text in "[^$]{0,60}") {
            let outcome = eval(&text).unwrap();
            prop_assert_eq!(outcome.as_str(), text);
        }
    }
}
