//! The heuristic that offers environment variables as secrets.

/// Words that make a variable name look like a credential (`DB_PASSWORD`,
/// `STRIPE_SECRET_KEY`, `GITHUB_TOKEN`, …), compared per `_`-separated word.
const SECRET_WORDS: &[&str] = &[
    "PASSWORD",
    "PASSWD",
    "PASS",
    "PASSPHRASE",
    "SECRET",
    "SECRETS",
    "TOKEN",
    "TOKENS",
    "KEY",
    "KEYS",
    "APIKEY",
    "CREDENTIAL",
    "CREDENTIALS",
    "PRIVATE",
    "SALT",
    "DSN",
    "AUTH",
    "COOKIE",
    "SIGNATURE",
];

/// Value prefixes of well-known credential formats.
const SECRET_PREFIXES: &[&str] = &[
    "-----BEGIN ",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "whsec_",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "AIza",
    "SG.",
];

/// Returns `true` if an environment variable looks like a credential, so the
/// migration offers to import it as a sealed secret rather than a plain
/// variable.
///
/// It looks at the name (a word such as `PASSWORD`, `SECRET`, `TOKEN` or `KEY`)
/// and at the value (a URL with a password, a PEM block, a JWT, a well-known
/// API key prefix). Empty values never are; neither are `*_FILE`/`*_PATH`
/// variables pointing at a file (Docker secrets conventions) nor the shell's
/// `PWD`. It errs on the side of secrets: a false positive only seals a value.
#[must_use]
pub fn looks_like_secret(key: &str, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    let words: Vec<&str> = upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let points_to_file = value.starts_with('/')
        && (matches!(words.last(), Some(&("FILE" | "PATH" | "DIR"))) || upper == "PWD");
    if points_to_file {
        return false;
    }
    words.iter().any(|w| SECRET_WORDS.contains(w)) || value_looks_like_secret(value)
}

fn value_looks_like_secret(value: &str) -> bool {
    if SECRET_PREFIXES.iter().any(|p| value.starts_with(p)) {
        return true;
    }
    // A URL with a password: `scheme://user:password@host`.
    if let Some((_, rest)) = value.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if let Some((userinfo, _)) = authority.rsplit_once('@')
            && userinfo
                .split_once(':')
                .is_some_and(|(_, pw)| !pw.is_empty())
        {
            return true;
        }
    }
    // A JWT: three base64url segments, the first a JSON object (`eyJ`).
    let segments: Vec<&str> = value.split('.').collect();
    segments.len() == 3
        && value.starts_with("eyJ")
        && segments.iter().all(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::looks_like_secret;

    #[test]
    fn credential_names_are_secrets() {
        for key in [
            "POSTGRES_PASSWORD",
            "MYSQL_ROOT_PASSWORD",
            "db_pass",
            "SECRET_KEY_BASE",
            "JWT_SECRET",
            "GITHUB_TOKEN",
            "STRIPE_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "SENTRY_DSN",
            "APIKEY",
            "SMTP_CREDENTIALS",
            "PASSWORD_SALT",
            "BASIC_AUTH",
            "SESSION_COOKIE_SIGNATURE",
            "PRIVATE_KEY",
        ] {
            assert!(looks_like_secret(key, "x"), "{key}");
        }
    }

    #[test]
    fn ordinary_variables_are_not_secrets() {
        for (key, value) in [
            ("NODE_ENV", "production"),
            ("PORT", "3000"),
            ("TZ", "Europe/Madrid"),
            ("DATABASE_HOST", "db"),
            ("KEYBOARD_LAYOUT", "us"),
            ("PASSENGER_APP_ENV", "production"),
            ("TOKENIZER_MODEL", "bert"),
            ("REDIS_URL", "redis://cache:6379/0"),
            ("PUBLIC_URL", "https://example.com/path?a=b"),
            ("LOG_LEVEL", "info"),
        ] {
            assert!(!looks_like_secret(key, value), "{key}");
        }
    }

    #[test]
    fn empty_values_and_file_pointers_are_not_secrets() {
        assert!(!looks_like_secret("POSTGRES_PASSWORD", ""));
        assert!(!looks_like_secret(
            "POSTGRES_PASSWORD_FILE",
            "/run/secrets/db_password"
        ));
        assert!(!looks_like_secret("TLS_KEY_PATH", "/certs/key.pem"));
        assert!(!looks_like_secret("PWD", "/app"));
        // A `_FILE` variable that does not hold a path still counts.
        assert!(looks_like_secret("PASSWORD_FILE", "hunter2"));
    }

    #[test]
    fn credential_values_are_secrets_whatever_the_name() {
        for value in [
            "postgres://app:s3cr3t@db:5432/app",
            "amqp://guest:guest@rabbit//",
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----",
            "sk_live_0000000000000000",
            "ghp_000000000000000000000000000000000000",
            "xoxb-000-000-000",
            "AKIA0000000000000000",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl",
        ] {
            assert!(looks_like_secret("CONFIG", value), "{value}");
        }
        // A user without a password, or an `@` in the path, is not.
        assert!(!looks_like_secret("UPSTREAM", "https://user@example.com/x"));
        assert!(!looks_like_secret("FEED", "https://example.com/@user:x"));
        assert!(!looks_like_secret("VERSION", "eyJ.not.jwt!"));
    }
}
