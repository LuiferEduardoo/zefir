//! Reading the YAML of a Docker Compose file into the tree the domain plans from
//! ([`zefir_domain::compose`]).
//!
//! The file is untrusted. Nothing in it is opened, followed or run, and its size
//! is bounded before anything is copied. Errors are a [`Code`] and a line: the
//! scanner's own messages can contain characters of the file.
//!
//! This is the only module that touches `saphyr-parser`, which changes its API
//! between minor versions.

use std::collections::{HashMap, HashSet};

use saphyr_parser::{Event, Parser, ScalarStyle, ScanError, Span, StrInput, Tag};
use zefir_domain::compose::{Code, Entry, Finding, Level, Node, NodeValue};

/// The largest Compose file, in bytes.
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// The largest env file, in bytes.
pub const MAX_ENV_FILE_BYTES: usize = 64 * 1024;
/// The most env files.
pub const MAX_ENV_FILES: usize = 20;
/// How deep the file may nest, aliases included.
const MAX_DEPTH: usize = 32;
/// The most nodes, aliases included.
const MAX_NODES: usize = 20_000;
/// The most text in keys and values, aliases included.
const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// Why a file cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlError {
    code: Code,
    line: Option<usize>,
}

impl From<YamlError> for Finding {
    fn from(error: YamlError) -> Self {
        let finding = Self::new(Level::Blocker, error.code);
        match error.line {
            Some(line) => finding.at(line),
            None => finding,
        }
    }
}

const fn error(code: Code, line: usize) -> YamlError {
    YamlError {
        code,
        line: Some(line),
    }
}

/// Reads the only document of `text`.
///
/// # Errors
///
/// A [`YamlError`] for invalid YAML, what Compose files do not need (several
/// documents, custom tags, keys that are not text), repeated keys and files that
/// nest or grow too much.
pub fn read_yaml(text: &str) -> Result<Node, YamlError> {
    let mut reader = Reader {
        parser: Parser::new_from_str(text.trim_start_matches('\u{feff}')),
        anchors: HashMap::new(),
        size: Size::default(),
    };
    let mut root = None;
    loop {
        let (event, line) = reader.next()?;
        match event {
            Event::StreamStart | Event::Nothing | Event::DocumentEnd => {}
            Event::DocumentStart(_) if root.is_none() => {}
            Event::DocumentStart(_) => return Err(error(Code::YamlUnsupported, line)),
            Event::StreamEnd => return Ok(root.unwrap_or_else(|| Node::scalar("", false, 1))),
            event => root = Some(reader.node(event, line, 0)?.0),
        }
    }
}

/// How much a node takes with everything below it.
#[derive(Debug, Clone, Copy, Default)]
struct Size {
    nodes: usize,
    bytes: usize,
    depth: usize,
}

struct Reader<'t> {
    parser: Parser<'t, StrInput<'t>>,
    anchors: HashMap<usize, (Node, Size)>,
    /// Of what was read so far; its depth is not used.
    size: Size,
}

impl<'t> Reader<'t> {
    fn next(&mut self) -> Result<(Event<'t>, usize), YamlError> {
        let next: Option<Result<(Event<'t>, Span), ScanError>> = self.parser.next();
        match next {
            Some(Ok((event, span))) => Ok((event, span.start.line())),
            Some(Err(e)) => Err(error(Code::YamlSyntax, e.marker().line())),
            None => Err(YamlError {
                code: Code::YamlSyntax,
                line: None,
            }),
        }
    }

    /// Counts what is about to be kept.
    fn count(&mut self, nodes: usize, bytes: usize, line: usize) -> Result<(), YamlError> {
        self.size.nodes = self.size.nodes.saturating_add(nodes);
        self.size.bytes = self.size.bytes.saturating_add(bytes);
        if self.size.nodes > MAX_NODES || self.size.bytes > MAX_TEXT_BYTES {
            return Err(error(Code::YamlTooComplex, line));
        }
        Ok(())
    }

    /// The node `event` starts, at `depth` levels below the document.
    fn node(
        &mut self,
        event: Event<'t>,
        line: usize,
        depth: usize,
    ) -> Result<(Node, Size), YamlError> {
        if depth > MAX_DEPTH {
            return Err(error(Code::YamlTooComplex, line));
        }
        let (node, size, anchor) = match event {
            Event::Scalar(text, style, anchor, tag) => {
                let text_tag = check_tag(tag.as_deref(), line)?;
                self.count(1, text.len(), line)?;
                let size = Size {
                    nodes: 1,
                    bytes: text.len(),
                    depth: 0,
                };
                let quoted = style != ScalarStyle::Plain || text_tag;
                (Node::scalar(text.into_owned(), quoted, line), size, anchor)
            }
            Event::Alias(anchor) => {
                let Some(&(_, size)) = self.anchors.get(&anchor) else {
                    return Err(error(Code::YamlUnsupported, line));
                };
                // Before copying: a few bytes of aliases can stand for gigabytes.
                self.count(size.nodes, size.bytes, line)?;
                if depth + size.depth > MAX_DEPTH {
                    return Err(error(Code::YamlTooComplex, line));
                }
                return Ok((self.anchors[&anchor].0.clone(), size));
            }
            Event::SequenceStart(anchor, tag) => {
                check_tag(tag.as_deref(), line)?;
                let (node, size) = self.sequence(line, depth)?;
                (node, size, anchor)
            }
            Event::MappingStart(anchor, tag) => {
                check_tag(tag.as_deref(), line)?;
                let (node, size) = self.mapping(line, depth)?;
                (node, size, anchor)
            }
            _ => return Err(error(Code::YamlSyntax, line)),
        };
        if anchor > 0 {
            // The copy counts too.
            self.count(size.nodes, size.bytes, line)?;
            self.anchors.insert(anchor, (node.clone(), size));
        }
        Ok((node, size))
    }

    fn sequence(&mut self, line: usize, depth: usize) -> Result<(Node, Size), YamlError> {
        self.count(1, 0, line)?;
        let mut total = Size {
            nodes: 1,
            ..Size::default()
        };
        let mut items = Vec::new();
        loop {
            let (event, line) = self.next()?;
            if matches!(event, Event::SequenceEnd) {
                break;
            }
            let (item, size) = self.node(event, line, depth + 1)?;
            total = total.with(size);
            items.push(item);
        }
        let value = NodeValue::List(items);
        Ok((Node { value, line }, total))
    }

    fn mapping(&mut self, line: usize, depth: usize) -> Result<(Node, Size), YamlError> {
        self.count(1, 0, line)?;
        let mut total = Size {
            nodes: 1,
            ..Size::default()
        };
        let mut entries: Vec<Entry> = Vec::new();
        let mut keys: HashSet<String> = HashSet::new();
        let mut merged: Option<Vec<Entry>> = None;
        loop {
            let (event, line) = self.next()?;
            if matches!(event, Event::MappingEnd) {
                break;
            }
            let (key, size) = self.node(event, line, depth + 1)?;
            total = total.with(size);
            let NodeValue::Scalar(key) = key.value else {
                return Err(error(Code::YamlUnsupported, line));
            };
            let (event, value_line) = self.next()?;
            let (value, size) = self.node(event, value_line, depth + 1)?;
            total = total.with(size);
            if !key.quoted && key.text.as_str() == "<<" {
                if merged.is_some() {
                    return Err(error(Code::YamlDuplicateKey, line));
                }
                merged = Some(merge_sources(value).ok_or(error(Code::YamlUnsupported, line))?);
                continue;
            }
            if !keys.insert(key.text.to_string()) {
                return Err(error(Code::YamlDuplicateKey, line));
            }
            entries.push(Entry {
                key: key.text.to_string(),
                line,
                value,
            });
        }
        // What the mapping says itself wins, then the first merged one.
        for entry in merged.into_iter().flatten() {
            if keys.insert(entry.key.clone()) {
                entries.push(entry);
            }
        }
        let value = NodeValue::Map(entries);
        Ok((Node { value, line }, total))
    }
}

impl Size {
    /// This one with a child added.
    fn with(self, child: Self) -> Self {
        Self {
            nodes: self.nodes + child.nodes,
            bytes: self.bytes + child.bytes,
            depth: self.depth.max(child.depth + 1),
        }
    }
}

/// The entries `<<` brings in: those of a mapping, or of a list of them.
fn merge_sources(node: Node) -> Option<Vec<Entry>> {
    match node.value {
        NodeValue::Map(entries) => Some(entries),
        NodeValue::List(items) => {
            let mut all = Vec::new();
            for item in items {
                let NodeValue::Map(entries) = item.value else {
                    return None;
                };
                all.extend(entries);
            }
            Some(all)
        }
        NodeValue::Scalar(_) => None,
    }
}

/// Whether a tag makes a value text. Tags outside of YAML's core, such as
/// Compose's `!reset`, are errors.
fn check_tag(tag: Option<&Tag>, line: usize) -> Result<bool, YamlError> {
    match tag {
        None => Ok(false),
        Some(tag) if tag.is_yaml_core_schema() => match tag.suffix.as_str() {
            "str" => Ok(true),
            "map" | "seq" | "int" | "float" | "bool" | "null" => Ok(false),
            _ => Err(error(Code::YamlUnsupported, line)),
        },
        Some(_) => Err(error(Code::YamlUnsupported, line)),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn fails(text: &str) -> (Code, Option<usize>) {
        let error = read_yaml(text).unwrap_err();
        (error.code, error.line)
    }

    fn text<'n>(node: &'n Node, path: &[&str]) -> &'n str {
        let node = path.iter().fold(node, |node, key| node.get(key).unwrap());
        match &node.value {
            NodeValue::Scalar(scalar) => &scalar.text,
            other => panic!("not a scalar: {other:?}"),
        }
    }

    #[test]
    fn lines_and_quotes_are_kept() {
        let node =
            read_yaml("\u{feff}a: 0755\nb:\n  - \"0755\"\n  - !!str 1\n  - |\n    x\n").unwrap();
        let entries = node.as_map().unwrap();
        assert_eq!((entries[0].line, entries[1].line), (1, 2));
        let NodeValue::List(items) = &entries[1].value.value else {
            panic!("a list");
        };
        let quoted: Vec<(usize, bool)> = items
            .iter()
            .map(|item| match &item.value {
                NodeValue::Scalar(s) => (item.line, s.quoted),
                _ => panic!("a scalar"),
            })
            .collect();
        assert_eq!(quoted[..2], [(3, true), (4, true)]);
        assert!(quoted[2].1);
        assert_eq!(text(&node, &["a"]), "0755");
        assert!(read_yaml("").unwrap().is_null());
        assert!(read_yaml("# nothing\n").unwrap().is_null());
    }

    #[test]
    fn anchors_and_merges_follow_yaml() {
        let node = read_yaml(
            "x-a: &a {k: 1, only: a}\nx-b: &b {k: 2, b: b}\none:\n  <<: [*a, *b]\n  own: 1\ntwo:\n  k: 3\n  <<: *b\nthree: *a\n",
        )
        .unwrap();
        assert_eq!(text(&node, &["one", "k"]), "1");
        assert_eq!(text(&node, &["one", "b"]), "b");
        assert_eq!(text(&node, &["two", "k"]), "3");
        assert_eq!(text(&node, &["three", "only"]), "a");
        // A quoted `<<` is a key like any other.
        assert_eq!(text(&read_yaml("\"<<\": x\n").unwrap(), &["<<"]), "x");
    }

    #[test]
    fn what_compose_files_do_not_need_is_refused() {
        for (yaml, code, line) in [
            ("a: 1\na: 2\n", Code::YamlDuplicateKey, 2),
            ("a:\n  b: 1\n  \"b\": 2\n", Code::YamlDuplicateKey, 3),
            ("a: 1\n---\nb: 1\n", Code::YamlUnsupported, 2),
            ("a: !reset null\n", Code::YamlUnsupported, 1),
            ("a: !!binary aGk=\n", Code::YamlUnsupported, 1),
            ("a: 1\n? [b]\n: 1\n", Code::YamlUnsupported, 2),
            ("a:\n  <<: text\n", Code::YamlUnsupported, 2),
            ("a:\n\t- b\n", Code::YamlSyntax, 2),
            ("a: *nope\n", Code::YamlSyntax, 1),
            ("a: [1, 2\n", Code::YamlSyntax, 2),
        ] {
            let (found, at) = fails(yaml);
            assert_eq!(found, code, "{yaml:?}");
            assert!(
                at.is_some_and(|at| at.abs_diff(line) <= 1),
                "{yaml:?} {at:?}"
            );
        }
    }

    #[test]
    fn hostile_files_stop_early() {
        let lines = |n: usize, line: &dyn Fn(usize) -> String| -> String {
            (0..n).map(line).collect::<Vec<_>>().concat()
        };
        let bomb = lines(10, &|i| {
            let item = i
                .checked_sub(1)
                .map_or("x".to_owned(), |i| format!("*a{i}"));
            format!("a{i}: &a{i} [{}]\n", vec![item; 10].join(", "))
        });
        // Few nodes, but each a copy of a long text.
        let long = format!(
            "a: &a \"{}\"\nb: [{}]\n",
            "x".repeat(100_000),
            vec!["*a"; 15_000].join(",")
        );
        // Each anchor nests in the one before.
        let (open, close) = ("[".repeat(20), "]".repeat(20));
        let chain = lines(200, &|i| {
            let item = i.checked_sub(1).map_or(String::new(), |i| format!("*a{i}"));
            format!("a{i}: &a{i} {open}{item}{close}\n")
        });
        let nested = lines(700, &|i| format!("{}a:\n", " ".repeat(i)));
        let anchors = lines(15_000, &|i| format!("- &a{i} x\n"));
        for (name, yaml) in [
            ("bomb", bomb),
            ("long", long),
            ("chain", chain),
            ("nested", nested),
            ("anchors", anchors),
            ("brackets", "[".repeat(100_000)),
            ("braces", "{a: ".repeat(60_000)),
            ("dashes", "- ".repeat(120_000)),
            ("many", "- x\n".repeat(60_000)),
        ] {
            let started = Instant::now();
            let (code, _) = fails(&yaml);
            assert!(
                matches!(code, Code::YamlTooComplex | Code::YamlSyntax),
                "{name}: {code:?}"
            );
            assert!(started.elapsed() < Duration::from_secs(10), "{name}");
        }
        assert!(read_yaml("a: &a [*a]\n").is_err());
    }

    #[test]
    fn limits_are_exact() {
        let nested = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(read_yaml(&nested(MAX_DEPTH + 1)).is_ok());
        assert_eq!(fails(&nested(MAX_DEPTH + 2)).0, Code::YamlTooComplex);
        assert!(read_yaml(&"- x\n".repeat(MAX_NODES - 1)).is_ok());
        assert_eq!(fails(&"- x\n".repeat(MAX_NODES)).0, Code::YamlTooComplex);
    }

    #[test]
    fn errors_never_repeat_the_file() {
        for yaml in [
            "a: \"hunter2",
            "a: hunter2: b\n",
            "%hunter2\n",
            "a: @hunter2\n",
            "- *hunter2",
        ] {
            let finding = Finding::from(read_yaml(yaml).unwrap_err());
            assert!(!format!("{finding:?} {}", finding.message()).contains("hunter2"));
        }
    }
}
