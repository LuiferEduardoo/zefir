//! The `nginx -T` parser over fixture dumps, and the migration planner on its
//! output. No Docker, no nginx: the fixtures are text.
#![cfg(feature = "discovery")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::num::NonZeroU16;

use zefir_adapters::discovery::nginx::parse;
use zefir_domain::Exposure;
use zefir_domain::migration::{
    COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, Classification, DiscoveredContainer,
    DiscoveredEnv, DiscoveredNetwork, DiscoveredPort, DiscoveredRestart, NetworkMode, NginxConfig,
    NginxSite, Planner, SiteKind,
};
use zefir_domain::ports::PortProtocol;

const HOST: &str = include_str!("fixtures/nginx/host.txt");
const CONTAINER: &str = include_str!("fixtures/nginx/container.txt");

fn site<'a>(config: &'a NginxConfig, name: &str, ssl: bool) -> &'a NginxSite {
    config
        .sites
        .iter()
        .find(|s| {
            s.server_names.iter().any(|n| n == name) && s.listens.iter().any(|l| l.ssl) == ssl
        })
        .unwrap_or_else(|| panic!("no site {name} (ssl: {ssl})"))
}

#[test]
fn parses_a_host_dump_with_includes_upstreams_and_comments() {
    let config = parse(HOST).unwrap();

    // `stream` servers and upstreams are not HTTP sites.
    assert_eq!(config.sites.len(), 7);
    let upstreams: Vec<(&str, Vec<&str>)> = config
        .upstreams
        .iter()
        .map(|u| {
            (
                u.name.as_str(),
                u.servers.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        upstreams,
        [
            ("shop_backend", vec!["127.0.0.1:3000"]),
            ("api_pool", vec!["10.0.0.11:8080", "10.0.0.12:8080"]),
        ]
    );
    assert_eq!(
        config.upstreams[0].origin.as_deref(),
        Some("/etc/nginx/conf.d/upstreams.conf:1")
    );

    // `sites-enabled/*` expands in sorted order, like glob(3).
    let order: Vec<&str> = config
        .sites
        .iter()
        .map(|s| s.server_names[0].as_str())
        .collect();
    assert_eq!(
        order,
        [
            "api.example.com",
            "blog.example.com",
            "chat.example.com",
            "_",
            "shop.example.com",
            "shop.example.com",
            "docs.example.com",
        ]
    );

    // The default server.
    let default = site(&config, "_", false);
    assert_eq!(default.server_names, ["_"]);
    assert!(
        default
            .listens
            .iter()
            .all(|l| l.default_server && l.port == Some(80))
    );
    assert_eq!(default.listens[1].address.as_deref(), Some("[::]"));
    assert_eq!(
        default.directives[0].to_string(),
        "return 444; (/etc/nginx/sites-enabled/default:5)"
    );
}

#[test]
fn parses_sites_with_spliced_snippets() {
    let config = parse(HOST).unwrap();

    // Multiple names, `listen 443 ssl http2`, the certificate path and the
    // snippets spliced back where they were included.
    let shop = site(&config, "www.shop.example.com", true);
    assert_eq!(
        shop.server_names,
        ["shop.example.com", "www.shop.example.com"]
    );
    assert!(
        shop.listens
            .iter()
            .all(|l| l.ssl && l.port == Some(443) && l.params == ["http2"])
    );
    assert_eq!(
        shop.ssl_certificate.as_deref(),
        Some("/etc/letsencrypt/live/shop.example.com/fullchain.pem")
    );
    assert!(
        !shop
            .directives
            .iter()
            .any(|d| d.name == "ssl_certificate_key")
    );
    let hsts = shop
        .directives
        .iter()
        .find(|d| d.name == "add_header")
        .unwrap();
    assert_eq!(
        hsts.args,
        [
            "Strict-Transport-Security",
            "max-age=63072000; includeSubDomains",
            "always"
        ]
    );
    assert_eq!(
        hsts.origin.as_deref(),
        Some("/etc/nginx/snippets/ssl-params.conf:3")
    );
    let root = &shop.locations[0];
    assert!(root.is_root());
    assert_eq!(root.proxy_pass.as_deref(), Some("http://shop_backend"));
    let headers: Vec<&str> = root.directives.iter().map(|d| d.args[0].as_str()).collect();
    assert_eq!(
        headers,
        ["Host", "X-Real-IP", "X-Forwarded-For", "X-Forwarded-Proto"]
    );
    assert_eq!(
        shop.origin.as_deref(),
        Some("/etc/nginx/sites-enabled/shop:9")
    );
}

#[test]
fn parses_quotes_modifiers_and_blocks() {
    let config = parse(HOST).unwrap();

    // Quoted strings with spaces, `;` and `#`; trailing comments; modifiers.
    let blog = site(&config, "blog.example.com", true);
    assert_eq!(
        blog.ssl_certificate.as_deref(),
        Some("/etc/ssl/blog example/cert.pem")
    );
    let paths: Vec<(Option<&str>, &str)> = blog
        .locations
        .iter()
        .map(|l| (l.modifier.as_deref(), l.path.as_str()))
        .collect();
    assert_eq!(
        paths,
        [
            (None, "/"),
            (Some("^~"), "/ghost/"),
            (Some("~*"), "\\.(png|jpe?g|gif)$")
        ]
    );
    assert_eq!(blog.locations[0].directives.len(), 1);
    assert_eq!(
        blog.locations[1].directives[0].args,
        ["Admin area; keep out"]
    );

    // WebSocket headers and `$scheme`.
    let chat = site(&config, "chat.example.com", true);
    assert_eq!(
        chat.locations[0].proxy_pass.as_deref(),
        Some("http://172.18.0.5:4000/")
    );
    assert!(chat.mentions("$scheme"));

    // Static files and an `if` block.
    let docs = site(&config, "docs.example.com", false);
    let iff = docs.directives.iter().find(|d| d.name == "if").unwrap();
    assert_eq!(iff.args, ["($https", "!=", "on", ")"]);
    assert_eq!(iff.block.as_ref().unwrap()[0].args, ["$note", "plain"]);
    assert!(docs.mentions("$https"));
}

fn container(name: &str, image: &str) -> DiscoveredContainer {
    DiscoveredContainer {
        id: format!("{name}0123456789"),
        name: name.to_owned(),
        image: image.to_owned(),
        image_in_registry: Some(true),
        running: true,
        env: DiscoveredEnv::new(),
        ports: Vec::new(),
        mounts: Vec::new(),
        networks: Vec::new(),
        network_mode: NetworkMode::Bridge,
        privileged: false,
        restart: DiscoveredRestart::UnlessStopped,
        command: None,
        entrypoint: None,
        extra_settings: Vec::new(),
        labels: BTreeMap::new(),
    }
}

fn published(container_port: u16, host_ip: Option<&str>, host_port: u16) -> DiscoveredPort {
    DiscoveredPort {
        container_port: NonZeroU16::new(container_port).unwrap(),
        protocol: PortProtocol::Tcp,
        host_ip: host_ip.map(|ip| ip.parse().unwrap()),
        host_port: Some(host_port),
    }
}

fn network(name: &str, ip: &str, aliases: &[&str]) -> DiscoveredNetwork {
    DiscoveredNetwork {
        name: name.to_owned(),
        ip: Some(ip.parse().unwrap()),
        aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
    }
}

#[test]
fn plans_the_host_fixture() {
    let config = parse(HOST).unwrap();
    let mut shop = container("shop-web-1", "ghcr.io/acme/shop:1.4");
    shop.labels
        .insert(COMPOSE_PROJECT_LABEL.into(), "shop".into());
    shop.labels
        .insert(COMPOSE_SERVICE_LABEL.into(), "web".into());
    shop.ports.push(published(3000, None, 3000));
    let mut blog = container("blog", "ghost:5");
    blog.ports.push(published(2368, Some("127.0.0.1"), 2368));
    let mut chat = container("chat", "acme/chat:2");
    chat.networks
        .push(network("chat_net", "172.18.0.5", &["chat"]));
    let api = container("api", "acme/api:3");

    let plan = Planner::new().plan(&[shop, blog, chat, api], Some(&config));

    let shop = plan.candidate("shop-web-1").unwrap();
    assert_eq!(
        (shop.project.as_str(), shop.service.as_str()),
        ("shop", "web")
    );
    assert_eq!(
        shop.exposure,
        Exposure::Public {
            port: NonZeroU16::new(3000).unwrap()
        }
    );
    let domains: Vec<&str> = shop
        .domains
        .iter()
        .map(zefir_domain::Hostname::as_str)
        .collect();
    assert_eq!(domains, ["shop.example.com", "www.shop.example.com"]);
    // Only the HSTS header (from a snippet) keeps it from being ready.
    let reviews: Vec<String> = shop
        .findings
        .iter()
        .filter(|f| f.level == Classification::NeedsReview)
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        reviews,
        [
            "custom response header, not replicated: add_header Strict-Transport-Security \"max-age=63072000; includeSubDomains\" always; (/etc/nginx/snippets/ssl-params.conf:3)"
        ]
    );
    // The HTTP redirect block goes with it.
    let redirect = plan
        .sites
        .iter()
        .position(|s| s.kind == SiteKind::HttpsRedirect)
        .unwrap();
    assert!(shop.sites.contains(&redirect));

    let blog = plan.candidate("blog").unwrap();
    assert_eq!(blog.classification, Classification::NeedsReview);
    let text: Vec<String> = blog.findings.iter().map(ToString::to_string).collect();
    for needle in [
        "location ^~ /ghost/ (/etc/nginx/sites-enabled/blog.conf:11)",
        "auth_basic \"Admin area; keep out\";",
        "auth_basic_user_file /etc/nginx/.htpasswd;",
        "location not proxied to this container: location ~* \\.(png|jpe?g|gif)$",
        "root /var/www/blog;",
        "expires 30d;",
    ] {
        assert!(
            text.iter().any(|t| t.contains(needle)),
            "{needle}: {text:#?}"
        );
    }

    let chat = plan.candidate("chat").unwrap();
    assert_eq!(chat.classification, Classification::NeedsReview);
    let text: Vec<String> = chat.findings.iter().map(ToString::to_string).collect();
    assert_eq!(
        text.iter().filter(|t| t.contains("WebSocket")).count(),
        2,
        "{text:#?}"
    );
    assert!(
        text.iter()
            .any(|t| t.contains("proxy_redirect http:// $scheme://;"))
    );

    // The pool's addresses are not this host's: nothing matches it.
    let api = plan.candidate("api").unwrap();
    assert_eq!(api.exposure, Exposure::Internal);
    assert_eq!(api.classification, Classification::Ready);

    // The static site stays in nginx and depends on `$https`.
    let docs = plan
        .sites
        .iter()
        .find(|s| s.site.server_names == ["docs.example.com"])
        .unwrap();
    assert_eq!(docs.kind, SiteKind::Static);
    assert_eq!(docs.candidates.len(), 0);
    assert_eq!(
        docs.findings_if_kept()[0].level,
        Classification::NeedsReview
    );
    let default = plan
        .sites
        .iter()
        .find(|s| s.site.server_names == ["_"])
        .unwrap();
    assert_eq!(default.kind, SiteKind::Other);
}

#[test]
fn plans_the_container_fixture() {
    let config = parse(CONTAINER).unwrap();
    assert_eq!(config.sites.len(), 2);
    // Quoted `log_format` lines with `[`, `"` and `$` parse as words.
    let mut proxy = container("edge", "nginx:1.27-alpine");
    proxy
        .networks
        .push(network("front", "172.30.0.2", &["edge"]));
    let mut app = container("app-1", "acme/app:7");
    app.networks.push(network("front", "172.30.0.3", &["app"]));
    let plan = Planner::new()
        .with_nginx_container("edge")
        .plan(&[proxy, app], Some(&config));
    assert_eq!(plan.nginx_container.as_deref(), Some("edge"));
    assert_eq!(plan.candidates.len(), 1);
    let app = &plan.candidates[0];
    assert_eq!(
        app.classification,
        Classification::Ready,
        "{:#?}",
        app.findings
    );
    assert_eq!(
        app.exposure,
        Exposure::Public {
            port: NonZeroU16::new(3000).unwrap()
        }
    );
    assert_eq!(app.domains[0].as_str(), "app.example.test");
    assert_eq!(app.project.as_str(), "imported");
    // A redirect to another domain stays in nginx.
    assert_eq!(plan.sites[1].kind, SiteKind::Redirect);
    assert_eq!(plan.sites[1].candidates.len(), 0);
}

#[test]
fn reports_syntax_errors_with_file_and_line() {
    let cases = [
        (
            "# configuration file /etc/nginx/nginx.conf:\nhttp {\n  include /etc/nginx/conf.d/*.conf;\n}\n# configuration file /etc/nginx/conf.d/a.conf:\nserver {\n  server_name \"a.example.com;\n}\n",
            "/etc/nginx/conf.d/a.conf:2: unterminated quoted string",
        ),
        (
            "http {\n server {\n  listen 80;\n }\n",
            "nginx.conf:4: unexpected end of file, expecting `}`",
        ),
        ("server { }\n}\n", "nginx.conf:2: unexpected `}`"),
        (
            "server {\n listen 80\n}\n",
            "nginx.conf:2: directive `listen` is not terminated by `;`",
        ),
        ("server_name a;\n;\n", "nginx.conf:2: unexpected `;`"),
        ("{ }", "nginx.conf:1: unexpected `{`"),
        (
            "listen 80",
            "nginx.conf:1: directive `listen` is not terminated by `;`",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(parse(input).unwrap_err().to_string(), expected, "{input}");
    }
    let deep = format!("{}{}", "a {".repeat(100), "}".repeat(100));
    assert!(
        parse(&deep)
            .unwrap_err()
            .message
            .contains("nested too deeply")
    );
}

#[test]
fn includes_resolve_relative_paths_globs_and_missing_files() {
    let dump = "\
# configuration file /etc/nginx/nginx.conf:
http {
    include sites/*.conf;
    include /etc/nginx/missing.conf;
    include /etc/nginx/none/*.conf;
    include loop.conf;
}
# configuration file /etc/nginx/sites/b.conf:
server { server_name b.example.com; }
# configuration file /etc/nginx/sites/a.conf:
server { server_name a.example.com; }
# configuration file /etc/nginx/loop.conf:
include loop.conf;
";
    let config = parse(dump).unwrap();
    // Sorted like glob(3), whatever the dump's order.
    let names: Vec<&str> = config
        .sites
        .iter()
        .map(|s| s.server_names[0].as_str())
        .collect();
    assert_eq!(names, ["a.example.com", "b.example.com"]);
    assert_eq!(
        config.sites[0].origin.as_deref(),
        Some("/etc/nginx/sites/a.conf:1")
    );
    // Empty input and a dump without sites are fine.
    assert_eq!(parse("").unwrap(), NginxConfig::default());
    assert_eq!(parse("events {}\n").unwrap(), NginxConfig::default());
}

#[test]
fn unresolved_includes_reach_the_planner() {
    let dump = "\
# configuration file /etc/nginx/nginx.conf:
http { server { server_name x.example.com; location / { proxy_pass http://127.0.0.1:1; include /etc/nginx/gone.conf; } } }
";
    let config = parse(dump).unwrap();
    let directives = &config.sites[0].locations[0].directives;
    assert_eq!(
        directives[0].to_string(),
        "include /etc/nginx/gone.conf; (/etc/nginx/nginx.conf:1)"
    );
}
