//! A reader of the little YAML the tests of this module use: nested mappings and
//! sequences by indentation, `[a, b]`, quotes, `|` blocks and comments. The real
//! reader lives in the Control Plane.

use super::node::{Entry, Node, NodeValue};

pub(super) fn read(text: &str) -> Node {
    let lines: Vec<(usize, usize, &str)> = text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty() && !line.trim().starts_with('#'))
        .map(|(at, line)| {
            let content = line.trim_start();
            (at + 1, line.len() - content.len(), content.trim_end())
        })
        .collect();
    let mut at = 0;
    let node = block(&lines, &mut at);
    assert_eq!(
        at,
        lines.len(),
        "line {} is not understood",
        lines[at.min(lines.len() - 1)].0
    );
    node
}

fn block(lines: &[(usize, usize, &str)], at: &mut usize) -> Node {
    let (line, indent, first) = lines[*at];
    if first == "-" || first.starts_with("- ") {
        let mut items = Vec::new();
        while let Some((line, _, text)) = lines.get(*at).filter(|l| l.1 == indent) {
            let Some(rest) = text.strip_prefix('-') else {
                break;
            };
            let rest = rest.trim_start();
            let inner = indent + text.len() - rest.len();
            if split_key(rest).is_some() {
                // `- key: value`: a mapping that starts on this line.
                let mut nested = vec![(*line, inner, rest)];
                *at += 1;
                while let Some(next) = lines.get(*at).filter(|l| l.1 >= inner) {
                    nested.push(*next);
                    *at += 1;
                }
                items.push(block(&nested, &mut 0));
            } else {
                items.push(value(rest, *line));
                *at += 1;
            }
        }
        return Node {
            value: NodeValue::List(items),
            line,
        };
    }
    let mut entries = Vec::new();
    while let Some((line, _, text)) = lines.get(*at).filter(|l| l.1 == indent) {
        let Some((key, rest)) = split_key(text) else {
            break;
        };
        *at += 1;
        let nested = lines
            .get(*at)
            .is_some_and(|next| next.1 > indent || (next.1 == indent && next.2.starts_with("- ")));
        let value = if rest.is_empty() && nested {
            block(lines, at)
        } else {
            value(rest, *line)
        };
        entries.push(Entry {
            key: key.trim_matches(['"', '\'']).to_owned(),
            line: *line,
            value,
        });
    }
    Node {
        value: NodeValue::Map(entries),
        line,
    }
}

fn split_key(text: &str) -> Option<(&str, &str)> {
    if text.starts_with(['"', '\'', '[']) {
        return None;
    }
    text.split_once(": ")
        .or_else(|| text.strip_suffix(':').map(|key| (key, "")))
        .map(|(key, rest)| (key, rest.trim()))
}

fn value(text: &str, line: usize) -> Node {
    if let Some(items) = text.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        let items = items.split(", ").filter(|item| !item.is_empty());
        return Node {
            value: NodeValue::List(items.map(|item| value(item, line)).collect()),
            line,
        };
    }
    for quote in ['"', '\''] {
        if let Some(inner) = text.strip_prefix(quote).and_then(|t| t.strip_suffix(quote)) {
            return Node::scalar(inner, true, line);
        }
    }
    Node::scalar(text, false, line)
}
