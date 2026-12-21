//! Pure conversions between bollard models and domain types.

use std::collections::HashMap;

use bollard::errors::Error as DockerError;
use bollard::models::{
    ContainerInspectResponse, ContainerStateStatusEnum, ContainerStatsResponse, EventMessage,
    RestartPolicy as DockerRestartPolicy, RestartPolicyNameEnum,
};
use zefir_domain::Timestamp;
use zefir_domain::ports::{
    ContainerEvent, ContainerEventKind, ContainerId, ContainerInfo, ContainerState, ContainerStats,
    Labels, RestartPolicy, RuntimeError,
};

/// Maps a bollard error, naming the resource for `404`s.
pub(super) fn map_err(err: DockerError, resource: &str) -> RuntimeError {
    match err {
        DockerError::DockerResponseServerError {
            status_code: 404, ..
        } => RuntimeError::NotFound(resource.to_owned()),
        DockerError::DockerResponseServerError {
            status_code: 409,
            message,
        } => RuntimeError::Conflict(message),
        DockerError::DockerResponseServerError {
            status_code,
            message,
        } => RuntimeError::Other(format!(
            "{resource}: Docker returned {status_code}: {message}"
        )),
        DockerError::DockerStreamError { error } => {
            RuntimeError::Other(format!("{resource}: {error}"))
        }
        other => RuntimeError::Unavailable(other.to_string()),
    }
}

/// Returns `true` for a Docker `404`.
pub(super) fn is_not_found(err: &DockerError) -> bool {
    matches!(
        err,
        DockerError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

pub(super) fn to_hash_map(labels: &Labels) -> HashMap<String, String> {
    labels.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

pub(super) fn to_labels(labels: Option<&HashMap<String, String>>) -> Labels {
    labels
        .map(|l| l.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

pub(super) fn restart_policy(policy: RestartPolicy) -> DockerRestartPolicy {
    let (name, retries) = match policy {
        RestartPolicy::No => (RestartPolicyNameEnum::NO, None),
        RestartPolicy::UnlessStopped => (RestartPolicyNameEnum::UNLESS_STOPPED, None),
        RestartPolicy::OnFailure { max_retries } => (
            RestartPolicyNameEnum::ON_FAILURE,
            Some(i64::from(max_retries)),
        ),
    };
    DockerRestartPolicy {
        name: Some(name),
        maximum_retry_count: retries,
    }
}

fn container_state(status: Option<ContainerStateStatusEnum>) -> ContainerState {
    match status {
        Some(ContainerStateStatusEnum::CREATED) => ContainerState::Created,
        Some(ContainerStateStatusEnum::RUNNING) => ContainerState::Running,
        Some(ContainerStateStatusEnum::PAUSED) => ContainerState::Paused,
        Some(ContainerStateStatusEnum::RESTARTING) => ContainerState::Restarting,
        Some(ContainerStateStatusEnum::EXITED) => ContainerState::Exited,
        Some(ContainerStateStatusEnum::REMOVING) => ContainerState::Removing,
        Some(ContainerStateStatusEnum::DEAD) => ContainerState::Dead,
        _ => ContainerState::Unknown,
    }
}

pub(super) fn container_info(inspect: ContainerInspectResponse) -> ContainerInfo {
    let state = inspect.state.unwrap_or_default();
    let config = inspect.config.unwrap_or_default();
    let endpoints = inspect
        .network_settings
        .and_then(|n| n.networks)
        .unwrap_or_default();
    let addresses = endpoints
        .iter()
        .filter_map(|(network, endpoint)| {
            let ip = endpoint.ip_address.as_deref()?.parse().ok()?;
            Some((network.clone(), ip))
        })
        .collect();
    let mut networks: Vec<String> = endpoints.into_keys().collect();
    networks.sort();
    let lifecycle = container_state(state.status);
    ContainerInfo {
        id: ContainerId(inspect.id.unwrap_or_default()),
        name: inspect
            .name
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_owned(),
        image: config.image.unwrap_or_default(),
        state: lifecycle,
        labels: to_labels(config.labels.as_ref()),
        networks,
        addresses,
        exit_code: match lifecycle {
            ContainerState::Exited | ContainerState::Dead => state.exit_code,
            _ => None,
        },
        restart_count: inspect
            .restart_count
            .and_then(|c| u64::try_from(c).ok())
            .unwrap_or(0),
    }
}

/// Computes container stats the way `docker stats` does.
#[allow(clippy::cast_precision_loss)] // byte and tick counters fit comfortably in f64 for a ratio
pub(super) fn container_stats(stats: &ContainerStatsResponse) -> ContainerStats {
    let cpu = stats.cpu_stats.clone().unwrap_or_default();
    let precpu = stats.precpu_stats.clone().unwrap_or_default();
    let total = |c: &bollard::models::ContainerCpuStats| {
        c.cpu_usage
            .as_ref()
            .and_then(|u| u.total_usage)
            .unwrap_or(0)
    };
    let cpu_delta = total(&cpu).saturating_sub(total(&precpu));
    let system_delta = cpu
        .system_cpu_usage
        .unwrap_or(0)
        .saturating_sub(precpu.system_cpu_usage.unwrap_or(0));
    let online_cpus = cpu.online_cpus.map_or_else(
        || {
            cpu.cpu_usage
                .as_ref()
                .and_then(|u| u.percpu_usage.as_ref())
                .map_or(1, Vec::len)
        },
        |n| n as usize,
    );
    let cpu_percent = if system_delta > 0 && cpu_delta > 0 {
        cpu_delta as f64 / system_delta as f64 * online_cpus as f64 * 100.0
    } else {
        0.0
    };

    let memory = stats.memory_stats.clone().unwrap_or_default();
    let cache = memory
        .stats
        .as_ref()
        .and_then(|s| s.get("inactive_file").or_else(|| s.get("cache")).copied())
        .unwrap_or(0);
    let (rx, tx) = stats
        .networks
        .as_ref()
        .map(|nets| {
            nets.values().fold((0u64, 0u64), |(rx, tx), n| {
                (
                    rx.saturating_add(n.rx_bytes.unwrap_or(0)),
                    tx.saturating_add(n.tx_bytes.unwrap_or(0)),
                )
            })
        })
        .unwrap_or_default();

    let (block_read, block_write) = stats
        .blkio_stats
        .as_ref()
        .and_then(|b| b.io_service_bytes_recursive.as_ref())
        .map(|entries| {
            entries.iter().fold((0u64, 0u64), |(r, w), e| {
                let value = e.value.unwrap_or(0);
                match e.op.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("read") => (r.saturating_add(value), w),
                    Some("write") => (r, w.saturating_add(value)),
                    _ => (r, w),
                }
            })
        })
        .unwrap_or_default();

    ContainerStats {
        cpu_percent,
        memory_usage_bytes: memory.usage.unwrap_or(0).saturating_sub(cache),
        memory_limit_bytes: memory.limit.unwrap_or(0),
        network_rx_bytes: rx,
        network_tx_bytes: tx,
        block_read_bytes: block_read,
        block_write_bytes: block_write,
        pids: stats
            .pids_stats
            .as_ref()
            .and_then(|p| p.current)
            .unwrap_or(0),
    }
}

/// Attributes Docker adds to container events that are not labels.
const NON_LABEL_ATTRIBUTES: [&str; 4] = ["name", "image", "exitCode", "signal"];

pub(super) fn container_event(message: EventMessage) -> Option<ContainerEvent> {
    let actor = message.actor?;
    let attributes = actor.attributes.unwrap_or_default();
    let action = message.action.unwrap_or_default();
    let kind = match action.as_str() {
        "create" => ContainerEventKind::Create,
        "start" => ContainerEventKind::Start,
        "stop" => ContainerEventKind::Stop,
        "die" => ContainerEventKind::Die {
            exit_code: attributes.get("exitCode").and_then(|c| c.parse().ok()),
        },
        "oom" => ContainerEventKind::Oom,
        "restart" => ContainerEventKind::Restart,
        "destroy" => ContainerEventKind::Destroy,
        other => match other.strip_prefix("health_status:") {
            Some(status) => ContainerEventKind::Health(status.trim().to_owned()),
            None => ContainerEventKind::Other(other.to_owned()),
        },
    };
    let at = message
        .time_nano
        .map(|nanos| nanos / 1_000_000)
        .or_else(|| message.time.map(|secs| secs.saturating_mul(1_000)))
        .map_or(Timestamp::EPOCH, Timestamp::from_millis);
    Some(ContainerEvent {
        container_id: ContainerId(actor.id.unwrap_or_default()),
        name: attributes.get("name").cloned().unwrap_or_default(),
        kind,
        labels: attributes
            .into_iter()
            .filter(|(k, _)| !NON_LABEL_ATTRIBUTES.contains(&k.as_str()))
            .collect(),
        at,
    })
}

/// Splits the timestamp Docker prefixes to each log frame when asked for
/// (`timestamps=true`, RFC 3339 with nanoseconds, for example
/// `2026-01-01T00:00:00.123456789Z hello`) from the message, and drops the
/// message's trailing line break. A frame without a parsable prefix is kept whole,
/// without a time.
pub(super) fn split_log_line(raw: &str) -> (Option<Timestamp>, &str) {
    let (at, message) = match raw.split_once(' ') {
        Some((prefix, rest)) => match parse_rfc3339(prefix) {
            Some(at) => (Some(at), rest),
            None => (None, raw),
        },
        // An empty line without a line break: just the timestamp.
        None => match parse_rfc3339(raw) {
            Some(at) => (Some(at), ""),
            None => (None, raw),
        },
    };
    let message = message
        .strip_suffix('\n')
        .map_or(message, |m| m.strip_suffix('\r').unwrap_or(m));
    (at, message)
}

/// Parses an RFC 3339 date-time (`YYYY-MM-DDTHH:MM:SS[.fraction](Z|±HH:MM)`) to
/// millisecond precision (extra fraction digits are truncated).
fn parse_rfc3339(s: &str) -> Option<Timestamp> {
    let bytes = s.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = digits(s.get(0..4)?)?;
    let month = digits(s.get(5..7)?)?;
    let day = digits(s.get(8..10)?)?;
    let hour = digits(s.get(11..13)?)?;
    let minute = digits(s.get(14..16)?)?;
    let second = digits(s.get(17..19)?)?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = s.get(19..)?;
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let len = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if len == 0 {
            return None;
        }
        let mut ms = fraction[..len.min(3)].to_owned();
        while ms.len() < 3 {
            ms.push('0');
        }
        millis = digits(&ms)?;
        rest = &fraction[len..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            if rest.len() != 6 || rest.as_bytes()[3] != b':' {
                return None;
            }
            sign * (digits(rest.get(1..3)?)? * 3_600 + digits(rest.get(4..6)?)? * 60)
        }
    };
    let seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    Some(Timestamp::from_millis(seconds * 1_000 + millis))
}

/// An unsigned decimal number made only of ASCII digits.
fn digits(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use bollard::models::{
        ContainerBlkioStatEntry, ContainerBlkioStats, ContainerCpuStats, ContainerCpuUsage,
        ContainerMemoryStats, ContainerNetworkStats, EventActor,
    };

    use super::*;

    #[test]
    fn splits_docker_log_timestamps() {
        assert_eq!(
            split_log_line("2026-01-01T00:00:00.123456789Z hello world\n"),
            (
                Some(Timestamp::from_millis(1_767_225_600_123)),
                "hello world"
            )
        );
        assert_eq!(
            split_log_line("1970-01-01T00:00:01Z crlf\r\n"),
            (Some(Timestamp::from_millis(1_000)), "crlf")
        );
        assert_eq!(
            split_log_line("2000-02-29T12:30:00.5+02:00 leap"),
            (Some(Timestamp::from_millis(951_820_200_500)), "leap")
        );
        assert_eq!(
            split_log_line("2026-01-01T00:00:00.000000000Z \n"),
            (Some(Timestamp::from_millis(1_767_225_600_000)), "")
        );
        assert_eq!(
            split_log_line("2026-01-01T00:00:00Z"),
            (Some(Timestamp::from_millis(1_767_225_600_000)), "")
        );
        // No (valid) timestamp: the frame is kept whole.
        for raw in [
            "plain output",
            "2026-13-01T00:00:00Z bad month",
            "2026-01-01T00:00:00 no zone",
            "2026-01-01T00:00:00.Z empty fraction",
            "",
        ] {
            assert_eq!(split_log_line(raw), (None, raw), "{raw}");
        }
    }

    #[test]
    fn converts_civil_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2026, 1, 1), 20_454);
    }

    #[test]
    fn maps_docker_errors() {
        let err = |status_code| DockerError::DockerResponseServerError {
            status_code,
            message: "boom".into(),
        };
        assert!(matches!(map_err(err(404), "x"), RuntimeError::NotFound(r) if r == "x"));
        assert!(matches!(map_err(err(409), "x"), RuntimeError::Conflict(_)));
        assert!(matches!(map_err(err(500), "x"), RuntimeError::Other(_)));
        assert!(is_not_found(&err(404)));
        assert!(!is_not_found(&err(500)));
    }

    #[test]
    fn computes_cpu_and_memory_like_docker_stats() {
        let cpu = |total, system| ContainerCpuStats {
            cpu_usage: Some(ContainerCpuUsage {
                total_usage: Some(total),
                ..Default::default()
            }),
            system_cpu_usage: Some(system),
            online_cpus: Some(2),
            ..Default::default()
        };
        let stats = ContainerStatsResponse {
            cpu_stats: Some(cpu(300, 2_000)),
            precpu_stats: Some(cpu(100, 1_000)),
            memory_stats: Some(ContainerMemoryStats {
                usage: Some(1_000),
                limit: Some(4_000),
                stats: Some(HashMap::from([("inactive_file".to_owned(), 200)])),
                ..Default::default()
            }),
            networks: Some(HashMap::from([
                (
                    "eth0".to_owned(),
                    ContainerNetworkStats {
                        rx_bytes: Some(5),
                        tx_bytes: Some(7),
                        ..Default::default()
                    },
                ),
                (
                    "eth1".to_owned(),
                    ContainerNetworkStats {
                        rx_bytes: Some(1),
                        tx_bytes: Some(1),
                        ..Default::default()
                    },
                ),
            ])),
            blkio_stats: Some(ContainerBlkioStats {
                io_service_bytes_recursive: Some(vec![
                    ContainerBlkioStatEntry {
                        op: Some("read".into()),
                        value: Some(10),
                        ..Default::default()
                    },
                    ContainerBlkioStatEntry {
                        op: Some("Write".into()),
                        value: Some(20),
                        ..Default::default()
                    },
                    ContainerBlkioStatEntry {
                        op: Some("read".into()),
                        value: Some(5),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let s = container_stats(&stats);
        assert_eq!((s.block_read_bytes, s.block_write_bytes), (15, 20));
        assert!((s.cpu_percent - 40.0).abs() < f64::EPSILON);
        assert_eq!(s.memory_usage_bytes, 800);
        assert_eq!(s.memory_limit_bytes, 4_000);
        assert_eq!((s.network_rx_bytes, s.network_tx_bytes), (6, 8));
    }

    #[test]
    fn maps_container_events() {
        let event = |action: &str| EventMessage {
            action: Some(action.into()),
            actor: Some(EventActor {
                id: Some("abc".into()),
                attributes: Some(HashMap::from([
                    ("name".to_owned(), "zefir-shop--api".to_owned()),
                    ("exitCode".to_owned(), "137".to_owned()),
                    ("dev.zefir.managed".to_owned(), "true".to_owned()),
                ])),
            }),
            time: Some(2),
            ..Default::default()
        };
        let die = container_event(event("die")).unwrap();
        assert_eq!(
            die.kind,
            ContainerEventKind::Die {
                exit_code: Some(137)
            }
        );
        assert_eq!(die.name, "zefir-shop--api");
        assert_eq!(die.at, Timestamp::from_millis(2_000));
        assert_eq!(die.labels.len(), 1);
        assert_eq!(
            container_event(event("health_status: unhealthy"))
                .unwrap()
                .kind,
            ContainerEventKind::Health("unhealthy".into())
        );
        assert_eq!(
            container_event(event("exec_start: sh")).unwrap().kind,
            ContainerEventKind::Other("exec_start: sh".into())
        );
    }
}
