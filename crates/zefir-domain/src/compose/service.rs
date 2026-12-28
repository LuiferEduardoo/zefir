//! Translation of one service of the file.

use std::collections::{BTreeMap, BTreeSet};

use zeroize::Zeroizing;

use super::env_file::{EnvFormat, parse_env_file};
use super::finding::{Code, Finding, Level, Reason};
use super::keys::{DEPLOY_KEYS, SERVICE_KEYS, SERVICE_NETWORK_KEYS};
use super::node::{Entry, Node, NodeValue};
use super::plan::{EnvFileUse, PlannedService, PlannedVariable, SecretReason, ServiceChoices};
use super::planner::{Context, Place, is_ambiguous, normalized};
use super::scalar::{duration_secs, is_tcp, short_port, split_command};
use super::text::{Text, interpolate};
use crate::backup::DatabaseEngine;
use crate::migration::looks_like_secret;
use crate::{EnvKey, Hostname, ImageRef, RouteMatch, Service};

/// What the file declares outside of the service.
pub(super) struct Declared<'n> {
    pub volumes: Option<&'n Node>,
    pub services: BTreeSet<String>,
}

/// A service another one needs.
pub(super) struct Dependency {
    pub on: String,
    pub line: usize,
    pub required: bool,
    pub healthy: bool,
}

/// A name Compose would resolve to the service.
pub(super) struct LostName {
    pub name: String,
    pub key: String,
    pub service: String,
    pub line: usize,
}

/// A service with what the planner needs to relate it to the others.
pub(super) struct ReadService {
    pub service: PlannedService,
    pub dependencies: Vec<Dependency>,
    pub lost_names: Vec<LostName>,
    pub networks: BTreeSet<String>,
}

pub(super) struct ServiceReader<'r, 'a> {
    pub(super) context: &'r mut Context<'a>,
    pub(super) declared: &'r Declared<'r>,
    choices: &'r ServiceChoices,
    entry: &'r Entry,
    pub(super) service: PlannedService,
    dependencies: Vec<Dependency>,
    lost_names: Vec<LostName>,
    networks: BTreeSet<String>,
    /// TCP ports of `ports`, before those of `expose`.
    published: Vec<u16>,
    restart: Option<String>,
    health_line: Option<usize>,
}

impl<'r, 'a> ServiceReader<'r, 'a> {
    pub fn new(
        context: &'r mut Context<'a>,
        declared: &'r Declared<'r>,
        choices: &'r ServiceChoices,
        entry: &'r Entry,
    ) -> Self {
        Self {
            context,
            declared,
            choices,
            entry,
            service: PlannedService {
                name: entry.key.clone(),
                line: entry.line,
                ..PlannedService::default()
            },
            dependencies: Vec::new(),
            lost_names: Vec::new(),
            networks: BTreeSet::new(),
            published: Vec::new(),
            restart: None,
            health_line: None,
        }
    }

    pub fn read(mut self) -> ReadService {
        let entry = self.entry;
        let place = self.place("");
        let handled = self.context.sift(SERVICE_KEYS, place, &entry.value);
        for entry in &handled {
            self.read_key(entry);
        }
        self.read_image(&handled);
        self.read_variables(&handled);
        self.read_domains();
        self.read_probe();
        self.check_restart();
        if self.networks.is_empty() {
            self.networks.insert("default".to_owned());
        }
        ReadService {
            service: self.service,
            dependencies: self.dependencies,
            lost_names: self.lost_names,
            networks: self.networks,
        }
    }

    pub(super) fn place<'k>(&self, key: &'k str) -> Place<'k>
    where
        'r: 'k,
    {
        Place {
            service: &self.entry.key,
            key,
        }
    }

    pub(super) fn finding(&self, level: Level, code: Code, line: usize) -> Finding {
        Finding::new(level, code).of(&self.entry.key).at(line)
    }

    fn ignored(&mut self, key: impl Into<String>, line: usize, reason: Reason) {
        let service = &self.entry.key;
        self.context
            .keyed(Level::Warning, service, key, line, reason);
    }

    fn refused(&mut self, key: impl Into<String>, line: usize, reason: Reason) {
        let service = &self.entry.key;
        self.context
            .keyed(Level::Blocker, service, key, line, reason);
    }

    fn read_key(&mut self, entry: &'r Entry) {
        let (value, line) = (&entry.value, entry.line);
        match entry.key.as_str() {
            "command" => self.read_command(entry),
            "container_name" | "hostname" => {
                if let Some(name) = self.context.open_text(self.place(&entry.key), value) {
                    self.lose_name(name, &entry.key, line);
                }
            }
            "depends_on" => self.read_depends_on(value),
            "deploy" => self.read_deploy(value),
            "expose" => self.read_expose(value),
            "healthcheck" => {
                let place = self.place("healthcheck.disable");
                let disabled = self.context.flag(place, value.get("disable"));
                self.health_line = (!disabled).then_some(line);
            }
            "labels" => self.read_labels(entry),
            "links" => self.read_links(value),
            "networks" => self.read_networks(value),
            "ports" => self.read_ports(value),
            "pull_policy" => match self.context.open_text(self.place("pull_policy"), value) {
                Some(policy) if matches!(policy.as_str(), "build" | "never") => {
                    self.refused("pull_policy", line, Reason::ImageLocal);
                }
                Some(_) => self.ignored("pull_policy", line, Reason::NoEffect),
                None => {}
            },
            "restart" => {
                self.restart = self.context.open_text(self.place("restart"), value);
            }
            "scale" => self.read_replicas("scale", value),
            "stop_grace_period" => self.read_stop_grace(value),
            "volumes" => self.read_volumes(value),
            // Read once the others are known, or before all of them.
            _ => {}
        }
    }

    fn read_image(&mut self, handled: &[&Entry]) {
        let find = |key: &str| handled.iter().find(|entry| entry.key == key);
        let build = find("build");
        let Some(image) = find("image").filter(|entry| !entry.value.is_null()) else {
            let (code, line) = build.map_or((Code::ImageMissing, self.entry.line), |build| {
                (Code::ImageBuild, build.line)
            });
            let finding = self.finding(Level::Blocker, code, line);
            self.context.find(finding);
            return;
        };
        if let Some(build) = build {
            let finding = self.finding(Level::Warning, Code::BuildIgnored, build.line);
            self.context.find(finding);
        }
        let Some(text) = self.context.open_text(self.place("image"), &image.value) else {
            return;
        };
        match ImageRef::new(text) {
            // Images Zefir built belong to the service they were built for.
            Ok(reference) if !reference.is_local_build() => self.service.image = Some(reference),
            _ => {
                let finding = self.finding(Level::Blocker, Code::ImageInvalid, image.line);
                self.context.find(finding);
            }
        }
    }

    fn read_command(&mut self, entry: &Entry) {
        let place = self.place("command");
        let node = &entry.value;
        let mut texts: Vec<Text> = Vec::new();
        match &node.value {
            _ if node.is_null() => return,
            NodeValue::List(items) => {
                for item in items {
                    if is_ambiguous(item) || item.is_null() {
                        self.context.shape(place, item.line);
                        return;
                    }
                    let Some(text) = self.context.text(place, item) else {
                        return;
                    };
                    texts.push(text);
                }
            }
            NodeValue::Scalar(_) => {
                let Some(text) = self.context.text(place, node) else {
                    return;
                };
                texts.push(text);
            }
            NodeValue::Map(_) => {
                self.context.shape(place, node.line);
                return;
            }
        }
        if texts.iter().any(Text::is_sensitive) {
            let finding = self.finding(Level::Blocker, Code::SecretInCommand, entry.line);
            self.context.find(finding);
            return;
        }
        let argv = if matches!(node.value, NodeValue::Scalar(_)) {
            split_command(texts[0].as_str())
        } else {
            Some(texts.iter().map(|t| t.as_str().to_owned()).collect())
        };
        let Some(argv) = argv else {
            let finding = self.finding(Level::Blocker, Code::CommandSyntax, entry.line);
            self.context.find(finding);
            return;
        };
        if argv.first().is_none_or(String::is_empty) {
            let finding = self.finding(Level::Blocker, Code::CommandEmpty, entry.line);
            self.context.find(finding);
            return;
        }
        if holds_credential(&argv) {
            self.service.command_sensitive = true;
            let finding = self.finding(Level::Warning, Code::CommandLiteralSecret, entry.line);
            self.context.find(finding);
        }
        self.service.command = Some(argv);
    }

    fn lose_name(&mut self, name: String, key: &str, line: usize) {
        self.lost_names.push(LostName {
            name,
            key: key.to_owned(),
            service: self.entry.key.clone(),
            line,
        });
    }

    fn read_depends_on(&mut self, node: &Node) {
        let place = self.place("depends_on");
        let Some(entries) = node.as_map() else {
            for (on, line) in self.context.strings(place, node) {
                self.depend(on, line);
            }
            return;
        };
        for entry in entries {
            let (mut required, mut healthy) = (true, false);
            for option in entry.value.as_map().unwrap_or_default() {
                let line = option.line;
                match option.key.as_str() {
                    "condition" => match self.context.open_text(place, &option.value).as_deref() {
                        Some("service_started") => {}
                        Some("service_healthy") => healthy = true,
                        Some("service_completed_successfully") => {
                            let finding = self
                                .finding(Level::Blocker, Code::DependsJob, line)
                                .with("service", entry.key.as_str());
                            self.context.find(finding);
                        }
                        _ => self.context.shape(place, line),
                    },
                    "restart" => {
                        if self.context.flag(place, Some(&option.value)) {
                            let finding = self
                                .finding(Level::Warning, Code::DependsRestart, line)
                                .with("service", entry.key.as_str());
                            self.context.find(finding);
                        }
                    }
                    "required" => {
                        required =
                            option.value.is_null() || self.context.flag(place, Some(&option.value));
                    }
                    key if key.starts_with("x-") => {}
                    key => self.unknown(format!("depends_on.{key}"), line),
                }
            }
            self.dependencies.push(Dependency {
                on: entry.key.clone(),
                line: entry.line,
                required,
                healthy,
            });
        }
    }

    fn depend(&mut self, on: String, line: usize) {
        self.dependencies.push(Dependency {
            on,
            line,
            required: true,
            healthy: false,
        });
    }

    pub(super) fn unknown(&mut self, key: String, line: usize) {
        let finding = self
            .finding(Level::Blocker, Code::UnknownKey, line)
            .with("key", key);
        self.context.find(finding);
    }

    fn read_links(&mut self, node: &Node) {
        for (link, line) in self.context.strings(self.place("links"), node) {
            let (on, alias) = link.split_once(':').unwrap_or((&link, &link));
            if alias != on {
                self.lost_names.push(LostName {
                    name: alias.to_owned(),
                    key: "links".to_owned(),
                    service: on.to_owned(),
                    line,
                });
            }
            self.depend(on.to_owned(), line);
        }
    }

    fn read_deploy(&mut self, node: &Node) {
        for entry in self.context.sift(DEPLOY_KEYS, self.place("deploy"), node) {
            let (value, line) = (&entry.value, entry.line);
            match entry.key.as_str() {
                "mode" => {
                    let mode = self.context.open_text(self.place("deploy.mode"), value);
                    if mode.is_some_and(|mode| mode != "replicated") {
                        self.refused("deploy.mode", line, Reason::Replicas);
                    }
                }
                "replicas" => self.read_replicas("deploy.replicas", value),
                _ => {
                    let reserved = value.get("reservations");
                    let has = |key| reserved.is_some_and(|r| r.get(key).is_some());
                    if has("devices") || has("generic_resources") {
                        self.refused(
                            "deploy.resources.reservations.devices",
                            line,
                            Reason::HostAccess,
                        );
                    } else {
                        self.ignored("deploy.resources", line, Reason::Limits);
                    }
                }
            }
        }
    }

    fn read_replicas(&mut self, key: &'static str, node: &Node) {
        match self.context.open_text(self.place(key), node) {
            Some(count) if count != "1" => self.refused(key, node.line, Reason::Replicas),
            _ => {}
        }
    }

    fn read_labels(&mut self, entry: &Entry) {
        let mut labels: Vec<(String, Option<&Node>)> = Vec::new();
        match &entry.value.value {
            NodeValue::Map(entries) => {
                labels.extend(entries.iter().map(|e| (e.key.clone(), Some(&e.value))));
            }
            NodeValue::List(items) => {
                for item in items {
                    if let NodeValue::Scalar(scalar) = &item.value {
                        let key = scalar.text.split('=').next().unwrap_or_default();
                        labels.push((key.to_owned(), Some(item)));
                    }
                }
            }
            NodeValue::Scalar(_) => {}
        }
        labels.retain(|(key, _)| key.starts_with("traefik."));
        if labels.is_empty() {
            self.ignored("labels", entry.line, Reason::NoEffect);
            return;
        }
        let mut domains = BTreeSet::new();
        for (_, node) in &labels {
            // Labels are left out, so a variable they miss blocks nothing.
            let Some(NodeValue::Scalar(scalar)) = node.map(|node| &node.value) else {
                continue;
            };
            let context = &mut *self.context;
            let text = interpolate(&scalar.text, &context.variables, &mut context.budget);
            if let Ok(text) = text
                && !text.is_sensitive()
            {
                domains.extend(traefik_hosts(text.as_str()));
            }
        }
        self.service.suggested_domains = domains.into_iter().collect();
        let listed = if self.service.suggested_domains.is_empty() {
            "-".to_owned()
        } else {
            self.service.suggested_domains.join(", ")
        };
        let finding = self
            .finding(Level::Warning, Code::TraefikLabels, entry.line)
            .with("domains", listed);
        self.context.find(finding);
    }

    fn read_networks(&mut self, node: &Node) {
        let place = self.place("networks");
        let Some(entries) = node.as_map() else {
            let names = self.context.strings(place, node);
            self.networks
                .extend(names.into_iter().map(|(name, _)| name));
            return;
        };
        for entry in entries {
            self.networks.insert(entry.key.clone());
            let handled = self.context.sift(SERVICE_NETWORK_KEYS, place, &entry.value);
            for aliases in handled {
                for (alias, line) in self.context.strings(place, &aliases.value) {
                    self.lose_name(alias, "networks.aliases", line);
                }
            }
        }
    }

    fn read_ports(&mut self, node: &Node) {
        let place = self.place("ports");
        let NodeValue::List(items) = &node.value else {
            if !node.is_null() {
                self.context.shape(place, node.line);
            }
            return;
        };
        let mut listed = Vec::new();
        for item in items {
            let read = if item.as_map().is_some() {
                self.long_port(item)
            } else {
                match self.context.open_text(place, item) {
                    Some(text) => short_port(&text),
                    None => continue,
                }
            };
            let Some((ports, tcp)) = read else {
                let finding = self.finding(Level::Blocker, Code::PortInvalid, item.line);
                self.context.find(finding);
                continue;
            };
            for port in ports {
                listed.push(format!("{port}/{}", if tcp { "tcp" } else { "udp" }));
                if tcp && !self.published.contains(&port) {
                    self.published.push(port);
                }
            }
        }
        if !listed.is_empty() {
            let finding = self
                .finding(Level::Warning, Code::PortsNotPublished, node.line)
                .with("ports", listed.join(", "));
            self.context.find(finding);
        }
    }

    fn long_port(&mut self, item: &Node) -> Option<(Vec<u16>, bool)> {
        let place = self.place("ports");
        let mut target = None;
        let mut tcp = true;
        for entry in item.as_map().unwrap_or_default() {
            match entry.key.as_str() {
                "target" => target = self.context.open_text(place, &entry.value),
                "protocol" => {
                    if let Some(protocol) = self.context.open_text(place, &entry.value) {
                        tcp = is_tcp(&protocol)?;
                    }
                }
                "app_protocol" | "host_ip" | "mode" | "name" | "published" => {}
                key if key.starts_with("x-") => {}
                key => self.unknown(format!("ports.{key}"), entry.line),
            }
        }
        let port = target?.parse().ok().filter(|port| *port > 0)?;
        Some((vec![port], tcp))
    }

    fn read_expose(&mut self, node: &Node) {
        for (text, line) in self.context.strings(self.place("expose"), node) {
            match short_port(&text).filter(|_| !text.contains(':')) {
                Some((ports, true)) => self.service.ports.extend(ports),
                Some(_) => {}
                None => {
                    let finding = self.finding(Level::Blocker, Code::PortInvalid, line);
                    self.context.find(finding);
                }
            }
        }
    }

    fn read_stop_grace(&mut self, node: &Node) {
        let place = self.place("stop_grace_period");
        let Some(text) = self.context.open_text(place, node) else {
            return;
        };
        match duration_secs(&text) {
            Some(secs) if secs <= Service::MAX_STOP_GRACE.as_secs() => {
                self.service.stop_grace_secs = Some(secs);
            }
            Some(_) => {
                let finding = self
                    .finding(Level::Blocker, Code::GraceTooLong, node.line)
                    .with("max", Service::MAX_STOP_GRACE.as_secs().to_string());
                self.context.find(finding);
            }
            None => self.context.shape(place, node.line),
        }
    }

    fn read_domains(&mut self) {
        // Those of `ports` first: `expose` often lists internal ones.
        let mut ports = std::mem::take(&mut self.published);
        let candidates = if ports.is_empty() {
            self.service.ports.clone()
        } else {
            ports.clone()
        };
        for port in std::mem::take(&mut self.service.ports) {
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
        self.service.ports = ports;
        self.service.port = self.choices.port.or(match candidates[..] {
            [port] => Some(port),
            _ => None,
        });
        let line = self.entry.line;
        if self.choices.port == Some(0) {
            self.service.port = None;
            let finding = self.finding(Level::Blocker, Code::PortInvalid, line);
            self.context.find(finding);
        }
        for domain in &self.choices.domains {
            if let Ok(domain) = domain.trim().parse::<RouteMatch>() {
                self.service.domains.insert(domain);
            } else {
                let finding = self
                    .finding(Level::Blocker, Code::DomainInvalid, line)
                    .with("domain", domain.as_str());
                self.context.find(finding);
            }
        }
        if !self.service.domains.is_empty()
            && self.service.port.is_none()
            && self.choices.port.is_none()
        {
            let finding = self.finding(Level::Blocker, Code::PortNeeded, line);
            self.context.find(finding);
        }
    }

    fn read_probe(&mut self) {
        let internal = self.service.domains.is_empty();
        self.service.probe_port = match self.choices.probe_port {
            Some(0) => None,
            Some(port) => Some(port),
            None if internal => self.service.port.or_else(|| {
                let image = self.service.image.as_ref();
                image
                    .filter(|_| runs_server(self.service.command.as_deref()))
                    .and_then(known_port)
            }),
            None => None,
        };
        if let Some(line) = self.health_line {
            let finding = self.finding(Level::Warning, Code::HealthcheckReplaced, line);
            self.context.find(finding);
        }
    }

    fn check_restart(&mut self) {
        if !matches!(self.restart.as_deref(), Some("always" | "unless-stopped")) {
            let finding = self.finding(Level::Warning, Code::RestartChanged, self.entry.line);
            self.context.find(finding);
        }
    }

    fn read_variables(&mut self, handled: &[&Entry]) {
        let mut variables: BTreeMap<String, Text> = BTreeMap::new();
        for entry in handled.iter().filter(|entry| entry.key == "env_file") {
            self.read_env_files(&entry.value, &mut variables);
        }
        for entry in handled.iter().filter(|entry| entry.key == "environment") {
            self.read_environment(&entry.value, &mut variables);
        }
        for (key, text) in variables {
            let detected = if looks_like_secret(&key, text.as_str()) {
                Some(SecretReason::Looks)
            } else if text.is_sensitive() {
                Some(SecretReason::Built)
            } else {
                None
            };
            let secret = self
                .choices
                .secrets
                .get(&key)
                .copied()
                .unwrap_or(detected.is_some());
            if secret && detected.is_none() {
                self.context.marked.extend(text.sources().iter().cloned());
            }
            if detected.is_some() && !secret {
                let finding = self
                    .finding(Level::Warning, Code::VariableMarkedPlain, self.entry.line)
                    .with("variable", key.as_str());
                self.context.find(finding);
            }
            let variable = PlannedVariable {
                value: Zeroizing::new(text.as_str().to_owned()),
                secret,
                detected,
            };
            self.service.variables.insert(key, variable);
        }
    }

    fn read_env_files(&mut self, node: &Node, variables: &mut BTreeMap<String, Text>) {
        match &node.value {
            NodeValue::List(items) => {
                for item in items {
                    self.read_env_file(item, variables);
                }
            }
            _ if node.is_null() => {}
            _ => self.read_env_file(node, variables),
        }
    }

    fn read_env_file(&mut self, node: &Node, variables: &mut BTreeMap<String, Text>) {
        let place = self.place("env_file");
        let (mut path, mut required, mut format) = (None, true, EnvFormat::Compose);
        if let Some(entries) = node.as_map() {
            for entry in entries {
                match entry.key.as_str() {
                    "path" => path = self.context.open_text(place, &entry.value),
                    "required" => {
                        required =
                            entry.value.is_null() || self.context.flag(place, Some(&entry.value));
                    }
                    "format" => {
                        if self.context.open_text(place, &entry.value).as_deref() == Some("raw") {
                            format = EnvFormat::Raw;
                        } else {
                            self.context.shape(place, entry.line);
                        }
                    }
                    key => self.unknown(format!("env_file.{key}"), entry.line),
                }
            }
            if path.is_none() {
                self.context.shape(place, node.line);
            }
        } else {
            path = self.context.open_text(place, node);
        }
        let Some(path) = path else { return };
        let known = normalized(&path).to_owned();
        let text = self.context.env_files.get(&known).copied();
        let listed = EnvFileUse {
            path: path.clone(),
            required,
            supplied: text.is_some(),
        };
        let files = &mut self.context.plan.env_files;
        match files
            .iter_mut()
            .find(|file| normalized(&file.path) == known)
        {
            Some(file) => file.required |= required,
            None => files.push(listed),
        }
        let Some(text) = text else {
            let (level, code) = if required {
                (Level::Blocker, Code::EnvFileMissing)
            } else {
                (Level::Note, Code::EnvFileSkipped)
            };
            let finding = self.finding(level, code, node.line).with("path", path);
            self.context.find(finding);
            return;
        };
        self.context.used_env_files.insert(known);
        let parsed = parse_env_file(
            text,
            format,
            &self.context.variables,
            &mut self.context.budget,
        );
        match parsed {
            Err(error) => {
                let service = &self.entry.key;
                self.context
                    .env_file_error(service, &path, error.line, error.problem);
            }
            Ok(lines) => {
                for line in lines {
                    self.set_variable(line.name, line.value, node.line, variables);
                }
            }
        }
    }

    fn read_environment(&mut self, node: &Node, variables: &mut BTreeMap<String, Text>) {
        let place = self.place("environment");
        match &node.value {
            _ if node.is_null() => {}
            NodeValue::Map(entries) => {
                for entry in entries {
                    if entry.value.is_null() {
                        self.set_variable(entry.key.clone(), None, entry.line, variables);
                    } else if is_ambiguous(&entry.value) {
                        let finding = self
                            .finding(Level::Blocker, Code::VariableAmbiguous, entry.line)
                            .with("variable", entry.key.as_str());
                        self.context.find(finding);
                    } else if let Some(text) = self.context.text(place, &entry.value) {
                        self.set_variable(entry.key.clone(), Some(text), entry.line, variables);
                    }
                }
            }
            NodeValue::List(items) => {
                for item in items {
                    let NodeValue::Scalar(scalar) = &item.value else {
                        self.context.shape(place, item.line);
                        continue;
                    };
                    let Some((name, value)) = scalar.text.split_once('=') else {
                        self.set_variable(scalar.text.to_string(), None, item.line, variables);
                        continue;
                    };
                    let value = Node::scalar(value, true, item.line);
                    if let Some(text) = self.context.text(place, &value) {
                        self.set_variable(name.to_owned(), Some(text), item.line, variables);
                    }
                }
            }
            NodeValue::Scalar(_) => self.context.shape(place, node.line),
        }
    }

    /// Sets a variable; without a value it takes the one of `.env`.
    fn set_variable(
        &mut self,
        name: String,
        value: Option<Text>,
        line: usize,
        variables: &mut BTreeMap<String, Text>,
    ) {
        if EnvKey::new(name.as_str()).is_err() {
            // A line without its `=` could be a value: do not repeat it.
            let shown = if value.is_some() && !name.contains(char::is_whitespace) {
                name
            } else {
                "…".to_owned()
            };
            let finding = self
                .finding(Level::Blocker, Code::VariableName, line)
                .with("variable", shown);
            self.context.find(finding);
            return;
        }
        let value = value.or_else(|| self.context.variables.get(&name).cloned());
        if let Some(value) = value {
            variables.insert(name, value);
        } else {
            let finding = self
                .finding(Level::Note, Code::VariableDropped, line)
                .with("variable", name);
            self.context.find(finding);
        }
    }
}

/// The usual port of a database or cache image.
fn known_port(image: &ImageRef) -> Option<u16> {
    match DatabaseEngine::of_image(image) {
        Some(DatabaseEngine::Postgres) => return Some(5432),
        Some(DatabaseEngine::Mysql | DatabaseEngine::Mariadb) => return Some(3306),
        Some(DatabaseEngine::Mongodb) => return Some(27017),
        None => {}
    }
    matches!(
        image.repository().rsplit('/').next(),
        Some("redis" | "valkey")
    )
    .then_some(6379)
}

/// Whether a database image still runs its server with this command. The same
/// image often runs a client, such as a scheduled dump, which listens on nothing.
fn runs_server(command: Option<&[String]>) -> bool {
    const SERVERS: [&str; 7] = [
        "postgres",
        "mysqld",
        "mysqld_safe",
        "mariadbd",
        "mongod",
        "redis-server",
        "valkey-server",
    ];
    let Some(command) = command else {
        return true;
    };
    command.first().is_some_and(|arg| arg.starts_with('-'))
        || command
            .iter()
            .flat_map(|arg| arg.split_whitespace())
            .filter_map(|word| word.rsplit('/').next())
            .any(|program| SERVERS.contains(&program))
}

/// Whether an argument seems to be a credential: `--password=x`, `--token x` or
/// a value that looks like one by itself.
fn holds_credential(argv: &[String]) -> bool {
    // `$NAME` is expanded by a shell in the container: not a value.
    let is_value = |text: &str| !text.is_empty() && !text.contains('$');
    argv.iter().enumerate().any(|(at, arg)| {
        if !is_value(arg) {
            return false;
        }
        let option = arg.trim_start_matches('-');
        if let Some((name, value)) = option.split_once('=')
            && !name.contains(char::is_whitespace)
        {
            return is_value(value) && looks_like_secret(name, value);
        }
        let previous = at.checked_sub(1).and_then(|at| argv.get(at));
        let named = previous.is_some_and(|previous| {
            let name = previous.trim_start_matches('-');
            let name = if name == "requirepass" { "pass" } else { name };
            previous.starts_with('-') && !arg.starts_with('-') && looks_like_secret(name, arg)
        });
        named || looks_like_secret("", arg)
    })
}

/// The hosts of ``Host(`a`, `b`)`` in a Traefik rule.
fn traefik_hosts(rule: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for part in rule.split("Host(").skip(1) {
        let inside = part.split(')').next().unwrap_or_default();
        hosts.extend(
            inside
                .split(',')
                .map(|host| host.trim().trim_matches(['`', '"', '\'']))
                .filter(|host| Hostname::new(host).is_ok())
                .map(str::to_owned),
        );
    }
    hosts
}
