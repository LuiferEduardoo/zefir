//! The migration part of the installer: plans it from the host facts,
//! resolves `--migrate` into a [`MigrationSelection`] and describes
//! candidates; [`crate::migrate`] executes it.

use std::collections::BTreeSet;
use std::num::NonZeroU16;

use zefir_domain::migration::{
    Candidate, Classification, Cutover, MigrationPlan, MigrationSelection, NginxConfig, NginxHost,
    Planner,
};
use zefir_domain::{Exposure, VolumeSource};

use super::facts::HostFacts;
use super::options::MigrateChoice;

/// Plans the migration of the host's candidate containers with the nginx
/// configuration, if it could be loaded. The nginx container is never a
/// candidate, even when its configuration could not be read. Pure.
#[must_use]
pub fn plan(
    facts: &HostFacts,
    nginx: Option<&NginxHost>,
    config: Option<&NginxConfig>,
) -> MigrationPlan {
    let mut planner = Planner::new().with_host_addresses(facts.addresses.clone());
    if let Some(NginxHost::Container(name)) = nginx {
        planner = planner.with_nginx_container(name.clone());
    }
    planner.plan(&facts.candidates(), config)
}

/// Returns `true` when `candidate` is called `name`: its container name or
/// `<project>/<service>`.
#[must_use]
pub fn is_named(candidate: &Candidate, name: &str) -> bool {
    candidate.container_name == name
        || format!("{}/{}", candidate.project, candidate.service) == name
}

/// The candidate indices `choice` designates.
///
/// # Errors
///
/// Returns a message for a name that matches no candidate or an unsupported
/// one.
pub fn choose(plan: &MigrationPlan, choice: &MigrateChoice) -> Result<Vec<usize>, String> {
    match choice {
        MigrateChoice::None => Ok(Vec::new()),
        MigrateChoice::All => Ok(plan
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_importable())
            .map(|(i, _)| i)
            .collect()),
        MigrateChoice::Only(names) => names
            .iter()
            .map(|name| {
                let index = plan
                    .candidates
                    .iter()
                    .position(|c| is_named(c, name))
                    .ok_or_else(|| format!("--migrate: no candidate container `{name}`"))?;
                if plan.candidates[index].is_importable() {
                    Ok(index)
                } else {
                    Err(format!(
                        "--migrate: `{name}` is unsupported and cannot be migrated"
                    ))
                }
            })
            .collect(),
    }
}

/// Builds the selection of `choice` (validated by the domain).
///
/// # Errors
///
/// Returns a message for an unknown or unsupported name.
pub fn select(
    plan: MigrationPlan,
    choice: &MigrateChoice,
    nginx: Option<NginxHost>,
    nginx_port: NonZeroU16,
) -> Result<MigrationSelection, String> {
    let selected = choose(&plan, choice)?;
    MigrationSelection::new(plan, selected, nginx, nginx_port).map_err(|e| e.to_string())
}

/// One-line facts about a candidate: image, domains, ports, volumes.
#[must_use]
pub fn describe(candidate: &Candidate) -> Vec<(&'static str, String)> {
    let or_none = |values: Vec<String>| {
        if values.is_empty() {
            "none".to_owned()
        } else {
            values.join(", ")
        }
    };
    vec![
        (
            "image",
            candidate
                .image
                .as_ref()
                .map_or_else(|| "none (built locally)".to_owned(), ToString::to_string),
        ),
        (
            "service",
            format!("{}/{}", candidate.project, candidate.service),
        ),
        (
            "domains",
            or_none(candidate.domains.iter().map(ToString::to_string).collect()),
        ),
        (
            "port",
            match candidate.exposure {
                Exposure::Public { port } => format!("{port} (public)"),
                Exposure::Internal => "internal".to_owned(),
            },
        ),
        (
            "volumes",
            or_none(
                candidate
                    .volumes
                    .iter()
                    .map(|v| {
                        let source = match &v.source {
                            VolumeSource::Named(name) => name.to_string(),
                            VolumeSource::Bind(path) => path.to_string(),
                        };
                        format!(
                            "{source}:{}{}",
                            v.target,
                            if v.read_only { ":ro" } else { "" }
                        )
                    })
                    .collect(),
            ),
        ),
        (
            "secrets",
            or_none(
                candidate
                    .secret_candidates()
                    .map(|e| e.key.to_string())
                    .collect(),
            ),
        ),
    ]
}

/// What the migration of `selection` will do that the operator must know:
/// the downtime of stop-first services, the port hand-over, the backup.
#[must_use]
pub fn summary_notes(selection: &MigrationSelection) -> Vec<String> {
    if selection.is_empty() {
        return Vec::new();
    }
    let mut notes = Vec::new();
    for candidate in selection.candidates() {
        if let Cutover::StopFirst { reason } = &candidate.cutover {
            notes.push(format!(
                "{}/{} is stop-first ({reason}): it is down from stopping `{}` until its new container is ready",
                candidate.project, candidate.service, candidate.container_name
            ));
        }
    }
    if let Some(nginx) = selection.nginx() {
        notes.push(match selection.handed_over_listen() {
            // An earlier migration did the hand-over: it is not repeated.
            Some(listen) => format!(
                "Caddy already holds ports 80/443: an earlier migration moved the sites nginx ({nginx}) keeps to {} behind Caddy; they stay there, Caddy keeps forwarding their domains to nginx, and nginx stops only once it serves no domain",
                listen.endpoint()
            ),
            None => format!(
                "Caddy takes ports 80/443 from nginx ({nginx}); the sites nginx keeps move to port {} behind Caddy, HTTPS redirects are disabled, and nginx stops once it serves no domain",
                selection.nginx_port()
            ),
        });
    }
    notes.push(
        "the old containers are stopped, not removed; a backup under <data-dir>/migration/ lets `zefir migrate rollback` undo everything".to_owned(),
    );
    let registries: BTreeSet<String> = selection
        .candidates()
        .filter_map(|c| c.image.as_ref()?.registry_host())
        .map(|host| host.to_string())
        .collect();
    if !registries.is_empty() {
        notes.push(format!(
            "images are pulled from {}: root's `docker login` credentials for them ({}) are imported into Zefir as registry credentials, unless Zefir has one already; a private image without a credential fails to deploy (add one with `zefir registries add`)",
            registries.into_iter().collect::<Vec<_>>().join(", "),
            crate::migrate::registries::ROOT_DOCKER_CONFIG,
        ));
    }
    notes
}

/// The label of a classification for the list.
#[must_use]
pub const fn badge(classification: Classification) -> &'static str {
    match classification {
        Classification::Ready => "ready",
        Classification::NeedsReview => "review",
        Classification::Unsupported => "unsupported",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::install::facts::tests::{container, facts};

    fn host() -> HostFacts {
        let mut privileged = container("root", "busybox:1", &[]);
        privileged.privileged = true;
        let mut facts = facts();
        facts.docker = Ok(vec![
            container("api", "acme/api:1", &[]),
            privileged,
            container("edge", "nginx:1.27", &[80]),
            container("web", "acme/web:1", &[]),
        ]);
        facts
    }

    fn names(plan: &MigrationPlan, indices: &[usize]) -> Vec<String> {
        indices
            .iter()
            .map(|&i| plan.candidates[i].container_name.clone())
            .collect()
    }

    #[test]
    fn plans_without_the_nginx_container() {
        let nginx = NginxHost::Container("edge".into());
        let plan = plan(&host(), Some(&nginx), None);
        assert_eq!(plan.nginx_container.as_deref(), Some("edge"));
        let all: Vec<&str> = plan
            .candidates
            .iter()
            .map(|c| c.container_name.as_str())
            .collect();
        assert_eq!(all, ["api", "root", "web"]);
    }

    #[test]
    fn resolves_the_choice() {
        let plan = plan(&host(), None, None);
        assert_eq!(
            choose(&plan, &MigrateChoice::None).unwrap(),
            Vec::<usize>::new()
        );
        assert_eq!(
            names(&plan, &choose(&plan, &MigrateChoice::All).unwrap()),
            ["api", "edge", "web"]
        );
        let only = MigrateChoice::Only(vec!["web".into(), "imported/api".into()]);
        assert_eq!(names(&plan, &choose(&plan, &only).unwrap()), ["web", "api"]);
        assert!(
            choose(&plan, &MigrateChoice::Only(vec!["nope".into()]))
                .unwrap_err()
                .contains("no candidate")
        );
        assert!(
            choose(&plan, &MigrateChoice::Only(vec!["root".into()]))
                .unwrap_err()
                .contains("unsupported")
        );
        let port = NonZeroU16::new(8080).unwrap();
        let selection = select(plan, &only, Some(NginxHost::Host), port).unwrap();
        assert_eq!(selection.selected().len(), 2);
    }

    #[test]
    fn describes_a_candidate() {
        let plan = plan(&host(), None, None);
        let lines = describe(&plan.candidates[0]);
        assert_eq!(lines[0], ("image", "acme/api:1".to_owned()));
        assert_eq!(lines[1], ("service", "imported/api".to_owned()));
        assert_eq!(lines[2], ("domains", "none".to_owned()));
        assert_eq!(badge(Classification::NeedsReview), "review");
    }

    #[test]
    fn the_summary_states_the_hand_over_and_the_backup() {
        let port = NonZeroU16::new(8081).unwrap();
        let none = select(plan(&host(), None, None), &MigrateChoice::None, None, port).unwrap();
        assert_eq!(summary_notes(&none), Vec::<String>::new());
        let all = select(
            plan(&host(), None, None),
            &MigrateChoice::All,
            Some(NginxHost::Host),
            port,
        )
        .unwrap();
        let notes = summary_notes(&all);
        assert!(notes[0].contains("Caddy takes ports 80/443 from nginx (the host)"));
        assert!(notes[0].contains("port 8081"));
        assert!(notes[1].contains("zefir migrate rollback"));
        let registries = notes.last().unwrap();
        assert!(
            registries.contains("pulled from docker.io:"),
            "{registries}"
        );
        assert!(registries.contains("docker login"), "{registries}");
        assert!(
            registries.contains("/root/.docker/config.json"),
            "{registries}"
        );
    }

    #[test]
    fn the_summary_does_not_repeat_an_earlier_hand_over() {
        // What a first migration left: the kept site on the hand-over address.
        let config = zefir_adapters::discovery::nginx::parse(
            "# configuration file /etc/nginx/sites-enabled/app:\nserver {\n    listen 172.25.0.1:8080; # zefir-migrate: was `listen 80;`\n    server_name app.example.com;\n    location / { proxy_pass http://127.0.0.1:3000; }\n}\n",
        )
        .unwrap();
        let port = NonZeroU16::new(8080).unwrap();
        let all = select(
            plan(&host(), None, Some(&config)),
            &MigrateChoice::All,
            Some(NginxHost::Host),
            port,
        )
        .unwrap();
        let notes = summary_notes(&all);
        assert!(
            notes[0].starts_with("Caddy already holds ports 80/443: an earlier migration moved the sites nginx (the host) keeps to 172.25.0.1:8080"),
            "{notes:?}"
        );
        assert!(!notes[0].contains("takes ports"), "{notes:?}");
        assert!(notes[0].contains("nginx stops only once it serves no domain"));
    }
}
