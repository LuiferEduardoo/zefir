//! The migration part of the installer: plans it from the host facts,
//! resolves `--migrate` into a [`MigrationSelection`], describes candidates,
//! and calls the [`MigrationExecutor`] port.

use std::num::NonZeroU16;

use async_trait::async_trait;
use zefir_domain::migration::{
    Candidate, Classification, MigrationPlan, MigrationSelection, NginxConfig, NginxHost, Planner,
};
use zefir_domain::ports::{MigrationError, MigrationExecutor, MigrationOutcome, MigrationProgress};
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

/// The label of a classification for the list.
#[must_use]
pub const fn badge(classification: Classification) -> &'static str {
    match classification {
        Classification::Ready => "ready",
        Classification::NeedsReview => "review",
        Classification::Unsupported => "unsupported",
    }
}

/// The executor this build has: the migration itself (deploy, traffic
/// switch, rollback) is not implemented yet (plan 0002, unit 27), so it
/// refuses in [`MigrationExecutor::preflight`], before anything changes.
#[derive(Debug, Clone, Copy, Default)]
pub struct PendingExecutor;

/// Why [`PendingExecutor`] refuses.
pub const PENDING: &str = "the migration executor is not available in this version yet: \
                           install without migrating (--migrate none) and migrate later";

#[async_trait]
impl MigrationExecutor for PendingExecutor {
    async fn preflight(&self, selection: &MigrationSelection) -> Result<(), MigrationError> {
        if selection.is_empty() {
            Ok(())
        } else {
            Err(MigrationError::Unavailable(PENDING.to_owned()))
        }
    }

    async fn migrate(
        &self,
        selection: &MigrationSelection,
        _progress: &dyn MigrationProgress,
    ) -> Result<MigrationOutcome, MigrationError> {
        if selection.is_empty() {
            Ok(MigrationOutcome::default())
        } else {
            Err(MigrationError::Unavailable(PENDING.to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use zefir_domain::ports::MigrationEvent;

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

    struct Sink;
    impl MigrationProgress for Sink {
        fn report(&self, _event: MigrationEvent) {}
    }

    #[tokio::test]
    async fn the_pending_executor_refuses_before_any_change() {
        let port = NonZeroU16::new(8080).unwrap();
        let empty = select(plan(&host(), None, None), &MigrateChoice::None, None, port).unwrap();
        assert_eq!(PendingExecutor.preflight(&empty).await, Ok(()));
        assert_eq!(
            PendingExecutor.migrate(&empty, &Sink).await,
            Ok(MigrationOutcome::default())
        );
        let all = select(plan(&host(), None, None), &MigrateChoice::All, None, port).unwrap();
        assert!(matches!(
            PendingExecutor.preflight(&all).await,
            Err(MigrationError::Unavailable(_))
        ));
        assert!(PendingExecutor.migrate(&all, &Sink).await.is_err());
    }
}
