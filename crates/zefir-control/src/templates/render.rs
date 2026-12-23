//! `${...}` placeholders in template values.
//!
//! - `${domain}`: the hostname entered for the public service;
//! - `${project}`: the project's name (slug);
//! - `${input.<key>}`: a value asked at creation;
//! - `${secret.<name>}`: a generated secret (only in `secret_env`).
//!
//! A `$` not followed by `{` is literal (shell commands keep their `$VAR`).

use std::collections::BTreeMap;

/// A placeholder found in a value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Placeholder {
    /// `${domain}`.
    Domain,
    /// `${project}`.
    Project,
    /// `${input.<key>}`.
    Input(String),
    /// `${secret.<name>}`.
    Secret(String),
}

/// The values placeholders are replaced with.
#[derive(Debug)]
pub struct Context<'a> {
    /// The public hostname.
    pub domain: Option<&'a str>,
    /// The project name.
    pub project: &'a str,
    /// Input values by key.
    pub inputs: &'a BTreeMap<String, String>,
    /// Generated secrets by name (empty when rendering plain values).
    pub secrets: &'a BTreeMap<String, String>,
}

static EMPTY: BTreeMap<String, String> = BTreeMap::new();

impl Default for Context<'static> {
    /// No domain, an empty project name, no inputs and no secrets.
    fn default() -> Self {
        Self {
            domain: None,
            project: "",
            inputs: &EMPTY,
            secrets: &EMPTY,
        }
    }
}

/// Splits `value` into literal text and placeholders.
fn parse(value: &str) -> Result<Vec<Result<&str, Placeholder>>, String> {
    let mut parts = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        parts.push(Ok(&rest[..start]));
        let after = &rest[start + 2..];
        let end = after
            .find('}')
            .ok_or_else(|| format!("unclosed `${{` in `{value}`"))?;
        let name = &after[..end];
        let placeholder = match name.split_once('.') {
            None if name == "domain" => Placeholder::Domain,
            None if name == "project" => Placeholder::Project,
            Some(("input", key)) if !key.is_empty() => Placeholder::Input(key.to_owned()),
            Some(("secret", key)) if !key.is_empty() => Placeholder::Secret(key.to_owned()),
            _ => return Err(format!("unknown placeholder `${{{name}}}`")),
        };
        parts.push(Err(placeholder));
        rest = &after[end + 1..];
    }
    parts.push(Ok(rest));
    Ok(parts)
}

/// The placeholders of `value`, in order.
///
/// # Errors
///
/// An unclosed `${` or an unknown placeholder.
pub fn placeholders(value: &str) -> Result<Vec<Placeholder>, String> {
    Ok(parse(value)?.into_iter().filter_map(Result::err).collect())
}

/// `value` with its placeholders replaced.
///
/// # Errors
///
/// A placeholder without a value in `context`.
pub fn render(value: &str, context: &Context<'_>) -> Result<String, String> {
    let mut out = String::with_capacity(value.len());
    for part in parse(value)? {
        match part {
            Ok(text) => out.push_str(text),
            Err(Placeholder::Domain) => out.push_str(
                context
                    .domain
                    .ok_or("`${domain}` used without a public domain")?,
            ),
            Err(Placeholder::Project) => out.push_str(context.project),
            Err(Placeholder::Input(key)) => out.push_str(
                context
                    .inputs
                    .get(&key)
                    .ok_or_else(|| format!("no value for input `{key}`"))?,
            ),
            Err(Placeholder::Secret(name)) => out.push_str(
                context
                    .secrets
                    .get(&name)
                    .ok_or_else(|| format!("secret `{name}` is not available here"))?,
            ),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn finds_and_renders_placeholders() {
        let inputs = BTreeMap::from([("admin_email".to_owned(), "a@b.c".to_owned())]);
        let secrets = BTreeMap::from([("pw".to_owned(), "s3".to_owned())]);
        let ctx = Context {
            domain: Some("x.example.com"),
            project: "shop",
            inputs: &inputs,
            secrets: &secrets,
        };
        let value = "https://${domain}/${project}?u=${input.admin_email}&p=${secret.pw}";
        assert_eq!(
            placeholders(value).unwrap(),
            [
                Placeholder::Domain,
                Placeholder::Project,
                Placeholder::Input("admin_email".into()),
                Placeholder::Secret("pw".into()),
            ]
        );
        assert_eq!(
            render(value, &ctx).unwrap(),
            "https://x.example.com/shop?u=a@b.c&p=s3"
        );
    }

    #[test]
    fn a_dollar_without_brace_is_literal() {
        let ctx = Context::default();
        assert_eq!(
            render(r#"exec redis-server --requirepass "$REDIS_PASSWORD""#, &ctx).unwrap(),
            r#"exec redis-server --requirepass "$REDIS_PASSWORD""#
        );
    }

    #[test]
    fn rejects_unknown_unclosed_and_missing_values() {
        assert!(placeholders("${nope}").is_err());
        assert!(placeholders("${secret.}").is_err());
        assert!(placeholders("${domain").is_err());
        let ctx = Context::default();
        assert!(render("${domain}", &ctx).is_err());
        assert!(render("${secret.pw}", &ctx).is_err());
        assert!(render("${input.x}", &ctx).is_err());
    }
}
