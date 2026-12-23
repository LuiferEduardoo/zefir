//! Builds: images built on the server from a commit of a service's
//! [`crate::GitSource`] (plan 0009).
//!
//! ```text
//! Queued → Fetching → Building → Succeeded
//!    │         └──────────┴──────→ Failed
//!    └──→ Cancelled (superseded by a newer push) | Failed
//! ```

use std::collections::VecDeque;
use std::fmt;
use std::str::FromStr;

use crate::{
    BranchName, BuildId, CommitInfo, ImageRef, NodeId, ReleaseId, RolloutId, ServiceId, Timestamp,
    ValidationError,
};

/// The state of a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuildStatus {
    /// Waiting for the node's build slot.
    Queued,
    /// Downloading the commit's source.
    Fetching,
    /// Running the image build.
    Building,
    /// The image was built (its deployment, if any, is a separate rollout).
    Succeeded,
    /// The build failed (see its error and log).
    Failed,
    /// Dropped before it started (superseded by a newer push).
    Cancelled,
}

impl BuildStatus {
    /// Every status, in lifecycle order.
    pub const ALL: [Self; 6] = [
        Self::Queued,
        Self::Fetching,
        Self::Building,
        Self::Succeeded,
        Self::Failed,
        Self::Cancelled,
    ];

    /// Stable string form, used for persistence and the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Fetching => "fetching",
            Self::Building => "building",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// `true` once the build can no longer change.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }

    /// `true` if `self → next` is allowed.
    #[must_use]
    pub const fn can_transition_to(self, next: Self) -> bool {
        use BuildStatus as S;
        matches!(
            (self, next),
            (S::Queued, S::Fetching | S::Failed | S::Cancelled)
                | (S::Fetching, S::Building | S::Failed)
                | (S::Building, S::Succeeded | S::Failed)
        )
    }
}

impl fmt::Display for BuildStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BuildStatus {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| ValidationError::new("build status", s, "unknown status"))
    }
}

/// What started a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuildTrigger {
    /// A push to the source's branch (GitHub webhook).
    Push,
    /// An operator (API, CLI or dashboard).
    Manual,
}

impl BuildTrigger {
    /// Every trigger.
    pub const ALL: [Self; 2] = [Self::Push, Self::Manual];

    /// Stable string form, used for persistence and the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Manual => "manual",
        }
    }
}

impl fmt::Display for BuildTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BuildTrigger {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|trigger| trigger.as_str() == s)
            .ok_or_else(|| ValidationError::new("build trigger", s, "expected push or manual"))
    }
}

/// An illegal build transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid build transition {from} → {to}")]
pub struct InvalidBuildTransition {
    /// Current state.
    pub from: BuildStatus,
    /// Requested state.
    pub to: BuildStatus,
}

/// One build of a service's image from a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// Identifier.
    pub id: BuildId,
    /// The service built.
    pub service_id: ServiceId,
    /// The node that builds (and deploys) it.
    pub node_id: Option<NodeId>,
    /// Current state.
    pub status: BuildStatus,
    /// What started it.
    pub trigger: BuildTrigger,
    /// The commit built.
    pub commit: CommitInfo,
    /// The branch the commit was taken from.
    pub branch: BranchName,
    /// Deploy the image once built.
    pub deploy: bool,
    /// The image tag (`zefir-build/<project>/<service>:<sha12>`).
    pub image: Option<ImageRef>,
    /// The built image's id (`sha256:…`), which releases pin.
    pub image_id: Option<ImageRef>,
    /// The release recorded for the built image.
    pub release_id: Option<ReleaseId>,
    /// The rollout that deploys it.
    pub rollout_id: Option<RolloutId>,
    /// Why it failed (or why its deployment could not be queued).
    pub error: Option<String>,
    /// When it was queued.
    pub created_at: Timestamp,
    /// When it left the queue.
    pub started_at: Option<Timestamp>,
    /// When it reached a terminal state.
    pub finished_at: Option<Timestamp>,
}

impl Build {
    /// A new queued build.
    #[must_use]
    pub fn queued(
        service_id: ServiceId,
        node_id: Option<NodeId>,
        trigger: BuildTrigger,
        commit: CommitInfo,
        branch: BranchName,
        deploy: bool,
        now: Timestamp,
    ) -> Self {
        Self {
            id: BuildId::generate(),
            service_id,
            node_id,
            status: BuildStatus::Queued,
            trigger,
            commit,
            branch,
            deploy,
            image: None,
            image_id: None,
            release_id: None,
            rollout_id: None,
            error: None,
            created_at: now,
            started_at: None,
            finished_at: None,
        }
    }

    /// Moves to `to` at `now`, recording `error` on a failure or a
    /// cancellation.
    ///
    /// # Errors
    ///
    /// [`InvalidBuildTransition`] when the state machine forbids it.
    pub fn transition(
        &mut self,
        to: BuildStatus,
        now: Timestamp,
        error: Option<String>,
    ) -> Result<(), InvalidBuildTransition> {
        if !self.status.can_transition_to(to) {
            return Err(InvalidBuildTransition {
                from: self.status,
                to,
            });
        }
        if self.status == BuildStatus::Queued && to != BuildStatus::Cancelled {
            self.started_at = Some(now);
        }
        self.status = to;
        if to.is_terminal() {
            self.finished_at = Some(now);
        }
        if error.is_some() {
            self.error = error;
        }
        Ok(())
    }
}

/// The bounded tail of a build log: whole lines, the oldest dropped first
/// once their total size exceeds the bound. Longer single lines are cut at a
/// UTF-8 boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTail {
    max_bytes: usize,
    lines: VecDeque<String>,
    size: usize,
    dropped: u64,
}

impl LogTail {
    /// Longest kept line, in bytes (longer ones are cut and end with `…`).
    pub const MAX_LINE_BYTES: usize = 16 * 1024;

    /// An empty tail keeping at most `max_bytes` (counting one newline per
    /// line).
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(1),
            lines: VecDeque::new(),
            size: 0,
            dropped: 0,
        }
    }

    /// A tail holding the stored text of a previous log (for example to
    /// resume serving it).
    #[must_use]
    pub fn from_text(text: &str, max_bytes: usize) -> Self {
        let mut tail = Self::new(max_bytes);
        for line in text.lines() {
            tail.push(line);
        }
        tail
    }

    /// Appends one line (without its newline) and returns it as kept.
    pub fn push(&mut self, line: &str) -> String {
        let mut line = line.trim_end_matches(['\r', '\n']).to_owned();
        if line.len() > Self::MAX_LINE_BYTES {
            let mut cut = Self::MAX_LINE_BYTES;
            while !line.is_char_boundary(cut) {
                cut -= 1;
            }
            line.truncate(cut);
            line.push('…');
        }
        self.size += line.len() + 1;
        self.lines.push_back(line.clone());
        while self.size > self.max_bytes && self.lines.len() > 1 {
            if let Some(old) = self.lines.pop_front() {
                self.size -= old.len() + 1;
                self.dropped += 1;
            }
        }
        line
    }

    /// The kept lines joined by `\n`.
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = String::with_capacity(self.size);
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            text.push_str(line);
        }
        text
    }

    /// The kept lines.
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(String::as_str)
    }

    /// How many lines were dropped from the front.
    #[must_use]
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CommitSha;

    fn build() -> Build {
        Build::queued(
            ServiceId::generate(),
            None,
            BuildTrigger::Push,
            CommitInfo::new(CommitSha::new("a".repeat(40)).unwrap(), None, None),
            BranchName::new("main").unwrap(),
            true,
            Timestamp::from_millis(1),
        )
    }

    #[test]
    fn statuses_and_triggers_round_trip() {
        for status in BuildStatus::ALL {
            assert_eq!(status.as_str().parse::<BuildStatus>().unwrap(), status);
        }
        for trigger in BuildTrigger::ALL {
            assert_eq!(trigger.as_str().parse::<BuildTrigger>().unwrap(), trigger);
        }
        assert!("done".parse::<BuildStatus>().is_err());
        assert!("cron".parse::<BuildTrigger>().is_err());
    }

    #[test]
    fn a_build_goes_through_its_steps() {
        let mut b = build();
        b.transition(BuildStatus::Fetching, Timestamp::from_millis(2), None)
            .unwrap();
        assert_eq!(b.started_at, Some(Timestamp::from_millis(2)));
        b.transition(BuildStatus::Building, Timestamp::from_millis(3), None)
            .unwrap();
        b.transition(BuildStatus::Succeeded, Timestamp::from_millis(4), None)
            .unwrap();
        assert_eq!(b.finished_at, Some(Timestamp::from_millis(4)));
        assert_eq!(b.started_at, Some(Timestamp::from_millis(2)));
        assert!(
            b.transition(BuildStatus::Failed, Timestamp::from_millis(5), None)
                .is_err()
        );
    }

    #[test]
    fn only_a_queued_build_can_be_cancelled() {
        let mut b = build();
        b.transition(
            BuildStatus::Cancelled,
            Timestamp::from_millis(2),
            Some("superseded".into()),
        )
        .unwrap();
        assert_eq!(b.started_at, None);
        assert_eq!(b.error.as_deref(), Some("superseded"));
        let mut b = build();
        b.transition(BuildStatus::Fetching, Timestamp::from_millis(2), None)
            .unwrap();
        assert_eq!(
            b.transition(BuildStatus::Cancelled, Timestamp::from_millis(3), None),
            Err(InvalidBuildTransition {
                from: BuildStatus::Fetching,
                to: BuildStatus::Cancelled
            })
        );
        // A queued build can fail without starting (interrupted by a restart).
        let mut b = build();
        b.transition(BuildStatus::Failed, Timestamp::from_millis(2), None)
            .unwrap();
    }

    #[test]
    fn the_log_tail_keeps_whole_recent_lines() {
        let mut tail = LogTail::new(10);
        tail.push("aaaa");
        tail.push("bbbb");
        assert_eq!(tail.text(), "aaaa\nbbbb");
        tail.push("cc\r\n");
        assert_eq!(tail.text(), "bbbb\ncc");
        assert_eq!(tail.dropped(), 1);
        // A single line larger than the bound stays (the newest is never dropped).
        tail.push(&"x".repeat(30));
        assert_eq!(tail.lines().count(), 1);
    }

    #[test]
    fn overlong_lines_are_cut_at_a_char_boundary() {
        let mut tail = LogTail::new(1 << 20);
        let kept = tail.push(&"é".repeat(LogTail::MAX_LINE_BYTES));
        assert!(kept.ends_with('…'));
        assert!(kept.len() <= LogTail::MAX_LINE_BYTES + '…'.len_utf8());
        let restored = LogTail::from_text("a\nb\nc", 4);
        assert_eq!(restored.text(), "b\nc");
    }
}
