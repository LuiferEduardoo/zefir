//! Applies [`Step`]s through [`HostActions`]: [`SystemActions`] changes the
//! host, [`DryRunActions`] only describes; tests use a recording fake.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use super::paths;
use super::steps::{Action, Step};

/// What applying an action produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// Output lines worth showing (never a secret).
    pub log: Vec<String>,
    /// The node name `zefir-agent enroll` reported.
    pub node_name: Option<String>,
}

/// Applies one primitive action ([`Action::WriteAgentConfig`] arrives
/// already rendered as an [`Action::WriteFile`]).
pub trait HostActions: Send {
    /// Applies `action`.
    ///
    /// # Errors
    ///
    /// Returns why it failed, in one line.
    fn apply(&mut self, action: &Action) -> Result<Applied, String>;
}

/// A step of a running installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgressEvent {
    /// Step `index` started.
    Started(usize),
    /// A line of output.
    Log(String),
    /// Step `index` succeeded.
    Done(usize),
    /// Step `index` failed; the installation stops.
    Failed(usize, String),
    /// Every step succeeded.
    Finished,
}

/// Applies `steps` in order, stopping at the first failure, and reports
/// every [`ProgressEvent`] to `report`.
///
/// # Errors
///
/// Returns the failing step's title and error.
pub fn run_steps(
    steps: &[Step],
    actions: &mut dyn HostActions,
    report: &mut dyn FnMut(ProgressEvent),
) -> Result<(), String> {
    let mut enrolled: Option<String> = None;
    for (index, step) in steps.iter().enumerate() {
        report(ProgressEvent::Started(index));
        let action = match &step.action {
            Action::WriteAgentConfig(config) => Action::WriteFile {
                path: paths::AGENT_CONFIG.into(),
                contents: config.render(enrolled.as_deref()),
                mode: 0o640,
                group: Some(paths::SERVICE_USER.to_owned()),
            },
            other => other.clone(),
        };
        match actions.apply(&action) {
            Ok(applied) => {
                for line in applied.log {
                    report(ProgressEvent::Log(line));
                }
                if applied.node_name.is_some() {
                    enrolled = applied.node_name;
                }
                report(ProgressEvent::Done(index));
            }
            Err(error) => {
                report(ProgressEvent::Failed(index, error.clone()));
                return Err(format!("{}: {error}", step.title));
            }
        }
    }
    report(ProgressEvent::Finished);
    Ok(())
}

/// Describes every action without applying it (`--dry-run`).
#[derive(Debug, Clone, Copy, Default)]
pub struct DryRunActions;

impl HostActions for DryRunActions {
    fn apply(&mut self, action: &Action) -> Result<Applied, String> {
        let mut log = vec![format!("would {action}")];
        if let Action::WriteFile { contents, .. } = action {
            log.extend(contents.lines().map(|l| format!("    {l}")));
        }
        Ok(Applied {
            log,
            node_name: None,
        })
    }
}

/// Applies actions to this host (as root): `useradd`, directories and files
/// with their modes and owners, `docker`, `zefir-agent enroll`,
/// `zefir-control keygen`, `chown` and `systemctl`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemActions;

/// The last lines of a failed command's output.
fn tail(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join(" / ")
}

fn command(program: &Path, args: &[String], envs: &[(String, String)]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .envs(envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", program.display()))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let mut why = tail(&output.stderr);
        if why.is_empty() {
            why = tail(&output.stdout);
        }
        Err(format!(
            "{} failed ({}): {why}",
            program.display(),
            output.status
        ))
    }
}

fn chown(path: &Path, owner: &str) -> Result<(), String> {
    command(
        Path::new("chown"),
        &[
            format!("{owner}:{owner}"),
            path.to_string_lossy().into_owned(),
        ],
        &[],
    )
    .map(drop)
}

fn chgrp(path: &Path, group: &str) -> Result<(), String> {
    command(
        Path::new("chown"),
        &[format!("root:{group}"), path.to_string_lossy().into_owned()],
        &[],
    )
    .map(drop)
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("cannot set the mode of {}: {e}", path.display()))
}

fn write_file(path: &Path, contents: &str, mode: u32, group: Option<&str>) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    let mut name = path.as_os_str().to_owned();
    name.push(".zefir-new");
    let temporary = std::path::PathBuf::from(name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&temporary)
        .map_err(|e| format!("cannot write {}: {e}", temporary.display()))?;
    file.write_all(contents.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("cannot write {}: {e}", temporary.display()))?;
    set_mode(&temporary, mode)?;
    if let Some(group) = group {
        chgrp(&temporary, group)?;
    }
    std::fs::rename(&temporary, path).map_err(|e| format!("cannot replace {}: {e}", path.display()))
}

impl HostActions for SystemActions {
    fn apply(&mut self, action: &Action) -> Result<Applied, String> {
        let mut applied = Applied::default();
        match action {
            Action::CreateUser { name, home } => {
                command(
                    Path::new("useradd"),
                    &[
                        "--system".into(),
                        "--user-group".into(),
                        "--home-dir".into(),
                        home.to_string_lossy().into_owned(),
                        "--no-create-home".into(),
                        "--shell".into(),
                        "/usr/sbin/nologin".into(),
                        "--comment".into(),
                        "Zefir".into(),
                        name.clone(),
                    ],
                    &[],
                )?;
            }
            Action::CreateDir {
                path,
                mode,
                owner,
                group,
            } => {
                std::fs::create_dir_all(path)
                    .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
                match (owner, group) {
                    (Some(owner), _) => chown(path, owner)?,
                    (None, Some(group)) => chgrp(path, group)?,
                    (None, None) => {}
                }
                // After the ownership: a change of group may clear setgid.
                set_mode(path, *mode)?;
            }
            Action::WriteFile {
                path,
                contents,
                mode,
                group,
            } => write_file(path, contents, *mode, group.as_deref())?,
            Action::EnsureEdgeNetwork => {
                let docker = Path::new("docker");
                let exists = command(
                    docker,
                    &[
                        "network".into(),
                        "inspect".into(),
                        paths::EDGE_NETWORK.into(),
                    ],
                    &[],
                )
                .is_ok();
                if exists {
                    applied.log.push(format!("{} exists", paths::EDGE_NETWORK));
                } else {
                    command(
                        docker,
                        &[
                            "network".into(),
                            "create".into(),
                            "--label".into(),
                            "dev.zefir.managed=true".into(),
                            paths::EDGE_NETWORK.into(),
                        ],
                        &[],
                    )?;
                }
            }
            Action::Run { program, args, env } => {
                let env: Vec<(String, String)> = env
                    .iter()
                    .map(|(k, v)| (k.clone(), v.expose().to_owned()))
                    .collect();
                let output = command(program, args, &env)?;
                applied.log.extend(output.lines().map(str::to_owned));
            }
            Action::Enroll { args, token } => {
                let output = command(
                    Path::new(paths::AGENT_BIN),
                    args,
                    &[("ZEFIR_ENROLL_TOKEN".to_owned(), token.expose().to_owned())],
                )?;
                applied.node_name = enrolled_name(&output);
                applied.log.extend(output.lines().map(str::to_owned));
            }
            Action::WriteAgentConfig(config) => write_file(
                Path::new(paths::AGENT_CONFIG),
                &config.render(None),
                0o640,
                Some(paths::SERVICE_USER),
            )?,
        }
        Ok(applied)
    }
}

/// The `node_name: <name>` line of `zefir-agent enroll`'s output, when it is
/// a plain node name.
#[must_use]
pub fn enrolled_name(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|l| l.strip_prefix("node_name: "))
        .map(str::trim)
        .filter(|n| zefir_domain::NodeName::new(*n).is_ok())
        .map(str::to_owned)
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::PathBuf;

    use super::*;
    use crate::install::steps::AgentConfig;

    /// Records every action; fails the one whose description contains
    /// `fail_on`; reports `node_name` for an enrollment.
    #[derive(Debug, Default)]
    pub struct Recorder {
        pub applied: Vec<Action>,
        pub fail_on: Option<String>,
        pub node_name: Option<String>,
    }

    impl HostActions for Recorder {
        fn apply(&mut self, action: &Action) -> Result<Applied, String> {
            if self
                .fail_on
                .as_deref()
                .is_some_and(|f| action.to_string().contains(f))
            {
                return Err("boom".to_owned());
            }
            self.applied.push(action.clone());
            Ok(Applied {
                log: vec![format!("did {action}")],
                node_name: matches!(action, Action::Enroll { .. })
                    .then(|| self.node_name.clone())
                    .flatten(),
            })
        }
    }

    fn step(title: &str, action: Action) -> Step {
        Step {
            title: title.into(),
            action,
        }
    }

    fn dir(path: &str) -> Action {
        Action::CreateDir {
            path: PathBuf::from(path),
            mode: 0o750,
            owner: None,
            group: None,
        }
    }

    #[test]
    fn applies_steps_in_order_and_fills_the_enrolled_name() {
        let token = crate::install::options::InstallOptions::from_raw(
            &crate::install::options::RawOptions {
                mode: Some(crate::install::options::Mode::Agent),
                cp: "https://cp:8444".into(),
                token: "zfe_x".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .enrollment
        .unwrap()
        .token
        .unwrap();
        let steps = [
            step("one", dir("/a")),
            step(
                "enroll",
                Action::Enroll {
                    args: vec!["enroll".into()],
                    token,
                },
            ),
            step(
                "config",
                Action::WriteAgentConfig(AgentConfig {
                    data_dir: "/var/lib/zefir".into(),
                    node_name: None,
                    cp: "https://cp:8444".into(),
                    acme_email: None,
                }),
            ),
        ];
        let mut recorder = Recorder {
            node_name: Some("edge-9".into()),
            ..Recorder::default()
        };
        let mut events = Vec::new();
        run_steps(&steps, &mut recorder, &mut |e| events.push(e)).unwrap();
        assert_eq!(events.first(), Some(&ProgressEvent::Started(0)));
        assert_eq!(events.last(), Some(&ProgressEvent::Finished));
        let Action::WriteFile {
            path,
            contents,
            group,
            mode,
        } = &recorder.applied[2]
        else {
            panic!("not rendered");
        };
        assert_eq!(path, Path::new(paths::AGENT_CONFIG));
        assert!(contents.contains("node_name = \"edge-9\""));
        assert_eq!((group.as_deref(), *mode), (Some("zefir"), 0o640));
    }

    #[test]
    fn stops_at_the_first_failure() {
        let steps = [
            step("one", dir("/a")),
            step("two", dir("/b")),
            step("three", dir("/c")),
        ];
        let mut recorder = Recorder {
            fail_on: Some("/b".into()),
            ..Recorder::default()
        };
        let mut events = Vec::new();
        let error = run_steps(&steps, &mut recorder, &mut |e| events.push(e)).unwrap_err();
        assert_eq!(error, "two: boom");
        assert_eq!(recorder.applied.len(), 1);
        assert_eq!(
            events.last(),
            Some(&ProgressEvent::Failed(1, "boom".into()))
        );
        assert!(!events.contains(&ProgressEvent::Finished));
    }

    #[test]
    fn a_dry_run_describes_files() {
        let applied = DryRunActions
            .apply(&Action::WriteFile {
                path: "/etc/zefir/x.toml".into(),
                contents: "a = 1\n".into(),
                mode: 0o640,
                group: None,
            })
            .unwrap();
        assert_eq!(
            applied.log,
            ["would write /etc/zefir/x.toml (mode 0640)", "    a = 1"]
        );
    }

    #[test]
    fn reads_the_enrolled_name() {
        let output = "node_id: 0190\nnode_name: edge-3\nfingerprint: ab\n";
        assert_eq!(enrolled_name(output).as_deref(), Some("edge-3"));
        assert_eq!(enrolled_name("node_name: Bad Name\n"), None);
        assert_eq!(enrolled_name(""), None);
    }

    #[test]
    fn system_actions_write_files_atomically_with_their_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/file.toml");
        SystemActions
            .apply(&Action::WriteFile {
                path: path.clone(),
                contents: "x = 1\n".into(),
                mode: 0o600,
                group: None,
            })
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x = 1\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!dir.path().join("sub/file.toml.zefir-new").exists());
        let created = dir.path().join("d/e");
        SystemActions
            .apply(&Action::CreateDir {
                path: created.clone(),
                mode: 0o750,
                owner: None,
                group: None,
            })
            .unwrap();
        assert_eq!(
            std::fs::metadata(&created).unwrap().permissions().mode() & 0o777,
            0o750
        );
    }

    #[test]
    fn system_actions_report_a_failing_program() {
        let error = SystemActions
            .apply(&Action::Run {
                program: "sh".into(),
                args: vec!["-c".into(), "echo out; echo nope >&2; exit 3".into()],
                env: Vec::new(),
            })
            .unwrap_err();
        assert!(error.contains("nope"), "{error}");
        let applied = SystemActions
            .apply(&Action::Run {
                program: "sh".into(),
                args: vec!["-c".into(), "echo hello".into()],
                env: Vec::new(),
            })
            .unwrap();
        assert_eq!(applied.log, ["hello"]);
    }
}
