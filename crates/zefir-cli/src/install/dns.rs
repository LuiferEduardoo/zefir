//! The DNS preflight of an all-in-one install with a domain: the dashboard is
//! published on the domain with a Let's Encrypt certificate, which can only be
//! issued when the domain resolves to this server.
//!
//! [`classify`] is pure: it compares the addresses the domain resolves to
//! (through [`super::facts::HostProbe::resolve`]) with the host's own
//! addresses. No third-party "what is my IP" service is called: a server
//! behind 1:1 NAT (EC2, most clouds) never sees its public address on an
//! interface, so a mismatch only warns.

use std::net::IpAddr;

use zefir_domain::Hostname;

use super::facts::{Check, Level};
use super::options::{InstallOptions, Mode};

/// The name of the checks [`classify`] returns.
pub const CHECK: &str = "dns";

/// Returns `true` for an IPv6 address reachable from the Internet: not
/// loopback, unspecified, link-local (`fe80::/10`) or unique local
/// (`fc00::/7`).
fn global_v6(address: &IpAddr) -> bool {
    match address {
        IpAddr::V4(_) => false,
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || first & 0xffc0 == 0xfe80
                || first & 0xfe00 == 0xfc00)
        }
    }
}

fn list(addresses: &[IpAddr]) -> String {
    addresses
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Classifies the resolution of `domain` against the host's own addresses
/// (`local`, loopback excluded):
///
/// | Resolution | Level |
/// |---|---|
/// | no address (or an error) | fail: the certificate cannot be issued |
/// | an address of this host | pass |
/// | only other addresses | warn: NAT, or DNS points elsewhere |
///
/// plus a warning when the domain has an IPv6 record but the host has no
/// global IPv6 address (Let's Encrypt prefers IPv6 and would fail).
#[must_use]
pub fn classify(
    domain: &Hostname,
    resolved: &Result<Vec<IpAddr>, String>,
    local: &[IpAddr],
) -> Vec<Check> {
    let records = match resolved {
        Ok(records) if !records.is_empty() => records,
        Ok(_) | Err(_) => {
            let why = resolved
                .as_ref()
                .err()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default();
            return vec![Check::new(
                CHECK,
                Level::Fail,
                format!(
                    "{domain} does not resolve{why}: create an A record pointing to this server, \
                     then run the installer again (or pass --skip-dns-check)"
                ),
            )];
        }
    };
    let mut checks = vec![if records.iter().any(|r| local.contains(r)) {
        Check::new(
            CHECK,
            Level::Pass,
            format!("{domain} resolves to this server ({})", list(records)),
        )
    } else {
        Check::new(
            CHECK,
            Level::Warn,
            format!(
                "{domain} resolves to {}, not an address of this server: fine behind NAT \
                 (most clouds), otherwise DNS points elsewhere and the certificate will fail",
                list(records)
            ),
        )
    }];
    if records.iter().any(IpAddr::is_ipv6) && !local.iter().any(global_v6) {
        checks.push(Check::new(
            CHECK,
            Level::Warn,
            format!(
                "{domain} has an AAAA record but this server has no global IPv6 address: \
                 Let's Encrypt prefers IPv6 and validation will likely fail (remove the record \
                 or configure IPv6)"
            ),
        ));
    }
    checks
}

/// The domain the DNS preflight checks for `options`: all-in-one with a
/// domain, unless `--skip-dns-check`.
#[must_use]
pub fn checked_domain(options: &InstallOptions) -> Option<&Hostname> {
    options
        .domain
        .as_ref()
        .filter(|_| options.mode == Mode::AllInOne && !options.skip_dns_check)
}

/// [`classify`] for `options`: in a dry run a failure only warns.
#[must_use]
pub fn preflight(
    options: &InstallOptions,
    domain: &Hostname,
    resolved: &Result<Vec<IpAddr>, String>,
    local: &[IpAddr],
) -> Vec<Check> {
    classify(domain, resolved, local)
        .into_iter()
        .map(|mut check| {
            if options.dry_run && check.level == Level::Fail {
                check.level = Level::Warn;
            }
            check
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn levels(resolved: Result<&[&str], &str>, local: &[&str]) -> Vec<Level> {
        let domain = Hostname::new("zefir.example.com").unwrap();
        let resolved = resolved
            .map(|r| r.iter().map(|a| ip(a)).collect())
            .map_err(str::to_owned);
        let local: Vec<IpAddr> = local.iter().map(|a| ip(a)).collect();
        classify(&domain, &resolved, &local)
            .into_iter()
            .map(|c| c.level)
            .collect()
    }

    /// Resolution, local addresses, expected levels.
    type Case<'a> = (Result<&'a [&'a str], &'a str>, &'a [&'a str], &'a [Level]);

    #[test]
    fn classifies_the_resolution() {
        use Level::{Fail, Pass, Warn};
        let host = ["203.0.113.7", "10.0.0.4"];
        let dual = ["203.0.113.7", "2001:db8::7"];
        let v4_only_local = ["203.0.113.7", "fe80::1", "fd00::1"];
        let cases: [Case<'_>; 8] = [
            // No record at all.
            (Ok(&[]), &host, &[Fail]),
            (Err("no such host"), &host, &[Fail]),
            // An A record of this server.
            (Ok(&["203.0.113.7"]), &host, &[Pass]),
            // Several records, one of them ours.
            (Ok(&["198.51.100.1", "10.0.0.4"]), &host, &[Pass]),
            // Behind 1:1 NAT, or pointing elsewhere.
            (Ok(&["198.51.100.1"]), &host, &[Warn]),
            // A and AAAA, the host has both.
            (Ok(&dual), &dual, &[Pass]),
            // An AAAA record, the host only has link-local/ULA IPv6.
            (Ok(&dual), &v4_only_local, &[Pass, Warn]),
            // An AAAA record only, elsewhere, no IPv6 here.
            (Ok(&["2001:db8::9"]), &host, &[Warn, Warn]),
        ];
        for (resolved, local, expected) in cases {
            assert_eq!(
                levels(resolved, local),
                expected,
                "{resolved:?} with {local:?}"
            );
        }
    }

    #[test]
    fn says_what_to_do() {
        let domain = Hostname::new("zefir.example.com").unwrap();
        let checks = classify(&domain, &Err("no such host".into()), &[]);
        assert_eq!(checks[0].name, "dns");
        assert_eq!(
            checks[0].detail,
            "zefir.example.com does not resolve (no such host): create an A record pointing to \
             this server, then run the installer again (or pass --skip-dns-check)"
        );
        let checks = classify(&domain, &Ok(vec![ip("198.51.100.1")]), &[ip("10.0.0.4")]);
        assert!(
            checks[0]
                .detail
                .contains("resolves to 198.51.100.1, not an address of this server")
        );
        let checks = classify(
            &domain,
            &Ok(vec![ip("10.0.0.4"), ip("2001:db8::1")]),
            &[ip("10.0.0.4")],
        );
        assert!(checks[1].detail.contains("AAAA record"), "{checks:?}");
    }

    #[test]
    fn only_all_in_one_with_a_domain_is_checked_and_a_dry_run_only_warns() {
        use crate::install::options::RawOptions;
        let raw = RawOptions {
            mode: Some(Mode::AllInOne),
            domain: "cp.example.com".into(),
            ..RawOptions::default()
        };
        let mut options = InstallOptions::from_raw(&raw).unwrap();
        let domain = checked_domain(&options).unwrap().clone();
        let missing = Err("no such host".to_owned());
        assert_eq!(
            preflight(&options, &domain, &missing, &[])[0].level,
            Level::Fail
        );
        options.dry_run = true;
        assert_eq!(
            preflight(&options, &domain, &missing, &[])[0].level,
            Level::Warn
        );
        options.skip_dns_check = true;
        assert_eq!(checked_domain(&options), None);
        options.skip_dns_check = false;
        options.mode = Mode::Agent;
        assert_eq!(checked_domain(&options), None);
    }

    #[test]
    fn recognizes_global_ipv6_addresses() {
        assert!(global_v6(&ip("2001:db8::1")));
        for local in [
            "::1", "::", "fe80::1", "febf::1", "fc00::1", "fdff::1", "10.0.0.1",
        ] {
            assert!(!global_v6(&ip(local)), "{local}");
        }
    }
}
