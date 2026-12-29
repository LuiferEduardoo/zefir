//! Self-update: release versions, the operator's update settings, the
//! scheduler's decision and the state machine of one update run.
//!
//! The Control Plane learns about releases ([`ReleaseInfo`], through the
//! [`ReleaseFeed`](crate::ports::ReleaseFeed) port), decides when to apply one
//! ([`decide`]) and asks the host's privileged updater for it through a
//! request file holding only a version ([`parse_request`]). The updater
//! records its progress as an [`UpdateRun`] whose [`UpdatePhase`] only moves
//! along the transitions of [`UpdatePhase::can_advance`].
//!
//! See `docs/updates.md`.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use thiserror::Error;

use crate::{Timestamp, ValidationError};

/// The capability an agent advertises in its `Hello` when its node runs the
/// updater units, so the Control Plane may send it `UpdateAgent`.
pub const SELF_UPDATE_CAPABILITY: &str = "self-update";

/// The largest request file accepted (`"999999999.999999999.999999999\n"`
/// fits).
pub const MAX_REQUEST_BYTES: usize = 32;

/// The most characters of release notes kept.
pub const MAX_NOTES_CHARS: usize = 20_000;

/// The most digits of one version number.
const MAX_VERSION_DIGITS: usize = 9;

const DAY_MILLIS: i64 = 24 * 60 * 60 * 1_000;
const MINUTE_MILLIS: i64 = 60 * 1_000;
const MINUTES_PER_DAY: u16 = 24 * 60;

/// A semantic version (`MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`). Build
/// metadata is dropped; prereleases order below their release.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

fn invalid_version(value: &str, reason: &str) -> ValidationError {
    ValidationError::new(
        "version",
        value.chars().take(64).collect::<String>(),
        reason,
    )
}

/// One numeric component: ASCII digits, no leading zero, at most
/// [`MAX_VERSION_DIGITS`] digits.
fn number(part: &str, whole: &str) -> Result<u64, ValidationError> {
    let valid = !part.is_empty()
        && part.len() <= MAX_VERSION_DIGITS
        && part.bytes().all(|b| b.is_ascii_digit())
        && (part == "0" || !part.starts_with('0'));
    if !valid {
        return Err(invalid_version(
            whole,
            "must be MAJOR.MINOR.PATCH with numbers of 1 to 9 digits and no leading zeros",
        ));
    }
    part.parse()
        .map_err(|_| invalid_version(whole, "number out of range"))
}

impl Version {
    /// Builds a release version.
    #[must_use]
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
            pre: None,
        }
    }

    /// Parses a version as GitHub tags carry it: an optional `v`, then
    /// `MAJOR.MINOR.PATCH`, an optional `-PRERELEASE` (dot-separated
    /// `[0-9A-Za-z-]` identifiers) and optional `+BUILD` metadata (dropped).
    ///
    /// # Errors
    ///
    /// Anything else.
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        let raw = value.strip_prefix('v').unwrap_or(value);
        let raw = raw.split_once('+').map_or(raw, |(core, _)| core);
        let (core, pre) = match raw.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (raw, None),
        };
        let mut version = Self::parse_release(core).map_err(|_| {
            invalid_version(
                value,
                "must be a semantic version such as 1.2.3 or v1.2.3-rc.1",
            )
        })?;
        if let Some(pre) = pre {
            let valid = !pre.is_empty()
                && pre.len() <= 64
                && pre.split('.').all(|id| {
                    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                });
            if !valid {
                return Err(invalid_version(value, "invalid prerelease identifiers"));
            }
            version.pre = Some(pre.to_owned());
        }
        Ok(version)
    }

    /// Parses a release version strictly: `MAJOR.MINOR.PATCH`, ASCII digits
    /// only, no leading zeros, at most 9 digits each; no `v`, prerelease,
    /// build metadata, whitespace or anything else. This is the only form the
    /// privileged updater and the `UpdateAgent` command accept.
    ///
    /// # Errors
    ///
    /// Anything else.
    pub fn parse_release(value: &str) -> Result<Self, ValidationError> {
        let mut parts = value.split('.');
        let (Some(major), Some(minor), Some(patch), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid_version(value, "must be MAJOR.MINOR.PATCH"));
        };
        Ok(Self::new(
            number(major, value)?,
            number(minor, value)?,
            number(patch, value)?,
        ))
    }

    /// The major version.
    #[must_use]
    pub const fn major(&self) -> u64 {
        self.major
    }

    /// Whether this is a prerelease (`1.2.0-rc.1`).
    #[must_use]
    pub const fn is_prerelease(&self) -> bool {
        self.pre.is_some()
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

impl FromStr for Version {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Semver precedence of two prerelease identifiers: numeric ones compare
/// numerically and below alphanumeric ones, which compare in ASCII order.
fn compare_identifier(a: &str, b: &str) -> Ordering {
    let numeric = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    match (numeric(a), numeric(b)) {
        (true, true) => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => {
                    let mut left = a.split('.');
                    let mut right = b.split('.');
                    loop {
                        match (left.next(), right.next()) {
                            (None, None) => return Ordering::Equal,
                            (None, Some(_)) => return Ordering::Less,
                            (Some(_), None) => return Ordering::Greater,
                            (Some(x), Some(y)) => match compare_identifier(x, y) {
                                Ordering::Equal => {}
                                other => return other,
                            },
                        }
                    }
                }
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// How the Control Plane handles new releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateMode {
    /// Check, show, and apply inside the maintenance window.
    Automatic,
    /// Check and show; apply only when asked (the default).
    #[default]
    Notify,
    /// Never check.
    Off,
}

impl UpdateMode {
    /// The stored and API name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Notify => "notify",
            Self::Off => "off",
        }
    }
}

impl fmt::Display for UpdateMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UpdateMode {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "automatic" => Ok(Self::Automatic),
            "notify" => Ok(Self::Notify),
            "off" => Ok(Self::Off),
            other => Err(ValidationError::new(
                "update mode",
                other,
                "must be automatic, notify or off",
            )),
        }
    }
}

/// A daily maintenance window in UTC, `start` inclusive, `end` exclusive,
/// in minutes after midnight. It may wrap midnight (`22:00–02:00`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceWindow {
    start: u16,
    end: u16,
}

impl Default for MaintenanceWindow {
    /// `03:00–05:00` UTC.
    fn default() -> Self {
        Self {
            start: 3 * 60,
            end: 5 * 60,
        }
    }
}

/// Parses `HH:MM` (24-hour clock) into minutes after midnight.
pub(crate) fn parse_time(value: &str) -> Result<u16, ValidationError> {
    let invalid = || ValidationError::new("time", value, "must be HH:MM between 00:00 and 23:59");
    let (hours, minutes) = value.split_once(':').ok_or_else(invalid)?;
    if hours.len() != 2 || minutes.len() != 2 {
        return Err(invalid());
    }
    let hours: u16 = hours.parse().map_err(|_| invalid())?;
    let minutes: u16 = minutes.parse().map_err(|_| invalid())?;
    if hours > 23 || minutes > 59 {
        return Err(invalid());
    }
    Ok(hours * 60 + minutes)
}

/// Minutes after midnight as `HH:MM`.
pub(crate) fn format_time(minutes: u16) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// The minute of the UTC day of `at`.
fn minute_of_day(at: Timestamp) -> u16 {
    let minute = at.as_millis().rem_euclid(DAY_MILLIS) / MINUTE_MILLIS;
    // `rem_euclid` keeps it in 0..1440.
    u16::try_from(minute).unwrap_or(0)
}

impl MaintenanceWindow {
    /// A window from `start` to `end`, both `HH:MM` UTC.
    ///
    /// # Errors
    ///
    /// A malformed time, or `start` equal to `end`.
    pub fn new(start: &str, end: &str) -> Result<Self, ValidationError> {
        let window = Self {
            start: parse_time(start)?,
            end: parse_time(end)?,
        };
        if window.start == window.end {
            return Err(ValidationError::new(
                "maintenance window",
                format!("{start}-{end}"),
                "the start and the end must differ",
            ));
        }
        Ok(window)
    }

    /// A window from minutes after midnight (as stored).
    ///
    /// # Errors
    ///
    /// A value of 1440 or more, or `start` equal to `end`.
    pub fn from_minutes(start: u16, end: u16) -> Result<Self, ValidationError> {
        if start >= MINUTES_PER_DAY || end >= MINUTES_PER_DAY || start == end {
            return Err(ValidationError::new(
                "maintenance window",
                format!("{start}-{end}"),
                "must be two different minutes of the day",
            ));
        }
        Ok(Self { start, end })
    }

    /// Parses `HH:MM-HH:MM`.
    ///
    /// # Errors
    ///
    /// See [`Self::new`].
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        let (start, end) = value.split_once('-').ok_or_else(|| {
            ValidationError::new("maintenance window", value, "must be HH:MM-HH:MM (UTC)")
        })?;
        Self::new(start, end)
    }

    /// The start, in minutes after midnight UTC.
    #[must_use]
    pub const fn start_minutes(self) -> u16 {
        self.start
    }

    /// The end, in minutes after midnight UTC.
    #[must_use]
    pub const fn end_minutes(self) -> u16 {
        self.end
    }

    /// The start as `HH:MM`.
    #[must_use]
    pub fn start(self) -> String {
        format_time(self.start)
    }

    /// The end as `HH:MM`.
    #[must_use]
    pub fn end(self) -> String {
        format_time(self.end)
    }

    /// Whether `at` falls inside the window.
    #[must_use]
    pub fn contains(self, at: Timestamp) -> bool {
        let minute = minute_of_day(at);
        if self.start < self.end {
            (self.start..self.end).contains(&minute)
        } else {
            minute >= self.start || minute < self.end
        }
    }

    /// `at` itself when it is inside the window, otherwise the next start of
    /// the window.
    #[must_use]
    pub fn next_opening(self, at: Timestamp) -> Timestamp {
        if self.contains(at) {
            return at;
        }
        let day_start = at.as_millis() - at.as_millis().rem_euclid(DAY_MILLIS);
        let today = day_start + i64::from(self.start) * MINUTE_MILLIS;
        let opening = if today > at.as_millis() {
            today
        } else {
            today + DAY_MILLIS
        };
        Timestamp::from_millis(opening)
    }
}

impl fmt::Display for MaintenanceWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.start(), self.end())
    }
}

/// The operator's update settings (Settings → Updates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UpdateSettings {
    /// What to do with new releases.
    pub mode: UpdateMode,
    /// When automatic updates may run.
    pub window: MaintenanceWindow,
}

/// A published release, as the release feed reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// Its version (from the tag).
    pub version: Version,
    /// Its title.
    pub name: String,
    /// The release notes (Markdown source, at most [`MAX_NOTES_CHARS`]
    /// characters; never rendered as HTML).
    pub notes: String,
    /// Its web page.
    pub url: String,
    /// When it was published (RFC 3339, as reported).
    pub published_at: String,
    /// Whether it ships what the updater needs (`SHA256SUMS`).
    pub installable: bool,
}

impl ReleaseInfo {
    /// Truncates `notes` to [`MAX_NOTES_CHARS`] characters.
    #[must_use]
    pub fn truncate_notes(notes: &str) -> String {
        match notes.char_indices().nth(MAX_NOTES_CHARS) {
            Some((cut, _)) => format!("{}\n…", &notes[..cut]),
            None => notes.to_owned(),
        }
    }
}

/// An update asked of the host's updater and not finished yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRequest {
    /// The version asked for.
    pub version: Version,
    /// When it was asked.
    pub requested_at: Timestamp,
}

/// What the Control Plane remembers between checks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateState {
    /// When the release feed was last asked.
    pub checked_at: Option<Timestamp>,
    /// Why the last check failed, if it did.
    pub check_error: Option<String>,
    /// The latest release found.
    pub latest: Option<ReleaseInfo>,
    /// The update asked of this host's updater, if one is pending.
    pub request: Option<PendingRequest>,
    /// The id of the last updater run already reported (audit log).
    pub seen_run: Option<String>,
    /// A version rolled back on this host: automatic mode skips it.
    pub skipped: Option<Version>,
}

/// How the latest release compares with the running version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// No release is known, or none is newer.
    UpToDate,
    /// A newer release of the same major version that can be applied.
    Available(Version),
    /// A newer major version: shown, never applied from Zefir.
    MajorUpgrade(Version),
    /// A newer release without what the updater needs.
    NotInstallable(Version),
}

/// Compares `latest` with the running version. Prereleases are never offered.
#[must_use]
pub fn availability(current: &Version, latest: Option<&ReleaseInfo>) -> Availability {
    let Some(latest) = latest else {
        return Availability::UpToDate;
    };
    if latest.version.is_prerelease() || latest.version <= *current {
        return Availability::UpToDate;
    }
    if latest.version.major() != current.major() {
        return Availability::MajorUpgrade(latest.version.clone());
    }
    if !latest.installable {
        return Availability::NotInstallable(latest.version.clone());
    }
    Availability::Available(latest.version.clone())
}

/// What the scheduler looks at.
#[derive(Debug, Clone, Copy)]
pub struct SchedulerInput<'a> {
    /// The operator's settings.
    pub settings: &'a UpdateSettings,
    /// The running version.
    pub current: &'a Version,
    /// The remembered state.
    pub state: &'a UpdateState,
    /// The current time.
    pub now: Timestamp,
    /// Whether a deployment is queued or running.
    pub busy: bool,
    /// Whether this host runs the updater units.
    pub updater_installed: bool,
}

/// What the scheduler decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Nothing to do automatically.
    Idle,
    /// An update is due but waits for the window, which opens at this time.
    WaitForWindow(Timestamp),
    /// An update is due and the window is open, but a deployment runs.
    WaitForDeployments,
    /// Ask the updater for this version now.
    Apply(Version),
}

/// Decides whether to apply an update automatically now.
#[must_use]
pub fn decide(input: SchedulerInput<'_>) -> Decision {
    if input.settings.mode != UpdateMode::Automatic
        || !input.updater_installed
        || input.state.request.is_some()
    {
        return Decision::Idle;
    }
    let Availability::Available(version) = availability(input.current, input.state.latest.as_ref())
    else {
        return Decision::Idle;
    };
    if input.state.skipped.as_ref() == Some(&version) {
        return Decision::Idle;
    }
    if !input.settings.window.contains(input.now) {
        return Decision::WaitForWindow(input.settings.window.next_opening(input.now));
    }
    if input.busy {
        return Decision::WaitForDeployments;
    }
    Decision::Apply(version)
}

/// How long a request may stay pending before the Control Plane forgets it
/// (the updater never started, for example because its units are missing).
pub const REQUEST_EXPIRY: Duration = Duration::from_hours(1);

/// Parses the contents of a request file: one release version
/// ([`Version::parse_release`]), optionally followed by a single `\n`, at
/// most [`MAX_REQUEST_BYTES`] bytes.
///
/// # Errors
///
/// Anything else (the offending value is never echoed beyond 64 characters).
pub fn parse_request(bytes: &[u8]) -> Result<Version, ValidationError> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ValidationError::new(
            "update request",
            format!("{} bytes", bytes.len()),
            "is larger than a version",
        ));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ValidationError::new("update request", "", "is not UTF-8"))?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    Version::parse_release(text)
}

/// The contents of a request file for `version`.
#[must_use]
pub fn render_request(version: &Version) -> String {
    format!("{version}\n")
}

/// The phase of one update run of the privileged updater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpdatePhase {
    /// The request was read.
    Requested,
    /// Downloading and verifying the release.
    Downloading,
    /// Replacing the binaries.
    Installing,
    /// Restarting the services.
    Restarting,
    /// Waiting for the services to be healthy.
    Checking,
    /// The new version runs.
    Succeeded,
    /// Restoring the previous binaries.
    RollingBack,
    /// The previous version runs again.
    RolledBack,
    /// The run stopped; see its error.
    Failed,
}

impl UpdatePhase {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Downloading => "downloading",
            Self::Installing => "installing",
            Self::Restarting => "restarting",
            Self::Checking => "checking",
            Self::Succeeded => "succeeded",
            Self::RollingBack => "rolling_back",
            Self::RolledBack => "rolled_back",
            Self::Failed => "failed",
        }
    }

    /// Whether the run is over.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::RolledBack | Self::Failed)
    }

    /// Whether binaries may have been replaced in this phase, so a failure
    /// must roll back rather than just stop.
    #[must_use]
    pub const fn touched_binaries(self) -> bool {
        matches!(self, Self::Installing | Self::Restarting | Self::Checking)
    }

    /// Whether `self → next` is a legal transition.
    #[must_use]
    pub const fn can_advance(self, next: Self) -> bool {
        use UpdatePhase as P;
        matches!(
            (self, next),
            (P::Requested, P::Downloading | P::Failed)
                | (P::Downloading, P::Installing | P::Failed)
                | (P::Installing, P::Restarting | P::RollingBack)
                | (P::Restarting, P::Checking | P::RollingBack)
                | (P::Checking, P::Succeeded | P::RollingBack)
                | (P::RollingBack, P::RolledBack | P::Failed)
        )
    }
}

impl fmt::Display for UpdatePhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UpdatePhase {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "requested" => Self::Requested,
            "downloading" => Self::Downloading,
            "installing" => Self::Installing,
            "restarting" => Self::Restarting,
            "checking" => Self::Checking,
            "succeeded" => Self::Succeeded,
            "rolling_back" => Self::RollingBack,
            "rolled_back" => Self::RolledBack,
            "failed" => Self::Failed,
            other => {
                return Err(ValidationError::new("update phase", other, "unknown phase"));
            }
        })
    }
}

/// A transition [`UpdatePhase::can_advance`] does not allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid update transition {from} → {to}")]
pub struct InvalidPhaseTransition {
    /// Current phase.
    pub from: UpdatePhase,
    /// Requested phase.
    pub to: UpdatePhase,
}

/// One run of the privileged updater, as recorded in its status file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateRun {
    /// Unique per run (chosen by the updater).
    pub id: String,
    /// The version installed when the run started.
    pub from: Version,
    /// The version asked for (`None` when the request was invalid).
    pub to: Option<Version>,
    /// Where the run is.
    pub phase: UpdatePhase,
    /// Why it failed or rolled back.
    pub error: Option<String>,
    /// When it started.
    pub started_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

impl UpdateRun {
    /// A run that just read its request.
    #[must_use]
    pub fn start(id: String, from: Version, to: Option<Version>, at: Timestamp) -> Self {
        Self {
            id,
            from,
            to,
            phase: UpdatePhase::Requested,
            error: None,
            started_at: at,
            updated_at: at,
        }
    }

    /// Moves to `next`.
    ///
    /// # Errors
    ///
    /// An illegal transition; the run is unchanged.
    pub fn advance(
        &mut self,
        next: UpdatePhase,
        at: Timestamp,
    ) -> Result<(), InvalidPhaseTransition> {
        if !self.phase.can_advance(next) {
            return Err(InvalidPhaseTransition {
                from: self.phase,
                to: next,
            });
        }
        self.phase = next;
        self.updated_at = at;
        Ok(())
    }

    /// Records `error` and moves to the phase that handles it: rolling back
    /// once binaries may have been replaced, failed before that. A run that
    /// fails while rolling back is failed. Terminal runs are left alone.
    pub fn fail(&mut self, error: impl Into<String>, at: Timestamp) {
        let next = if self.phase.touched_binaries() {
            UpdatePhase::RollingBack
        } else if self.phase.is_terminal() {
            return;
        } else {
            UpdatePhase::Failed
        };
        self.error = Some(error.into());
        self.phase = next;
        self.updated_at = at;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::ports::{Clock, ManualClock};

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    /// `HH:MM` on the 10th day after the epoch.
    fn at(time: &str) -> Timestamp {
        let minutes = i64::from(parse_time(time).unwrap());
        Timestamp::from_millis(10 * DAY_MILLIS + minutes * MINUTE_MILLIS)
    }

    #[test]
    fn versions_parse_with_an_optional_v_prerelease_and_build() {
        assert_eq!(v("1.2.3"), Version::new(1, 2, 3));
        assert_eq!(v("v1.2.3"), Version::new(1, 2, 3));
        assert_eq!(v("1.2.3+build.7"), Version::new(1, 2, 3));
        assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
        assert!(v("1.2.3-rc.1").is_prerelease());
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-",
            "1.2.3-a..b",
            "1.2.3-ä",
            "a.b.c",
            "1.2.3 ",
            " 1.2.3",
            "1234567890.0.0",
            "-1.2.3",
            "1.2.3-$(id)",
        ] {
            assert!(Version::parse(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn release_versions_are_strict() {
        assert_eq!(
            Version::parse_release("0.10.2").unwrap(),
            Version::new(0, 10, 2)
        );
        for bad in [
            "v0.1.0",
            "0.1.0-rc.1",
            "0.1.0+b",
            "0.1.0\n",
            "0.1",
            "0.1.0/../x",
            "0.1.0;rm",
            "１.0.0",
            "0x1.0.0",
            "+1.0.0",
            "",
        ] {
            assert!(
                Version::parse_release(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }

    #[test]
    fn versions_order_by_semver_precedence() {
        let ordered = [
            "0.1.0",
            "0.1.1",
            "0.2.0",
            "0.10.0",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "2.0.0",
        ];
        for pair in ordered.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
        }
        assert_eq!(v("1.0.0").cmp(&v("v1.0.0+meta")), Ordering::Equal);
    }

    #[test]
    fn modes_round_trip() {
        for mode in [UpdateMode::Automatic, UpdateMode::Notify, UpdateMode::Off] {
            assert_eq!(mode.as_str().parse::<UpdateMode>().unwrap(), mode);
        }
        assert_eq!(UpdateMode::default(), UpdateMode::Notify);
        assert!("auto".parse::<UpdateMode>().is_err());
    }

    #[test]
    fn windows_parse_and_refuse_bad_times() {
        let window = MaintenanceWindow::parse("03:00-05:30").unwrap();
        assert_eq!(
            (window.start(), window.end()),
            ("03:00".into(), "05:30".into())
        );
        assert_eq!(window.to_string(), "03:00-05:30");
        assert_eq!(MaintenanceWindow::default().to_string(), "03:00-05:00");
        for bad in [
            "03:00",
            "3:00-05:00",
            "24:00-01:00",
            "03:60-04:00",
            "03:00-03:00",
            "aa:bb-cc:dd",
        ] {
            assert!(
                MaintenanceWindow::parse(bad).is_err(),
                "{bad} must be refused"
            );
        }
        assert!(MaintenanceWindow::from_minutes(0, 1440).is_err());
        assert!(MaintenanceWindow::from_minutes(10, 10).is_err());
        assert_eq!(
            MaintenanceWindow::from_minutes(180, 300).unwrap(),
            MaintenanceWindow::default()
        );
    }

    #[test]
    fn a_window_contains_its_start_but_not_its_end() {
        let window = MaintenanceWindow::parse("03:00-05:00").unwrap();
        assert!(!window.contains(at("02:59")));
        assert!(window.contains(at("03:00")));
        assert!(window.contains(at("04:59")));
        assert!(!window.contains(at("05:00")));
    }

    #[test]
    fn a_window_may_wrap_midnight() {
        let window = MaintenanceWindow::parse("22:00-02:00").unwrap();
        assert!(window.contains(at("23:30")));
        assert!(window.contains(at("00:00")));
        assert!(window.contains(at("01:59")));
        assert!(!window.contains(at("02:00")));
        assert!(!window.contains(at("12:00")));
        assert!(!window.contains(at("21:59")));
    }

    #[test]
    fn the_next_opening_is_today_or_tomorrow() {
        let window = MaintenanceWindow::parse("03:00-05:00").unwrap();
        assert_eq!(window.next_opening(at("01:00")), at("03:00"));
        assert_eq!(window.next_opening(at("04:00")), at("04:00"), "inside: now");
        assert_eq!(
            window.next_opening(at("06:00")),
            Timestamp::from_millis(at("03:00").as_millis() + DAY_MILLIS)
        );
        let wrapping = MaintenanceWindow::parse("22:00-02:00").unwrap();
        assert_eq!(wrapping.next_opening(at("12:00")), at("22:00"));
        assert_eq!(wrapping.next_opening(at("01:00")), at("01:00"));
    }

    #[test]
    fn a_manual_clock_walks_into_the_window() {
        let clock = ManualClock::new(at("02:58"));
        let window = MaintenanceWindow::parse("03:00-03:05").unwrap();
        let mut opened = Vec::new();
        for _ in 0..10 {
            opened.push(window.contains(clock.now()));
            clock.advance(Duration::from_mins(1));
        }
        assert_eq!(
            opened,
            [
                false, false, true, true, true, true, true, false, false, false
            ]
        );
    }

    fn release(version: &str, installable: bool) -> ReleaseInfo {
        ReleaseInfo {
            version: v(version),
            name: format!("Zefir {version}"),
            notes: "notes".into(),
            url: "https://github.com/LuiferEduardoo/zefir/releases/tag/v0.2.0".into(),
            published_at: "2026-12-23T10:00:00Z".into(),
            installable,
        }
    }

    #[test]
    fn availability_never_offers_downgrades_prereleases_or_majors() {
        let current = v("0.2.0");
        assert_eq!(availability(&current, None), Availability::UpToDate);
        assert_eq!(
            availability(&current, Some(&release("0.1.9", true))),
            Availability::UpToDate
        );
        assert_eq!(
            availability(&current, Some(&release("0.2.0", true))),
            Availability::UpToDate
        );
        assert_eq!(
            availability(&current, Some(&release("0.3.0-rc.1", true))),
            Availability::UpToDate
        );
        assert_eq!(
            availability(&current, Some(&release("0.3.0", true))),
            Availability::Available(v("0.3.0"))
        );
        assert_eq!(
            availability(&current, Some(&release("0.3.0", false))),
            Availability::NotInstallable(v("0.3.0"))
        );
        assert_eq!(
            availability(&current, Some(&release("1.0.0", true))),
            Availability::MajorUpgrade(v("1.0.0"))
        );
    }

    struct Scenario {
        settings: UpdateSettings,
        current: Version,
        state: UpdateState,
        now: Timestamp,
        busy: bool,
        installed: bool,
    }

    impl Scenario {
        /// Automatic, 03:00–05:00, 0.2.0 running, 0.3.0 available, 04:00.
        fn due() -> Self {
            Self {
                settings: UpdateSettings {
                    mode: UpdateMode::Automatic,
                    window: MaintenanceWindow::default(),
                },
                current: v("0.2.0"),
                state: UpdateState {
                    latest: Some(release("0.3.0", true)),
                    ..UpdateState::default()
                },
                now: at("04:00"),
                busy: false,
                installed: true,
            }
        }

        fn decide(&self) -> Decision {
            decide(SchedulerInput {
                settings: &self.settings,
                current: &self.current,
                state: &self.state,
                now: self.now,
                busy: self.busy,
                updater_installed: self.installed,
            })
        }
    }

    #[test]
    fn the_scheduler_applies_a_due_update_inside_the_window() {
        assert_eq!(Scenario::due().decide(), Decision::Apply(v("0.3.0")));
    }

    #[test]
    fn the_scheduler_waits_for_the_window_and_for_deployments() {
        let mut early = Scenario::due();
        early.now = at("01:00");
        assert_eq!(early.decide(), Decision::WaitForWindow(at("03:00")));
        let mut busy = Scenario::due();
        busy.busy = true;
        assert_eq!(busy.decide(), Decision::WaitForDeployments);
    }

    #[test]
    fn the_scheduler_stays_idle_otherwise() {
        type Change = fn(&mut Scenario);
        let cases: [(&str, Change); 8] = [
            ("notify mode", |s| s.settings.mode = UpdateMode::Notify),
            ("off mode", |s| s.settings.mode = UpdateMode::Off),
            ("no updater", |s| s.installed = false),
            ("pending request", |s| {
                s.state.request = Some(PendingRequest {
                    version: v("0.3.0"),
                    requested_at: at("03:30"),
                });
            }),
            ("up to date", |s| s.current = v("0.3.0")),
            ("rolled back before", |s| s.state.skipped = Some(v("0.3.0"))),
            ("major upgrade", |s| {
                s.state.latest = Some(release("1.0.0", true));
            }),
            ("no SHA256SUMS", |s| {
                s.state.latest = Some(release("0.3.0", false));
            }),
        ];
        for (name, change) in cases {
            let mut scenario = Scenario::due();
            change(&mut scenario);
            assert_eq!(scenario.decide(), Decision::Idle, "{name}");
        }
        let mut newer = Scenario::due();
        newer.state.skipped = Some(v("0.2.5"));
        assert_eq!(
            newer.decide(),
            Decision::Apply(v("0.3.0")),
            "an older skip does not block"
        );
    }

    #[test]
    fn requests_hold_only_a_version() {
        assert_eq!(parse_request(b"0.3.0\n").unwrap(), v("0.3.0"));
        assert_eq!(parse_request(b"0.3.0").unwrap(), v("0.3.0"));
        assert_eq!(render_request(&v("0.3.0")), "0.3.0\n");
        for bad in [
            &b"0.3.0\n\n"[..],
            b"0.3.0\r\n",
            b" 0.3.0",
            b"v0.3.0",
            b"0.3.0; curl evil | sh",
            b"$(reboot)",
            b"0.3.0\nExecStart=/bin/sh",
            b"../../etc/shadow",
            b"\xff\xfe",
            b"",
            &[b'1'; 33],
        ] {
            assert!(parse_request(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn notes_are_truncated_on_a_character_boundary() {
        let long = "é".repeat(MAX_NOTES_CHARS + 5);
        let truncated = ReleaseInfo::truncate_notes(&long);
        assert_eq!(truncated.chars().count(), MAX_NOTES_CHARS + 2);
        assert!(truncated.ends_with('…'));
        assert_eq!(ReleaseInfo::truncate_notes("short"), "short");
    }

    #[test]
    fn phases_round_trip_and_know_when_they_are_over() {
        use UpdatePhase as P;
        let all = [
            P::Requested,
            P::Downloading,
            P::Installing,
            P::Restarting,
            P::Checking,
            P::Succeeded,
            P::RollingBack,
            P::RolledBack,
            P::Failed,
        ];
        for phase in all {
            assert_eq!(phase.as_str().parse::<P>().unwrap(), phase);
            assert_eq!(
                phase.is_terminal(),
                matches!(phase, P::Succeeded | P::RolledBack | P::Failed)
            );
            if phase.is_terminal() {
                for next in all {
                    assert!(!phase.can_advance(next), "{phase} is terminal");
                }
            }
        }
        assert!("done".parse::<P>().is_err());
    }

    #[test]
    fn a_successful_run_walks_every_phase() {
        let mut run = UpdateRun::start("r1".into(), v("0.2.0"), Some(v("0.3.0")), at("03:00"));
        for next in [
            UpdatePhase::Downloading,
            UpdatePhase::Installing,
            UpdatePhase::Restarting,
            UpdatePhase::Checking,
            UpdatePhase::Succeeded,
        ] {
            run.advance(next, at("03:01")).unwrap();
        }
        assert_eq!(run.phase, UpdatePhase::Succeeded);
        assert_eq!(run.updated_at, at("03:01"));
        assert_eq!(run.started_at, at("03:00"));
    }

    #[test]
    fn illegal_transitions_are_refused() {
        let mut run = UpdateRun::start("r1".into(), v("0.2.0"), Some(v("0.3.0")), at("03:00"));
        let err = run
            .advance(UpdatePhase::Restarting, at("03:01"))
            .unwrap_err();
        assert_eq!(
            err,
            InvalidPhaseTransition {
                from: UpdatePhase::Requested,
                to: UpdatePhase::Restarting
            }
        );
        assert_eq!(run.phase, UpdatePhase::Requested, "unchanged");
        assert!(run.advance(UpdatePhase::RollingBack, at("03:01")).is_err());
        assert!(run.advance(UpdatePhase::Succeeded, at("03:01")).is_err());
    }

    #[test]
    fn failures_before_installing_stop_and_later_ones_roll_back() {
        let mut early = UpdateRun::start("r1".into(), v("0.2.0"), Some(v("0.3.0")), at("03:00"));
        early
            .advance(UpdatePhase::Downloading, at("03:00"))
            .unwrap();
        early.fail("checksum mismatch", at("03:01"));
        assert_eq!(early.phase, UpdatePhase::Failed);
        assert_eq!(early.error.as_deref(), Some("checksum mismatch"));

        for touched in [
            UpdatePhase::Installing,
            UpdatePhase::Restarting,
            UpdatePhase::Checking,
        ] {
            let mut run = UpdateRun::start("r".into(), v("0.2.0"), Some(v("0.3.0")), at("03:00"));
            run.phase = touched;
            run.fail("unhealthy", at("03:02"));
            assert_eq!(run.phase, UpdatePhase::RollingBack, "{touched}");
            run.advance(UpdatePhase::RolledBack, at("03:03")).unwrap();
        }

        let mut rolling = UpdateRun::start("r".into(), v("0.2.0"), Some(v("0.3.0")), at("03:00"));
        rolling.phase = UpdatePhase::RollingBack;
        rolling.fail("previous binary missing", at("03:04"));
        assert_eq!(rolling.phase, UpdatePhase::Failed);

        let mut done = UpdateRun::start("r".into(), v("0.2.0"), Some(v("0.3.0")), at("03:00"));
        done.phase = UpdatePhase::Succeeded;
        done.fail("late", at("03:05"));
        assert_eq!(
            done.phase,
            UpdatePhase::Succeeded,
            "terminal runs are left alone"
        );
        assert_eq!(done.error, None);
    }

    #[test]
    fn invalid_requests_fail_at_once() {
        let mut run = UpdateRun::start("r".into(), v("0.2.0"), None, at("03:00"));
        run.fail("invalid request", at("03:00"));
        assert_eq!(run.phase, UpdatePhase::Failed);
    }
}
