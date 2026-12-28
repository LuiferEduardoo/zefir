//! The `.env` format of Compose.

use zeroize::Zeroizing;

use super::text::{Budget, Text, TextError, Variables, interpolate};

/// How an env file is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EnvFormat {
    /// Quotes, comments, escapes and variables.
    #[default]
    Compose,
    /// `format: raw`: everything after the `=` is the value.
    Raw,
}

/// A variable of an env file.
#[derive(Debug, Clone)]
pub struct EnvLine {
    /// Its name.
    pub name: String,
    /// Its value; `None` for a name alone, which takes its value from outside
    /// the file.
    pub value: Option<Text>,
    /// Its line, from 1.
    pub line: usize,
}

/// Why an env file cannot be read. It never quotes the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {problem}")]
pub struct EnvFileError {
    /// The line, from 1.
    pub line: usize,
    /// What is wrong with it.
    pub problem: EnvFileProblem,
}

/// What is wrong with a line of an env file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnvFileProblem {
    /// Nothing before the `=`, or a name with spaces.
    #[error("expected NAME=value")]
    Name,
    /// The closing quote is missing.
    #[error("the quoted value has no end")]
    Unterminated,
    /// Something other than a comment after the closing quote.
    #[error("unexpected text after the closing quote")]
    Trailing,
    /// A variable in the value.
    #[error(transparent)]
    Text(#[from] TextError),
}

/// Reads an env file.
///
/// A value may use the variables of `outer` and those above it in the file;
/// `outer` wins, as in Compose.
///
/// # Errors
///
/// An [`EnvFileError`] at the first line that cannot be read.
pub fn parse_env_file(
    text: &str,
    format: EnvFormat,
    outer: &Variables,
    budget: &mut Budget,
) -> Result<Vec<EnvLine>, EnvFileError> {
    let text = Zeroizing::new(text.trim_start_matches('\u{feff}').replace("\r\n", "\n"));
    let mut variables = outer.clone();
    let mut lines = Vec::new();
    let mut rest = text.as_str();
    let mut line = 1;
    while !rest.is_empty() {
        let (first, after) = rest.split_once('\n').unwrap_or((rest, ""));
        let fail = |problem: EnvFileProblem| EnvFileError { line, problem };
        let trimmed = first.trim_start();
        if trimmed.trim_end().is_empty() || trimmed.starts_with('#') {
            rest = after;
            line += 1;
            continue;
        }
        let (name, value) = split_name(trimmed, format).map_err(fail)?;
        let mut taken = first.len();
        let value = match value {
            None => None,
            Some(value) if format == EnvFormat::Raw => {
                budget.take_text(value.len()).map_err(|e| fail(e.into()))?;
                Some(Text::literal(value))
            }
            Some(value) => {
                // Quoted values may span lines, so they are read from `rest`.
                let start = first.len() - value.len();
                let (template, end) = read_value(&rest[start..]).map_err(fail)?;
                taken = start + end;
                Some(match template {
                    Template::Literal(text) => {
                        budget.take_text(text.len()).map_err(|e| fail(e.into()))?;
                        Text::literal(text)
                    }
                    Template::Interpolated(text) => {
                        interpolate(&text, &variables, budget).map_err(|e| fail(e.into()))?
                    }
                })
            }
        };
        if let Some(value) = &value
            && outer.get(name).is_none()
        {
            variables.insert(name, value.clone());
        }
        lines.push(EnvLine {
            name: name.to_owned(),
            value,
            line,
        });
        let used = &rest[..taken];
        line += used.matches('\n').count() + 1;
        rest = rest[taken..].strip_prefix('\n').unwrap_or("");
    }
    Ok(lines)
}

/// The name of a line and what follows its `=` (or `:`, which Compose also
/// accepts).
fn split_name(line: &str, format: EnvFormat) -> Result<(&str, Option<&str>), EnvFileProblem> {
    let line = match line.strip_prefix("export") {
        Some(rest) if format == EnvFormat::Compose && rest.starts_with([' ', '\t']) => {
            rest.trim_start()
        }
        _ => line,
    };
    let separators: &[char] = match format {
        EnvFormat::Compose => &['=', ':'],
        EnvFormat::Raw => &['='],
    };
    let (name, value) = match line.find(separators) {
        Some(at) => (&line[..at], Some(&line[at + 1..])),
        // A name alone may be followed by a comment.
        None => (line.split(" #").next().unwrap_or(line), None),
    };
    let name = name.trim();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return Err(EnvFileProblem::Name);
    }
    Ok((name, value))
}

enum Template {
    Literal(String),
    Interpolated(Zeroizing<String>),
}

/// Reads the value `text` starts with; returns it and how much of `text` it
/// took, up to its line break.
fn read_value(text: &str) -> Result<(Template, usize), EnvFileProblem> {
    let line_end = |from: usize| text[from..].find('\n').map_or(text.len(), |at| from + at);
    let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
    let Some(quote @ ('"' | '\'')) = text[lead..].chars().next() else {
        let end = line_end(0);
        let line = &text[..end];
        let comment = line
            .char_indices()
            .find(|(at, c)| *c == '#' && line[..*at].ends_with([' ', '\t']))
            .map_or(line.len(), |(at, _)| at);
        let value = Zeroizing::new(line[..comment].trim().to_owned());
        return Ok((Template::Interpolated(value), end));
    };
    let start = lead + 1;
    let mut value = Zeroizing::new(String::new());
    let mut chars = text[start..].char_indices();
    let close = loop {
        let (at, c) = chars.next().ok_or(EnvFileProblem::Unterminated)?;
        if c == quote {
            break start + at;
        }
        if c != '\\' {
            value.push(c);
            continue;
        }
        let (_, escaped) = chars.next().ok_or(EnvFileProblem::Unterminated)?;
        match (quote, escaped) {
            ('\'', '\'') => value.push('\''),
            ('"', '"') => value.push('"'),
            ('"', '\\') => value.push('\\'),
            ('"', 'n') => value.push('\n'),
            ('"', 'r') => value.push('\r'),
            ('"', 't') => value.push('\t'),
            // Interpolation turns it back into one dollar sign.
            ('"', '$') => value.push_str("$$"),
            (_, other) => {
                value.push('\\');
                value.push(other);
            }
        }
    };
    let end = line_end(close + 1);
    let tail = text[close + 1..end].trim();
    if !tail.is_empty() && !tail.starts_with('#') {
        return Err(EnvFileProblem::Trailing);
    }
    let template = if quote == '\'' {
        Template::Literal(std::mem::take(&mut *value))
    } else {
        Template::Interpolated(value)
    };
    Ok((template, end))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn outer() -> Variables {
        let mut variables = Variables::new();
        variables.insert("SET", Text::literal("dotenv"));
        variables
    }

    fn parse(text: &str, format: EnvFormat) -> Result<Vec<EnvLine>, EnvFileError> {
        parse_env_file(text, format, &outer(), &mut Budget::new(10_000))
    }

    fn values(text: &str, format: EnvFormat) -> Vec<(String, Option<String>)> {
        parse(text, format)
            .unwrap()
            .into_iter()
            .map(|l| (l.name, l.value.map(|v| v.as_str().to_owned())))
            .collect()
    }

    #[test]
    fn matches_what_docker_compose_does() {
        // Recorded from `docker compose config` 5.1.3, with SET=dotenv in `.env`.
        let file = r#"# comment
SET=fromfile
SEEN=$SET
ONLYA=aval
KEYONLY
COL: colon
SP = spaced 
TAB=	tab	x
HASH=a#b #c
SQ='a\'b' # c
DQE="q\"q \$SET $SET \\ \z"
DEF=${NOPE:-dd}
JS={"a": 1}
UNQ=it's "fine"
DOL=pa$$word
DOL2='pa$word'
BS=a\nb
EMPQ=""
EMP=
MULTI="l1
l2"
FROMA=$ONLYA
export EXP1=1
"#;
        let expected = [
            ("SET", Some("fromfile")),
            ("SEEN", Some("dotenv")),
            ("ONLYA", Some("aval")),
            ("KEYONLY", None),
            ("COL", Some("colon")),
            ("SP", Some("spaced")),
            ("TAB", Some("tab\tx")),
            ("HASH", Some("a#b")),
            ("SQ", Some("a'b")),
            ("DQE", Some("q\"q $SET dotenv \\ \\z")),
            ("DEF", Some("dd")),
            ("JS", Some("{\"a\": 1}")),
            ("UNQ", Some("it's \"fine\"")),
            ("DOL", Some("pa$word")),
            ("DOL2", Some("pa$word")),
            ("BS", Some("a\\nb")),
            ("EMPQ", Some("")),
            ("EMP", Some("")),
            ("MULTI", Some("l1\nl2")),
            ("FROMA", Some("aval")),
            ("EXP1", Some("1")),
        ];
        let expected: Vec<_> = expected
            .map(|(k, v)| (k.to_owned(), v.map(str::to_owned)))
            .into();
        assert_eq!(values(file, EnvFormat::Compose), expected);
        // The same with Windows line breaks and a byte order mark.
        let windows = format!("\u{feff}{}", file.replace('\n', "\r\n"));
        assert_eq!(values(&windows, EnvFormat::Compose), expected);
    }

    #[test]
    fn raw_files_are_taken_as_they_are() {
        let file = "R1=\"quoted\"\nR2=$SET #c\n# c\nR3= sp \nR4\nR5=a=b:c\n";
        assert_eq!(
            values(file, EnvFormat::Raw),
            [
                ("R1", Some("\"quoted\"")),
                ("R2", Some("$SET #c")),
                ("R3", Some(" sp ")),
                ("R4", None),
                ("R5", Some("a=b:c")),
            ]
            .map(|(k, v)| (k.to_owned(), v.map(str::to_owned)))
        );
    }

    #[test]
    fn errors_have_the_line_and_never_the_text() {
        for (file, line, problem) in [
            ("A=1\nBAD KEY=2\n", 2, EnvFileProblem::Name),
            ("=hunter2\n", 1, EnvFileProblem::Name),
            ("\n\nA=\"hunter2\nB=2\n", 3, EnvFileProblem::Unterminated),
            ("A='x'hunter2\n", 1, EnvFileProblem::Trailing),
            (
                "A=\"1\n2\"\nB=pa$word\n",
                3,
                TextError::Unset("word".into()).into(),
            ),
        ] {
            let err = parse(file, EnvFormat::Compose).unwrap_err();
            assert_eq!(err, EnvFileError { line, problem }, "{file:?}");
            assert!(!err.to_string().contains("hunter2"));
        }
    }

    #[test]
    fn credentials_are_followed_between_variables() {
        let lines = parse(
            "DB_PASS=x\nURL=http://$DB_PASS\nPLAIN=1\n",
            EnvFormat::Compose,
        )
        .unwrap();
        let sensitive: Vec<bool> = lines
            .iter()
            .map(|l| l.value.as_ref().unwrap().is_sensitive())
            .collect();
        // The name of the first one is judged by whoever stores it.
        assert_eq!(sensitive, [false, true, false]);
    }

    proptest! {
        #[test]
        fn never_panics(text in "[A-Z$='\"\\\\#\n\r\t :{}ñ-]{0,60}") {
            let _ = parse(&text, EnvFormat::Compose);
            let _ = parse(&text, EnvFormat::Raw);
        }

        #[test]
        fn single_quotes_keep_any_text(value in "[^'\\\\\r]{0,40}") {
            let lines = values(&format!("A='{value}'\n"), EnvFormat::Compose);
            prop_assert_eq!(lines[0].1.as_deref(), Some(value.as_str()));
        }
    }
}
