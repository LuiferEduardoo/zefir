//! The migration's nginx rewrite over the fixture dumps: every rebound block
//! leaves ports 80 and 443, disabled blocks disappear from the parsed
//! configuration, and the result parses again. No nginx: the fixtures are
//! text.
#![cfg(feature = "discovery")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use zefir_adapters::discovery::nginx::rewrite::{BlockEdit, MARKER, Rewriter, SiteAction};
use zefir_adapters::discovery::nginx::{files, parse};
use zefir_domain::migration::{NginxConfig, NginxSite};

const HOST: &str = include_str!("fixtures/nginx/host.txt");
const CONTAINER: &str = include_str!("fixtures/nginx/container.txt");
/// After a first migration: the kept sites listen on the hand-over address.
const REBOUND: &str = include_str!("fixtures/nginx/rebound.txt");

/// `file:line` of a site.
fn origin(site: &NginxSite) -> (String, usize) {
    let origin = site.origin.as_deref().unwrap();
    let (file, line) = origin.rsplit_once(':').unwrap();
    (file.to_owned(), line.parse().unwrap())
}

/// Rewrites every file of `dump` with `action(site)` for each site, and
/// returns the new dump.
fn rewrite(dump: &str, listen: &str, action: impl Fn(&NginxSite) -> SiteAction) -> String {
    let config = parse(dump).unwrap();
    let mut edits: BTreeMap<String, Vec<BlockEdit>> = BTreeMap::new();
    for site in &config.sites {
        let (file, line) = origin(site);
        edits.entry(file).or_default().push(BlockEdit {
            line,
            action: action(site),
            listens: site.listens.len(),
        });
    }
    let mut rewriter = Rewriter::new(listen);
    let mut out = String::new();
    for (file, text) in files(dump) {
        let edits = edits.get(file).map(Vec::as_slice).unwrap_or_default();
        out.push_str("# configuration file ");
        out.push_str(file);
        out.push_str(":\n");
        out.push_str(&rewriter.rewrite(file, text, edits).unwrap());
    }
    out
}

fn names(config: &NginxConfig) -> Vec<String> {
    config
        .sites
        .iter()
        .map(|s| s.server_names.join(" "))
        .collect()
}

fn is_https_redirect(site: &NginxSite) -> bool {
    site.directives
        .iter()
        .any(|d| d.name == "return" && d.args.iter().any(|a| a.starts_with("https://")))
}

#[test]
fn rebinding_every_site_leaves_the_web_ports() {
    let out = rewrite(HOST, "172.18.0.1:8080", |_| SiteAction::Rebind);
    let config = parse(&out).unwrap();
    assert_eq!(config.sites.len(), parse(HOST).unwrap().sites.len());
    let mut defaults = 0;
    for site in &config.sites {
        assert_eq!(site.listens.len(), 1, "{site:?}");
        let listen = &site.listens[0];
        assert_eq!(listen.address.as_deref(), Some("172.18.0.1"), "{site:?}");
        assert_eq!(listen.port, Some(8080));
        assert!(!listen.ssl && listen.params.is_empty(), "{listen:?}");
        defaults += usize::from(listen.default_server);
    }
    assert_eq!(defaults, 1, "one default server per address");
    // Upstreams, `stream` and the rest are untouched.
    assert_eq!(config.upstreams, parse(HOST).unwrap().upstreams);
    assert!(out.contains("server { listen 15432; proxy_pass pg; }"));
    // Every change is marked, and the originals stay as comments.
    assert!(out.contains("# zefir-migrate: was `listen 443 ssl http2;`"));
    assert!(out.contains(&format!("# {MARKER}: listen [::]:443 ssl http2;")));
}

#[test]
fn disabling_blocks_removes_them_and_keeps_their_text() {
    let out = rewrite(HOST, "172.18.0.1:8080", |site| {
        if site.server_names.iter().any(|n| n == "shop.example.com") {
            SiteAction::Disable
        } else {
            SiteAction::Rebind
        }
    });
    let config = parse(&out).unwrap();
    assert!(
        !names(&config)
            .iter()
            .any(|n| n.contains("shop.example.com")),
        "{:?}",
        names(&config)
    );
    assert_eq!(config.sites.len(), parse(HOST).unwrap().sites.len() - 2);
    assert!(out.contains("# zefir-migrate: \tserver_name shop.example.com www.shop.example.com;"));
    assert!(out.contains("# zefir-migrate: \t\tproxy_pass http://shop_backend;"));
}

#[test]
fn redirect_blocks_can_be_disabled_while_their_site_is_kept() {
    let out = rewrite(HOST, "127.0.0.1:8080", |site| {
        if is_https_redirect(site) {
            SiteAction::Disable
        } else {
            SiteAction::Rebind
        }
    });
    let config = parse(&out).unwrap();
    let shop: Vec<&NginxSite> = config
        .sites
        .iter()
        .filter(|s| s.server_names.iter().any(|n| n == "shop.example.com"))
        .collect();
    assert_eq!(shop.len(), 1);
    assert!(!is_https_redirect(shop[0]));
}

#[test]
fn rebinding_is_stable_over_a_container_layout() {
    let out = rewrite(CONTAINER, "8080", |_| SiteAction::Rebind);
    let config = parse(&out).unwrap();
    for site in &config.sites {
        for listen in &site.listens {
            assert_eq!((listen.address.as_deref(), listen.port), (None, Some(8080)));
        }
    }
    // Rewriting the result again with the same edits only rebinds again.
    let again = rewrite(&out, "8080", |_| SiteAction::Rebind);
    assert_eq!(parse(&again).unwrap().sites.len(), config.sites.len());
}

#[test]
fn blocks_without_listen_get_one_and_ssl_on_is_commented_out() {
    let text = "server {\n    server_name a.example.com;\n    ssl on; return 200;\n}\n";
    let out = Rewriter::new("10.0.0.1:8080")
        .rewrite(
            "a.conf",
            text,
            &[BlockEdit {
                line: 1,
                action: SiteAction::Rebind,
                listens: 0,
            }],
        )
        .unwrap();
    assert_eq!(
        out,
        "server {\n    listen 10.0.0.1:8080; # zefir-migrate: was the default port 80\n\n    server_name a.example.com;\n    # zefir-migrate: ssl on;\n return 200;\n}\n"
    );
    let site = &parse(&out).unwrap().sites[0];
    assert_eq!(site.listens.len(), 1);
    assert!(!site.directives.iter().any(|d| d.name == "ssl"));
}

#[test]
fn a_block_sharing_its_lines_is_split_before_it_is_commented() {
    let text = "http { server { listen 80; server_name a.example.com; } server { listen 80; server_name b.example.com; }\n}\n";
    let config = parse(text).unwrap();
    assert_eq!(config.sites.len(), 2);
    // Both blocks start on line 1: the rewrite refuses to guess.
    let err = Rewriter::new("8080")
        .rewrite(
            "nginx.conf",
            text,
            &[BlockEdit {
                line: 1,
                action: SiteAction::Disable,
                listens: 1,
            }],
        )
        .unwrap_err();
    assert!(err.message.contains("exactly one"));

    let text = "http { server {\n listen 80; server_name a.example.com; } include x; }\n";
    let out = Rewriter::new("8080")
        .rewrite(
            "nginx.conf",
            text,
            &[BlockEdit {
                line: 1,
                action: SiteAction::Disable,
                listens: 1,
            }],
        )
        .unwrap();
    assert_eq!(
        out,
        "http { \n# zefir-migrate: server {\n# zefir-migrate:  listen 80; server_name a.example.com; }\n include x; }\n"
    );
    let config = parse(&out).unwrap();
    assert_eq!(config.sites, []);
}

#[test]
fn sites_an_earlier_migration_rebound_are_recognized() {
    let config = parse(REBOUND).unwrap();
    assert_eq!(
        names(&config),
        [
            "api.elegio.example.com",
            "crm.example.com",
            "api.reforestacion.example.com",
            "localhost"
        ]
    );
    for site in &config.sites[..3] {
        let listen = site.handed_over_listen().expect("rebound");
        assert_eq!(listen.endpoint(), "172.25.0.1:8080", "{site:?}");
        assert_eq!(site.listens.len(), 1, "{site:?}");
    }
    // Another comment after a `listen` is not the migration's.
    assert!(config.sites[3].handed_over_listen().is_none());
    assert!(!config.sites[3].listens[0].handed_over);
}

#[test]
fn rewriting_an_already_rebound_configuration_is_idempotent() {
    // Rebinding again to the same address changes nothing.
    let out = rewrite(REBOUND, "172.25.0.1:8080", |_| SiteAction::Rebind);
    assert_eq!(parse(&out).unwrap(), parse(REBOUND).unwrap());
    assert_eq!(files(&out), files(REBOUND));

    // A second migration disables one rebound site; the others stay as they
    // are, still recognized as rebound.
    let out = rewrite(REBOUND, "172.25.0.1:8080", |site| {
        if site
            .server_names
            .iter()
            .any(|n| n == "api.reforestacion.example.com")
        {
            SiteAction::Disable
        } else {
            SiteAction::Rebind
        }
    });
    let config = parse(&out).unwrap();
    assert_eq!(
        names(&config),
        ["api.elegio.example.com", "crm.example.com", "localhost"]
    );
    assert!(
        config.sites[..2]
            .iter()
            .all(|s| s.handed_over_listen().is_some())
    );
    assert!(out.contains(
        "# zefir-migrate:     listen 172.25.0.1:8080; # zefir-migrate: was `listen 80;`"
    ));
}
