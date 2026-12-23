//! Planner tests: matching, classification, names, volumes, cutover, sites.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::num::NonZeroU16;

use super::planner::slugify;
use super::*;
use crate::ports::PortProtocol;
use crate::{BindPolicy, Exposure, Hostname, VolumeSource};

fn container(name: &str, image: &str) -> DiscoveredContainer {
    DiscoveredContainer {
        id: format!("{name}-0123456789abcdef"),
        name: name.to_owned(),
        image: image.to_owned(),
        image_in_registry: Some(true),
        running: true,
        env: DiscoveredEnv::new(),
        ports: Vec::new(),
        mounts: Vec::new(),
        networks: vec![DiscoveredNetwork {
            name: "bridge".into(),
            ip: Some(format!("172.17.0.{}", name.len()).parse().unwrap()),
            aliases: Vec::new(),
        }],
        network_mode: NetworkMode::Bridge,
        privileged: false,
        restart: DiscoveredRestart::UnlessStopped,
        command: None,
        entrypoint: None,
        extra_settings: Vec::new(),
        labels: BTreeMap::new(),
    }
}

fn published(container_port: u16, host_port: u16) -> DiscoveredPort {
    DiscoveredPort {
        container_port: NonZeroU16::new(container_port).unwrap(),
        protocol: PortProtocol::Tcp,
        host_ip: None,
        host_port: Some(host_port),
    }
}

fn on_network(
    mut c: DiscoveredContainer,
    network: &str,
    ip: &str,
    aliases: &[&str],
) -> DiscoveredContainer {
    c.networks.push(DiscoveredNetwork {
        name: network.into(),
        ip: Some(ip.parse().unwrap()),
        aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
    });
    c
}

fn compose(mut c: DiscoveredContainer, project: &str, service: &str) -> DiscoveredContainer {
    c.labels
        .insert(COMPOSE_PROJECT_LABEL.into(), project.into());
    c.labels
        .insert(COMPOSE_SERVICE_LABEL.into(), service.into());
    c
}

fn mount(source: MountSource, target: &str, read_only: bool) -> DiscoveredMount {
    DiscoveredMount {
        source,
        target: target.into(),
        read_only,
    }
}

fn d(name: &str, args: &[&str]) -> NginxDirective {
    NginxDirective::new(name, args.iter().copied())
}

fn listen(args: &[&str]) -> NginxListen {
    NginxListen::parse(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>()).unwrap()
}

fn location(path: &str, proxy: Option<&str>, directives: Vec<NginxDirective>) -> NginxLocation {
    NginxLocation {
        proxy_pass: proxy.map(str::to_owned),
        directives,
        ..NginxLocation::prefix(path)
    }
}

/// `server { listen 80; server_name <names>; location / { proxy_pass <target>; } }`
fn proxy_site(names: &[&str], target: &str) -> NginxSite {
    NginxSite {
        server_names: names.iter().map(|n| (*n).to_owned()).collect(),
        listens: vec![listen(&["80"])],
        locations: vec![location(
            "/",
            Some(target),
            vec![
                d("proxy_set_header", &["Host", "$host"]),
                d("proxy_set_header", &["X-Forwarded-Proto", "$scheme"]),
                d(
                    "proxy_set_header",
                    &["X-Forwarded-For", "$proxy_add_x_forwarded_for"],
                ),
            ],
        )],
        origin: Some("/etc/nginx/conf.d/site.conf:1".into()),
        ..NginxSite::default()
    }
}

fn config(sites: Vec<NginxSite>) -> NginxConfig {
    NginxConfig {
        sites,
        upstreams: Vec::new(),
    }
}

fn plan(containers: &[DiscoveredContainer], nginx: &NginxConfig) -> MigrationPlan {
    Planner::new().plan(containers, Some(nginx))
}

fn messages(c: &Candidate) -> Vec<String> {
    c.findings.iter().map(ToString::to_string).collect()
}

fn has_finding(c: &Candidate, level: Classification, needle: &str) -> bool {
    c.findings
        .iter()
        .any(|f| f.level == level && f.to_string().contains(needle))
}

fn port(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap()
}

// --- Matching ---------------------------------------------------------------

#[test]
fn a_single_root_location_on_a_published_port_is_ready() {
    let mut app = container("shop-web", "ghcr.io/acme/shop:1.4");
    app.ports.push(published(3000, 8080));
    let plan = plan(
        &[app],
        &config(vec![proxy_site(
            &["shop.example.com"],
            "http://127.0.0.1:8080",
        )]),
    );

    let c = &plan.candidates[0];
    assert_eq!(c.classification, Classification::Ready, "{:?}", messages(c));
    assert_eq!(c.exposure, Exposure::Public { port: port(3000) });
    assert_eq!(c.domains[0].as_str(), "shop.example.com");
    assert_eq!(c.sites, [0]);
    assert_eq!(c.project.as_str(), IMPORTED_PROJECT);
    assert_eq!(c.service.as_str(), "shop-web");
    assert_eq!(c.image.as_ref().unwrap().as_str(), "ghcr.io/acme/shop:1.4");
    assert_eq!(c.cutover, Cutover::BlueGreen);
    assert!(c.is_importable());
    assert_eq!(plan.sites[0].kind, SiteKind::Proxy);
    assert_eq!(plan.sites[0].candidates, [0]);
}

#[test]
fn matches_localhost_and_ports_bound_to_loopback() {
    let mut app = container("api", "acme/api:2");
    app.ports.push(DiscoveredPort {
        host_ip: Some("127.0.0.1".parse().unwrap()),
        ..published(8000, 9000)
    });
    let p = plan(
        std::slice::from_ref(&app),
        &config(vec![proxy_site(
            &["api.example.com"],
            "http://localhost:9000/",
        )]),
    );
    assert_eq!(
        p.candidates[0].exposure,
        Exposure::Public { port: port(8000) }
    );
    assert_eq!(p.candidates[0].classification, Classification::Ready);

    // A loopback-only port is not reachable on a host address.
    let host: IpAddr = "203.0.113.7".parse().unwrap();
    let p = Planner::new().with_host_addresses(vec![host]).plan(
        &[app],
        Some(&config(vec![proxy_site(
            &["api.example.com"],
            "http://203.0.113.7:9000",
        )])),
    );
    assert_eq!(p.candidates[0].exposure, Exposure::Internal);
    assert_eq!(p.sites[0].candidates.len(), 0);
}

#[test]
fn matches_host_addresses_only_when_known() {
    let mut app = container("api", "acme/api:2");
    app.ports.push(published(8000, 9000));
    let nginx = config(vec![proxy_site(
        &["api.example.com"],
        "http://10.0.0.4:9000",
    )]);
    assert_eq!(
        plan(std::slice::from_ref(&app), &nginx).candidates[0].exposure,
        Exposure::Internal
    );
    let p = Planner::new()
        .with_host_addresses(vec!["10.0.0.4".parse().unwrap()])
        .plan(&[app], Some(&nginx));
    assert_eq!(
        p.candidates[0].exposure,
        Exposure::Public { port: port(8000) }
    );
}

#[test]
fn matches_network_addresses_names_and_aliases() {
    let app = on_network(
        container("blog", "ghost:5"),
        "web",
        "172.20.0.5",
        &["ghost", "blog-svc"],
    );
    for target in [
        "http://172.20.0.5:2368",
        "http://blog:2368",
        "http://ghost:2368",
        "http://BLOG-SVC:2368",
    ] {
        let p = plan(
            std::slice::from_ref(&app),
            &config(vec![proxy_site(&["blog.example.com"], target)]),
        );
        assert_eq!(
            p.candidates[0].exposure,
            Exposure::Public { port: port(2368) },
            "{target}"
        );
    }
    // A name without a port is port 80.
    let p = plan(
        std::slice::from_ref(&app),
        &config(vec![proxy_site(&["blog.example.com"], "http://ghost")]),
    );
    assert_eq!(
        p.candidates[0].exposure,
        Exposure::Public { port: port(80) }
    );
    // Unknown names, other addresses and dynamic targets match nothing.
    for target in [
        "http://other:2368",
        "http://172.20.0.6:2368",
        "http://$backend:2368",
        "http://unix:/run/app.sock",
    ] {
        let p = plan(
            std::slice::from_ref(&app),
            &config(vec![proxy_site(&["blog.example.com"], target)]),
        );
        assert_eq!(p.candidates[0].exposure, Exposure::Internal, "{target}");
    }
}

#[test]
fn nginx_in_a_container_is_excluded_and_its_loopback_is_not_the_hosts() {
    let nginx_c = container("proxy", "nginx:1.27");
    let mut app = on_network(
        container("app", "acme/app:1"),
        "front",
        "172.21.0.3",
        &["app"],
    );
    app.ports.push(published(3000, 3000));
    let planner = Planner::new().with_nginx_container("proxy");

    let p = planner.plan(
        &[nginx_c.clone(), app.clone()],
        Some(&config(vec![proxy_site(
            &["app.example.com"],
            "http://127.0.0.1:3000",
        )])),
    );
    assert_eq!(p.nginx_container.as_deref(), Some("proxy"));
    assert_eq!(p.candidates.len(), 1);
    assert_eq!(p.candidates[0].exposure, Exposure::Internal);

    let p = planner.plan(
        &[nginx_c.clone(), app],
        Some(&config(vec![proxy_site(
            &["app.example.com"],
            "http://app:3000",
        )])),
    );
    assert_eq!(
        p.candidates[0].exposure,
        Exposure::Public { port: port(3000) }
    );

    // By id prefix too.
    let p = Planner::new()
        .with_nginx_container(&nginx_c.id[..12])
        .plan(&[nginx_c], None);
    assert_eq!(p.candidates.len(), 0);
    assert_eq!(p.nginx_container.as_deref(), Some("proxy"));
}

#[test]
fn upstreams_are_resolved() {
    let app = on_network(
        container("api", "acme/api:1"),
        "web",
        "172.20.0.9",
        &["api"],
    );
    let mut nginx = config(vec![proxy_site(&["api.example.com"], "http://backend")]);
    nginx.upstreams.push(NginxUpstream {
        name: "backend".into(),
        servers: vec!["api:8080".into()],
        origin: None,
    });
    let p = plan(std::slice::from_ref(&app), &nginx);
    assert_eq!(
        p.candidates[0].exposure,
        Exposure::Public { port: port(8080) }
    );
    assert_eq!(p.candidates[0].classification, Classification::Ready);

    // Several servers need review.
    nginx.upstreams[0].servers.push("api-2:8080".into());
    let p = plan(&[app], &nginx);
    let c = &p.candidates[0];
    assert_eq!(c.classification, Classification::NeedsReview);
    assert!(has_finding(
        c,
        Classification::NeedsReview,
        "upstream `backend` has 2 servers"
    ));
}

// --- Site classification -----------------------------------------------------

fn reviewed(site: NginxSite) -> Candidate {
    let app = on_network(
        container("app", "acme/app:1"),
        "web",
        "172.20.0.2",
        &["app"],
    );
    plan(&[app], &config(vec![site])).candidates.remove(0)
}

#[test]
fn other_locations_need_review_with_the_exact_location() {
    let mut site = proxy_site(&["app.example.com"], "http://app:3000");
    let mut api = location("/api/", Some("http://app:3000"), Vec::new());
    api.origin = Some("/etc/nginx/sites-enabled/app:14".into());
    site.locations.push(api);
    site.locations.push(location(
        "/static/",
        None,
        vec![d("alias", &["/srv/app/static/"])],
    ));
    let c = reviewed(site);
    assert_eq!(c.classification, Classification::NeedsReview);
    let all = messages(&c);
    assert!(
        all.iter()
            .any(|m| m.contains("location /api/ (/etc/nginx/sites-enabled/app:14)")),
        "{all:?}"
    );
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "location not proxied to this container: location /static/"
    ));
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "static files, not served by Caddy: alias /srv/app/static/;"
    ));
}

#[test]
fn unsupported_directives_are_listed_exactly() {
    let cases: Vec<(NginxDirective, &str)> = vec![
        (d("auth_basic", &["Restricted"]), "access control"),
        (
            d("auth_basic_user_file", &["/etc/nginx/.htpasswd"]),
            "access control",
        ),
        (d("allow", &["10.0.0.0/8"]), "access control"),
        (
            d("add_header", &["X-Frame-Options", "DENY"]),
            "custom response header",
        ),
        (
            d("proxy_set_header", &["X-Api-Key", "abc"]),
            "custom request header",
        ),
        (
            d("proxy_set_header", &["Upgrade", "$http_upgrade"]),
            "WebSocket",
        ),
        (
            d("proxy_set_header", &["Connection", "upgrade"]),
            "WebSocket",
        ),
        (
            d("rewrite", &["^/old/(.*)$", "/new/$1", "break"]),
            "rewrite",
        ),
        (d("return", &["403"]), "rewrite or redirect"),
        (d("root", &["/var/www/html"]), "static files"),
        (d("try_files", &["$uri", "@app"]), "static files"),
        (d("include", &["snippets/missing.conf"]), "include"),
        (d("limit_req", &["zone=one"]), "unsupported directive"),
        (
            d("proxy_redirect", &["http://app/", "/"]),
            "unsupported directive",
        ),
    ];
    for (directive, needle) in cases {
        let text = directive.to_string();
        // At location level.
        let mut site = proxy_site(&["app.example.com"], "http://app:3000");
        site.locations[0].directives.push(directive.clone());
        let c = reviewed(site);
        assert_eq!(c.classification, Classification::NeedsReview, "{text}");
        assert!(
            c.findings.iter().any(
                |f| f.message.contains(needle) && f.directive.as_deref() == Some(text.as_str())
            ),
            "{text}: {:?}",
            messages(&c)
        );
        // At server level.
        let mut site = proxy_site(&["app.example.com"], "http://app:3000");
        site.directives.push(directive);
        assert_eq!(
            reviewed(site).classification,
            Classification::NeedsReview,
            "{text}"
        );
    }
}

#[test]
fn benign_directives_keep_a_site_ready() {
    let mut site = proxy_site(&["app.example.com"], "http://app:3000");
    site.listens.push(listen(&["443", "ssl", "http2"]));
    site.listens.push(listen(&["[::]:443", "ssl"]));
    site.ssl_certificate = Some("/etc/letsencrypt/live/app/fullchain.pem".into());
    site.directives.extend([
        d(
            "ssl_certificate_key",
            &["/etc/letsencrypt/live/app/privkey.pem"],
        ),
        d("ssl_protocols", &["TLSv1.2", "TLSv1.3"]),
        d("access_log", &["/var/log/nginx/app.log"]),
        d("client_max_body_size", &["50m"]),
        d("gzip", &["on"]),
        d("gzip_types", &["text/css"]),
        d("http2", &["on"]),
    ]);
    site.locations[0].directives.extend([
        d("proxy_http_version", &["1.1"]),
        d("proxy_read_timeout", &["300s"]),
        d("proxy_buffering", &["off"]),
        d("proxy_redirect", &["off"]),
        d("proxy_set_header", &["X-Real-IP", "$remote_addr"]),
    ]);
    let c = reviewed(site);
    assert_eq!(
        c.classification,
        Classification::Ready,
        "{:?}",
        messages(&c)
    );
    // The certificate is a note.
    assert!(has_finding(
        &c,
        Classification::Ready,
        "is not imported: Caddy issues one through ACME"
    ));
}

#[test]
fn https_targets_path_rewrites_and_odd_ports_need_review() {
    let c = reviewed(proxy_site(&["app.example.com"], "https://app:3443"));
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "proxies over HTTPS"
    ));

    let c = reviewed(proxy_site(&["app.example.com"], "http://app:3000/v2/"));
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "rewrites the path to `/v2/`"
    ));

    let mut site = proxy_site(&["app.example.com"], "http://app:3000");
    site.listens = vec![listen(&["8080"])];
    let c = reviewed(site);
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "listens on port 8080"
    ));
}

#[test]
fn a_site_an_earlier_migration_rebound_is_behind_caddy_already() {
    // `listen 172.25.0.1:8080; # zefir-migrate: was `listen 80;``
    let mut site = proxy_site(&["app.example.com"], "http://app:3000");
    let mut rebound = listen(&["172.25.0.1:8080"]);
    rebound.handed_over = true;
    site.listens = vec![rebound.clone()];
    assert_eq!(site.handed_over_listen(), Some(&rebound));
    let c = reviewed(site.clone());
    assert!(
        !has_finding(&c, Classification::NeedsReview, "listens on port 8080"),
        "{:?}",
        messages(&c)
    );
    assert_eq!(c.domains, [Hostname::new("app.example.com").unwrap()]);

    let app = on_network(
        container("app", "acme/app:1"),
        "web",
        "172.20.0.2",
        &["app"],
    );
    let p = plan(std::slice::from_ref(&app), &config(vec![site]));
    assert_eq!(
        p.handed_over_listen().map(NginxListen::endpoint).as_deref(),
        Some("172.25.0.1:8080")
    );
    let fresh = plan(
        &[app],
        &config(vec![proxy_site(&["app.example.com"], "http://app:3000")]),
    );
    assert_eq!(fresh.handed_over_listen(), None);
}

#[test]
fn server_level_proxy_pass_maps_like_a_root_location() {
    let site = NginxSite {
        server_names: vec!["app.example.com".into()],
        listens: vec![listen(&["80"])],
        directives: vec![d("proxy_pass", &["http://app:3000"])],
        ..NginxSite::default()
    };
    let c = reviewed(site);
    assert_eq!(
        c.classification,
        Classification::Ready,
        "{:?}",
        messages(&c)
    );
    assert_eq!(c.exposure, Exposure::Public { port: port(3000) });
}

#[test]
fn server_names_become_domains_or_findings() {
    let site = proxy_site(
        &[
            "app.example.com",
            "www.app.example.com",
            "APP.example.com",
            "*.preview.example.com",
            "_",
            "",
            "localhost",
            "10.0.0.1",
            "~^(?<sub>.+)\\.example\\.com$",
            ".example.org",
        ],
        "http://app:3000",
    );
    let c = reviewed(site);
    let domains: Vec<&str> = c.domains.iter().map(crate::Hostname::as_str).collect();
    assert_eq!(
        domains,
        [
            "app.example.com",
            "www.app.example.com",
            "*.preview.example.com"
        ]
    );
    assert!(has_finding(&c, Classification::NeedsReview, "`localhost`"));
    assert!(has_finding(&c, Classification::NeedsReview, "`10.0.0.1`"));
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "regular-expression server_name"
    ));
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "`.example.org`"
    ));
    assert!(!messages(&c).iter().any(|m| m.contains("`_`")));

    // Proxied without any domain.
    let c = reviewed(proxy_site(&["_"], "http://app:3000"));
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "no server_name is a domain"
    ));
}

#[test]
fn several_sites_merge_domains_and_several_ports_need_review() {
    let app = on_network(
        container("app", "acme/app:1"),
        "web",
        "172.20.0.2",
        &["app"],
    );
    let p = plan(
        std::slice::from_ref(&app),
        &config(vec![
            proxy_site(&["a.example.com"], "http://app:3000"),
            proxy_site(&["b.example.com", "a.example.com"], "http://app:3000"),
        ]),
    );
    let c = &p.candidates[0];
    assert_eq!(c.classification, Classification::Ready, "{:?}", messages(c));
    assert_eq!(c.domains.len(), 2);
    assert_eq!(c.sites, [0, 1]);

    let p = plan(
        &[app],
        &config(vec![
            proxy_site(&["a.example.com"], "http://app:3001"),
            proxy_site(&["b.example.com"], "http://app:3000"),
        ]),
    );
    let c = &p.candidates[0];
    assert_eq!(c.exposure, Exposure::Public { port: port(3000) });
    assert!(has_finding(
        c,
        Classification::NeedsReview,
        "several container ports (3000, 3001)"
    ));
}

#[test]
fn a_site_split_across_containers_needs_review_on_both() {
    let web = on_network(
        container("web", "acme/web:1"),
        "net",
        "172.20.0.2",
        &["web"],
    );
    let api = on_network(
        container("api", "acme/api:1"),
        "net",
        "172.20.0.3",
        &["api"],
    );
    let mut site = proxy_site(&["app.example.com"], "http://web:3000");
    site.locations
        .push(location("/api/", Some("http://api:8000"), Vec::new()));
    let p = plan(&[web, api], &config(vec![site]));
    for c in &p.candidates {
        assert_eq!(
            c.classification,
            Classification::NeedsReview,
            "{}",
            c.container_name
        );
        assert!(has_finding(
            c,
            Classification::NeedsReview,
            "also routes to other containers"
        ));
        assert_eq!(c.domains[0].as_str(), "app.example.com");
    }
    assert_eq!(p.sites[0].candidates, [0, 1]);
}

// --- Redirects and kept sites -------------------------------------------------

fn redirect_site(names: &[&str], directives: Vec<NginxDirective>) -> NginxSite {
    NginxSite {
        server_names: names.iter().map(|n| (*n).to_owned()).collect(),
        listens: vec![listen(&["80"])],
        directives,
        ..NginxSite::default()
    }
}

#[test]
fn https_redirect_blocks_go_with_their_domains() {
    let app = on_network(
        container("app", "acme/app:1"),
        "web",
        "172.20.0.2",
        &["app"],
    );
    let mut https = proxy_site(&["app.example.com"], "http://app:3000");
    https.listens = vec![listen(&["443", "ssl", "http2"])];
    let sites = vec![
        redirect_site(
            &["app.example.com"],
            vec![d("return", &["301", "https://$host$request_uri"])],
        ),
        https,
        redirect_site(
            &["other.example.com"],
            vec![d("return", &["301", "https://$server_name$request_uri"])],
        ),
    ];
    let p = plan(&[app], &config(sites));
    assert_eq!(p.sites[0].kind, SiteKind::HttpsRedirect);
    assert_eq!(p.sites[2].kind, SiteKind::HttpsRedirect);
    assert_eq!(p.sites[0].candidates, [0]);
    assert_eq!(p.sites[2].candidates.len(), 0);
    let c = &p.candidates[0];
    assert_eq!(c.classification, Classification::Ready, "{:?}", messages(c));
    assert_eq!(c.sites, [1, 0]);
    assert!(has_finding(
        c,
        Classification::Ready,
        "HTTP to HTTPS redirect"
    ));

    // Only the unmigrated site stays when nothing of it is selected.
    let kept: Vec<usize> = p
        .kept_sites(&[0])
        .map(|s| p.sites.iter().position(|x| x == s).unwrap())
        .collect();
    assert_eq!(kept, [2]);
}

#[test]
fn redirect_variants_are_recognized() {
    let kinds = [
        (
            vec![d("return", &["https://example.com$request_uri"])],
            SiteKind::HttpsRedirect,
        ),
        (
            vec![d("return", &["308", "https://example.com:443$request_uri"])],
            SiteKind::HttpsRedirect,
        ),
        (
            vec![d(
                "rewrite",
                &["^", "https://$host$request_uri", "permanent"],
            )],
            SiteKind::HttpsRedirect,
        ),
        (
            vec![NginxDirective {
                block: Some(vec![d("return", &["301", "https://$host$request_uri"])]),
                ..d("if", &["($scheme", "=", "http)"])
            }],
            SiteKind::HttpsRedirect,
        ),
        (
            vec![d("return", &["301", "https://www.example.com$request_uri"])],
            SiteKind::Redirect,
        ),
        (
            vec![d("return", &["302", "http://example.com/"])],
            SiteKind::Redirect,
        ),
        (vec![d("return", &["404"])], SiteKind::Other),
        (
            vec![d("root", &["/var/www/html"]), d("index", &["index.html"])],
            SiteKind::Static,
        ),
        (
            vec![d("fastcgi_pass", &["unix:/run/php/php-fpm.sock"])],
            SiteKind::Other,
        ),
        (Vec::new(), SiteKind::Other),
    ];
    for (directives, kind) in kinds {
        let text: Vec<String> = directives.iter().map(ToString::to_string).collect();
        let p = plan(
            &[],
            &config(vec![redirect_site(&["example.com"], directives)]),
        );
        assert_eq!(p.sites[0].kind, kind, "{text:?}");
    }
    // A redirect inside `location /` counts too.
    let mut site = redirect_site(&["example.com"], Vec::new());
    site.locations.push(location(
        "/",
        None,
        vec![d("return", &["301", "https://$host$request_uri"])],
    ));
    let p = plan(&[], &config(vec![site]));
    assert_eq!(p.sites[0].kind, SiteKind::HttpsRedirect);
}

#[test]
fn redirects_elsewhere_from_a_migrated_domain_need_review() {
    let app = on_network(
        container("app", "acme/app:1"),
        "web",
        "172.20.0.2",
        &["app"],
    );
    let sites = vec![
        proxy_site(&["example.com"], "http://app:3000"),
        redirect_site(
            &["example.com"],
            vec![d("return", &["301", "https://www.example.com$request_uri"])],
        ),
    ];
    let p = plan(&[app], &config(sites));
    let c = &p.candidates[0];
    assert_eq!(c.classification, Classification::NeedsReview);
    assert!(has_finding(
        c,
        Classification::NeedsReview,
        "to `https://www.example.com$request_uri` is not replicated"
    ));
}

#[test]
fn sites_that_stay_in_nginx_report_scheme_dependence() {
    let mut legacy = redirect_site(&["legacy.example.com"], vec![d("root", &["/srv/legacy"])]);
    legacy.locations.push(location(
        "/",
        None,
        vec![d("add_header", &["X-Proto", "$scheme"])],
    ));
    let sites = vec![
        legacy,
        redirect_site(&["ok.example.com"], vec![d("root", &["/srv/ok"])]),
        redirect_site(
            &["tls.example.com"],
            vec![NginxDirective {
                block: Some(vec![d("return", &["404"])]),
                ..d("if", &["($https", "=", "\"\")"])
            }],
        ),
        redirect_site(
            &["up.example.com"],
            vec![d("return", &["301", "https://$host$request_uri"])],
        ),
    ];
    let p = plan(&[], &config(sites));
    assert!(p.sites[0].scheme_dependent);
    assert!(!p.sites[1].scheme_dependent);
    assert!(p.sites[2].scheme_dependent);
    let kept = p.sites[0].findings_if_kept();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].level, Classification::NeedsReview);
    assert!(kept[0].to_string().contains("legacy.example.com"));
    assert_eq!(p.sites[1].findings_if_kept().len(), 0);
    let up = p.sites[3].findings_if_kept();
    assert!(up.iter().any(|f| f.message.contains("Caddy redirects")));
    // A proxied `X-Forwarded-Proto $scheme` is dependence too when kept.
    let p = plan(
        &[],
        &config(vec![proxy_site(&["x.example.com"], "http://127.0.0.1:1")]),
    );
    assert!(p.sites[0].scheme_dependent);
}

// --- Container rules ------------------------------------------------------------

#[test]
fn containers_without_an_image_reference_are_unsupported() {
    for image in [
        "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "0123456789ab",
        "",
        "Not A Valid Image",
    ] {
        let p = Planner::new().plan(&[container("built", image)], None);
        let c = &p.candidates[0];
        assert_eq!(c.classification, Classification::Unsupported, "{image}");
        assert!(c.image.is_none());
        assert!(!c.is_importable());
    }
    let mut local = container("built", "myproj-web");
    local.image_in_registry = Some(false);
    let c = Planner::new().plan(&[local], None).candidates.remove(0);
    assert_eq!(c.classification, Classification::NeedsReview);
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "in no registry"
    ));
    let mut unknown = container("built", "myproj-web");
    unknown.image_in_registry = None;
    assert_eq!(
        Planner::new().plan(&[unknown], None).candidates[0].classification,
        Classification::Ready
    );
}

#[test]
fn host_network_shared_network_and_privileged_are_unsupported() {
    let mut host = container("monitor", "netdata/netdata:stable");
    host.network_mode = NetworkMode::Host;
    let mut shared = container("sidecar", "acme/sidecar:1");
    shared.network_mode = NetworkMode::Container("abc".into());
    let mut privileged = container("dind", "docker:dind");
    privileged.privileged = true;
    let p = Planner::new().plan(&[host, shared, privileged], None);
    for c in &p.candidates {
        assert_eq!(
            c.classification,
            Classification::Unsupported,
            "{}",
            c.container_name
        );
    }
    assert!(has_finding(
        &p.candidates[0],
        Classification::Unsupported,
        "network_mode: host"
    ));
    assert!(has_finding(
        &p.candidates[1],
        Classification::Unsupported,
        "container `abc`"
    ));
    assert!(has_finding(
        &p.candidates[2],
        Classification::Unsupported,
        "privileged"
    ));

    let mut none = container("batch", "acme/batch:1");
    none.network_mode = NetworkMode::None;
    let c = Planner::new().plan(&[none], None).candidates.remove(0);
    assert_eq!(c.classification, Classification::NeedsReview);
}

#[test]
fn settings_zefir_cannot_replicate_need_review() {
    let mut c = container("worker", "acme/worker:1");
    c.running = false;
    c.command = Some(vec!["celery".into(), "worker".into()]);
    c.entrypoint = Some(vec!["/entry.sh".into()]);
    c.extra_settings = vec!["cap_add=NET_ADMIN".into()];
    c.restart = DiscoveredRestart::OnFailure { max_retries: 3 };
    let c = Planner::new().plan(&[c], None).candidates.remove(0);
    assert_eq!(c.classification, Classification::NeedsReview);
    for needle in [
        "not running",
        "`celery worker`",
        "`/entry.sh`",
        "`cap_add=NET_ADMIN`",
    ] {
        assert!(
            has_finding(&c, Classification::NeedsReview, needle),
            "{needle}"
        );
    }
    assert!(has_finding(&c, Classification::Ready, "on-failure"));
    assert_eq!(c.restart, DiscoveredRestart::OnFailure { max_retries: 3 });

    let mut no = container("job", "acme/job:1");
    no.restart = DiscoveredRestart::No;
    let c = Planner::new().plan(&[no], None).candidates.remove(0);
    assert_eq!(c.classification, Classification::Ready);
    assert!(has_finding(&c, Classification::Ready, "`no`"));
}

#[test]
fn unmatched_published_ports_need_review() {
    let mut db = container("db", "postgres:16");
    db.ports.push(published(5432, 5432));
    db.ports.push(DiscoveredPort {
        container_port: port(5432),
        protocol: PortProtocol::Tcp,
        host_ip: None,
        host_port: None,
    });
    let c = Planner::new().plan(&[db], None).candidates.remove(0);
    assert_eq!(c.exposure, Exposure::Internal);
    assert_eq!(c.classification, Classification::NeedsReview);
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "host port 5432 (5432/tcp)"
    ));
    assert_eq!(
        c.findings
            .iter()
            .filter(|f| f.message.contains("host port"))
            .count(),
        1
    );

    let mut dns = container("dns", "coredns/coredns:1");
    dns.ports.push(DiscoveredPort {
        protocol: PortProtocol::Udp,
        ..published(53, 53)
    });
    let c = Planner::new().plan(&[dns], None).candidates.remove(0);
    assert!(has_finding(&c, Classification::NeedsReview, "(53/udp)"));
}

#[test]
fn environment_is_imported_with_secret_candidates() {
    let mut c = container("api", "acme/api:1");
    c.env = DiscoveredEnv::from_docker([
        "NODE_ENV=production",
        "DATABASE_URL=postgres://app:hunter2@db:5432/app",
        "JWT_SECRET=abc",
        "EMPTY_TOKEN=",
        "FLAG",
        "invalid-name=x",
    ]);
    let c = Planner::new().plan(&[c], None).candidates.remove(0);
    let env: Vec<(&str, &str, bool)> = c
        .env
        .iter()
        .map(|e| (e.key.as_str(), e.value.as_str(), e.secret))
        .collect();
    assert_eq!(
        env,
        [
            ("NODE_ENV", "production", false),
            ("DATABASE_URL", "postgres://app:hunter2@db:5432/app", true),
            ("JWT_SECRET", "abc", true),
            ("EMPTY_TOKEN", "", false),
            ("FLAG", "", false),
        ]
    );
    assert_eq!(c.secret_candidates().count(), 2);
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "`invalid-name`"
    ));
    // Values never reach Debug output.
    let debug = format!("{c:?}");
    assert!(!debug.contains("hunter2"), "{debug}");
    assert!(!debug.contains("abc\""), "{debug}");
}

#[test]
fn discovered_env_debug_prints_keys_only() {
    let env = DiscoveredEnv::from_docker(["PASSWORD=hunter2", "A=b=c"]);
    assert_eq!(format!("{env:?}"), "[\"PASSWORD\", \"A\"]");
    assert_eq!(env.iter().nth(1), Some(("A", "b=c")));
    assert_eq!(env.len(), 2);
    assert!(!env.is_empty());
}

// --- Volumes ----------------------------------------------------------------------

#[test]
fn volumes_are_reused_in_place() {
    let mut c = container("app", "acme/app:1");
    c.mounts = vec![
        mount(
            MountSource::Volume("app_uploads".into()),
            "/srv/uploads",
            false,
        ),
        mount(MountSource::Bind("/srv/app/config".into()), "/config", true),
        mount(
            MountSource::Bind("/etc/localtime".into()),
            "/etc/localtime",
            true,
        ),
    ];
    let c = Planner::new().plan(&[c], None).candidates.remove(0);
    assert_eq!(
        c.classification,
        Classification::Ready,
        "{:?}",
        messages(&c)
    );
    let volumes: Vec<String> = c.volumes.iter().map(ToString::to_string).collect();
    assert_eq!(
        volumes,
        [
            "app_uploads:/srv/uploads",
            "/srv/app/config:/config:ro",
            "/etc/localtime:/etc/localtime:ro",
        ]
    );
}

#[test]
fn refused_bind_mounts_are_unsupported() {
    for (source, read_only) in [
        ("/var/run/docker.sock", true),
        ("/var/run/docker.sock", false),
        ("/", true),
        ("/var/lib/docker/volumes", false),
        ("/proc", true),
        ("/etc", true),
    ] {
        let mut c = container("agent", "portainer/agent:2");
        c.mounts = vec![mount(MountSource::Bind(source.into()), "/host", read_only)];
        let c = Planner::new().plan(&[c], None).candidates.remove(0);
        assert_eq!(c.classification, Classification::Unsupported, "{source}");
        assert_eq!(c.volumes.len(), 0);
        assert!(
            c.findings
                .iter()
                .any(|f| f.level == Classification::Unsupported && f.message.contains(source)),
            "{source}: {:?}",
            messages(&c)
        );
    }
}

#[test]
fn read_write_system_binds_are_offered_read_only() {
    let mut c = container("app", "acme/app:1");
    c.mounts = vec![mount(
        MountSource::Bind("/etc/letsencrypt".into()),
        "/certs",
        false,
    )];
    let c = Planner::new().plan(&[c], None).candidates.remove(0);
    assert_eq!(c.classification, Classification::NeedsReview);
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "offered read-only"
    ));
    assert_eq!(c.volumes[0].to_string(), "/etc/letsencrypt:/certs:ro");
}

#[test]
fn nodes_can_refuse_more_bind_paths() {
    let mut c = container("app", "acme/app:1");
    c.mounts = vec![mount(
        MountSource::Bind("/srv/zefir/data".into()),
        "/data",
        false,
    )];
    let planner =
        Planner::new().with_bind_policy(BindPolicy::standard().deny("/srv/zefir".parse().unwrap()));
    assert_eq!(
        planner.plan(&[c], None).candidates[0].classification,
        Classification::Unsupported
    );
}

#[test]
fn odd_mounts_need_review_or_are_unsupported() {
    let mut c = container("app", "acme/app:1");
    c.mounts = vec![
        mount(MountSource::Tmpfs, "/tmp/cache", false),
        mount(MountSource::Other("npipe".into()), "/pipe", false),
    ];
    let c = Planner::new().plan(&[c], None).candidates.remove(0);
    assert_eq!(c.classification, Classification::NeedsReview);
    assert_eq!(c.volumes.len(), 0);
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "tmpfs mount at /tmp/cache"
    ));
    assert!(has_finding(
        &c,
        Classification::NeedsReview,
        "npipe mount at /pipe"
    ));

    for bad in [
        mount(MountSource::Volume("_bad".into()), "/data", false),
        mount(MountSource::Bind("relative/path".into()), "/data", false),
        mount(MountSource::Volume("good".into()), "relative", false),
    ] {
        let mut c = container("app", "acme/app:1");
        c.mounts = vec![bad.clone()];
        let c = Planner::new().plan(&[c], None).candidates.remove(0);
        assert_eq!(c.classification, Classification::Unsupported, "{bad:?}");
    }
}

// --- Cutover ----------------------------------------------------------------------

#[test]
fn databases_with_read_write_data_are_stop_first() {
    for (image, target) in [
        ("postgres:16", "/var/lib/postgresql/data"),
        ("docker.io/library/mysql:8", "/var/lib/mysql"),
        ("bitnami/postgresql:16", "/bitnami/postgresql"),
        ("mongo:7", "/data/db"),
        ("redis:7-alpine", "/data"),
        ("acme/custom-pg:1", "/var/lib/postgresql/data"),
    ] {
        let mut c = container("db", image);
        c.mounts = vec![mount(MountSource::Volume("dbdata".into()), target, false)];
        let c = Planner::new().plan(&[c], None).candidates.remove(0);
        let Cutover::StopFirst { reason } = &c.cutover else {
            panic!("{image} should be stop-first");
        };
        assert!(reason.contains("never mounted twice"), "{reason}");
        assert!(reason.contains(target), "{reason}");
    }
}

#[test]
fn other_workloads_keep_blue_green() {
    let cases = [
        // A database without data volumes.
        ("redis:7", Vec::new()),
        // A database whose only volume is read-only.
        (
            "postgres:16",
            vec![mount(
                MountSource::Bind("/srv/init".into()),
                "/docker-entrypoint-initdb.d",
                true,
            )],
        ),
        // An application with a read-write volume.
        (
            "acme/app:1",
            vec![mount(
                MountSource::Volume("uploads".into()),
                "/srv/uploads",
                false,
            )],
        ),
    ];
    for (image, mounts) in cases {
        let mut c = container("x", image);
        c.mounts = mounts;
        assert_eq!(
            Planner::new().plan(&[c], None).candidates[0].cutover,
            Cutover::BlueGreen,
            "{image}"
        );
    }
}

// --- Names --------------------------------------------------------------------

#[test]
fn compose_projects_become_projects() {
    let web = compose(container("shop-web-1", "acme/web:1"), "shop", "web");
    let db = compose(container("shop-db-1", "postgres:16"), "shop", "db");
    let loose = container("my_blog", "ghost:5");
    let p = Planner::new().plan(&[web, db, loose], None);
    let names: Vec<(&str, &str)> = p
        .candidates
        .iter()
        .map(|c| (c.project.as_str(), c.service.as_str()))
        .collect();
    assert_eq!(
        names,
        [("shop", "web"), ("shop", "db"), ("imported", "my-blog")]
    );
    assert!(has_finding(
        &p.candidates[2],
        Classification::Ready,
        "becomes service `my-blog`"
    ));
    assert_eq!(p.candidate("shop-db-1").unwrap().service.as_str(), "db");
    assert!(p.candidate("missing").is_none());
}

#[test]
fn names_are_made_valid_and_unique() {
    let a = compose(container("a", "acme/a:1"), "My_Project.Prod", "API");
    let b = compose(container("b", "acme/b:1"), "My_Project.Prod", "api");
    let c = compose(container("c", "acme/c:1"), "1234", "worker");
    let long = container("a-very-long-container-name-indeed", "acme/d:1");
    let long2 = container("a-very-long-container-name-again", "acme/d:1");
    let p = Planner::new().plan(&[a, b, c, long, long2], None);
    let names: Vec<(&str, &str)> = p
        .candidates
        .iter()
        .map(|c| (c.project.as_str(), c.service.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("my-project-prod", "api"),
            ("my-project-prod", "api-2"),
            ("imported", "worker"),
            ("imported", "a-very-long-containe"),
            ("imported", "a-very-long-contai-2"),
        ]
    );
    assert!(has_finding(
        &p.candidates[0],
        Classification::Ready,
        "becomes project `my-project-prod`"
    ));
    assert!(has_finding(
        &p.candidates[1],
        Classification::NeedsReview,
        "already taken"
    ));
    assert!(has_finding(
        &p.candidates[2],
        Classification::NeedsReview,
        "Compose project `1234`"
    ));
}

#[test]
fn slugs_follow_the_name_rules() {
    assert_eq!(slugify("Hello World").as_deref(), Some("hello-world"));
    assert_eq!(slugify("__x__y__").as_deref(), Some("x-y"));
    assert_eq!(slugify("9lives").as_deref(), Some("lives"));
    assert_eq!(slugify("app-1").as_deref(), Some("app-1"));
    assert_eq!(slugify("123").as_deref(), None);
    assert_eq!(slugify("").as_deref(), None);
    assert_eq!(
        slugify("ab---------------------------c").as_deref(),
        Some("ab-c")
    );
    assert_eq!(
        slugify("abcdefghijklmnopqrs-tuv").as_deref(),
        Some("abcdefghijklmnopqrs")
    );
}

#[test]
fn classification_orders_and_displays() {
    assert!(Classification::Ready < Classification::NeedsReview);
    assert!(Classification::NeedsReview < Classification::Unsupported);
    assert_eq!(Classification::NeedsReview.to_string(), "needs_review");
    assert_eq!(Classification::Ready.as_str(), "ready");
    assert_eq!(Classification::Unsupported.as_str(), "unsupported");
}

#[test]
fn without_nginx_every_container_is_internal() {
    let mut a = container("a", "acme/a:1");
    a.mounts = vec![mount(MountSource::Volume("adata".into()), "/data", false)];
    let p = Planner::new().plan(&[a], None);
    assert_eq!(p.sites.len(), 0);
    assert_eq!(p.candidates[0].exposure, Exposure::Internal);
    assert_eq!(p.candidates[0].domains.len(), 0);
    assert!(matches!(
        p.candidates[0].volumes[0].source,
        VolumeSource::Named(_)
    ));
}
