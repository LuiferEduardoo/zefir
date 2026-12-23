//! The terminal interface's state machine, pure: [`Wizard::update`] takes a
//! [`Msg`] (a key, or a result of background work) and returns the
//! [`Effect`] the terminal loop must start. Nothing here touches the host.

use std::collections::BTreeSet;
use std::net::IpAddr;

use zefir_domain::Hostname;
use zefir_domain::migration::{MigrationSelection, NginxHost};

use super::exec::ProgressEvent;
use super::facts::{Check, Level, blocked, evaluate};
use super::migrate::{choose, is_named};
use super::options::{Field, InstallOptions, MigrateChoice, Mode, RawOptions};
use super::steps::{InstallPlan, edge_blocker, plan_steps};
use super::{Confirmed, Discovery, Update};

/// A key, independent of the terminal library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// Arrow up.
    Up,
    /// Arrow down.
    Down,
    /// Arrow left.
    Left,
    /// Arrow right.
    Right,
    /// Enter.
    Enter,
    /// Escape.
    Esc,
    /// Tab.
    Tab,
    /// Shift+Tab.
    BackTab,
    /// Backspace.
    Backspace,
    /// A printable character (space included).
    Char(char),
    /// Ctrl+C.
    Interrupt,
}

/// The screens, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// Welcome and mode.
    Welcome,
    /// System checks.
    Checks,
    /// Configuration form.
    Config,
    /// Migration candidates and choice.
    Migration,
    /// Summary and confirmation.
    Summary,
    /// Live progress.
    Progress,
}

impl Screen {
    /// The screen's title.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome",
            Self::Checks => "System checks",
            Self::Config => "Configuration",
            Self::Migration => "Migration",
            Self::Summary => "Summary",
            Self::Progress => "Installation",
        }
    }
}

/// What the terminal loop must do after an update.
#[derive(Debug, Clone)]
pub enum Effect {
    /// Nothing.
    None,
    /// Run the read-only discovery, then send [`Msg::Discovered`].
    Discover,
    /// Run the executor's preflight, then send [`Msg::Preflight`]; resolve
    /// the domain when one is given, then send [`Msg::Resolved`].
    Preflight(MigrationSelection, Option<Hostname>),
    /// Apply the installation, sending [`Msg::Update`]s.
    Execute(Box<Confirmed>),
    /// Leave the interface.
    Quit,
}

/// An input of the state machine.
#[derive(Debug, Clone)]
pub enum Msg {
    /// A key press.
    Key(Key),
    /// The discovery finished.
    Discovered(Box<Discovery>),
    /// The executor's preflight answered.
    Preflight(Result<(), String>),
    /// The domain resolved (the DNS preflight).
    Resolved(Result<Vec<IpAddr>, String>),
    /// The installation progressed.
    Update(Update),
}

/// The three answers of the migration screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrateMode {
    /// Every importable candidate.
    All,
    /// The candidates ticked in the list.
    Choose,
    /// None.
    Skip,
}

impl MigrateMode {
    /// Every mode, in display order.
    pub const ALL: [Self; 3] = [Self::All, Self::Choose, Self::Skip];

    /// Its label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "Migrate all",
            Self::Choose => "Choose services",
            Self::Skip => "Skip",
        }
    }
}

/// The migration screen's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationState {
    /// The answer.
    pub mode: MigrateMode,
    /// The ticked candidates (indices), for [`MigrateMode::Choose`].
    pub ticked: BTreeSet<usize>,
    /// The candidate under the cursor.
    pub cursor: usize,
}

/// The state of a step on the progress screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    /// Not started.
    Pending,
    /// Running.
    Running,
    /// Succeeded.
    Done,
    /// Failed.
    Failed,
}

/// The progress screen's state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProgressState {
    /// Every step's title and state.
    pub steps: Vec<(String, StepState)>,
    /// Output lines, oldest first.
    pub log: Vec<String>,
    /// The final message or error, once finished.
    pub outcome: Option<Result<String, String>>,
}

/// The summary screen's state.
#[derive(Debug, Clone)]
pub struct SummaryState {
    /// The options, with the migration choice.
    pub options: InstallOptions,
    /// The planned steps.
    pub plan: InstallPlan,
    /// The selection.
    pub selection: MigrationSelection,
    /// The executor's preflight answer, once known.
    pub preflight: Option<Result<(), String>>,
    /// The DNS preflight's checks, once known (empty when the domain is not
    /// checked).
    pub dns: Option<Vec<Check>>,
}

/// The whole interface state.
#[derive(Debug, Clone)]
pub struct Wizard {
    /// The current screen.
    pub screen: Screen,
    /// Values typed so far (prefilled from the flags).
    pub raw: RawOptions,
    /// The highlighted mode on the welcome screen.
    pub mode: Mode,
    /// The discovery, once finished.
    pub discovery: Option<Box<Discovery>>,
    /// The checks of the discovery for the chosen mode.
    pub checks: Vec<Check>,
    /// The focused form field.
    pub focus: usize,
    /// The form's error and the field it is about.
    pub form_error: Option<(Option<Field>, String)>,
    /// The migration screen's state.
    pub migration: MigrationState,
    /// The summary, once built.
    pub summary: Option<SummaryState>,
    /// The progress, once started.
    pub progress: ProgressState,
    /// A one-line message for the status bar.
    pub status: Option<String>,
}

/// The form fields of `mode`, in order.
#[must_use]
pub fn fields(mode: Mode) -> &'static [Field] {
    match mode {
        Mode::AllInOne => &[Field::Domain, Field::AcmeEmail, Field::DataDir],
        Mode::Agent => &[
            Field::Cp,
            Field::Token,
            Field::CaSha256,
            Field::Name,
            Field::AcmeEmail,
            Field::DataDir,
        ],
    }
}

/// The value of a form field.
#[must_use]
pub fn value(raw: &RawOptions, field: Field) -> &str {
    match field {
        Field::Domain => &raw.domain,
        Field::AcmeEmail => &raw.acme_email,
        Field::DataDir => &raw.data_dir,
        Field::Cp => &raw.cp,
        Field::Token => &raw.token,
        Field::CaSha256 => &raw.ca_sha256,
        Field::Name => &raw.name,
        Field::Tags => &raw.tags,
        Field::Migrate => &raw.migrate,
        Field::NginxPort => &raw.nginx_port,
        Field::Mode => "",
    }
}

fn value_mut(raw: &mut RawOptions, field: Field) -> Option<&mut String> {
    Some(match field {
        Field::Domain => &mut raw.domain,
        Field::AcmeEmail => &mut raw.acme_email,
        Field::DataDir => &mut raw.data_dir,
        Field::Cp => &mut raw.cp,
        Field::Token => &mut raw.token,
        Field::CaSha256 => &mut raw.ca_sha256,
        Field::Name => &mut raw.name,
        Field::Tags => &mut raw.tags,
        Field::Migrate => &mut raw.migrate,
        Field::NginxPort => &mut raw.nginx_port,
        Field::Mode => return None,
    })
}

impl Wizard {
    /// A wizard on the welcome screen, with values from the flags.
    #[must_use]
    pub fn new(raw: RawOptions) -> Self {
        let mode = raw.mode.unwrap_or(Mode::AllInOne);
        Self {
            screen: Screen::Welcome,
            raw,
            mode,
            discovery: None,
            checks: Vec::new(),
            focus: 0,
            form_error: None,
            migration: MigrationState {
                mode: MigrateMode::Skip,
                ticked: BTreeSet::new(),
                cursor: 0,
            },
            summary: None,
            progress: ProgressState::default(),
            status: None,
        }
    }

    /// Returns `true` while the installation runs (keys are ignored).
    #[must_use]
    pub fn running(&self) -> bool {
        self.screen == Screen::Progress && self.progress.outcome.is_none()
    }

    /// The command line equivalent to the confirmed installation.
    #[must_use]
    pub fn equivalent_command(&self) -> Option<String> {
        self.summary
            .as_ref()
            .filter(|_| self.screen == Screen::Progress)
            .map(|s| s.options.equivalent_command())
    }

    fn has_candidates(&self) -> bool {
        self.discovery
            .as_ref()
            .is_some_and(|d| !d.plan.candidates.is_empty())
    }

    /// Applies `msg`.
    pub fn update(&mut self, msg: Msg) -> Effect {
        match msg {
            Msg::Key(key) => self.key(key),
            Msg::Discovered(discovery) => {
                self.discovered(discovery);
                Effect::None
            }
            Msg::Preflight(result) => {
                if let Some(summary) = &mut self.summary {
                    summary.preflight = Some(result);
                }
                Effect::None
            }
            Msg::Resolved(resolved) => {
                let local = self
                    .discovery
                    .as_ref()
                    .map(|d| d.facts.addresses.clone())
                    .unwrap_or_default();
                if let Some(summary) = &mut self.summary
                    && let Some(domain) = super::dns::checked_domain(&summary.options)
                {
                    summary.dns = Some(super::dns::preflight(
                        &summary.options,
                        domain,
                        &resolved,
                        &local,
                    ));
                }
                Effect::None
            }
            Msg::Update(update) => {
                self.progressed(update);
                Effect::None
            }
        }
    }

    fn key(&mut self, key: Key) -> Effect {
        if self.running() {
            if key == Key::Interrupt {
                self.status = Some("the installation is running: wait for it to finish".into());
            }
            return Effect::None;
        }
        self.status = None;
        if key == Key::Interrupt {
            return Effect::Quit;
        }
        match self.screen {
            Screen::Welcome => self.welcome_key(key),
            Screen::Checks => self.checks_key(key),
            Screen::Config => self.config_key(key),
            Screen::Migration => self.migration_key(key),
            Screen::Summary => self.summary_key(key),
            Screen::Progress => match key {
                Key::Enter | Key::Esc | Key::Char('q') => Effect::Quit,
                _ => Effect::None,
            },
        }
    }

    fn welcome_key(&mut self, key: Key) -> Effect {
        match key {
            Key::Up | Key::Down | Key::Tab | Key::BackTab => {
                self.mode = match self.mode {
                    Mode::AllInOne => Mode::Agent,
                    Mode::Agent => Mode::AllInOne,
                };
                Effect::None
            }
            Key::Enter => {
                self.raw.mode = Some(self.mode);
                self.screen = Screen::Checks;
                self.discovery = None;
                self.checks.clear();
                self.focus = 0;
                Effect::Discover
            }
            Key::Esc | Key::Char('q') => Effect::Quit,
            _ => Effect::None,
        }
    }

    fn checks_key(&mut self, key: Key) -> Effect {
        match key {
            Key::Char('r') => {
                self.discovery = None;
                self.checks.clear();
                Effect::Discover
            }
            Key::Enter if self.discovery.is_none() => Effect::None,
            Key::Enter if blocked(&self.checks) => {
                self.status = Some("a check failed: fix it, then press r to check again".into());
                Effect::None
            }
            Key::Enter => {
                self.screen = Screen::Config;
                Effect::None
            }
            Key::Esc => {
                self.screen = Screen::Welcome;
                Effect::None
            }
            Key::Char('q') => Effect::Quit,
            _ => Effect::None,
        }
    }

    fn config_key(&mut self, key: Key) -> Effect {
        let fields = fields(self.mode);
        let field = fields[self.focus.min(fields.len() - 1)];
        match key {
            Key::Up | Key::BackTab => {
                self.focus = self.focus.checked_sub(1).unwrap_or(fields.len() - 1);
                Effect::None
            }
            Key::Down | Key::Tab => {
                self.focus = (self.focus + 1) % fields.len();
                Effect::None
            }
            Key::Char(c) => {
                if let Some(value) = value_mut(&mut self.raw, field)
                    && !c.is_control()
                {
                    value.push(c);
                }
                Effect::None
            }
            Key::Backspace => {
                if let Some(value) = value_mut(&mut self.raw, field) {
                    value.pop();
                }
                Effect::None
            }
            Key::Enter if self.focus + 1 < fields.len() => {
                self.focus += 1;
                Effect::None
            }
            Key::Enter => self.submit_config(),
            Key::Esc => {
                self.screen = Screen::Checks;
                Effect::None
            }
            _ => Effect::None,
        }
    }

    /// Validates the form; on success goes to the migration screen (when
    /// there are candidates) or straight to the summary.
    fn submit_config(&mut self) -> Effect {
        let options = match InstallOptions::from_raw(&self.raw) {
            Ok(options) => options,
            Err(error) => return self.form_failed(Some(error.field), error.message),
        };
        if let Some(discovery) = &self.discovery
            && let Err(message) = plan_steps(&options, &discovery.facts)
        {
            let field = if message.contains("token") {
                Some(Field::Token)
            } else if message.contains("ca-sha256") {
                Some(Field::CaSha256)
            } else {
                None
            };
            return self.form_failed(field, message);
        }
        self.form_error = None;
        if self.has_candidates() {
            self.screen = Screen::Migration;
            Effect::None
        } else {
            self.open_summary()
        }
    }

    fn form_failed(&mut self, field: Option<Field>, message: String) -> Effect {
        if let Some(index) = field.and_then(|f| fields(self.mode).iter().position(|x| *x == f)) {
            self.focus = index;
        }
        self.form_error = Some((field, message));
        Effect::None
    }

    fn migration_key(&mut self, key: Key) -> Effect {
        let count = self
            .discovery
            .as_ref()
            .map_or(0, |d| d.plan.candidates.len());
        let modes = MigrateMode::ALL;
        let at = modes
            .iter()
            .position(|m| *m == self.migration.mode)
            .unwrap_or(0);
        match key {
            Key::Left | Key::BackTab => {
                self.migration.mode = modes[(at + modes.len() - 1) % modes.len()];
            }
            Key::Right | Key::Tab => self.migration.mode = modes[(at + 1) % modes.len()],
            Key::Up => self.migration.cursor = self.migration.cursor.saturating_sub(1),
            Key::Down if self.migration.cursor + 1 < count => self.migration.cursor += 1,
            Key::Char(' ') => self.toggle(),
            Key::Char('a') => self.migration.mode = MigrateMode::All,
            Key::Char('s') => self.migration.mode = MigrateMode::Skip,
            Key::Enter => return self.open_summary(),
            Key::Esc => self.screen = Screen::Config,
            Key::Char('q') => return Effect::Quit,
            _ => {}
        }
        Effect::None
    }

    /// Ticks or unticks the candidate under the cursor (switching to
    /// [`MigrateMode::Choose`]); unsupported candidates cannot be ticked.
    fn toggle(&mut self) {
        let Some(discovery) = &self.discovery else {
            return;
        };
        let cursor = self.migration.cursor;
        let Some(candidate) = discovery.plan.candidates.get(cursor) else {
            return;
        };
        if !candidate.is_importable() {
            self.status = Some(format!(
                "`{}` is unsupported and cannot be migrated",
                candidate.container_name
            ));
            return;
        }
        if self.migration.mode != MigrateMode::Choose {
            self.migration.ticked = self.selected().into_iter().collect();
            self.migration.mode = MigrateMode::Choose;
        }
        if !self.migration.ticked.remove(&cursor) {
            self.migration.ticked.insert(cursor);
        }
    }

    /// The selected candidate indices.
    #[must_use]
    pub fn selected(&self) -> Vec<usize> {
        let Some(discovery) = &self.discovery else {
            return Vec::new();
        };
        match self.migration.mode {
            MigrateMode::Skip => Vec::new(),
            MigrateMode::All => choose(&discovery.plan, &MigrateChoice::All).unwrap_or_default(),
            MigrateMode::Choose => self.migration.ticked.iter().copied().collect(),
        }
    }

    /// The `--migrate` equivalent of the migration screen.
    #[must_use]
    pub fn migrate_choice(&self) -> MigrateChoice {
        let names: Vec<String> = self
            .discovery
            .as_ref()
            .map(|d| {
                self.selected()
                    .into_iter()
                    .map(|i| d.plan.candidates[i].container_name.clone())
                    .collect()
            })
            .unwrap_or_default();
        match self.migration.mode {
            MigrateMode::All => MigrateChoice::All,
            _ if names.is_empty() => MigrateChoice::None,
            _ => MigrateChoice::Only(names),
        }
    }

    fn open_summary(&mut self) -> Effect {
        let Some(discovery) = &self.discovery else {
            return Effect::None;
        };
        let mut options = match InstallOptions::from_raw(&self.raw) {
            Ok(options) => options,
            Err(error) => {
                self.screen = Screen::Config;
                return self.form_failed(Some(error.field), error.message);
            }
        };
        options.migrate = self.migrate_choice();
        let plan = match plan_steps(&options, &discovery.facts) {
            Ok(plan) => plan,
            Err(message) => {
                self.screen = Screen::Config;
                return self.form_failed(None, message);
            }
        };
        let selection = match MigrationSelection::new(
            discovery.plan.clone(),
            self.selected(),
            discovery.nginx.clone(),
            options.nginx_port,
        ) {
            Ok(selection) => selection,
            Err(error) => {
                self.status = Some(error.to_string());
                return Effect::None;
            }
        };
        if let Some(blocker) = edge_blocker(&discovery.facts, options.mode, &selection) {
            self.status = Some(blocker);
            return Effect::None;
        }
        let domain = super::dns::checked_domain(&options).cloned();
        self.summary = Some(SummaryState {
            options,
            plan,
            selection: selection.clone(),
            preflight: None,
            dns: if domain.is_some() {
                None
            } else {
                Some(Vec::new())
            },
        });
        self.screen = Screen::Summary;
        Effect::Preflight(selection, domain)
    }

    fn summary_key(&mut self, key: Key) -> Effect {
        match key {
            Key::Enter | Key::Char('y') => {
                let Some(summary) = &self.summary else {
                    return Effect::None;
                };
                let dns_failed = summary
                    .dns
                    .iter()
                    .flatten()
                    .find(|c| c.level == Level::Fail);
                if summary.dns.is_none() {
                    self.status = Some("checking the domain…".into());
                    return Effect::None;
                }
                if let Some(check) = dns_failed {
                    self.status = Some(format!("{}: go back (Esc) to change it", check.detail));
                    return Effect::None;
                }
                match &summary.preflight {
                    None => {
                        self.status = Some("checking the migration…".into());
                        Effect::None
                    }
                    Some(Err(error)) if !summary.options.dry_run => {
                        self.status =
                            Some(format!("{error}: go back (Esc) and skip the migration"));
                        Effect::None
                    }
                    Some(_) => {
                        self.progress = ProgressState {
                            steps: summary
                                .plan
                                .steps
                                .iter()
                                .map(|s| (s.title.clone(), StepState::Pending))
                                .collect(),
                            log: Vec::new(),
                            outcome: None,
                        };
                        self.screen = Screen::Progress;
                        Effect::Execute(Box::new(Confirmed {
                            options: summary.options.clone(),
                            plan: summary.plan.clone(),
                            selection: summary.selection.clone(),
                        }))
                    }
                }
            }
            Key::Esc => {
                self.screen = if self.has_candidates() {
                    Screen::Migration
                } else {
                    Screen::Config
                };
                Effect::None
            }
            Key::Char('q') => Effect::Quit,
            _ => Effect::None,
        }
    }

    fn discovered(&mut self, discovery: Box<Discovery>) {
        self.checks = evaluate(&discovery.facts, self.mode, self.raw.dry_run);
        // Preselect what `--migrate` asked for.
        let choice = MigrateChoice::parse(&self.raw.migrate).unwrap_or_default();
        self.migration = MigrationState {
            mode: match choice {
                MigrateChoice::All => MigrateMode::All,
                MigrateChoice::None => MigrateMode::Skip,
                MigrateChoice::Only(_) => MigrateMode::Choose,
            },
            ticked: match &choice {
                MigrateChoice::Only(names) => discovery
                    .plan
                    .candidates
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.is_importable() && names.iter().any(|n| is_named(c, n)))
                    .map(|(i, _)| i)
                    .collect(),
                _ => BTreeSet::new(),
            },
            cursor: 0,
        };
        self.discovery = Some(discovery);
    }

    fn progressed(&mut self, update: Update) {
        let set = |steps: &mut Vec<(String, StepState)>, i: usize, state| {
            if let Some(step) = steps.get_mut(i) {
                step.1 = state;
            }
        };
        match update {
            Update::Step(ProgressEvent::Started(i)) => {
                set(&mut self.progress.steps, i, StepState::Running);
            }
            Update::Step(ProgressEvent::Done(i)) => {
                set(&mut self.progress.steps, i, StepState::Done);
            }
            Update::Step(ProgressEvent::Failed(i, error)) => {
                set(&mut self.progress.steps, i, StepState::Failed);
                self.progress.log.push(format!("error: {error}"));
            }
            Update::Step(ProgressEvent::Log(line))
            | Update::Migration(line)
            | Update::Waiting(line) => {
                self.progress.log.push(line);
            }
            Update::Step(ProgressEvent::Finished) => {}
            Update::Finished(outcome) => self.progress.outcome = Some(outcome),
        }
    }

    /// Where nginx runs, for the migration screen.
    #[must_use]
    pub fn nginx(&self) -> Option<&NginxHost> {
        self.discovery.as_ref().and_then(|d| d.nginx.as_ref())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::install::facts::tests::{container, facts};
    use crate::install::migrate;

    const CA: &str = "3b1f8c0a9d2e4f6071829a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f";

    /// A discovery with two importable candidates and an unsupported one.
    pub fn discovery() -> Discovery {
        let mut root = container("root", "busybox:1", &[]);
        root.privileged = true;
        let mut facts = facts();
        facts.docker = Ok(vec![
            container("api", "acme/api:1", &[]),
            root,
            container("web", "acme/web:1", &[]),
        ]);
        let plan = migrate::plan(&facts, None, None);
        Discovery {
            facts,
            nginx: None,
            nginx_error: None,
            plan,
        }
    }

    fn keys(wizard: &mut Wizard, keys: &[Key]) -> Effect {
        let mut effect = Effect::None;
        for key in keys {
            effect = wizard.update(Msg::Key(*key));
        }
        effect
    }

    fn typed(wizard: &mut Wizard, text: &str) {
        for c in text.chars() {
            wizard.update(Msg::Key(Key::Char(c)));
        }
    }

    /// A wizard past the checks, on the configuration screen.
    pub fn at_config(mode: Mode, discovery: Discovery) -> Wizard {
        let mut wizard = Wizard::new(RawOptions::default());
        if mode == Mode::Agent {
            keys(&mut wizard, &[Key::Down]);
        }
        assert!(matches!(keys(&mut wizard, &[Key::Enter]), Effect::Discover));
        assert_eq!(wizard.screen, Screen::Checks);
        wizard.update(Msg::Discovered(Box::new(discovery)));
        keys(&mut wizard, &[Key::Enter]);
        assert_eq!(wizard.screen, Screen::Config);
        wizard
    }

    /// An address of no interface of the test host: the DNS check warns.
    pub fn resolved() -> Msg {
        Msg::Resolved(Ok(vec!["203.0.113.7".parse().unwrap()]))
    }

    /// [`at_config`] in all-in-one with the domain typed.
    pub fn at_all_in_one_config(discovery: Discovery) -> Wizard {
        let mut wizard = at_config(Mode::AllInOne, discovery);
        typed(&mut wizard, "cp.example.com");
        wizard
    }

    #[test]
    fn walks_an_all_in_one_install_with_a_migration() {
        let mut wizard = at_config(Mode::AllInOne, discovery());
        typed(&mut wizard, "cp.example.com");
        keys(&mut wizard, &[Key::Enter]);
        typed(&mut wizard, "ops@example.com");
        keys(&mut wizard, &[Key::Enter, Key::Enter]);
        assert_eq!(wizard.screen, Screen::Migration, "{:?}", wizard.form_error);
        assert_eq!(wizard.migration.mode, MigrateMode::Skip);

        // Tick `web` (cursor 2): the screen switches to "choose".
        keys(&mut wizard, &[Key::Down, Key::Down, Key::Char(' ')]);
        assert_eq!(wizard.migration.mode, MigrateMode::Choose);
        assert_eq!(wizard.selected(), [2]);
        // `root` (unsupported) cannot be ticked.
        keys(&mut wizard, &[Key::Up, Key::Char(' ')]);
        assert_eq!(wizard.selected(), [2]);
        assert!(wizard.status.as_deref().unwrap().contains("unsupported"));
        assert_eq!(
            wizard.migrate_choice(),
            MigrateChoice::Only(vec!["web".into()])
        );

        let Effect::Preflight(selection, domain) = keys(&mut wizard, &[Key::Enter]) else {
            panic!("no preflight");
        };
        assert_eq!(selection.selected(), [2]);
        assert_eq!(domain.unwrap().as_str(), "cp.example.com");
        assert_eq!(wizard.screen, Screen::Summary);
        // Nothing runs before the preflight and the DNS check answer.
        assert!(matches!(keys(&mut wizard, &[Key::Enter]), Effect::None));
        wizard.update(Msg::Preflight(Ok(())));
        assert!(matches!(keys(&mut wizard, &[Key::Enter]), Effect::None));
        assert_eq!(wizard.status.as_deref(), Some("checking the domain…"));
        wizard.update(resolved());
        let dns = wizard.summary.as_ref().unwrap().dns.clone().unwrap();
        assert_eq!(dns[0].level, Level::Warn, "{dns:?}");
        let Effect::Execute(confirmed) = keys(&mut wizard, &[Key::Enter]) else {
            panic!("not confirmed");
        };
        assert_eq!(confirmed.selection.selected(), [2]);
        assert_eq!(wizard.screen, Screen::Progress);
        assert!(wizard.running());
        assert_eq!(
            wizard.equivalent_command().unwrap(),
            "zefir install --mode all-in-one --domain cp.example.com \
             --acme-email ops@example.com --migrate web --yes"
        );

        // Keys are ignored while it runs.
        assert!(matches!(keys(&mut wizard, &[Key::Interrupt]), Effect::None));
        wizard.update(Msg::Update(Update::Step(ProgressEvent::Started(0))));
        wizard.update(Msg::Update(Update::Step(ProgressEvent::Log(
            "hello".into(),
        ))));
        wizard.update(Msg::Update(Update::Step(ProgressEvent::Done(0))));
        wizard.update(Msg::Update(Update::Step(ProgressEvent::Failed(
            1,
            "boom".into(),
        ))));
        assert_eq!(wizard.progress.steps[0].1, StepState::Done);
        assert_eq!(wizard.progress.steps[1].1, StepState::Failed);
        assert_eq!(wizard.progress.log, ["hello", "error: boom"]);
        wizard.update(Msg::Update(Update::Finished(Err("boom".into()))));
        assert!(!wizard.running());
        assert!(matches!(keys(&mut wizard, &[Key::Enter]), Effect::Quit));
    }

    #[test]
    fn a_refused_preflight_blocks_the_confirmation() {
        let mut wizard = at_all_in_one_config(discovery());
        keys(&mut wizard, &[Key::Enter, Key::Enter, Key::Enter]);
        assert_eq!(wizard.screen, Screen::Migration);
        keys(&mut wizard, &[Key::Char('a')]);
        assert_eq!(wizard.selected(), [0, 2]);
        assert!(matches!(
            keys(&mut wizard, &[Key::Enter]),
            Effect::Preflight(..)
        ));
        wizard.update(resolved());
        wizard.update(Msg::Preflight(Err("not available".into())));
        assert!(matches!(keys(&mut wizard, &[Key::Enter]), Effect::None));
        assert!(wizard.status.as_deref().unwrap().contains("not available"));
        // Back, skip, and it goes through.
        keys(&mut wizard, &[Key::Esc, Key::Char('s')]);
        assert!(matches!(
            keys(&mut wizard, &[Key::Enter]),
            Effect::Preflight(..)
        ));
        wizard.update(resolved());
        wizard.update(Msg::Preflight(Ok(())));
        assert!(matches!(
            keys(&mut wizard, &[Key::Char('y')]),
            Effect::Execute(_)
        ));
    }

    #[test]
    fn the_form_points_at_the_invalid_field() {
        let mut wizard = at_config(Mode::Agent, discovery());
        assert_eq!(fields(wizard.mode)[0], Field::Cp);
        typed(&mut wizard, "http://cp");
        keys(&mut wizard, &[Key::BackTab]);
        assert_eq!(wizard.focus, fields(Mode::Agent).len() - 1);
        keys(&mut wizard, &[Key::Enter]);
        assert_eq!(wizard.form_error.as_ref().unwrap().0, Some(Field::Cp));
        assert_eq!(wizard.focus, 0);
        for _ in 0.."http://cp".len() {
            keys(&mut wizard, &[Key::Backspace]);
        }
        typed(&mut wizard, "https://cp.example.com:8444");
        keys(&mut wizard, &[Key::Tab, Key::Tab]);
        typed(&mut wizard, CA);
        keys(&mut wizard, &[Key::BackTab, Key::BackTab, Key::BackTab]);
        assert_eq!(wizard.focus, fields(Mode::Agent).len() - 1);
        keys(&mut wizard, &[Key::Enter]);
        // No token: the host is not enrolled yet.
        assert_eq!(wizard.form_error.as_ref().unwrap().0, Some(Field::Token));
        assert_eq!(fields(Mode::Agent)[wizard.focus], Field::Token);
        typed(&mut wizard, "zfe_secret");
        assert_eq!(wizard.raw.token, "zfe_secret");
        wizard.focus = fields(Mode::Agent).len() - 1;
        keys(&mut wizard, &[Key::Enter]);
        assert_eq!(wizard.screen, Screen::Migration);
        assert_eq!(wizard.form_error, None);
    }

    #[test]
    fn failed_checks_block_and_can_be_rerun() {
        let mut broken = discovery();
        broken.facts.docker = Err("connection refused".into());
        let mut wizard = Wizard::new(RawOptions::default());
        keys(&mut wizard, &[Key::Enter]);
        // Enter before the discovery answers does nothing.
        assert!(matches!(keys(&mut wizard, &[Key::Enter]), Effect::None));
        wizard.update(Msg::Discovered(Box::new(broken)));
        keys(&mut wizard, &[Key::Enter]);
        assert_eq!(wizard.screen, Screen::Checks);
        assert!(wizard.status.as_deref().unwrap().contains("press r"));
        assert!(matches!(
            keys(&mut wizard, &[Key::Char('r')]),
            Effect::Discover
        ));
        assert!(wizard.discovery.is_none());
        keys(&mut wizard, &[Key::Esc]);
        assert_eq!(wizard.screen, Screen::Welcome);
        assert!(matches!(keys(&mut wizard, &[Key::Char('q')]), Effect::Quit));
    }

    #[test]
    fn flags_prefill_the_screens() {
        let raw = RawOptions {
            mode: Some(Mode::Agent),
            migrate: "web,nope".into(),
            ..RawOptions::default()
        };
        let mut wizard = Wizard::new(raw);
        assert_eq!(wizard.mode, Mode::Agent);
        keys(&mut wizard, &[Key::Enter]);
        wizard.update(Msg::Discovered(Box::new(discovery())));
        assert_eq!(wizard.migration.mode, MigrateMode::Choose);
        assert_eq!(wizard.selected(), [2]);
    }

    #[test]
    fn nginx_on_the_web_ports_needs_a_migration_before_the_summary() {
        let mut with_nginx = discovery();
        if let Ok(containers) = &mut with_nginx.facts.docker {
            containers.push(container("edge", "nginx:1.27", &[80, 443]));
        }
        with_nginx.nginx = with_nginx.facts.nginx();
        with_nginx.plan = migrate::plan(&with_nginx.facts, with_nginx.nginx.as_ref(), None);
        let mut wizard = at_all_in_one_config(with_nginx);
        keys(&mut wizard, &[Key::Enter, Key::Enter, Key::Enter]);
        assert_eq!(wizard.screen, Screen::Migration, "{:?}", wizard.form_error);

        // Skipping the migration leaves Caddy without its ports.
        assert!(matches!(keys(&mut wizard, &[Key::Enter]), Effect::None));
        assert_eq!(wizard.screen, Screen::Migration);
        let status = wizard.status.clone().unwrap();
        assert!(status.starts_with("Caddy cannot be started"), "{status}");
        assert!(
            status.contains("held by nginx on container `edge`"),
            "{status}"
        );

        // Migrating hands them over.
        let effect = keys(&mut wizard, &[Key::Char('a'), Key::Enter]);
        assert!(matches!(effect, Effect::Preflight(..)));
        assert_eq!(wizard.screen, Screen::Summary);
    }

    #[test]
    fn without_candidates_the_summary_follows_the_form() {
        let mut empty = discovery();
        empty.facts.docker = Ok(Vec::new());
        empty.plan = migrate::plan(&empty.facts, None, None);
        let mut wizard = at_all_in_one_config(empty);
        let effect = keys(&mut wizard, &[Key::Enter, Key::Enter, Key::Enter]);
        assert!(matches!(effect, Effect::Preflight(..)));
        assert_eq!(wizard.screen, Screen::Summary);
        keys(&mut wizard, &[Key::Esc]);
        assert_eq!(wizard.screen, Screen::Config);
        assert!(matches!(keys(&mut wizard, &[Key::Interrupt]), Effect::Quit));
    }

    #[test]
    fn all_in_one_needs_a_domain() {
        let mut wizard = at_config(Mode::AllInOne, discovery());
        keys(&mut wizard, &[Key::Enter, Key::Enter, Key::Enter]);
        assert_eq!(wizard.screen, Screen::Config);
        let (field, message) = wizard.form_error.clone().unwrap();
        assert_eq!(field, Some(Field::Domain));
        assert!(message.contains("--no-domain"), "{message}");
        assert_eq!(fields(wizard.mode)[wizard.focus], Field::Domain);

        // --no-domain on the command line: no domain, no DNS check.
        let mut empty = discovery();
        empty.facts.docker = Ok(Vec::new());
        empty.plan = migrate::plan(&empty.facts, None, None);
        let mut wizard = Wizard::new(RawOptions {
            no_domain: true,
            ..RawOptions::default()
        });
        keys(&mut wizard, &[Key::Enter]);
        wizard.update(Msg::Discovered(Box::new(empty)));
        let effect = keys(
            &mut wizard,
            &[Key::Enter, Key::Enter, Key::Enter, Key::Enter],
        );
        assert!(matches!(effect, Effect::Preflight(_, None)), "{effect:?}");
        assert_eq!(wizard.summary.as_ref().unwrap().dns, Some(Vec::new()));
        wizard.update(Msg::Preflight(Ok(())));
        assert!(matches!(
            keys(&mut wizard, &[Key::Enter]),
            Effect::Execute(_)
        ));
    }

    #[test]
    fn a_domain_that_does_not_resolve_blocks_the_confirmation() {
        let mut empty = discovery();
        empty.facts.docker = Ok(Vec::new());
        empty.plan = migrate::plan(&empty.facts, None, None);
        let mut wizard = at_all_in_one_config(empty);
        keys(&mut wizard, &[Key::Enter, Key::Enter, Key::Enter]);
        assert_eq!(wizard.screen, Screen::Summary);
        wizard.update(Msg::Preflight(Ok(())));
        wizard.update(Msg::Resolved(Err("no such host".into())));
        assert!(matches!(keys(&mut wizard, &[Key::Enter]), Effect::None));
        let status = wizard.status.clone().unwrap();
        assert!(status.contains("does not resolve"), "{status}");
        assert!(status.contains("go back (Esc)"), "{status}");

        // A dry run only warns.
        let mut empty = discovery();
        empty.facts.docker = Ok(Vec::new());
        empty.plan = migrate::plan(&empty.facts, None, None);
        let mut wizard = Wizard::new(RawOptions {
            dry_run: true,
            ..RawOptions::default()
        });
        keys(&mut wizard, &[Key::Enter]);
        wizard.update(Msg::Discovered(Box::new(empty)));
        keys(&mut wizard, &[Key::Enter]);
        typed(&mut wizard, "cp.example.com");
        keys(&mut wizard, &[Key::Enter, Key::Enter, Key::Enter]);
        wizard.update(Msg::Preflight(Ok(())));
        wizard.update(Msg::Resolved(Err("no such host".into())));
        assert!(matches!(
            keys(&mut wizard, &[Key::Enter]),
            Effect::Execute(_)
        ));
    }
}
