//! Translation of the volumes of a service.

use super::finding::{Code, Level, Reason};
use super::keys::VOLUME_KEYS;
use super::node::{Node, NodeValue};
use super::planner::{Place, normalized};
use super::service::ServiceReader;
use crate::migration::slugify;
use crate::{
    BindPolicy, ContainerPath, DeployStrategy, HostPath, Volume, VolumeName, VolumeSource,
};

/// A volume of a service, whichever syntax it was written in.
#[derive(Default)]
struct Mount {
    source: Option<String>,
    target: String,
    read_only: bool,
}

/// What a path next to the Compose file seems to be.
fn is_directory_of_data(source: &str, target: &str, read_only: bool) -> bool {
    let has_extension = |path: &str| {
        path.trim_end_matches('/')
            .rsplit('/')
            .next()
            .is_some_and(|name| name.contains('.'))
    };
    let source = normalized(source);
    // Nothing could ever be written to a read-only volume that starts empty.
    !read_only
        && !matches!(source, "" | "." | ".." | "~")
        && !has_extension(source)
        && !has_extension(target)
        && target != "/etc"
        && !target.starts_with("/etc/")
}

/// The name of the volume that replaces a relative path.
fn empty_volume_name(project: &str, path: &str) -> String {
    let path = normalized(path);
    let last = path.rsplit('/').next().unwrap_or_default();
    let slug = slugify(last).unwrap_or_else(|| "data".to_owned());
    // FNV-1a: it only has to tell the paths of one file apart.
    let hash = path.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!(
        "{project}--{slug}-{:08x}",
        (hash >> 32) ^ (hash & 0xffff_ffff)
    )
}

impl ServiceReader<'_, '_> {
    pub(super) fn read_volumes(&mut self, node: &Node) {
        let place = self.place("volumes");
        let NodeValue::List(items) = &node.value else {
            if !node.is_null() {
                self.context.shape(place, node.line);
            }
            return;
        };
        for item in items {
            let mount = if item.as_map().is_some() {
                self.long_volume(item)
            } else {
                self.short_volume(item)
            };
            if let Some(mount) = mount {
                self.add_volume(&mount, item.line);
            }
        }
    }

    fn block(&mut self, code: Code, param: &'static str, value: &str, line: usize) {
        let finding = self.finding(Level::Blocker, code, line).with(param, value);
        self.context.find(finding);
    }

    /// `[source:]target[:options]`.
    fn short_volume(&mut self, node: &Node) -> Option<Mount> {
        let place = self.place("volumes");
        let text = self.context.open_text(place, node)?;
        let parts: Vec<&str> = text.split(':').collect();
        let (source, target, options) = match parts[..] {
            [target] => (None, target, ""),
            [source, target] => (Some(source), target, ""),
            [source, target, options] => (Some(source), target, options),
            _ => {
                self.context.shape(place, node.line);
                return None;
            }
        };
        let mut read_only = false;
        for option in options.split(',').filter(|option| !option.is_empty()) {
            match option {
                "ro" => read_only = true,
                "rw" => {}
                "z" | "Z" | "nocopy" | "cached" | "delegated" | "consistent" => {
                    let service = place.service;
                    self.context.keyed(
                        Level::Warning,
                        service,
                        format!("volumes: {option}"),
                        node.line,
                        Reason::NoEffect,
                    );
                }
                _ => {
                    self.refuse_mount(place, "volumes", node.line);
                    return None;
                }
            }
        }
        Some(Mount {
            source: source.map(str::to_owned),
            target: target.to_owned(),
            read_only,
        })
    }

    fn refuse_mount(&mut self, place: Place<'_>, key: &str, line: usize) {
        self.context
            .keyed(Level::Blocker, place.service, key, line, Reason::MountKind);
    }

    fn long_volume(&mut self, node: &Node) -> Option<Mount> {
        let place = self.place("volumes");
        let mut mount = Mount::default();
        let mut kind = None;
        for entry in node.as_map().unwrap_or_default() {
            let (value, line) = (&entry.value, entry.line);
            match entry.key.as_str() {
                "type" => kind = self.context.open_text(place, value),
                "source" => mount.source = self.context.open_text(place, value),
                "target" => mount.target = self.context.open_text(place, value)?,
                "read_only" => mount.read_only = self.context.flag(place, Some(value)),
                "consistency" => self.ignore_option("volumes.consistency", line),
                group @ ("bind" | "volume" | "tmpfs" | "image") => {
                    for option in value.as_map().unwrap_or_default() {
                        let key = format!("volumes.{group}.{}", option.key);
                        match option.key.as_str() {
                            "propagation" | "subpath" => {
                                self.refuse_mount(place, &key, option.line);
                            }
                            // Zefir never creates a path of the server.
                            _ => self.ignore_option(&key, option.line),
                        }
                    }
                }
                key if key.starts_with("x-") => {}
                key => self.unknown(format!("volumes.{key}"), line),
            }
        }
        match kind.as_deref() {
            Some("volume") if mount.source.as_deref().is_some_and(|s| !is_path(s)) => Some(mount),
            Some("bind") if mount.source.as_deref().is_some_and(is_path) => Some(mount),
            Some("volume") if mount.source.is_none() => Some(mount),
            Some("tmpfs") => {
                self.ignore_option("volumes: tmpfs", node.line);
                None
            }
            Some("image" | "npipe" | "cluster") => {
                self.refuse_mount(place, "volumes.type", node.line);
                None
            }
            _ => {
                self.context.shape(place, node.line);
                None
            }
        }
    }

    fn ignore_option(&mut self, key: &str, line: usize) {
        let service = self.place("").service;
        self.context
            .keyed(Level::Warning, service, key, line, Reason::NoEffect);
    }

    fn add_volume(&mut self, mount: &Mount, line: usize) {
        let target = match mount.target.as_str() {
            "/" => "/",
            target => target.trim_end_matches('/'),
        };
        let taken = |v: &Volume| v.target.as_str() == target;
        let Some(path) = ContainerPath::new(target)
            .ok()
            .filter(|_| !self.service.volumes.iter().any(taken))
        else {
            self.block(Code::VolumeTarget, "path", &mount.target, line);
            return;
        };
        let source = match mount.source.as_deref() {
            None | Some("") => {
                self.block(Code::VolumeAnonymous, "path", target, line);
                None
            }
            Some(source) if source.starts_with('/') => {
                self.host_path(source, mount.read_only, line)
            }
            Some(source) if is_path(source) => {
                self.relative_path(source, target, mount.read_only, line)
            }
            Some(name) => self.named_volume(name, line),
        };
        let Some(source) = source else { return };
        if !mount.read_only {
            self.service.strategy = DeployStrategy::StopFirst;
        }
        self.service.volumes.push(Volume {
            source,
            target: path,
            read_only: mount.read_only,
        });
    }

    fn host_path(&mut self, source: &str, read_only: bool, line: usize) -> Option<VolumeSource> {
        let trimmed = match source.trim_end_matches('/') {
            "" => "/",
            trimmed => trimmed,
        };
        let Ok(path) = HostPath::new(trimmed) else {
            self.block(Code::HostPathInvalid, "path", source, line);
            return None;
        };
        let policy = BindPolicy::standard();
        if policy.check(&path, true).is_err() {
            self.block(Code::HostPathRefused, "path", trimmed, line);
            return None;
        }
        if policy.check(&path, read_only).is_err() {
            self.block(Code::HostPathReadOnly, "path", trimmed, line);
            return None;
        }
        let confirmed = self.context.choices.host_paths.contains(trimmed);
        self.context
            .plan
            .host_paths
            .insert(trimmed.to_owned(), confirmed);
        if !confirmed {
            self.block(Code::HostPathUnconfirmed, "path", trimmed, line);
            return None;
        }
        let finding = self
            .finding(Level::Warning, Code::HostPathUsed, line)
            .with("path", trimmed);
        self.context.find(finding);
        Some(VolumeSource::Bind(path))
    }

    fn relative_path(
        &mut self,
        source: &str,
        target: &str,
        read_only: bool,
        line: usize,
    ) -> Option<VolumeSource> {
        if !is_directory_of_data(source, target, read_only) {
            self.block(Code::RelativeFile, "path", source, line);
            return None;
        }
        let known = normalized(source).to_owned();
        let chosen = self.context.empty_volumes.contains(&known);
        let paths = &mut self.context.plan.relative_paths;
        if !paths.keys().any(|path| normalized(path) == known) {
            paths.insert(source.to_owned(), chosen);
        }
        if !chosen {
            self.block(Code::RelativePath, "path", source, line);
            return None;
        }
        let finding = self
            .finding(Level::Warning, Code::EmptyVolume, line)
            .with("path", source);
        self.context.find(finding);
        let name = empty_volume_name(self.context.project.as_str(), source);
        let declared = self.declared.volumes.and_then(Node::as_map);
        let taken = declared
            .unwrap_or_default()
            .iter()
            .any(|entry| format!("{}--{}", self.context.project, entry.key) == name);
        if taken {
            self.block(Code::VolumeName, "volume", source, line);
            return None;
        }
        self.volume_name(name, source, line)
    }

    fn volume_name(&mut self, name: String, shown: &str, line: usize) -> Option<VolumeSource> {
        if let Ok(name) = VolumeName::new(name) {
            Some(VolumeSource::Named(name))
        } else {
            self.block(Code::VolumeName, "volume", shown, line);
            None
        }
    }

    fn named_volume(&mut self, name: &str, line: usize) -> Option<VolumeSource> {
        let declared = self.declared.volumes.and_then(Node::as_map);
        let Some(entry) = declared
            .unwrap_or_default()
            .iter()
            .find(|entry| entry.key == name)
        else {
            self.block(Code::VolumeUndeclared, "volume", name, line);
            return None;
        };
        let key = format!("volumes.{name}");
        let place = Place {
            service: "",
            key: &key,
        };
        for option in self.context.sift_declared(VOLUME_KEYS, place, &entry.value) {
            self.context.default_driver(place, option, "local");
        }
        let full = format!("{}--{name}", self.context.project);
        self.volume_name(full, name, line)
    }
}

/// Whether a source is a path rather than the name of a volume.
fn is_path(source: &str) -> bool {
    source.starts_with(['/', '.', '~'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_directories_that_may_start_empty_are_offered() {
        for (source, target) in [
            ("./data", "/data"),
            ("./data/", "/var/lib/app"),
            ("../media", "/media"),
            ("~/library", "/library"),
            ("./.cache/app-data", "/cache"),
        ] {
            assert!(is_directory_of_data(source, target, false), "{source}");
            assert!(!is_directory_of_data(source, target, true), "{source}");
        }
        for (source, target) in [
            ("./nginx.conf", "/conf"),
            ("./Caddyfile", "/etc/caddy/Caddyfile"),
            ("./init", "/docker-entrypoint-initdb.d"),
            ("./config", "/app/config.yml"),
            (".", "/app"),
            ("./", "/app"),
            ("..", "/app"),
        ] {
            assert!(!is_directory_of_data(source, target, false), "{source}");
        }
    }

    #[test]
    fn replaced_paths_get_one_name_each() {
        let name = empty_volume_name("shop", "./media");
        assert!(name.starts_with("shop--media-"), "{name}");
        assert_eq!(name, empty_volume_name("shop", "media/"));
        assert_ne!(name, empty_volume_name("shop", "./other/media"));
        assert!(VolumeName::new(empty_volume_name("shop", "./ñ ñ")).is_ok());
    }
}
