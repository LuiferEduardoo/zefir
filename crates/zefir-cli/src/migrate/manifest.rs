//! The record of one migration, `manifest.json` in its backup directory:
//! what was found, what changed, and what `zefir migrate rollback` and
//! `zefir migrate finalize` must undo or finish. It is rewritten after every
//! step, so a crash leaves an accurate record.

use serde::{Deserialize, Serialize};
use zefir_domain::migration::NginxHost;

use super::ports::{Backups, StepError};

/// The file name of the manifest in a backup directory.
pub const MANIFEST: &str = "manifest.json";
/// The `nginx -T` output kept in a backup directory.
pub const NGINX_DUMP: &str = "nginx-T.txt";

/// Where nginx runs, as recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum NginxLocation {
    /// On the host.
    Host,
    /// In this container.
    Container {
        /// Its name.
        name: String,
    },
}

impl From<&NginxHost> for NginxLocation {
    fn from(host: &NginxHost) -> Self {
        match host {
            NginxHost::Host => Self::Host,
            NginxHost::Container(name) => Self::Container { name: name.clone() },
        }
    }
}

impl From<&NginxLocation> for NginxHost {
    fn from(location: &NginxLocation) -> Self {
        match location {
            NginxLocation::Host => Self::Host,
            NginxLocation::Container { name } => Self::Container(name.clone()),
        }
    }
}

/// How ports 80/443 move from nginx to Caddy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandOver {
    /// nginx keeps running, rebound to where Caddy forwards (decision 6).
    Rebind,
    /// nginx stops: a container publishing 80/443 cannot be rebound, and
    /// every site it serves moves to Zefir.
    Stop,
}

/// An nginx file the migration may rewrite, and its copy in the backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    /// The file, as nginx names it.
    pub path: String,
    /// Its original contents, relative to the backup directory.
    pub backup: String,
}

/// What the migration did to nginx.
#[allow(clippy::struct_excessive_bools)] // Independent facts the rollback undoes one by one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NginxRecord {
    /// Where it runs.
    pub location: NginxLocation,
    /// How it hands 80/443 over.
    pub hand_over: HandOver,
    /// The files that may be rewritten (originals in the backup).
    #[serde(default)]
    pub files: Vec<FileRecord>,
    /// The `listen` address and Caddy's dial address, once prepared.
    #[serde(default)]
    pub listen: Option<String>,
    /// Where Caddy reaches nginx.
    #[serde(default)]
    pub dial: Option<String>,
    /// nginx's container joined the edge network for the hand-over.
    #[serde(default)]
    pub joined: bool,
    /// [`super::ports::NginxControl::prepare_rebind`] ran.
    #[serde(default)]
    pub prepared: bool,
    /// Files were written.
    #[serde(default)]
    pub rewritten: bool,
    /// nginx was stopped (and disabled) by the migration.
    #[serde(default)]
    pub stopped: bool,
    /// Caddy forwards the domains nginx keeps to it.
    #[serde(default)]
    pub fallback: bool,
    /// What starting nginx again needs (a container's restart policy).
    #[serde(default)]
    pub restore: Option<String>,
    /// An earlier migration had already handed ports 80/443 over (nginx
    /// serves its sites on the hand-over address): this one did not prepare
    /// the rebind, so its rollback leaves that hand-over in place.
    #[serde(default)]
    pub handed_over_before: bool,
    /// The domains Caddy's fallback route forwarded to nginx before this
    /// migration (an earlier one's route); a rollback routes them to nginx
    /// again instead of removing the route.
    #[serde(default)]
    pub previous_fallback: Vec<String>,
}

/// Where one service stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    /// Not migrated (yet).
    Pending,
    /// Served by Zefir; the old container is stopped.
    Migrated,
    /// Restored after a failure: the old container serves again.
    Restored,
    /// Finalized: the old container was removed.
    Finalized,
}

/// One selected container and its Zefir service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRecord {
    /// The old container.
    pub container: String,
    /// The Zefir project.
    pub project: String,
    /// The Zefir service.
    pub service: String,
    /// Where it stands.
    pub state: ServiceState,
    /// The Zefir service was created.
    #[serde(default)]
    pub created: bool,
    /// The old container was stopped by the migration.
    #[serde(default)]
    pub stopped: bool,
    /// The old container's restart policy before it was stopped.
    #[serde(default)]
    pub restart_policy: Option<String>,
    /// Why it was restored, if it was.
    #[serde(default)]
    pub error: Option<String>,
}

impl ServiceRecord {
    /// `<project>/<service>`.
    #[must_use]
    pub fn name(&self) -> String {
        format!("{}/{}", self.project, self.service)
    }
}

/// The record of one migration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Format version (1).
    pub version: u32,
    /// When it started (UTC, `YYYYMMDDTHHMMSSZ`, also the directory name).
    pub started_at: String,
    /// nginx, when one was found.
    #[serde(default)]
    pub nginx: Option<NginxRecord>,
    /// Caddy was started by the migration (a rollback stops it).
    #[serde(default)]
    pub edge_started: bool,
    /// The selected containers.
    pub services: Vec<ServiceRecord>,
    /// `zefir migrate rollback` ran.
    #[serde(default)]
    pub rolled_back: bool,
}

impl Manifest {
    /// Reads the manifest of the backup `dir`.
    ///
    /// # Errors
    ///
    /// Returns why it cannot be read or parsed.
    pub fn load(backups: &dyn Backups, dir: &std::path::Path) -> Result<Self, StepError> {
        let bytes = backups.read(dir, MANIFEST)?;
        serde_json::from_slice(&bytes).map_err(|e| {
            StepError::new(format!(
                "{}: not a migration manifest: {e}",
                dir.join(MANIFEST).display()
            ))
        })
    }

    /// Writes the manifest into the backup `dir`.
    ///
    /// # Errors
    ///
    /// Returns why it cannot be written.
    pub fn save(&self, backups: &dyn Backups, dir: &std::path::Path) -> Result<(), StepError> {
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| StepError::new(format!("cannot encode the manifest: {e}")))?;
        backups.write(dir, MANIFEST, &json)
    }

    /// The record of the service `<project>/<service>`.
    pub fn service_mut(&mut self, name: &str) -> Option<&mut ServiceRecord> {
        self.services.iter_mut().find(|s| s.name() == name)
    }
}

/// The backup name of an nginx file: `files/` and its path.
#[must_use]
pub fn backup_name(path: &str) -> String {
    format!("files/{}", path.trim_start_matches('/'))
}

/// A UTC timestamp `YYYYMMDDTHHMMSSZ` for `millis` since the Unix epoch.
#[must_use]
pub fn stamp(millis: i64) -> String {
    let secs = millis.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_are_utc() {
        assert_eq!(stamp(0), "19700101T000000Z");
        assert_eq!(stamp(1_798_000_000_000), "20261223T042640Z");
        assert_eq!(stamp(951_782_400_000), "20000229T000000Z");
    }

    #[test]
    fn backup_names_keep_the_path() {
        assert_eq!(
            backup_name("/etc/nginx/sites-enabled/shop"),
            "files/etc/nginx/sites-enabled/shop"
        );
    }

    #[test]
    fn locations_round_trip() {
        let container = NginxHost::Container("edge".into());
        assert_eq!(NginxHost::from(&NginxLocation::from(&container)), container);
        assert_eq!(
            serde_json::to_value(NginxLocation::from(&NginxHost::Host)).unwrap(),
            serde_json::json!({ "kind": "host" })
        );
    }
}
