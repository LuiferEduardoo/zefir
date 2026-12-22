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

fn start(
    effect: Effect,
    wizard: &Wizard,
    probe: &Arc<dyn HostProbe>,
    executors: &Executors,
    actions: &dyn Fn() -> Box<dyn HostActions>,
    sender: &UnboundedSender<Msg>,
) -> bool {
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
        Effect::Preflight(selection) => {
            let Some(summary) = &wizard.summary else {
                return true;
            };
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
            tokio::spawn(execute(*confirmed, actions(), executor, updates));
            tokio::spawn(async move {
                while let Some(update) = receiver.recv().await {
                    let _ = sender.send(Msg::Update(update));
                }
            });
        }
    }
    true
}

/// Runs the interface until the operator quits. Returns the equivalent
/// command line when an installation was confirmed.
///
/// # Errors
///
/// Returns a terminal error.
pub fn run(
    mut wizard: Wizard,
    probe: &Arc<dyn HostProbe>,
    executors: &Executors,
    actions: impl Fn() -> Box<dyn HostActions>,
) -> Result<Option<String>, CliError> {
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
            .all(|effect| start(effect, &wizard, probe, executors, &actions, &sender));
        if !keep {
            break Ok(());
        }
    };
    ratatui::try_restore()?;
    result?;
    Ok(wizard.equivalent_command())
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
