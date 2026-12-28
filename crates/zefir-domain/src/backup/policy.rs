//! Policies: what to back up, when, and for how long.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use super::{BackupKind, BackupRecord, DatabaseAccess, DestinationRef, JobStatus};
use crate::update::{format_time, parse_time};
use crate::{BackupId, BackupPolicyId, Service, ServiceId, Timestamp, ValidationError};

/// How many scheduled backups a policy keeps by default.
pub const DEFAULT_KEEP: u16 = 7;

/// The most scheduled backups a policy may keep.
pub const MAX_KEEP: u16 = 365;

const DAY_MILLIS: i64 = 24 * 60 * 60 * 1_000;
const MINUTE_MILLIS: i64 = 60 * 1_000;

/// A day of the week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    /// Every day, in ISO order.
    pub const ALL: [Self; 7] = [
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
        Self::Sunday,
    ];

    /// The lowercase English name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Monday => "monday",
            Self::Tuesday => "tuesday",
            Self::Wednesday => "wednesday",
            Self::Thursday => "thursday",
            Self::Friday => "friday",
            Self::Saturday => "saturday",
            Self::Sunday => "sunday",
        }
    }

    /// The day of the week of a day since 1970-01-01, which was a Thursday.
    fn of_day(day: i64) -> Self {
        // `rem_euclid` keeps it in 0..7.
        let index = usize::try_from((day + 3).rem_euclid(7)).unwrap_or(0);
        Self::ALL[index]
    }
}

/// When a policy runs. Times are UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackupSchedule {
    /// Only when asked.
    Manual,
    /// Every day.
    Daily {
        /// Minutes after midnight UTC (0 to 1439).
        minute: u16,
    },
    /// Once a week.
    Weekly {
        /// The day (UTC).
        day: Weekday,
        /// Minutes after midnight UTC (0 to 1439).
        minute: u16,
    },
}

impl BackupSchedule {
    /// The first run strictly after `at`; `None` for [`Self::Manual`].
    ///
    /// Runs missed while the Control Plane was down collapse into one: the
    /// next run is computed from now, not from the missed one.
    #[must_use]
    pub fn next_after(self, at: Timestamp) -> Option<Timestamp> {
        let (minute, weekday) = match self {
            Self::Manual => return None,
            Self::Daily { minute } => (minute, None),
            Self::Weekly { day, minute } => (minute, Some(day)),
        };
        let today = at.as_millis().div_euclid(DAY_MILLIS);
        // Today, or one of the next seven days, always matches.
        (today..=today + 7)
            .filter(|day| weekday.is_none_or(|wanted| Weekday::of_day(*day) == wanted))
            .map(|day| day * DAY_MILLIS + i64::from(minute) * MINUTE_MILLIS)
            .find(|run| *run > at.as_millis())
            .map(Timestamp::from_millis)
    }
}

impl fmt::Display for BackupSchedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manual => f.write_str("manual"),
            Self::Daily { minute } => write!(f, "daily {}", format_time(*minute)),
            Self::Weekly { day, minute } => {
                write!(f, "weekly {} {}", day.as_str(), format_time(*minute))
            }
        }
    }
}

impl FromStr for BackupSchedule {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            ValidationError::new(
                "backup schedule",
                s.chars().take(64).collect::<String>(),
                "must be `manual`, `daily HH:MM` or `weekly <day> HH:MM` (UTC)",
            )
        };
        let minute = |time: &str| parse_time(time).map_err(|_| invalid());
        match s.split(' ').collect::<Vec<_>>().as_slice() {
            ["manual"] => Ok(Self::Manual),
            ["daily", time] => Ok(Self::Daily {
                minute: minute(time)?,
            }),
            ["weekly", day, time] => Ok(Self::Weekly {
                day: Weekday::ALL
                    .into_iter()
                    .find(|d| d.as_str() == *day)
                    .ok_or_else(invalid)?,
                minute: minute(time)?,
            }),
            _ => Err(invalid()),
        }
    }
}

/// Checks how many scheduled backups to keep: 1 to [`MAX_KEEP`].
///
/// # Errors
///
/// Returns a [`ValidationError`] outside that range.
pub fn validate_keep(keep: u16) -> Result<(), ValidationError> {
    if (1..=MAX_KEEP).contains(&keep) {
        Ok(())
    } else {
        Err(ValidationError::new(
            "backups to keep",
            keep.to_string(),
            "must be between 1 and 365",
        ))
    }
}

/// Which database of a service is backed up, where to, when and for how long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupPolicy {
    /// Identifier.
    pub id: BackupPolicyId,
    /// The service whose database is backed up.
    pub service_id: ServiceId,
    /// The database and how to reach it.
    pub access: DatabaseAccess,
    /// Where backups are stored.
    pub destination: DestinationRef,
    /// When it runs.
    pub schedule: BackupSchedule,
    /// How many successful scheduled backups are kept per node.
    pub keep: u16,
    /// The next scheduled run; `None` for a manual policy.
    pub next_run_at: Option<Timestamp>,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last update time.
    pub updated_at: Timestamp,
}

impl BackupPolicy {
    /// Checks the policy against its service.
    ///
    /// # Errors
    ///
    /// See [`DatabaseAccess::validate_for`] and [`validate_keep`].
    pub fn validate_for(&self, service: &Service) -> Result<(), ValidationError> {
        validate_keep(self.keep)?;
        self.access.validate_for(service)
    }

    /// `true` when a scheduled run is due.
    #[must_use]
    pub fn is_due(&self, now: Timestamp) -> bool {
        self.next_run_at.is_some_and(|next| next <= now)
    }

    /// Computes the next run after `now`.
    pub fn reschedule(&mut self, now: Timestamp) {
        self.next_run_at = self.schedule.next_after(now);
    }

    /// How late a due run is.
    #[must_use]
    pub fn delay(&self, now: Timestamp) -> Duration {
        self.next_run_at
            .map_or(Duration::ZERO, |next| now.duration_since(next))
    }
}

/// The backups retention removes: of the *successful scheduled* backups in
/// `records`, all but the `keep` newest of each policy and node.
///
/// Failed, manual and pre-restore backups neither count nor expire, so however
/// many runs fail, the last good backups stay.
#[must_use]
pub fn expired(records: &[BackupRecord], keep: u16) -> Vec<BackupId> {
    let mut counted: Vec<&BackupRecord> = records
        .iter()
        .filter(|r| r.kind == BackupKind::Scheduled && r.status == JobStatus::Succeeded)
        .collect();
    counted.sort_by_key(|r| std::cmp::Reverse((r.created_at, r.id)));
    let mut kept = std::collections::HashMap::new();
    counted
        .into_iter()
        .filter(|record| {
            let seen: &mut u16 = kept.entry((record.policy_id, record.node_id)).or_insert(0);
            if *seen < keep {
                *seen += 1;
                false
            } else {
                true
            }
        })
        .map(|record| record.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::super::record::tests::record;
    use super::*;
    use crate::NodeId;

    /// 2026-12-28, a Monday, at midnight UTC.
    const MONDAY: i64 = 1_798_416_000_000;

    fn at(day: i64, time: &str) -> Timestamp {
        let minute = i64::from(parse_time(time).unwrap());
        Timestamp::from_millis(MONDAY + day * DAY_MILLIS + minute * MINUTE_MILLIS)
    }

    fn schedule(raw: &str) -> BackupSchedule {
        raw.parse().unwrap()
    }

    #[test]
    fn schedules_round_trip_and_reject_garbage() {
        for raw in [
            "manual",
            "daily 00:00",
            "daily 23:59",
            "weekly sunday 03:30",
        ] {
            assert_eq!(schedule(raw).to_string(), raw);
        }
        for bad in [
            "",
            "hourly",
            "daily",
            "daily 24:00",
            "daily 3:00",
            "daily  03:00",
            "weekly 03:00",
            "weekly someday 03:00",
            "weekly sunday",
            "manual 03:00",
        ] {
            assert!(bad.parse::<BackupSchedule>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn daily_runs_are_strictly_in_the_future() {
        let daily = schedule("daily 03:00");
        assert_eq!(daily.next_after(at(0, "02:59")), Some(at(0, "03:00")));
        assert_eq!(daily.next_after(at(0, "03:00")), Some(at(1, "03:00")));
        assert_eq!(daily.next_after(at(0, "12:00")), Some(at(1, "03:00")));
        assert_eq!(schedule("manual").next_after(at(0, "00:00")), None);
    }

    #[test]
    fn weekly_runs_fall_on_their_utc_day() {
        let weekly = schedule("weekly monday 03:00");
        assert_eq!(weekly.next_after(at(0, "00:00")), Some(at(0, "03:00")));
        assert_eq!(weekly.next_after(at(0, "03:00")), Some(at(7, "03:00")));
        assert_eq!(weekly.next_after(at(1, "00:00")), Some(at(7, "03:00")));
        for (offset, day) in Weekday::ALL.into_iter().enumerate() {
            let next = BackupSchedule::Weekly { day, minute: 1 }
                .next_after(at(0, "00:00"))
                .unwrap();
            assert_eq!(next, at(i64::try_from(offset).unwrap(), "00:01"));
        }
        // Before the epoch too.
        assert_eq!(Weekday::of_day(-1), Weekday::Wednesday);
    }

    #[test]
    fn missed_runs_happen_once() {
        let mut policy = crate::backup::record::tests::policy("daily 03:00", 7);
        policy.reschedule(at(0, "00:00"));
        // Three days of downtime.
        let back = at(3, "10:00");
        assert!(policy.is_due(back));
        assert_eq!(policy.delay(back), Duration::from_hours(3 * 24 + 7));
        policy.reschedule(back);
        assert!(!policy.is_due(back));
        assert_eq!(policy.next_run_at, Some(at(4, "03:00")));
    }

    #[test]
    fn manual_policies_are_never_due() {
        let mut policy = crate::backup::record::tests::policy("manual", 7);
        policy.reschedule(at(0, "00:00"));
        assert!(!policy.is_due(at(1_000, "00:00")));
        assert_eq!(policy.delay(at(1_000, "00:00")), Duration::ZERO);
    }

    #[test]
    fn keep_has_bounds() {
        assert!(validate_keep(0).is_err());
        assert!(validate_keep(1).is_ok());
        assert!(validate_keep(365).is_ok());
        assert!(validate_keep(366).is_err());
    }

    #[test]
    fn retention_counts_only_successful_scheduled_backups() {
        use BackupKind::{Manual, PreRestore, Scheduled};
        use JobStatus::{Failed, Running, Succeeded};

        let policy = BackupPolicyId::generate();
        let node = NodeId::generate();
        let make = |minute, kind, status| {
            let mut r = record(kind, status);
            r.policy_id = Some(policy);
            r.node_id = node;
            r.created_at = Timestamp::from_millis(minute);
            r
        };
        let records = [
            make(1, Scheduled, Succeeded),
            make(2, Scheduled, Succeeded),
            make(3, Manual, Succeeded),
            make(4, PreRestore, Succeeded),
            make(5, Scheduled, Failed),
            make(6, Scheduled, Failed),
            make(7, Scheduled, Running),
        ];
        assert_eq!(expired(&records, 2), []);
        assert_eq!(expired(&records, 1), [records[0].id]);
    }

    #[test]
    fn retention_is_per_policy_and_node() {
        let make = |policy, node| {
            let mut r = record(BackupKind::Scheduled, JobStatus::Succeeded);
            r.policy_id = Some(policy);
            r.node_id = node;
            r
        };
        let (p1, p2) = (BackupPolicyId::generate(), BackupPolicyId::generate());
        let (n1, n2) = (NodeId::generate(), NodeId::generate());
        let records = [make(p1, n1), make(p1, n2), make(p2, n1)];
        assert_eq!(expired(&records, 1), []);
    }

    proptest! {
        #[test]
        fn the_next_run_is_within_a_period(now in -4_000_000_000_000_i64..4_000_000_000_000, minute in 0_u16..1_440, day in 0_usize..7) {
            let now = Timestamp::from_millis(now);
            let week = Duration::from_hours(7 * 24);
            for (schedule, period) in [
                (BackupSchedule::Daily { minute }, Duration::from_hours(24)),
                (BackupSchedule::Weekly { day: Weekday::ALL[day], minute }, week),
            ] {
                let next = schedule.next_after(now).unwrap();
                prop_assert!(next > now);
                prop_assert!(next.duration_since(now) <= period);
            }
        }

        #[test]
        fn retention_keeps_the_newest(times in proptest::collection::vec(0_i64..100, 0..20), keep in 1_u16..10) {
            let (policy, node) = (BackupPolicyId::generate(), NodeId::generate());
            let records: Vec<_> = times.iter().map(|t| {
                let mut r = record(BackupKind::Scheduled, JobStatus::Succeeded);
                r.policy_id = Some(policy);
                r.node_id = node;
                r.created_at = Timestamp::from_millis(*t);
                r
            }).collect();
            let gone = expired(&records, keep);
            prop_assert_eq!(gone.len(), records.len().saturating_sub(usize::from(keep)));
            let newest_gone = records.iter().filter(|r| gone.contains(&r.id)).map(|r| r.created_at).max();
            let oldest_kept = records.iter().filter(|r| !gone.contains(&r.id)).map(|r| r.created_at).min();
            if let (Some(gone), Some(kept)) = (newest_gone, oldest_kept) {
                prop_assert!(gone <= kept);
            }
        }
    }
}
