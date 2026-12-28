//! From the tree of a file to a [`ComposePlan`].

use std::collections::{BTreeMap, BTreeSet};

use super::env_file::{EnvFileProblem, EnvFormat, parse_env_file};
use super::finding::{Code, Finding, Level, Reason};
use super::keys::{Decision, NETWORK_KEYS, TOP_LEVEL_KEYS, decision};
use super::node::{Entry, Node, NodeValue};
use super::plan::{Choices, ComposePlan, PlannedService, ServiceChoices};
use super::scalar::{is_rewritten, uses_host};
use super::service::{Declared, Dependency, LostName, ServiceReader};
use super::text::{Budget, Text, TextError, Variables, interpolate};
use crate::migration::slugify;
use crate::{ProjectName, ServiceName};

/// The most services a file may have.
pub const MAX_SERVICES: usize = 50;
/// The most findings a plan keeps.
pub const MAX_FINDINGS: usize = 200;
/// Beyond this many, findings are only counted.
const FINDINGS_KEPT_WHILE_PLANNING: usize = 1_000;
/// The most text variables may turn into, in bytes, for a whole file.
pub const MAX_TEXT: usize = 512 * 1024;
/// How the plan calls the user's `.env`.
pub const DOTENV: &str = ".env";

/// A file with everything it refers to.
#[derive(Debug)]
pub struct Import<'a> {
    /// The project to create.
    pub project: &'a ProjectName,
    /// The file.
    pub file: &'a Node,
    /// The variables it can use, as the text of an env file.
    pub dotenv: &'a str,
    /// The env files its services name, by path.
    pub env_files: &'a BTreeMap<String, zeroize::Zeroizing<String>>,
    /// What the user decided.
    pub choices: &'a Choices,
}

/// Plans an import. It never fails: what stops it is a [`Level::Blocker`].
#[must_use]
pub fn plan(import: &Import<'_>) -> ComposePlan {
    let (plan, marked) = plan_with(import, &BTreeSet::new());
    if marked.is_empty() {
        return plan;
    }
    // The user called something a secret: what it was built from is one too,
    // wherever else the file uses it.
    plan_with(import, &marked).0
}

/// Plans with the variables of `.env` named in `sensitive` as credentials.
/// Returns the plan and the variables the secrets the user chose are built from.
fn plan_with(import: &Import<'_>, sensitive: &BTreeSet<String>) -> (ComposePlan, BTreeSet<String>) {
    let mut context = Context {
        project: import.project,
        env_files: import
            .env_files
            .iter()
            .map(|(path, text)| (normalized(path).to_owned(), text.as_str()))
            .collect(),
        choices: import.choices,
        empty_volumes: normalize_all(&import.choices.empty_volumes),
        variables: Variables::new(),
        budget: Budget::new(MAX_TEXT),
        used_env_files: BTreeSet::new(),
        marked: BTreeSet::new(),
        plan: ComposePlan::default(),
    };
    context.read_dotenv(import.dotenv);
    for name in sensitive {
        context.variables.mark_sensitive(name);
    }
    context.read_file(import.file);
    let marked = std::mem::take(&mut context.marked);
    (context.finish(), marked)
}

/// `./web.env/` and `web.env` are the same path.
pub(super) fn normalized(path: &str) -> &str {
    let path = path.trim();
    let mut path = path.strip_prefix("./").unwrap_or(path);
    while let Some(shorter) = path.strip_suffix('/').filter(|p| !p.is_empty()) {
        path = shorter;
    }
    path
}

fn normalize_all(paths: &BTreeSet<String>) -> BTreeSet<String> {
    paths.iter().map(|p| normalized(p).to_owned()).collect()
}

/// What the parts of the planner share.
pub(super) struct Context<'a> {
    pub project: &'a ProjectName,
    pub env_files: BTreeMap<String, &'a str>,
    pub choices: &'a Choices,
    pub empty_volumes: BTreeSet<String>,
    pub variables: Variables,
    pub budget: Budget,
    pub used_env_files: BTreeSet<String>,
    /// The variables that went into those the user called secrets.
    pub marked: BTreeSet<String>,
    pub plan: ComposePlan,
}

/// Where a value is, for its findings.
#[derive(Clone, Copy)]
pub(super) struct Place<'p> {
    pub service: &'p str,
    pub key: &'p str,
}

impl Context<'_> {
    pub fn find(&mut self, finding: Finding) {
        let findings = &mut self.plan.findings;
        // One blocker is always kept: it is what stops the import.
        if findings.len() >= FINDINGS_KEPT_WHILE_PLANNING
            && (finding.level != Level::Blocker
                || findings.iter().any(|f| f.level == Level::Blocker))
        {
            self.plan.hidden_findings += 1;
        } else if !findings.contains(&finding) {
            // The same key read twice says the same twice.
            findings.push(finding);
        }
    }

    /// Reports a value of the wrong form.
    pub fn shape(&mut self, place: Place<'_>, line: usize) {
        self.find(
            Finding::new(Level::Blocker, Code::InvalidShape)
                .of(place.service)
                .at(line)
                .with("key", place.key),
        );
    }

    /// The finding of a text that could not be interpolated.
    pub fn text_error(&mut self, service: &str, line: Option<usize>, error: TextError) {
        let finding = |code| Finding::new(Level::Blocker, code);
        let finding = match error {
            TextError::Malformed => finding(Code::ExpressionMalformed),
            TextError::TooDeep => finding(Code::ExpressionTooDeep),
            TextError::TooLong => finding(Code::TextTooLong),
            TextError::Unset(name) => finding(Code::VariableUnset).with("variable", name),
            TextError::Required { name, message } => finding(Code::VariableRequired)
                .with("variable", name)
                .with("message", message),
        };
        let mut finding = finding.of(service);
        finding.line = line;
        self.find(finding);
    }

    /// The text of a scalar, interpolated. `None` with a finding if it is not
    /// one, or with nothing to say if it is null.
    pub fn text(&mut self, place: Place<'_>, node: &Node) -> Option<Text> {
        let NodeValue::Scalar(scalar) = &node.value else {
            self.shape(place, node.line);
            return None;
        };
        if scalar.is_null() {
            return None;
        }
        if scalar.text.contains('\0') {
            self.shape(place, node.line);
            return None;
        }
        match interpolate(&scalar.text, &self.variables, &mut self.budget) {
            Ok(text) => Some(text),
            Err(error) => {
                self.text_error(place.service, Some(node.line), error);
                None
            }
        }
    }

    /// The text of a scalar for a part of the service every user can read: a
    /// credential in it is a blocker.
    pub fn open_text(&mut self, place: Place<'_>, node: &Node) -> Option<String> {
        let text = self.text(place, node)?;
        if text.is_sensitive() {
            self.find(
                Finding::new(Level::Blocker, Code::SecretOutsideVariable)
                    .of(place.service)
                    .at(node.line)
                    .with("key", place.key),
            );
            return None;
        }
        Some(text.as_str().to_owned())
    }

    /// `true` or `false`; anything else is a finding. `None` is false.
    pub fn flag(&mut self, place: Place<'_>, node: Option<&Node>) -> bool {
        let Some(node) = node.filter(|node| !node.is_null()) else {
            return false;
        };
        match self.open_text(place, node).as_deref() {
            Some("true") => true,
            Some("false") | None => false,
            Some(_) => {
                self.shape(place, node.line);
                false
            }
        }
    }

    /// The strings of a list, or a single one.
    pub fn strings(&mut self, place: Place<'_>, node: &Node) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        match &node.value {
            NodeValue::List(items) => {
                for item in items {
                    if let Some(text) = self.open_text(place, item) {
                        out.push((text, item.line));
                    } else if item.is_null() {
                        self.shape(place, item.line);
                    }
                }
            }
            NodeValue::Scalar(_) => {
                out.extend(self.open_text(place, node).map(|text| (text, node.line)));
            }
            NodeValue::Map(_) => self.shape(place, node.line),
        }
        out
    }

    /// Applies a table of keys to a mapping and returns the entries to
    /// translate. `prefix` goes before the key in the findings.
    pub fn sift<'n>(
        &mut self,
        table: &[(&str, Decision)],
        place: Place<'_>,
        node: &'n Node,
    ) -> Vec<&'n Entry> {
        let Some(entries) = node.as_map() else {
            if !node.is_null() {
                self.shape(place, node.line);
            }
            return Vec::new();
        };
        let mut handled = Vec::new();
        for entry in entries {
            let key = if place.key.is_empty() {
                entry.key.clone()
            } else {
                format!("{}.{}", place.key, entry.key)
            };
            match decision(table, &entry.key) {
                Some(Decision::Handled) => handled.push(entry),
                Some(Decision::Refused(reason)) => {
                    self.keyed(Level::Blocker, place.service, key, entry.line, reason);
                }
                Some(Decision::Ignored(reason)) => {
                    self.keyed(Level::Warning, place.service, key, entry.line, reason);
                }
                None if entry.key.starts_with("x-") => {}
                None => self.find(
                    Finding::new(Level::Blocker, Code::UnknownKey)
                        .of(place.service)
                        .at(entry.line)
                        .with("key", key),
                ),
            }
        }
        handled
    }

    /// A refused ([`Level::Blocker`]) or ignored key.
    pub fn keyed(
        &mut self,
        level: Level,
        service: &str,
        key: impl Into<String>,
        line: usize,
        reason: Reason,
    ) {
        let code = if level == Level::Blocker {
            Code::RefusedKey
        } else {
            Code::IgnoredKey
        };
        self.find(
            Finding::new(level, code)
                .of(service)
                .at(line)
                .with("key", key)
                .with("reason", reason.as_str()),
        );
    }

    fn read_dotenv(&mut self, text: &str) {
        let mut outer = Variables::new();
        outer.insert("COMPOSE_PROJECT_NAME", Text::literal(self.project.as_str()));
        match parse_env_file(text, EnvFormat::Compose, &outer, &mut self.budget) {
            Ok(lines) => {
                for line in lines {
                    if let Some(value) = line.value
                        && outer.get(&line.name).is_none()
                    {
                        self.variables.insert(line.name, value);
                    }
                }
            }
            Err(error) => self.env_file_error("", DOTENV, error.line, error.problem),
        }
        self.variables
            .insert("COMPOSE_PROJECT_NAME", Text::literal(self.project.as_str()));
    }

    pub fn env_file_error(
        &mut self,
        service: &str,
        path: &str,
        line: usize,
        problem: EnvFileProblem,
    ) {
        self.find(
            Finding::new(Level::Blocker, Code::EnvFileInvalid)
                .of(service)
                .with("path", path)
                .with("at", line.to_string()),
        );
        if let EnvFileProblem::Text(error) = problem {
            // Its line is one of the env file, not of the Compose file.
            self.text_error(service, None, error);
        }
    }

    fn read_file(&mut self, file: &Node) {
        let place = Place {
            service: "",
            key: "",
        };
        if file.as_map().is_none() {
            self.find(Finding::new(Level::Blocker, Code::NoServices));
            return;
        }
        for entry in self.sift(TOP_LEVEL_KEYS, place, file) {
            match entry.key.as_str() {
                "name" => {
                    let name = self.open_text(
                        Place {
                            key: "name",
                            ..place
                        },
                        &entry.value,
                    );
                    self.plan.suggested_name = name.as_deref().and_then(slugify);
                }
                "version" => {
                    self.find(Finding::new(Level::Note, Code::VersionObsolete).at(entry.line));
                }
                _ => {}
            }
        }
        let services = match file.get("services") {
            Some(node) if node.as_map().is_some() => node.as_map().unwrap_or_default(),
            Some(node) if !node.is_null() => {
                self.shape(
                    Place {
                        key: "services",
                        ..place
                    },
                    node.line,
                );
                return;
            }
            _ => &[],
        };
        let services: Vec<&Entry> = services
            .iter()
            .filter(|entry| !entry.key.starts_with("x-") && self.is_chosen(entry))
            .collect();
        if services.is_empty() {
            self.find(Finding::new(Level::Blocker, Code::NoServices));
        }
        if services.len() > MAX_SERVICES {
            self.find(
                Finding::new(Level::Blocker, Code::TooManyServices)
                    .with("max", MAX_SERVICES.to_string()),
            );
            return;
        }
        self.read_services(file, &services);
    }

    /// Whether a service has no profile or one of the chosen ones.
    fn is_chosen(&mut self, entry: &Entry) -> bool {
        let Some(node) = entry.value.get("profiles") else {
            return true;
        };
        let place = Place {
            service: &entry.key,
            key: "profiles",
        };
        let profiles: Vec<String> = self
            .strings(place, node)
            .into_iter()
            .map(|(profile, _)| profile)
            .collect();
        self.plan.profiles.extend(profiles.iter().cloned());
        let chosen = profiles.is_empty()
            || profiles
                .iter()
                .any(|profile| self.choices.profiles.contains(profile));
        if !chosen {
            self.find(
                Finding::new(Level::Note, Code::ServiceSkipped)
                    .of(&entry.key)
                    .at(entry.line)
                    .with("profiles", profiles.join(", ")),
            );
            self.plan.skipped.push(entry.key.clone());
        }
        chosen
    }

    fn read_services(&mut self, file: &Node, entries: &[&Entry]) {
        let declared = Declared {
            volumes: file.get("volumes"),
            services: entries.iter().map(|entry| entry.key.clone()).collect(),
        };
        let mut services = Vec::new();
        let mut dependencies = Vec::new();
        let mut lost = Vec::new();
        let mut networks: Vec<(BTreeSet<String>, usize)> = Vec::new();
        let default = ServiceChoices::default();
        for entry in entries {
            self.check_name(file, entry, &declared);
            let choices = self.choices.services.get(&entry.key).unwrap_or(&default);
            let read = ServiceReader::new(self, &declared, choices, entry).read();
            services.push(read.service);
            dependencies.push(read.dependencies);
            lost.extend(read.lost_names);
            networks.push((read.networks, entry.line));
        }
        self.check_lost_names(&services, lost);
        self.check_networks(file.get("networks"), &networks);
        self.check_domains(&services);
        self.order(&mut services, &dependencies);
        self.plan.services = services;
    }

    /// Zefir does not rename services: others would look for the old name.
    fn check_name(&mut self, file: &Node, entry: &Entry, declared: &Declared<'_>) {
        if ServiceName::new(entry.key.as_str()).is_ok() {
            return;
        }
        let base = slugify(&entry.key).unwrap_or_else(|| "app".to_owned());
        let mut suggestion = base.clone();
        let mut n = 2;
        while declared.services.contains(&suggestion) {
            suggestion = format!(
                "{}-{n}",
                base.get(..16).unwrap_or(&base).trim_end_matches('-')
            );
            n += 1;
        }
        let mut lines = BTreeSet::new();
        mentions(file, &entry.key, &mut lines);
        let lines: Vec<String> = lines.iter().take(20).map(ToString::to_string).collect();
        self.find(
            Finding::new(Level::Blocker, Code::ServiceName)
                .of(&entry.key)
                .at(entry.line)
                .with("name", entry.key.as_str())
                .with("suggestion", suggestion)
                .with("lines", lines.join(", ")),
        );
    }

    /// Names Compose resolves and Zefir does not.
    fn check_lost_names(&mut self, services: &[PlannedService], lost: Vec<LostName>) {
        for LostName {
            name,
            key,
            service,
            line,
        } in lost
        {
            if services.iter().any(|s| s.name == name) {
                continue;
            }
            let user = services.iter().find(|s| {
                s.variables
                    .iter()
                    .any(|(key, variable)| uses_host(Some(key), &variable.value, &name))
                    || s.command
                        .iter()
                        .flatten()
                        .any(|arg| uses_host(None, arg, &name) || *arg == name)
            });
            let finding = match user {
                Some(user) => Finding::new(Level::Blocker, Code::NameLostInUse)
                    .with("user", user.name.as_str()),
                None => Finding::new(Level::Warning, Code::NameLost),
            };
            self.find(
                finding
                    .of(&service)
                    .at(line)
                    .with("name", name)
                    .with("key", key)
                    .with("service", service.as_str()),
            );
        }
    }

    /// The networks in use become the one of the project.
    fn check_networks(&mut self, declared: Option<&Node>, used: &[(BTreeSet<String>, usize)]) {
        let names: BTreeSet<&String> = used.iter().flat_map(|(names, _)| names).collect();
        let mut internal = BTreeMap::new();
        for name in &names {
            let node = declared.and_then(|node| node.get(name));
            let missing = declared
                .and_then(Node::as_map)
                .is_none_or(|entries| entries.iter().all(|entry| entry.key != **name));
            let line = node.map(|node| node.line);
            if missing && name.as_str() != "default" {
                let line = used.iter().find(|(names, _)| names.contains(*name));
                let mut finding = Finding::new(Level::Blocker, Code::NetworkUndeclared)
                    .with("network", name.as_str());
                finding.line = line.map(|(_, line)| *line);
                self.find(finding);
            }
            let closed = node.is_some_and(|node| self.read_network(name, node));
            internal.insert((*name).clone(), (closed, line));
        }
        let closed = internal.values().filter(|(closed, _)| *closed).count();
        self.plan.internal_network = closed > 0 && closed == internal.len();
        if closed < internal.len() {
            for (name, (_, line)) in internal.iter().filter(|(_, (closed, _))| *closed) {
                let mut finding = Finding::new(Level::Blocker, Code::NetworkPartlyInternal)
                    .with("network", name.as_str());
                finding.line = *line;
                self.find(finding);
            }
        }
        let apart = used
            .iter()
            .enumerate()
            .any(|(at, (a, _))| used[at + 1..].iter().any(|(b, _)| a.is_disjoint(b)));
        if apart {
            self.find(Finding::new(Level::Warning, Code::NetworksMerged));
        }
    }

    /// Reads a declared network; returns whether it is internal.
    fn read_network(&mut self, name: &str, node: &Node) -> bool {
        let prefix = format!("networks.{name}");
        let place = Place {
            service: "",
            key: &prefix,
        };
        let mut internal = false;
        for entry in self.sift_declared(NETWORK_KEYS, place, node) {
            match entry.key.as_str() {
                "internal" => internal = self.flag(place, Some(&entry.value)),
                "driver" => self.default_driver(place, entry, "bridge"),
                _ => {}
            }
        }
        internal
    }

    /// [`Self::sift`] for a volume or a network, where `external: false` says
    /// nothing.
    pub fn sift_declared<'n>(
        &mut self,
        table: &[(&str, Decision)],
        place: Place<'_>,
        node: &'n Node,
    ) -> Vec<&'n Entry> {
        let Some(entries) = node.as_map() else {
            return self.sift(table, place, node);
        };
        let entries = entries
            .iter()
            .filter(|entry| {
                !(entry.key == "external"
                    && matches!(&entry.value.value,
                        NodeValue::Scalar(s) if !s.quoted && s.text.as_str() == "false"))
            })
            .collect::<Vec<_>>();
        let mut handled = Vec::new();
        for entry in entries {
            let single = Node {
                value: NodeValue::Map(vec![entry.clone()]),
                line: entry.line,
            };
            if !self.sift(table, place, &single).is_empty() {
                handled.push(entry);
            }
        }
        handled
    }

    /// Refuses a driver that is not the default one.
    pub fn default_driver(&mut self, place: Place<'_>, entry: &Entry, default: &str) {
        if let Some(driver) = self.open_text(place, &entry.value)
            && !driver.is_empty()
            && driver != default
        {
            let key = format!("{}.driver", place.key);
            self.keyed(
                Level::Blocker,
                place.service,
                key,
                entry.line,
                Reason::Driver,
            );
        }
    }

    fn check_domains(&mut self, services: &[PlannedService]) {
        let mut seen = BTreeSet::new();
        for service in services {
            for domain in &service.domains {
                if !seen.insert(domain.clone()) {
                    self.find(
                        Finding::new(Level::Blocker, Code::DomainRepeated)
                            .of(&service.name)
                            .at(service.line)
                            .with("domain", domain.to_string()),
                    );
                }
            }
        }
        if seen.is_empty() && !services.is_empty() {
            self.find(Finding::new(Level::Warning, Code::NoDomain));
        }
    }

    /// Sets the dependencies of the services and the levels to deploy them in.
    fn order(&mut self, services: &mut [PlannedService], dependencies: &[Vec<Dependency>]) {
        let names: Vec<String> = services.iter().map(|s| s.name.clone()).collect();
        for (service, dependencies) in services.iter_mut().zip(dependencies) {
            for dependency in dependencies {
                if names.contains(&dependency.on) {
                    service.depends_on.insert(dependency.on.clone());
                } else {
                    self.missing_dependency(&service.name, dependency);
                }
            }
        }
        let healthy = dependencies.iter().zip(&names).flat_map(|(list, name)| {
            list.iter()
                .filter(|d| d.healthy)
                .map(move |d| (name.clone(), d.on.clone(), d.line))
        });
        for (name, on, line) in healthy.collect::<Vec<_>>() {
            let unknown = services
                .iter()
                .any(|s| s.name == on && s.probe_port.is_none() && s.domains.is_empty());
            if unknown {
                self.find(
                    Finding::new(Level::Warning, Code::NoProbe)
                        .of(&name)
                        .at(line)
                        .with("service", on),
                );
            }
        }
        if let Some(cycle) = self.level(services) {
            self.find(
                Finding::new(Level::Blocker, Code::DependsCycle).with("services", cycle.join(", ")),
            );
            return;
        }
        for (at, from) in names.iter().enumerate() {
            for on in &names {
                let service = &services[at];
                if from == on || service.depends_on.contains(on) {
                    continue;
                }
                let used = service
                    .variables
                    .iter()
                    .any(|(key, variable)| uses_host(Some(key), &variable.value, on))
                    || service
                        .command
                        .iter()
                        .flatten()
                        .any(|arg| uses_host(None, arg, on));
                if !used || depends(services, on, from) {
                    continue;
                }
                let line = service.line;
                services[at].depends_on.insert(on.clone());
                services[at].inferred.insert(on.clone());
                self.find(
                    Finding::new(Level::Note, Code::OrderInferred)
                        .of(from)
                        .at(line)
                        .with("service", on.as_str()),
                );
            }
        }
        self.level(services);
    }

    fn missing_dependency(&mut self, service: &str, dependency: &Dependency) {
        if !dependency.required {
            return;
        }
        let code = if self.plan.skipped.contains(&dependency.on) {
            Code::DependsSkipped
        } else {
            Code::DependsUnknown
        };
        self.find(
            Finding::new(Level::Blocker, code)
                .of(service)
                .at(dependency.line)
                .with("service", dependency.on.as_str()),
        );
    }

    /// Sets the levels; returns the services left over if there is a cycle.
    fn level(&mut self, services: &[PlannedService]) -> Option<Vec<String>> {
        self.plan.levels.clear();
        let mut done: BTreeSet<&str> = BTreeSet::new();
        while done.len() < services.len() {
            let level: Vec<&PlannedService> = services
                .iter()
                .filter(|s| !done.contains(s.name.as_str()))
                .filter(|s| s.depends_on.iter().all(|on| done.contains(on.as_str())))
                .collect();
            if level.is_empty() {
                self.plan.levels.clear();
                let left = services.iter().filter(|s| !done.contains(s.name.as_str()));
                return Some(left.map(|s| s.name.clone()).collect());
            }
            done.extend(level.iter().map(|s| s.name.as_str()));
            self.plan
                .levels
                .push(level.iter().map(|s| s.name.clone()).collect());
        }
        None
    }

    fn finish(mut self) -> ComposePlan {
        self.check_choices();
        self.plan.findings.sort_by_key(|finding| finding.level);
        self.plan.hidden_findings += self.plan.findings.len().saturating_sub(MAX_FINDINGS);
        self.plan.findings.truncate(MAX_FINDINGS);
        self.plan
    }

    /// A choice that matches nothing is a mistake, or belongs to an older text.
    fn check_choices(&mut self) {
        let mut unknown: Vec<String> = Vec::new();
        let choices = self.choices;
        for profile in &choices.profiles {
            if !self.plan.profiles.contains(profile) {
                unknown.push(profile.clone());
            }
        }
        for (name, choice) in &choices.services {
            match self.plan.services.iter().find(|s| s.name == *name) {
                None => unknown.push(name.clone()),
                Some(service) => unknown.extend(
                    choice
                        .secrets
                        .keys()
                        .filter(|key| !service.variables.contains_key(*key))
                        .map(|key| format!("{name}/{key}")),
                ),
            }
        }
        for path in &choices.empty_volumes {
            let path_known = self
                .plan
                .relative_paths
                .keys()
                .any(|known| normalized(known) == normalized(path));
            if !path_known {
                unknown.push(path.clone());
            }
        }
        for path in &choices.host_paths {
            if !self.plan.host_paths.contains_key(path) {
                unknown.push(path.clone());
            }
        }
        for path in self.env_files.keys() {
            if !self.used_env_files.contains(path) {
                unknown.push(path.clone());
            }
        }
        for name in unknown {
            self.find(Finding::new(Level::Blocker, Code::ChoiceUnknown).with("name", name));
        }
    }
}

/// Whether `from` depends on `on`, directly or through others.
fn depends(services: &[PlannedService], from: &str, on: &str) -> bool {
    let mut pending = vec![from];
    let mut seen = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if name == on {
            return true;
        }
        if seen.insert(name)
            && let Some(service) = services.iter().find(|s| s.name == name)
        {
            pending.extend(service.depends_on.iter().map(String::as_str));
        }
    }
    false
}

/// The lines of the keys and values that contain `name` as a word.
fn mentions(node: &Node, name: &str, lines: &mut BTreeSet<usize>) {
    let is_word = |text: &str| {
        let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        text.match_indices(name).any(|(at, _)| {
            !text[..at].ends_with(in_name) && !text[at + name.len()..].starts_with(in_name)
        })
    };
    match &node.value {
        NodeValue::Scalar(scalar) => {
            if is_word(&scalar.text) {
                lines.insert(node.line);
            }
        }
        NodeValue::List(items) => items.iter().for_each(|item| mentions(item, name, lines)),
        NodeValue::Map(entries) => {
            for entry in entries {
                if entry.key == name {
                    lines.insert(entry.line);
                }
                mentions(&entry.value, name, lines);
            }
        }
    }
}

/// Whether an unquoted value would reach the container changed.
pub(super) fn is_ambiguous(node: &Node) -> bool {
    matches!(&node.value, NodeValue::Scalar(s) if !s.quoted && is_rewritten(&s.text))
}
