//! The tree a Compose file is read into.

use std::fmt;

use zeroize::Zeroizing;

/// A value of the file and the line it starts on (from 1).
#[derive(Debug, Clone)]
pub struct Node {
    /// The value.
    pub value: NodeValue,
    /// Its line.
    pub line: usize,
}

/// What a [`Node`] holds.
#[derive(Debug, Clone)]
pub enum NodeValue {
    /// Text, a number, a boolean or nothing.
    Scalar(Scalar),
    /// A sequence.
    List(Vec<Node>),
    /// A mapping, in the order of the file and without repeated keys.
    Map(Vec<Entry>),
}

/// A key of a mapping with its value.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The key.
    pub key: String,
    /// The line of the key.
    pub line: usize,
    /// The value.
    pub value: Node,
}

/// A scalar exactly as written: whether `1.10` is text or a number is up to
/// whoever reads it. `Debug` never prints the text, which may be a password.
#[derive(Clone)]
pub struct Scalar {
    /// The text, without quotes.
    pub text: Zeroizing<String>,
    /// Whether it was quoted (or a block scalar), and so is text for sure.
    pub quoted: bool,
}

impl fmt::Debug for Scalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scalar")
            .field("len", &self.text.len())
            .field("quoted", &self.quoted)
            .finish()
    }
}

impl Scalar {
    /// Whether it is YAML's null: nothing, `~` or `null`, unquoted.
    #[must_use]
    pub fn is_null(&self) -> bool {
        !self.quoted && matches!(self.text.as_str(), "" | "~" | "null" | "Null" | "NULL")
    }
}

impl Node {
    /// A scalar.
    #[must_use]
    pub fn scalar(text: impl Into<String>, quoted: bool, line: usize) -> Self {
        Self {
            value: NodeValue::Scalar(Scalar {
                text: Zeroizing::new(text.into()),
                quoted,
            }),
            line,
        }
    }

    /// Whether it is YAML's null.
    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(&self.value, NodeValue::Scalar(s) if s.is_null())
    }

    /// The entries, if it is a mapping.
    #[must_use]
    pub fn as_map(&self) -> Option<&[Entry]> {
        match &self.value {
            NodeValue::Map(entries) => Some(entries),
            _ => None,
        }
    }

    /// The value of `key`, if it is a mapping that has it.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        self.as_map()?
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| &entry.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_a_scalar() {
        let node = Node::scalar("hunter2", true, 3);
        assert!(!format!("{node:?}").contains("hunter2"));
    }

    #[test]
    fn only_an_unquoted_null_is_null() {
        for null in ["", "~", "null"] {
            assert!(Node::scalar(null, false, 1).is_null(), "{null}");
            assert!(!Node::scalar(null, true, 1).is_null(), "{null}");
        }
        assert!(!Node::scalar("nothing", false, 1).is_null());
    }
}
