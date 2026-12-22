//! The terminal loop: raw mode and the alternate screen (crossterm through
//! ratatui), keys into [`Wizard::update`], and the [`Effect`]s it returns run
//! as background tasks whose results come back as [`Msg`]s.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::exec::HostActions;
use super::facts::HostProbe;
use super::options::DEFAULT_DATA_DIR;
use super::ready::ReadyProbe;
use super::wizard::{Effect, Key, Msg, Wizard};
use super::{Executors, discover, execute, view};
use crate::error::CliError;

/// How long to wait for a key before redrawing.
const TICK: Duration = Duration::from_millis(100);

/// Maps a crossterm key event to a [`Key`].
#[must_use]
pub fn key(event: &event::KeyEvent) -> Option<Key> {
    if event.kind != KeyEventKind::Press {
        return None;
    }
    let control = event.modifiers.contains(KeyModifiers::CONTROL);
    Some(match event.code {
        KeyCode::Char('c') if control => Key::Interrupt,
        KeyCode::Char(c) if !control => Key::Char(c),
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => Key::BackTab,
        KeyCode::Backspace => Key::Backspace,
        _ => return None,
    })
}

/// The services the interface runs its effects with.
struct Services<'a> {
    probe: &'a Arc<dyn HostProbe>,
    executors: &'a Executors,
    ready: &'a Arc<dyn ReadyProbe>,
    actions: &'a dyn Fn() -> Box<dyn HostActions>,
}

fn start(
    effect: Effect,
    wizard: &Wizard,
    services: &Services<'_>,
    sender: &UnboundedSender<Msg>,
) -> bool {
    let Services {
        probe,
        executors,
        ready,
        actions,
    } = *services;
    let sender = sender.clone();
    match effect {
        Effect::None => {}
        Effect::Quit => return false,
        Effect::Discover => {
            let probe = Arc::clone(probe);
            let data_dir = PathBuf::from(if wizard.raw.data_dir.trim().is_empty() {
                DEFAULT_DATA_DIR
            } else {
                wizard.raw.data_dir.trim()
            });
            tokio::spawn(async move {
                let discovery = discover(probe.as_ref(), &data_dir).await;
                let _ = sender.send(Msg::Discovered(Box::new(discovery)));
            });
        }
        Effect::Preflight(selection, domain) => {
            let Some(summary) = &wizard.summary else {
                return true;
            };
            if let Some(domain) = domain {
                let probe = Arc::clone(probe);
                let sender = sender.clone();
                tokio::spawn(async move {
                    let resolved = probe.resolve(&domain).await;
                    let _ = sender.send(Msg::Resolved(resolved));
                });
            }
            let executor = executors(&summary.options);
            tokio::spawn(async move {
                let result = executor
                    .preflight(&selection)
                    .await
                    .map_err(|e| e.to_string());
                let _ = sender.send(Msg::Preflight(result));
            });
        }
        Effect::Execute(confirmed) => {
            let executor = executors(&confirmed.options);
            let (updates, mut receiver) = unbounded_channel();
            tokio::spawn(execute(
                *confirmed,
                actions(),
                executor,
                Arc::clone(ready),
                updates,
            ));
            tokio::spawn(async move {
                while let Some(update) = receiver.recv().await {
                    let _ = sender.send(Msg::Update(update));
                }
            });
        }
    }
    true
}

/// How the interface ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ended {
    /// The command line equivalent to the confirmed installation.
    pub command: Option<String>,
    /// The installation's final message (with the setup token): printed
    /// again once the interface is closed, since the screen is cleared.
    pub message: Option<String>,
}

/// Runs the interface until the operator quits.
///
/// # Errors
///
/// Returns a terminal error.
pub fn run(
    mut wizard: Wizard,
    probe: &Arc<dyn HostProbe>,
    executors: &Executors,
    ready: &Arc<dyn ReadyProbe>,
    actions: impl Fn() -> Box<dyn HostActions>,
) -> Result<Ended, CliError> {
    let services = Services {
        probe,
        executors,
        ready,
        actions: &actions,
    };
    let mut terminal = ratatui::try_init()?;
    let (sender, mut receiver) = unbounded_channel();
    let result = loop {
        if let Err(error) = terminal.draw(|frame| view::draw(frame, &wizard)) {
            break Err(error);
        }
        let mut effects = Vec::new();
        while let Ok(msg) = receiver.try_recv() {
            effects.push(wizard.update(msg));
        }
        match tokio::task::block_in_place(|| event::poll(TICK)) {
            Ok(true) => match event::read() {
                Ok(Event::Key(event)) => {
                    if let Some(key) = key(&event) {
                        effects.push(wizard.update(Msg::Key(key)));
                    }
                }
                Ok(_) => {}
                Err(error) => break Err(error),
            },
            Ok(false) => {}
            Err(error) => break Err(error),
        }
        let keep = effects
            .into_iter()
            .all(|effect| start(effect, &wizard, &services, &sender));
        if !keep {
            break Ok(());
        }
    };
    ratatui::try_restore()?;
    result?;
    Ok(Ended {
        command: wizard.equivalent_command(),
        message: wizard
            .progress
            .outcome
            .as_ref()
            .and_then(|o| o.as_ref().ok())
            .cloned(),
    })
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyEvent, KeyEventState};

    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    #[test]
    fn maps_keys() {
        assert_eq!(
            key(&press(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(Key::Interrupt)
        );
        assert_eq!(
            key(&press(KeyCode::Char('x'), KeyModifiers::NONE)),
            Some(Key::Char('x'))
        );
        assert_eq!(
            key(&press(KeyCode::Char('X'), KeyModifiers::SHIFT)),
            Some(Key::Char('X'))
        );
        assert_eq!(
            key(&press(KeyCode::BackTab, KeyModifiers::SHIFT)),
            Some(Key::BackTab)
        );
        assert_eq!(key(&press(KeyCode::F(1), KeyModifiers::NONE)), None);
        let mut release = press(KeyCode::Enter, KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(key(&release), None);
    }
}
