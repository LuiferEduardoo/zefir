//! Self-update endpoints (`docs/api.md#self-update`): the status (`read`),
//! a check, the settings and applying an update (`admin`, audited).

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;
use zefir_domain::Timestamp;
use zefir_domain::update::{Availability, ReleaseInfo, UpdateRun, UpdateSettings};

use super::{ApiResult, AppState};
use crate::app::{ApplyOutcome, UpdateSettingsInput, UpdateView};

/// A release.
#[derive(Debug, Serialize)]
pub struct ReleaseDto {
    /// Its version.
    pub version: String,
    /// Its title.
    pub name: String,
    /// The release notes (Markdown source: show as text).
    pub notes: String,
    /// Its web page.
    pub url: String,
    /// When it was published (RFC 3339).
    pub published_at: String,
    /// Whether it can be applied (it has `SHA256SUMS`).
    pub installable: bool,
}

impl From<&ReleaseInfo> for ReleaseDto {
    fn from(release: &ReleaseInfo) -> Self {
        Self {
            version: release.version.to_string(),
            name: release.name.clone(),
            notes: release.notes.clone(),
            url: release.url.clone(),
            published_at: release.published_at.clone(),
            installable: release.installable,
        }
    }
}

/// The maintenance window.
#[derive(Debug, Serialize)]
pub struct WindowDto {
    /// `HH:MM` UTC.
    pub start: String,
    /// `HH:MM` UTC.
    pub end: String,
}

/// The update settings.
#[derive(Debug, Serialize)]
pub struct SettingsDto {
    /// `automatic`, `notify` or `off`.
    pub mode: &'static str,
    /// The maintenance window (UTC).
    pub window: WindowDto,
}

impl From<&UpdateSettings> for SettingsDto {
    fn from(settings: &UpdateSettings) -> Self {
        Self {
            mode: settings.mode.as_str(),
            window: WindowDto {
                start: settings.window.start(),
                end: settings.window.end(),
            },
        }
    }
}

/// A pending request.
#[derive(Debug, Serialize)]
pub struct RequestDto {
    /// The version asked for.
    pub version: String,
    /// When (ms since the epoch).
    pub requested_at: i64,
}

/// One run of the updater.
#[derive(Debug, Serialize)]
pub struct RunDto {
    /// Its id.
    pub id: String,
    /// The version before.
    pub from: String,
    /// The version asked for.
    pub to: Option<String>,
    /// Its phase.
    pub phase: &'static str,
    /// Why it failed or rolled back.
    pub error: Option<String>,
    /// When it started (ms).
    pub started_at: i64,
    /// When it last changed (ms).
    pub updated_at: i64,
}

impl From<&UpdateRun> for RunDto {
    fn from(run: &UpdateRun) -> Self {
        Self {
            id: run.id.clone(),
            from: run.from.to_string(),
            to: run.to.as_ref().map(ToString::to_string),
            phase: run.phase.as_str(),
            error: run.error.clone(),
            started_at: run.started_at.as_millis(),
            updated_at: run.updated_at.as_millis(),
        }
    }
}

/// `GET /update`.
#[derive(Debug, Serialize)]
// A JSON document, not a state machine: each flag is a separate fact.
#[allow(clippy::struct_excessive_bools)]
pub struct UpdateDto {
    /// The running version.
    pub current_version: String,
    /// `up_to_date`, `available`, `major_upgrade` or `not_installable`.
    pub status: &'static str,
    /// Whether an update can be applied now from Zefir.
    pub available: bool,
    /// The latest release found.
    pub latest: Option<ReleaseDto>,
    /// When the release feed was last asked (ms).
    pub checked_at: Option<i64>,
    /// Why the last check failed.
    pub check_error: Option<String>,
    /// Whether releases are checked at all.
    pub check_enabled: bool,
    /// The settings.
    pub settings: SettingsDto,
    /// When an automatic update may start next (ms).
    pub next_window_at: Option<i64>,
    /// Whether this host runs the updater units.
    pub updater_installed: bool,
    /// The pending request.
    pub request: Option<RequestDto>,
    /// The updater's last run on this host.
    pub last_run: Option<RunDto>,
    /// A version rolled back here: automatic mode skips it.
    pub skipped_version: Option<String>,
    /// The agents of the remote nodes.
    pub agents: Vec<AgentDto>,
    /// Whether the agent rollout runs.
    pub agents_updating: bool,
}

/// One remote node's agent.
#[derive(Debug, Serialize)]
pub struct AgentDto {
    /// The node.
    pub node: String,
    /// The version its agent reported (`null` when offline).
    pub version: Option<String>,
    /// `up_to_date`, `behind`, `unsupported`, `offline`, `updating`,
    /// `updated` or `failed`.
    pub state: &'static str,
    /// Why it failed.
    pub error: Option<String>,
}

impl From<&UpdateView> for UpdateDto {
    fn from(view: &UpdateView) -> Self {
        let status = match &view.availability {
            Availability::UpToDate => "up_to_date",
            Availability::Available(_) => "available",
            Availability::MajorUpgrade(_) => "major_upgrade",
            Availability::NotInstallable(_) => "not_installable",
        };
        Self {
            current_version: view.current.to_string(),
            status,
            available: matches!(view.availability, Availability::Available(_)),
            latest: view.state.latest.as_ref().map(ReleaseDto::from),
            checked_at: view.state.checked_at.map(Timestamp::as_millis),
            check_error: view.state.check_error.clone(),
            check_enabled: view.check_enabled,
            settings: SettingsDto::from(&view.settings),
            next_window_at: view.next_window_at.map(Timestamp::as_millis),
            updater_installed: view.updater_installed,
            request: view.state.request.as_ref().map(|r| RequestDto {
                version: r.version.to_string(),
                requested_at: r.requested_at.as_millis(),
            }),
            last_run: view.last_run.as_ref().map(RunDto::from),
            skipped_version: view.state.skipped.as_ref().map(ToString::to_string),
            agents: view
                .agents
                .iter()
                .map(|a| AgentDto {
                    node: a.node.clone(),
                    version: a.version.clone(),
                    state: a.state.as_str(),
                    error: a.error.clone(),
                })
                .collect(),
            agents_updating: view.agents_updating,
        }
    }
}

/// `GET /update`.
pub(super) async fn status(State(app): State<AppState>) -> ApiResult<Json<UpdateDto>> {
    Ok(Json(UpdateDto::from(&app.update_status().await?)))
}

/// `POST /update/check`.
pub(super) async fn check(State(app): State<AppState>) -> ApiResult<Json<UpdateDto>> {
    Ok(Json(UpdateDto::from(&app.check_for_updates().await?)))
}

/// `PUT /update/settings`.
pub(super) async fn set_settings(
    State(app): State<AppState>,
    Json(input): Json<UpdateSettingsInput>,
) -> ApiResult<Json<SettingsDto>> {
    Ok(Json(SettingsDto::from(
        &app.set_update_settings(input).await?,
    )))
}

/// `POST /update/apply`: `202` with the status once the update is requested.
pub(super) async fn apply(State(app): State<AppState>) -> ApiResult<(StatusCode, Json<UpdateDto>)> {
    match app.apply_update().await? {
        ApplyOutcome::Requested(_) | ApplyOutcome::Agents => {}
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(UpdateDto::from(&app.update_status().await?)),
    ))
}
