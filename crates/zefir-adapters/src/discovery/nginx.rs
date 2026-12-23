//! A parser for the output of `nginx -T`.
//!
//! `nginx -T` prints the main configuration file and then every file it
//! includes, each after a `# configuration file <path>:` line. `include`
//! directives stay in place in that output, so the parser splices each
//! included file back where it is included (glob patterns expand in sorted
//! order, relative paths are relative to the main file's directory, as nginx
//! does). It only extracts the `server` and `upstream` blocks of the `http`
//! context (see [`zefir_domain::migration::NginxConfig`]); anything it does not
//! understand is kept as a generic directive for the planner to report.
//!
//! The syntax follows nginx's: words separated by whitespace, `;` ends a
//! directive, `{ … }` a block, `#` starts a comment outside quotes, single or
//! double quotes group a word (with `\"`, `\'`, `\\`, `\n`, `\r`, `\t`
//! escapes), and `${var}` stays inside a word.

pub mod rewrite;

use std::collections::HashMap;

use thiserror::Error;
use zefir_domain::migration::{
    NginxConfig, NginxDirective, NginxListen, NginxLocation, NginxSite, NginxUpstream,
};

/// The header `nginx -T` prints before each file.
const FILE_HEADER: &str = "# configuration file ";
/// The name given to the input when it has no file header.
const UNNAMED: &str = "nginx.conf";
/// Maximum block nesting.
const MAX_DEPTH: usize = 64;
/// Maximum include nesting.
const MAX_INCLUDE_DEPTH: usize = 16;

/// The configuration could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{file}:{line}: {message}")]
pub struct NginxParseError {
    /// The file, as `nginx -T` names it.
    pub file: String,
    /// The line, starting at 1.
    pub line: usize,
    /// What is wrong.
    pub message: String,
}

/// Parses the standard output of `nginx -T` (text before the first file
/// header, such as nginx's own `syntax is ok` lines, is ignored; text without
/// any header is one file).
///
/// # Errors
///
/// Returns an [`NginxParseError`] naming the file and line of the first syntax
/// error (an unterminated quote, a missing `;` or `}`, an unexpected `}`), or
/// of blocks nested deeper than 64 levels.
pub fn parse(dump: &str) -> Result<NginxConfig, NginxParseError> {
    let sections = sections(dump);
    let mut files: HashMap<&str, Vec<Node>> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for (index, (file, text)) in sections.iter().enumerate() {
        let tokens = tokenize(text, file)?;
        let mut pos = 0;
        let nodes = parse_block(&tokens, &mut pos, index, file, 0)?;
        if files.insert(file, nodes).is_none() {
            order.push(file);
        }
    }
    let Some(main) = order.first().copied() else {
        return Ok(NginxConfig::default());
    };
    let prefix = main.rsplit_once('/').map_or("", |(dir, _)| dir);
    let includes = Includes {
        files: &files,
        order: &order,
        prefix,
    };
    let root = includes.expand(files.get(main).cloned().unwrap_or_default(), 0);
    let names: Vec<&str> = sections.iter().map(|(file, _)| *file).collect();
    let texts: Vec<&str> = sections.iter().map(|(_, text)| *text).collect();
    let mut config = NginxConfig::default();
    collect(
        &root,
        &Sources {
            names: &names,
            texts: &texts,
        },
        &mut config,
    );
    Ok(config)
}

/// The files of an `nginx -T` dump, as `(path, contents)` in dump order
/// (text without any file header is one file named `nginx.conf`).
#[must_use]
pub fn files(dump: &str) -> Vec<(&str, &str)> {
    sections(dump)
}

/// Splits the dump into `(file, text)` sections.
fn sections(dump: &str) -> Vec<(&str, &str)> {
    let mut sections = Vec::new();
    let mut current: Option<(&str, usize)> = None;
    let mut offset = 0;
    for line in dump.split_inclusive('\n') {
        let trimmed = line.trim_end();
        if let Some(file) = trimmed
            .strip_prefix(FILE_HEADER)
            .and_then(|rest| rest.strip_suffix(':'))
        {
            if let Some((name, start)) = current {
                sections.push((name, &dump[start..offset]));
            }
            current = Some((file, offset + line.len()));
        }
        offset += line.len();
    }
    match current {
        Some((name, start)) => sections.push((name, &dump[start..])),
        None if !dump.trim().is_empty() => sections.push((UNNAMED, dump)),
        None => {}
    }
    sections
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(String),
    Semi,
    Open,
    Close,
}

#[derive(Debug)]
struct Token {
    tok: Tok,
    line: usize,
    /// Byte offset of its first character.
    start: usize,
    /// Byte offset just past it.
    end: usize,
}

fn error(file: &str, line: usize, message: impl Into<String>) -> NginxParseError {
    NginxParseError {
        file: file.to_owned(),
        line,
        message: message.into(),
    }
}

/// Splits one file into tokens (with their byte offsets).
fn tokenize(text: &str, file: &str) -> Result<Vec<Token>, NginxParseError> {
    let mut tokens = Vec::new();
    let mut chars = text.char_indices().peekable();
    let mut line = 1;
    while let Some(&(at, c)) = chars.peek() {
        match c {
            '\n' => {
                line += 1;
                chars.next();
            }
            c if c.is_whitespace() => {
                chars.next();
            }
            '#' => while chars.next_if(|&(_, c)| c != '\n').is_some() {},
            ';' | '{' | '}' => {
                chars.next();
                let tok = match c {
                    ';' => Tok::Semi,
                    '{' => Tok::Open,
                    _ => Tok::Close,
                };
                tokens.push(Token {
                    tok,
                    line,
                    start: at,
                    end: at + 1,
                });
            }
            '"' | '\'' => {
                let start = line;
                chars.next();
                let mut word = String::new();
                loop {
                    match chars.next().map(|(_, ch)| ch) {
                        None => return Err(error(file, start, "unterminated quoted string")),
                        Some(q) if q == c => break,
                        Some('\\') => match chars.next().map(|(_, ch)| ch) {
                            Some(e) if e == c || e == '\\' => word.push(e),
                            Some('n') => word.push('\n'),
                            Some('r') => word.push('\r'),
                            Some('t') => word.push('\t'),
                            Some(e) => {
                                if e == '\n' {
                                    line += 1;
                                }
                                word.push('\\');
                                word.push(e);
                            }
                            None => {
                                return Err(error(file, start, "unterminated quoted string"));
                            }
                        },
                        Some(ch) => {
                            if ch == '\n' {
                                line += 1;
                            }
                            word.push(ch);
                        }
                    }
                }
                tokens.push(Token {
                    tok: Tok::Word(word),
                    line: start,
                    start: at,
                    end: chars.peek().map_or(text.len(), |&(i, _)| i),
                });
            }
            _ => {
                let mut word = String::new();
                while let Some(&(_, ch)) = chars.peek() {
                    if ch.is_whitespace() || ch == ';' || ch == '}' {
                        break;
                    }
                    if ch == '{' {
                        if !word.ends_with('$') {
                            break;
                        }
                        // `${name}`: the braces belong to the variable.
                        while let Some((_, v)) = chars.next_if(|&(_, v)| v != '}' && v != '\n') {
                            word.push(v);
                        }
                        if let Some((_, close)) = chars.next_if(|&(_, v)| v == '}') {
                            word.push(close);
                        }
                        continue;
                    }
                    word.push(ch);
                    chars.next();
                }
                tokens.push(Token {
                    tok: Tok::Word(word),
                    line,
                    start: at,
                    end: chars.peek().map_or(text.len(), |&(i, _)| i),
                });
            }
        }
    }
    Ok(tokens)
}

/// A parsed directive.
#[derive(Debug, Clone)]
struct Node {
    name: String,
    args: Vec<String>,
    block: Option<Vec<Node>>,
    /// Index of the file section.
    file: usize,
    line: usize,
    /// Byte offset of the name in its file.
    start: usize,
    /// Byte offset just past its `;` or closing `}`.
    end: usize,
    /// Byte offset just past its `{`, for a block.
    body: Option<usize>,
}

/// Parses directives until the end of the input (`depth == 0`) or the `}`
/// closing the current block.
fn parse_block(
    tokens: &[Token],
    pos: &mut usize,
    file_index: usize,
    file: &str,
    depth: usize,
) -> Result<Vec<Node>, NginxParseError> {
    let mut nodes = Vec::new();
    loop {
        let Some(token) = tokens.get(*pos) else {
            if depth == 0 {
                return Ok(nodes);
            }
            let line = tokens.last().map_or(1, |t| t.line);
            return Err(error(file, line, "unexpected end of file, expecting `}`"));
        };
        *pos += 1;
        let name = match &token.tok {
            Tok::Word(name) => name.clone(),
            Tok::Close if depth > 0 => return Ok(nodes),
            Tok::Close => return Err(error(file, token.line, "unexpected `}`")),
            Tok::Semi => return Err(error(file, token.line, "unexpected `;`")),
            Tok::Open => return Err(error(file, token.line, "unexpected `{`")),
        };
        let mut args = Vec::new();
        let mut body = None;
        let block = loop {
            match tokens.get(*pos).map(|t| &t.tok) {
                Some(Tok::Word(arg)) => {
                    args.push(arg.clone());
                    *pos += 1;
                }
                Some(Tok::Semi) => {
                    *pos += 1;
                    break None;
                }
                Some(Tok::Open) => {
                    body = Some(tokens[*pos].end);
                    *pos += 1;
                    if depth + 1 > MAX_DEPTH {
                        return Err(error(file, token.line, "blocks are nested too deeply"));
                    }
                    break Some(parse_block(tokens, pos, file_index, file, depth + 1)?);
                }
                Some(Tok::Close) | None => {
                    return Err(error(
                        file,
                        token.line,
                        format!("directive `{name}` is not terminated by `;`"),
                    ));
                }
            }
        };
        nodes.push(Node {
            name,
            args,
            block,
            file: file_index,
            line: token.line,
            start: token.start,
            end: tokens[*pos - 1].end,
            body,
        });
    }
}

/// Splices included files into the main configuration.
struct Includes<'a> {
    files: &'a HashMap<&'a str, Vec<Node>>,
    order: &'a [&'a str],
    /// The main file's directory: relative includes start there.
    prefix: &'a str,
}

impl Includes<'_> {
    fn expand(&self, nodes: Vec<Node>, depth: usize) -> Vec<Node> {
        let mut out = Vec::new();
        for mut node in nodes {
            if node.name == "include" && node.block.is_none() && node.args.len() == 1 {
                let pattern = if node.args[0].starts_with('/') || self.prefix.is_empty() {
                    node.args[0].clone()
                } else {
                    format!("{}/{}", self.prefix, node.args[0])
                };
                let mut matched: Vec<&str> = self
                    .order
                    .iter()
                    .copied()
                    .filter(|file| glob_match(pattern.as_bytes(), file.as_bytes()))
                    .collect();
                matched.sort_unstable();
                let has_glob = pattern.contains(['*', '?', '[']);
                if depth >= MAX_INCLUDE_DEPTH || (matched.is_empty() && !has_glob) {
                    // Kept: the planner reports what it could not see.
                    out.push(node);
                }
                if depth < MAX_INCLUDE_DEPTH {
                    for file in matched {
                        let included = self.files.get(file).cloned().unwrap_or_default();
                        out.extend(self.expand(included, depth + 1));
                    }
                }
                continue;
            }
            node.block = node.block.map(|block| self.expand(block, depth));
            out.push(node);
        }
        out
    }
}

/// Matches a glob(3)-style pattern: `*` and `?` never match `/`, `[…]` is a
/// character class (`[!…]` or `[^…]` negated, with `a-z` ranges).
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    // Where to resume after the last `*`.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        let step = match pattern.get(p) {
            Some(b'*') => {
                star = Some((p + 1, t));
                p += 1;
                continue;
            }
            Some(b'?') if text[t] != b'/' => Some(1),
            Some(b'[') => class_match(&pattern[p..], text[t]),
            Some(&c) if c == text[t] => Some(1),
            _ => None,
        };
        match step {
            Some(len) => {
                p += len;
                t += 1;
            }
            None => match star {
                Some((sp, st)) if text[st] != b'/' => {
                    star = Some((sp, st + 1));
                    p = sp;
                    t = st + 1;
                }
                _ => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// Matches `c` against the class at the start of `pattern`; returns the
/// class's length on a match.
fn class_match(pattern: &[u8], c: u8) -> Option<usize> {
    let end = pattern.iter().skip(2).position(|&b| b == b']')? + 2;
    let body = &pattern[1..end];
    let (negated, body) = match body.first() {
        Some(b'!' | b'^') => (true, &body[1..]),
        _ => (false, body),
    };
    let mut found = false;
    let mut i = 0;
    while i < body.len() {
        if i + 2 < body.len() && body[i + 1] == b'-' {
            found |= (body[i]..=body[i + 2]).contains(&c);
            i += 3;
        } else {
            found |= body[i] == c;
            i += 1;
        }
    }
    (found != negated && c != b'/').then_some(end + 1)
}

/// The files of the dump: their names and their text, by section index.
struct Sources<'a> {
    names: &'a [&'a str],
    texts: &'a [&'a str],
}

impl Sources<'_> {
    /// Returns `true` when the migration's `# zefir-migrate: was …` comment
    /// follows `node` on its line: an earlier migration wrote it (see
    /// [`rewrite`]).
    fn handed_over(&self, node: &Node) -> bool {
        let Some(text) = self.texts.get(node.file) else {
            return false;
        };
        let rest = text
            .get(node.end..)
            .and_then(|rest| rest.split('\n').next())
            .unwrap_or_default();
        rest.trim_start().strip_prefix('#').is_some_and(|comment| {
            comment
                .trim_start()
                .starts_with(&format!("{}: was ", rewrite::MARKER))
        })
    }
}

/// Collects `server` and `upstream` blocks (inside `http`, or at the top level
/// of a dump without one); `stream`, `mail` and `events` are skipped.
fn collect(nodes: &[Node], sources: &Sources<'_>, config: &mut NginxConfig) {
    let files = sources.names;
    for node in nodes {
        let Some(block) = &node.block else {
            continue;
        };
        match node.name.as_str() {
            "http" => collect(block, sources, config),
            "server" => config.sites.push(site(node, block, sources)),
            "upstream" if node.args.len() == 1 => config.upstreams.push(NginxUpstream {
                name: node.args[0].clone(),
                servers: block
                    .iter()
                    .filter(|d| d.name == "server")
                    .filter_map(|d| d.args.first().cloned())
                    .collect(),
                origin: Some(origin(node, files)),
            }),
            _ => {}
        }
    }
}

fn origin(node: &Node, files: &[&str]) -> String {
    format!(
        "{}:{}",
        files.get(node.file).copied().unwrap_or(UNNAMED),
        node.line
    )
}

fn directive(node: &Node, files: &[&str]) -> NginxDirective {
    NginxDirective {
        name: node.name.clone(),
        args: node.args.clone(),
        block: node
            .block
            .as_ref()
            .map(|block| block.iter().map(|n| directive(n, files)).collect()),
        origin: Some(origin(node, files)),
    }
}

fn site(node: &Node, block: &[Node], sources: &Sources<'_>) -> NginxSite {
    let files = sources.names;
    let mut site = NginxSite {
        origin: Some(origin(node, files)),
        ..NginxSite::default()
    };
    for child in block {
        match child.name.as_str() {
            "server_name" => site.server_names.extend(child.args.iter().cloned()),
            "listen" => site
                .listens
                .extend(NginxListen::parse(&child.args).map(|listen| NginxListen {
                    handed_over: sources.handed_over(child),
                    ..listen
                })),
            "ssl_certificate" if site.ssl_certificate.is_none() => {
                site.ssl_certificate = child.args.first().cloned();
            }
            // The key's path is of no use to the migration.
            "ssl_certificate_key" => {}
            "location" if child.block.is_some() => site.locations.push(location(child, files)),
            _ => site.directives.push(directive(child, files)),
        }
    }
    site
}

fn location(node: &Node, files: &[&str]) -> NginxLocation {
    let (modifier, path) = match node.args.as_slice() {
        [modifier, path] if matches!(modifier.as_str(), "=" | "~" | "~*" | "^~") => {
            (Some(modifier.clone()), path.clone())
        }
        [path, ..] => (None, path.clone()),
        [] => (None, String::new()),
    };
    let mut location = NginxLocation {
        modifier,
        path,
        proxy_pass: None,
        directives: Vec::new(),
        origin: Some(origin(node, files)),
    };
    for child in node.block.iter().flatten() {
        if child.name == "proxy_pass" && location.proxy_pass.is_none() && child.block.is_none() {
            location.proxy_pass = child.args.first().cloned();
        } else {
            location.directives.push(directive(child, files));
        }
    }
    location
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<Tok> {
        tokenize(text, "t")
            .unwrap()
            .into_iter()
            .map(|t| t.tok)
            .collect()
    }

    fn w(s: &str) -> Tok {
        Tok::Word(s.to_owned())
    }

    #[test]
    fn tokenizes_quotes_comments_and_variables() {
        assert_eq!(
            words("add_header X \"a # b; {c}\"; # comment\nset $v '${host}x';"),
            [
                w("add_header"),
                w("X"),
                w("a # b; {c}"),
                Tok::Semi,
                w("set"),
                w("$v"),
                w("${host}x"),
                Tok::Semi
            ]
        );
        assert_eq!(
            words(r#"return 200 "say \"hi\"\n" ;"#),
            [w("return"), w("200"), w("say \"hi\"\n"), Tok::Semi]
        );
        assert_eq!(
            words("location /{proxy_pass http://${up}:80;}"),
            [
                w("location"),
                w("/"),
                Tok::Open,
                w("proxy_pass"),
                w("http://${up}:80"),
                Tok::Semi,
                Tok::Close
            ]
        );
        assert_eq!(words("a \"\";"), [w("a"), w(""), Tok::Semi]);
        assert_eq!(words("a\\b c"), [w("a\\b"), w("c")]);
    }

    #[test]
    fn globs_like_nginx() {
        let m = |p: &str, t: &str| glob_match(p.as_bytes(), t.as_bytes());
        assert!(m("/etc/nginx/conf.d/*.conf", "/etc/nginx/conf.d/app.conf"));
        assert!(!m(
            "/etc/nginx/conf.d/*.conf",
            "/etc/nginx/conf.d/app.conf.bak"
        ));
        assert!(!m(
            "/etc/nginx/conf.d/*.conf",
            "/etc/nginx/conf.d/sub/app.conf"
        ));
        assert!(m(
            "/etc/nginx/sites-enabled/*",
            "/etc/nginx/sites-enabled/default"
        ));
        assert!(m("/a/?.conf", "/a/b.conf"));
        assert!(!m("/a/?.conf", "/a/bc.conf"));
        assert!(m("/a/[a-c]*.conf", "/a/beta.conf"));
        assert!(!m("/a/[!a-c]*.conf", "/a/beta.conf"));
        assert!(m("/a/[!a-c]*.conf", "/a/delta.conf"));
        assert!(m("/a/b.conf", "/a/b.conf"));
        assert!(!m("/a/b.conf", "/a/c.conf"));
        assert!(m("*", "x"));
        assert!(m("/a/*", "/a/"));
        assert!(!m("/a/[x", "/a/x"));
    }

    #[test]
    fn splits_sections_by_file_header() {
        let dump = "nginx: the configuration file /etc/nginx/nginx.conf syntax is ok\n\
                    # configuration file /etc/nginx/nginx.conf:\nhttp {}\n\n\
                    # configuration file /etc/nginx/conf.d/a.conf:\nserver {}\n";
        let s = sections(dump);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0], ("/etc/nginx/nginx.conf", "http {}\n\n"));
        assert_eq!(s[1], ("/etc/nginx/conf.d/a.conf", "server {}\n"));
        assert_eq!(sections("server {}"), [(UNNAMED, "server {}")]);
        assert_eq!(sections(" \n").len(), 0);
    }
}
