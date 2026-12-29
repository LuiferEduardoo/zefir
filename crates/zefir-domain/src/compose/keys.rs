//! What happens to every key of the Compose Specification.

use super::finding::Reason;

/// What the import does with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Read and translated by the planner.
    Handled,
    /// Left out with a warning.
    Ignored(Reason),
    /// The file cannot be imported with it.
    Refused(Reason),
}

use Decision::{Handled, Ignored, Refused};

/// The keys of the file itself.
pub const TOP_LEVEL_KEYS: &[(&str, Decision)] = &[
    ("name", Handled),
    ("networks", Handled),
    ("services", Handled),
    ("version", Handled),
    ("volumes", Handled),
    ("configs", Refused(Reason::Files)),
    ("secrets", Refused(Reason::Files)),
    ("include", Refused(Reason::OtherFiles)),
    ("jobs", Refused(Reason::Jobs)),
    ("models", Refused(Reason::Models)),
];

/// The keys of a service.
pub const SERVICE_KEYS: &[(&str, Decision)] = &[
    ("build", Handled),
    ("command", Handled),
    ("container_name", Handled),
    ("depends_on", Handled),
    ("deploy", Handled),
    ("env_file", Handled),
    ("environment", Handled),
    ("expose", Handled),
    ("healthcheck", Handled),
    ("hostname", Handled),
    ("image", Handled),
    ("labels", Handled),
    ("links", Handled),
    ("networks", Handled),
    ("ports", Handled),
    ("profiles", Handled),
    ("pull_policy", Handled),
    ("restart", Handled),
    ("scale", Handled),
    ("stop_grace_period", Handled),
    ("volumes", Handled),
    // The program.
    ("entrypoint", Refused(Reason::Process)),
    ("group_add", Refused(Reason::Process)),
    ("stop_signal", Refused(Reason::Process)),
    ("umask", Refused(Reason::Process)),
    ("user", Refused(Reason::Process)),
    ("working_dir", Refused(Reason::Process)),
    // The server.
    ("cap_add", Refused(Reason::HostAccess)),
    ("cgroup", Refused(Reason::HostAccess)),
    ("cgroup_parent", Refused(Reason::HostAccess)),
    ("credential_spec", Refused(Reason::HostAccess)),
    ("device_cgroup_rules", Refused(Reason::HostAccess)),
    ("devices", Refused(Reason::HostAccess)),
    ("gpus", Refused(Reason::HostAccess)),
    ("ipc", Refused(Reason::HostAccess)),
    ("isolation", Refused(Reason::HostAccess)),
    ("pid", Refused(Reason::HostAccess)),
    ("privileged", Refused(Reason::HostAccess)),
    ("runtime", Refused(Reason::HostAccess)),
    ("storage_opt", Refused(Reason::HostAccess)),
    ("sysctls", Refused(Reason::HostAccess)),
    ("use_api_socket", Refused(Reason::HostAccess)),
    ("userns_mode", Refused(Reason::HostAccess)),
    ("uts", Refused(Reason::HostAccess)),
    // Protections.
    ("cap_drop", Refused(Reason::Protection)),
    ("read_only", Refused(Reason::Protection)),
    ("security_opt", Refused(Reason::Protection)),
    // The network.
    ("dns", Refused(Reason::Network)),
    ("dns_opt", Refused(Reason::Network)),
    ("dns_search", Refused(Reason::Network)),
    ("external_links", Refused(Reason::Network)),
    ("extra_hosts", Refused(Reason::Network)),
    ("mac_address", Refused(Reason::Network)),
    ("network_mode", Refused(Reason::Network)),
    // What Zefir does not have.
    ("configs", Refused(Reason::Files)),
    ("secrets", Refused(Reason::Files)),
    ("volumes_from", Refused(Reason::Files)),
    ("extends", Refused(Reason::OtherFiles)),
    ("models", Refused(Reason::Models)),
    ("provider", Refused(Reason::Models)),
    ("post_start", Refused(Reason::Hooks)),
    ("pre_start", Refused(Reason::Hooks)),
    ("pre_stop", Refused(Reason::Hooks)),
    // Limits and tuning.
    ("blkio_config", Ignored(Reason::Limits)),
    ("cpu_count", Ignored(Reason::Limits)),
    ("cpu_percent", Ignored(Reason::Limits)),
    ("cpu_period", Ignored(Reason::Limits)),
    ("cpu_quota", Ignored(Reason::Limits)),
    ("cpu_rt_period", Ignored(Reason::Limits)),
    ("cpu_rt_runtime", Ignored(Reason::Limits)),
    ("cpu_shares", Ignored(Reason::Limits)),
    ("cpus", Ignored(Reason::Limits)),
    ("cpuset", Ignored(Reason::Limits)),
    ("mem_limit", Ignored(Reason::Limits)),
    ("mem_reservation", Ignored(Reason::Limits)),
    ("mem_swappiness", Ignored(Reason::Limits)),
    ("memswap_limit", Ignored(Reason::Limits)),
    ("oom_kill_disable", Ignored(Reason::Limits)),
    ("oom_score_adj", Ignored(Reason::Limits)),
    ("pids_limit", Ignored(Reason::Limits)),
    ("shm_size", Ignored(Reason::Limits)),
    ("ulimits", Ignored(Reason::Limits)),
    // No effect.
    ("annotations", Ignored(Reason::NoEffect)),
    ("attach", Ignored(Reason::NoEffect)),
    ("develop", Ignored(Reason::NoEffect)),
    ("domainname", Ignored(Reason::NoEffect)),
    ("init", Ignored(Reason::NoEffect)),
    ("label_file", Ignored(Reason::NoEffect)),
    ("logging", Ignored(Reason::NoEffect)),
    ("platform", Ignored(Reason::NoEffect)),
    ("pull_refresh_after", Ignored(Reason::NoEffect)),
    ("stdin_open", Ignored(Reason::NoEffect)),
    ("tmpfs", Ignored(Reason::NoEffect)),
    ("tty", Ignored(Reason::NoEffect)),
];

/// The keys of an entry of `volumes` at the top level.
pub(super) const VOLUME_KEYS: &[(&str, Decision)] = &[
    ("driver", Handled),
    ("driver_opts", Refused(Reason::Driver)),
    ("external", Refused(Reason::Outside)),
    ("labels", Ignored(Reason::NoEffect)),
    ("name", Refused(Reason::Outside)),
];

/// The keys of an entry of `networks` at the top level.
pub(super) const NETWORK_KEYS: &[(&str, Decision)] = &[
    ("attachable", Ignored(Reason::NoEffect)),
    ("driver", Handled),
    ("driver_opts", Refused(Reason::Driver)),
    ("enable_ipv4", Ignored(Reason::NoEffect)),
    ("enable_ipv6", Ignored(Reason::NoEffect)),
    ("external", Refused(Reason::Outside)),
    ("internal", Handled),
    ("ipam", Refused(Reason::Network)),
    ("labels", Ignored(Reason::NoEffect)),
    ("name", Ignored(Reason::NoEffect)),
];

/// The keys of a network inside a service.
pub(super) const SERVICE_NETWORK_KEYS: &[(&str, Decision)] = &[
    ("aliases", Handled),
    ("driver_opts", Refused(Reason::Network)),
    ("gw_priority", Ignored(Reason::NoEffect)),
    ("interface_name", Ignored(Reason::NoEffect)),
    ("ipv4_address", Refused(Reason::Network)),
    ("ipv6_address", Refused(Reason::Network)),
    ("link_local_ips", Refused(Reason::Network)),
    ("mac_address", Refused(Reason::Network)),
    ("priority", Ignored(Reason::NoEffect)),
    ("use_service_name_alias", Ignored(Reason::NoEffect)),
];

/// The keys of `deploy`.
pub(super) const DEPLOY_KEYS: &[(&str, Decision)] = &[
    ("endpoint_mode", Ignored(Reason::NoEffect)),
    ("labels", Ignored(Reason::NoEffect)),
    ("mode", Handled),
    ("placement", Refused(Reason::Replicas)),
    ("replicas", Handled),
    ("resources", Handled),
    ("restart_policy", Ignored(Reason::NoEffect)),
    ("rollback_config", Ignored(Reason::NoEffect)),
    ("update_config", Ignored(Reason::NoEffect)),
];

/// The decision about `key`, if `table` has it.
pub(super) fn decision(table: &[(&str, Decision)], key: &str) -> Option<Decision> {
    table
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, decision)| *decision)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(section, keys)` of `schema/compose-spec.json` at commit `2109aa2`.
    const SPECIFICATION: &str = include_str!("specification-keys.txt");

    fn specified(section: &str) -> Vec<&'static str> {
        SPECIFICATION
            .lines()
            .find_map(|line| line.strip_prefix(section)?.strip_prefix(": "))
            .unwrap_or_else(|| panic!("no section {section}"))
            .split(' ')
            .collect()
    }

    /// An updated list of keys fails here until each new one is decided.
    #[test]
    fn every_key_of_the_specification_has_one_decision() {
        for (section, table) in [
            ("top level", TOP_LEVEL_KEYS),
            ("service", SERVICE_KEYS),
            ("volume", VOLUME_KEYS),
            ("network", NETWORK_KEYS),
            ("service network", SERVICE_NETWORK_KEYS),
            ("deploy", DEPLOY_KEYS),
        ] {
            let mut decided: Vec<&str> = table.iter().map(|(key, _)| *key).collect();
            decided.sort_unstable();
            assert_eq!(decided, specified(section), "{section}");
        }
    }
}
