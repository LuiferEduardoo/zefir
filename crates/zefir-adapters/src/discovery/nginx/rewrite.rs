//! Rewrites nginx files for the port hand-over of the migration (plan 0002,
//! decision 6): the `server` blocks nginx keeps serving move off ports 80 and
//! 443 to the address Caddy forwards to, in plain HTTP, and the blocks the
//! migration takes over (or that only redirect to HTTPS) are commented out.
//!
//! The rewrite is pure: it takes a file's original text and the
//! [`BlockEdit`]s of its blocks (located by the line of their `server`
//! directive, the `file:line` origin of a parsed
//! [`zefir_domain::migration::NginxSite`]) and returns the new text. Only the
//! edited spans change; every changed line carries the [`MARKER`]. Nothing is
//! ever deleted: a disabled block or `listen` stays in the file as a comment.

use zefir_domain::migration::NginxListen;

use super::{NginxParseError, Node, error, parse_block, tokenize};

/// The marker written on every line the migration adds or comments out.
pub const MARKER: &str = "zefir-migrate";

/// What the migration does with one `server` block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteAction {
    /// Keep serving, on the hand-over address instead of ports 80 and 443,
    /// in plain HTTP (`ssl` dropped): Caddy terminates TLS and forwards.
    Rebind,
    /// Comment the whole block out: Caddy serves its domains (or redirects
    /// to HTTPS itself).
    Disable,
}

/// One `server` block of a file and what to do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockEdit {
    /// The line its `server` directive is on (the parsed site's origin).
    pub line: usize,
    /// What to do.
    pub action: SiteAction,
    /// How many `listen` directives the parsed site has, included files
    /// spliced in: a rebound block must hold every one of them itself.
    pub listens: usize,
}

/// Rewrites the files of one configuration. Keep one per configuration and
/// call [`Self::rewrite`] on its files in configuration order: only the first
/// rebound `default_server` keeps the flag, since every rebound block shares
/// one address.
#[derive(Debug, Clone)]
pub struct Rewriter {
    listen: String,
    default_taken: bool,
}

/// A replacement of the byte range `start..end`.
struct Edit {
    start: usize,
    end: usize,
    text: String,
}

impl Rewriter {
    /// Rebinds blocks to `listen` (`address:port` or `port`).
    #[must_use]
    pub fn new(listen: impl Into<String>) -> Self {
        Self {
            listen: listen.into(),
            default_taken: false,
        }
    }

    /// Applies `edits` to `text`, the contents of `file`.
    ///
    /// # Errors
    ///
    /// Returns an [`NginxParseError`] when the file does not parse, when no
    /// `server` block (or more than one) starts on an edit's line, or when a
    /// rebound block's `listen` directives come from another file (that file
    /// may be shared; it must be edited by hand).
    pub fn rewrite(
        &mut self,
        file: &str,
        text: &str,
        edits: &[BlockEdit],
    ) -> Result<String, NginxParseError> {
        if edits.is_empty() {
            return Ok(text.to_owned());
        }
        let tokens = tokenize(text, file)?;
        let mut pos = 0;
        let nodes = parse_block(&tokens, &mut pos, 0, file, 0)?;
        let mut servers = Vec::new();
        collect_servers(&nodes, &mut servers);
        let mut changes = Vec::new();
        for edit in edits {
            let mut found = servers.iter().filter(|n| n.line == edit.line);
            let (Some(server), None) = (found.next(), found.next()) else {
                return Err(error(
                    file,
                    edit.line,
                    "expected exactly one `server` block on this line",
                ));
            };
            match edit.action {
                SiteAction::Disable => changes.push(disable(text, server)),
                SiteAction::Rebind => {
                    self.rebind(file, text, server, edit.listens, &mut changes)?;
                }
            }
        }
        changes.sort_by_key(|c| std::cmp::Reverse(c.start));
        let mut out = text.to_owned();
        for change in changes {
            out.replace_range(change.start..change.end, &change.text);
        }
        Ok(out)
    }

    fn rebind(
        &mut self,
        file: &str,
        text: &str,
        server: &Node,
        expected: usize,
        changes: &mut Vec<Edit>,
    ) -> Result<(), NginxParseError> {
        let block = server.block.as_deref().unwrap_or_default();
        let listens: Vec<&Node> = block
            .iter()
            .filter(|d| d.name == "listen" && d.block.is_none())
            .collect();
        if listens.len() != expected {
            return Err(error(
                file,
                server.line,
                "this server's `listen` directives come from an included file: edit them by hand",
            ));
        }
        for ssl in block
            .iter()
            .filter(|d| d.name == "ssl" && d.args == ["on"] && d.block.is_none())
        {
            changes.push(comment_out(text, ssl));
        }
        if listens.is_empty() {
            // nginx listens on port 80 without a `listen` directive.
            if let Some(body) = server.body {
                changes.push(Edit {
                    start: body,
                    end: body,
                    text: format!(
                        "\n    listen {}; # {MARKER}: was the default port 80\n",
                        self.listen
                    ),
                });
            }
            return Ok(());
        }
        let web: Vec<(&Node, NginxListen)> = listens
            .iter()
            .filter_map(|node| Some((*node, NginxListen::parse(&node.args)?)))
            .filter(|(_, listen)| {
                matches!(listen.port, Some(80 | 443))
                    && !listen
                        .address
                        .as_deref()
                        .is_some_and(|a| a.starts_with("unix:"))
            })
            .collect();
        let Some(((first, _), rest)) = web.split_first() else {
            return Ok(());
        };
        let default = web.iter().any(|(_, l)| l.default_server) && !self.default_taken;
        self.default_taken |= default;
        let original = one_line(&text[first.start..first.end]);
        let replacement = format!(
            "listen {}{}; # {MARKER}: was `{original}`",
            self.listen,
            if default { " default_server" } else { "" }
        );
        changes.push(Edit {
            start: first.start,
            end: first.end,
            text: replacement + line_break_after(text, first.end),
        });
        for (node, _) in rest {
            changes.push(comment_out(text, node));
        }
        Ok(())
    }
}

/// Every `server` block, at any depth (`http`, an included file's top level).
fn collect_servers<'a>(nodes: &'a [Node], out: &mut Vec<&'a Node>) {
    for node in nodes {
        let Some(block) = &node.block else {
            continue;
        };
        if node.name == "server" {
            out.push(node);
        } else {
            collect_servers(block, out);
        }
    }
}

/// The directive's text on one line.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `"\n"` when something other than blanks follows `end` on its line (a
/// comment added before it would swallow it), `""` otherwise.
fn line_break_after(text: &str, end: usize) -> &'static str {
    let rest = text[end..].split('\n').next().unwrap_or_default();
    if rest.trim().is_empty() { "" } else { "\n" }
}

/// Comments out one directive on a line of its own.
fn comment_out(text: &str, node: &Node) -> Edit {
    let original = one_line(&text[node.start..node.end]);
    Edit {
        start: node.start,
        end: node.end,
        text: format!("# {MARKER}: {original}") + line_break_after(text, node.end),
    }
}

/// Comments out every line of a block (its first and last lines whole when
/// nothing else is on them).
fn disable(text: &str, node: &Node) -> Edit {
    let line_start = text[..node.start].rfind('\n').map_or(0, |i| i + 1);
    let (start, before) = if text[line_start..node.start].trim().is_empty() {
        (line_start, "")
    } else {
        (node.start, "\n")
    };
    let after = line_break_after(text, node.end);
    let commented: Vec<String> = text[start..node.end]
        .split('\n')
        .map(|line| format!("# {MARKER}: {line}"))
        .collect();
    Edit {
        start,
        end: node.end,
        text: format!("{before}{}{after}", commented.join("\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rebind(line: usize, listens: usize) -> BlockEdit {
        BlockEdit {
            line,
            action: SiteAction::Rebind,
            listens,
        }
    }

    fn disable_at(line: usize) -> BlockEdit {
        BlockEdit {
            line,
            action: SiteAction::Disable,
            listens: 0,
        }
    }

    #[test]
    fn no_edit_keeps_the_text() {
        let text = "server { listen 80; }";
        assert_eq!(Rewriter::new("8080").rewrite("a", text, &[]).unwrap(), text);
    }

    #[test]
    fn rebinds_web_listens_and_comments_the_duplicates() {
        let text = "server {\n    listen 80 default_server;\n    listen [::]:443 ssl http2;\n    listen 8081;\n    server_name a.example.com;\n}\n";
        let out = Rewriter::new("172.18.0.1:8080")
            .rewrite("a", text, &[rebind(1, 3)])
            .unwrap();
        assert_eq!(
            out,
            "server {\n    listen 172.18.0.1:8080 default_server; # zefir-migrate: was `listen 80 default_server;`\n    # zefir-migrate: listen [::]:443 ssl http2;\n    listen 8081;\n    server_name a.example.com;\n}\n"
        );
    }

    #[test]
    fn errors_name_the_file_and_line() {
        let mut rewriter = Rewriter::new("8080");
        let err = rewriter
            .rewrite("a.conf", "server { listen 80; }\n", &[rebind(3, 1)])
            .unwrap_err();
        assert_eq!((err.file.as_str(), err.line), ("a.conf", 3));
        let err = rewriter
            .rewrite(
                "a.conf",
                "server { include listen.conf; }\n",
                &[rebind(1, 1)],
            )
            .unwrap_err();
        assert!(err.message.contains("included file"), "{err}");
        let err = rewriter
            .rewrite("a.conf", "server { } server { }\n", &[disable_at(1)])
            .unwrap_err();
        assert!(err.message.contains("exactly one"), "{err}");
        assert!(
            rewriter
                .rewrite("a.conf", "server {", &[rebind(1, 0)])
                .is_err()
        );
    }
}
