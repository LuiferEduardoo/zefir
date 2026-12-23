//! Validation of every embedded template, and of the validator itself.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use super::*;

fn catalog_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("catalog")
}

#[test]
fn every_template_file_is_embedded_and_valid() {
    let on_disk: BTreeSet<String> = std::fs::read_dir(catalog_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .map(|p| p.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    let embedded: BTreeSet<String> = embedded::FILES
        .iter()
        .map(|(id, _)| (*id).to_owned())
        .collect();
    assert_eq!(
        on_disk, embedded,
        "list every catalog/*.toml in embedded.rs"
    );

    let catalog = Catalog::embedded().unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(catalog.templates().len(), on_disk.len());
}

#[test]
fn the_first_batch_has_the_promised_templates() {
    let catalog = Catalog::embedded().unwrap();
    for id in [
        "postgresql",
        "mysql",
        "mariadb",
        "redis",
        "mongodb",
        "clickhouse",
        "wordpress",
        "n8n",
        "uptime-kuma",
    ] {
        assert!(catalog.get(id).is_some(), "missing template `{id}`");
    }
    assert!(catalog.templates().len() >= 40);
}

#[test]
fn every_template_pins_exact_versions_and_generates_its_secrets() {
    for template in Catalog::embedded().unwrap().templates() {
        for service in &template.services {
            assert!(
                check_image(&service.image).is_ok(),
                "{}: {}",
                template.id,
                service.image
            );
            assert!(!service.image.ends_with(":latest"));
            // Secret values come only from generated secrets.
            for value in service.secret_env.values() {
                assert!(value.contains("${secret."), "{}: {value}", template.id);
            }
        }
        // Every database exposes connection details.
        if template.category == Category::Database {
            assert!(
                template.services.iter().any(|s| s.connection.is_some()),
                "{} has no connection block",
                template.id
            );
        }
    }
}

#[test]
fn levels_order_dependencies_first() {
    let catalog = Catalog::embedded().unwrap();
    let wordpress = catalog.get("wordpress").unwrap();
    let levels: Vec<Vec<&str>> = wordpress
        .levels()
        .iter()
        .map(|l| l.iter().map(|s| s.name.as_str()).collect())
        .collect();
    assert_eq!(levels, [vec!["db"], vec!["web"]]);
}

/// A minimal valid template, as TOML.
const BASE: &str = r#"
id = "demo"
name = "Demo"
category = "cms"
website = "https://example.com"
docs = "https://example.com/docs"
logo = "demo.svg"

[description]
en = "Demo."
es = "Demo."

[[inputs]]
key = "admin_email"
kind = "email"
label = { en = "Admin email", es = "Correo" }

[secrets.pw]
length = 24

[[services]]
name = "db"
image = "postgres:18.7"
port = 5432
strategy = "stop-first"
volumes = [{ source = "data", target = "/var/lib/postgresql" }]
probe = { kind = "tcp" }
[services.env]
POSTGRES_USER = "app"
[services.secret_env]
POSTGRES_PASSWORD = "${secret.pw}"
[services.connection]
scheme = "postgresql"
user = "app"
password = "pw"

[[services]]
name = "web"
image = "acme/web:1.2.3"
port = 8080
public = true
strategy = "blue-green"
depends_on = ["db"]
probe = { kind = "http", path = "/health" }
[services.env]
URL = "https://${domain}"
ADMIN = "${input.admin_email}"
[services.secret_env]
DATABASE_URL = "postgresql://app:${secret.pw}@db:5432/app"
"#;

fn base() -> Template {
    Template::parse(BASE).unwrap()
}

fn invalid(change: impl FnOnce(&mut Template)) -> String {
    let mut template = base();
    change(&mut template);
    template
        .validate()
        .expect_err("the template should be refused")
}

#[test]
fn the_base_template_is_valid() {
    base().validate().unwrap();
}

#[test]
fn unknown_fields_are_refused() {
    assert!(Template::parse(&format!("{BASE}\nunknown = 1")).is_err());
}

#[test]
fn floating_or_major_only_tags_are_refused() {
    for image in [
        "postgres",
        "postgres:latest",
        "postgres:18",
        "acme/web:v1",
        "acme/web:stable",
        "acme/web:latest-alpine",
    ] {
        let err = invalid(|t| t.services[0].image = image.into());
        assert!(err.contains("image"), "{image}: {err}");
    }
    for image in [
        "postgres:18.7-trixie",
        "ghcr.io/acme/web:v1.2.3",
        "registry.example.com:5000/acme/web:2024.10.22-7ca5933",
    ] {
        assert!(check_image(image).is_ok(), "{image}");
    }
}

#[test]
fn hardcoded_secrets_are_refused() {
    let err = invalid(|t| {
        t.services[0]
            .env
            .insert("POSTGRES_PASSWORD_X".into(), "hunter2".into());
    });
    assert!(err.contains("looks like a secret"), "{err}");
    let err = invalid(|t| {
        t.services[1]
            .env
            .insert("DB".into(), "postgres://app:hunter2@db/app".into());
    });
    assert!(err.contains("credentials"), "{err}");
    let err = invalid(|t| {
        t.services[1]
            .secret_env
            .insert("API_KEY".into(), "literal".into());
    });
    assert!(err.contains("hardcoded"), "{err}");
    let err = invalid(|t| {
        t.services[1].env.insert("X".into(), "${secret.pw}".into());
    });
    assert!(err.contains("only allowed in `secret_env`"), "{err}");
    let err = invalid(|t| t.services[1].command = Some(vec!["${secret.pw}".into()]));
    assert!(err.contains("only allowed"), "{err}");
}

#[test]
fn references_must_exist_and_be_used() {
    let err = invalid(|t| {
        t.services[1]
            .secret_env
            .insert("X".into(), "${secret.missing}".into());
    });
    assert!(err.contains("unknown secret"), "{err}");
    let err = invalid(|t| {
        t.services[1].env.insert("Y".into(), "${input.nope}".into());
    });
    assert!(err.contains("unknown input"), "{err}");
    let err = invalid(|t| t.services[1].depends_on = vec!["cache".into()]);
    assert!(err.contains("unknown service"), "{err}");
    let err = invalid(|t| {
        t.secrets.insert(
            "unused".into(),
            SecretSpec {
                length: 32,
                charset: Charset::Hex,
            },
        );
    });
    assert!(err.contains("never used"), "{err}");
    let err = invalid(|t| {
        t.services[1].env.remove("ADMIN");
    });
    assert!(err.contains("input `admin_email` is never used"), "{err}");
    let err = invalid(|t| t.services[0].connection.as_mut().unwrap().password = Some("x".into()));
    assert!(err.contains("not a secret"), "{err}");
}

#[test]
fn structure_rules_are_enforced() {
    let err = invalid(|t| t.services[0].depends_on = vec!["web".into()]);
    assert!(err.contains("cycle"), "{err}");
    let err = invalid(|t| t.services[0].public = true);
    assert!(err.contains("more than one public"), "{err}");
    let err = invalid(|t| t.services[0].strategy = "blue-green".into());
    assert!(err.contains("stop-first"), "{err}");
    let err = invalid(|t| t.services[1].port = 0);
    assert!(err.contains("port"), "{err}");
    let err = invalid(|t| t.services[1].name = "db".into());
    assert!(err.contains("duplicate"), "{err}");
    let err = invalid(|t| t.services[0].volumes[0].target = "relative".into());
    assert!(err.contains("relative"), "{err}");
    let err = invalid(|t| t.services[1].probe.path = None);
    assert!(err.contains("probe"), "{err}");
    let err = invalid(|t| t.description.es = String::new());
    assert!(err.contains("`es`"), "{err}");
    let err = invalid(|t| t.id = "Bad Id".into());
    assert!(err.contains("Bad Id"), "{err}");
    let err = invalid(|t| {
        t.services[1].public = false;
    });
    assert!(err.contains("`${domain}` needs a public service"), "{err}");
}

#[test]
fn inputs_are_checked() {
    let template = base();
    let email = template.input("admin_email").unwrap();
    assert!(check_input(email, "admin@example.com").is_ok());
    for bad in ["", "admin", "a@b", "a b@c.d", "@c.d", "a@.d"] {
        assert!(check_input(email, bad).is_err(), "{bad}");
    }
}

#[test]
fn url_secret_keys_follow_the_service_name() {
    assert_eq!(
        url_secret_key(&ServiceName::new("db").unwrap()).as_str(),
        "DB_URL"
    );
    assert_eq!(
        url_secret_key(&ServiceName::new("pg-main").unwrap()).as_str(),
        "PG_MAIN_URL"
    );
}

#[test]
fn every_template_has_an_embedded_inert_logo() {
    let on_disk: BTreeSet<String> = std::fs::read_dir(catalog_dir().join("logos"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let embedded: BTreeSet<String> = embedded::LOGOS
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(
        on_disk, embedded,
        "list every catalog/logos/*.svg in embedded.rs"
    );
    let catalog = Catalog::embedded().unwrap();
    let used: BTreeSet<String> = catalog.templates().iter().map(|t| t.logo.clone()).collect();
    assert_eq!(used, embedded, "every logo belongs to one template");
    for template in catalog.templates() {
        let svg = logo_svg(&template.logo).unwrap();
        assert!(check_logo(svg).is_ok(), "{}", template.id);
        assert!(svg.contains("viewBox=\"0 0 64 64\""), "{}", template.id);
    }
}

#[test]
fn logos_must_be_named_after_the_template_and_inert() {
    let err = invalid(|t| t.logo = "other.svg".into());
    assert!(err.contains("logo must be"), "{err}");
    let ok = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64"/></svg>"#;
    assert_eq!(check_logo(ok), Ok(()));
    for bad in [
        "<div></div>",
        r"<svg><script>alert(1)</script></svg>",
        r#"<svg><rect onload="x()"/></svg>"#,
        r#"<svg><image href="https://example.com/x.png"/></svg>"#,
        r#"<svg><rect fill="url(https://example.com/#g)"/></svg>"#,
        r"<svg><foreignObject></foreignObject></svg>",
    ] {
        assert!(check_logo(bad).is_err(), "{bad}");
    }
}
