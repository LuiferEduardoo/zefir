//! Draws the [`Wizard`] with ratatui. Pure rendering: tested with ratatui's
//! `TestBackend`.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Paragraph, Wrap};

use super::facts::Level;
use super::migrate::{badge, describe};
use super::options::{Field, Mode};
use super::paths;
use super::wizard::{MigrateMode, Screen, StepState, Wizard, fields, value};
use zefir_domain::migration::Classification;

const SCREENS: [Screen; 6] = [
    Screen::Welcome,
    Screen::Checks,
    Screen::Config,
    Screen::Migration,
    Screen::Summary,
    Screen::Progress,
];

fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn selected() -> Style {
    Style::new().fg(Color::Black).bg(Color::Cyan)
}

fn level_style(level: Level) -> Style {
    match level {
        Level::Pass => Style::new().fg(Color::Green),
        Level::Warn => Style::new().fg(Color::Yellow),
        Level::Fail => Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
    }
}

fn class_style(classification: Classification) -> Style {
    match classification {
        Classification::Ready => Style::new().fg(Color::Green),
        Classification::NeedsReview => Style::new().fg(Color::Yellow),
        Classification::Unsupported => Style::new().fg(Color::Red),
    }
}

/// Draws the whole interface.
pub fn draw(frame: &mut Frame<'_>, wizard: &Wizard) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(2),
    ])
    .areas(frame.area());

    let step = SCREENS
        .iter()
        .position(|s| *s == wizard.screen)
        .unwrap_or(0)
        + 1;
    let mut title = vec![
        Span::styled(" Zefir installer ", bold().fg(Color::Cyan)),
        Span::raw(format!(
            " {step}/{}  {}",
            SCREENS.len(),
            wizard.screen.title()
        )),
    ];
    if wizard.raw.dry_run {
        title.push(Span::styled(
            "  [dry run: nothing changes]",
            Style::new().fg(Color::Yellow),
        ));
    }
    frame.render_widget(Line::from(title), header);

    let block = Block::bordered().title(format!(" {} ", wizard.screen.title()));
    let inner = block.inner(body);
    frame.render_widget(block, body);
    match wizard.screen {
        Screen::Welcome => welcome(frame, inner, wizard),
        Screen::Checks => checks(frame, inner, wizard),
        Screen::Config => config(frame, inner, wizard),
        Screen::Migration => migration(frame, inner, wizard),
        Screen::Summary => summary(frame, inner, wizard),
        Screen::Progress => progress(frame, inner, wizard),
    }

    let hints = match wizard.screen {
        Screen::Welcome => "↑/↓ choose  Enter continue  q quit",
        Screen::Checks => "Enter continue  r check again  Esc back  q quit",
        Screen::Config => "Tab/↑/↓ move  type to edit  Enter next/continue  Esc back",
        Screen::Migration => {
            "←/→ answer  ↑/↓ move  Space tick  a all  s skip  Enter continue  Esc back"
        }
        Screen::Summary => "Enter/y install  Esc back  q quit",
        Screen::Progress if wizard.running() => "installing…",
        Screen::Progress => "Enter/q quit",
    };
    let mut lines = vec![Line::styled(hints, dim())];
    if let Some(status) = &wizard.status {
        lines.push(Line::styled(status.clone(), Style::new().fg(Color::Yellow)));
    }
    frame.render_widget(Paragraph::new(lines), footer);
}

fn welcome(frame: &mut Frame<'_>, area: Rect, wizard: &Wizard) {
    let mut lines = vec![
        Line::raw("Zefir runs your containers behind Caddy with automatic HTTPS."),
        Line::raw("This installer checks the host, writes the configuration, starts the"),
        Line::raw("service and, when it finds Docker containers behind nginx, offers to"),
        Line::raw("migrate them. Nothing changes before you confirm the summary."),
        Line::raw(""),
        Line::styled("How does this server join Zefir?", bold()),
        Line::raw(""),
    ];
    for (mode, text) in [
        (
            Mode::AllInOne,
            "All-in-one: the Control Plane (API, dashboard) with the embedded agent",
        ),
        (
            Mode::Agent,
            "Agent: a node joining an existing Control Plane (enrollment token)",
        ),
    ] {
        let chosen = wizard.mode == mode;
        lines.push(Line::styled(
            format!(" {} {text}", if chosen { "●" } else { "○" }),
            if chosen { selected() } else { Style::new() },
        ));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn checks(frame: &mut Frame<'_>, area: Rect, wizard: &Wizard) {
    let Some(discovery) = &wizard.discovery else {
        frame.render_widget(
            Paragraph::new("Checking the host (Docker, ports, nginx)…"),
            area,
        );
        return;
    };
    let mut lines: Vec<Line<'_>> = wizard
        .checks
        .iter()
        .map(|c| {
            Line::from(vec![
                Span::styled(format!("[{}] ", c.level), level_style(c.level)),
                Span::styled(format!("{:<13}", c.name), bold()),
                Span::raw(c.detail.clone()),
            ])
        })
        .collect();
    if let Some(error) = &discovery.nginx_error {
        lines.push(Line::styled(
            format!("[warn] nginx's configuration cannot be read: {error}"),
            level_style(Level::Warn),
        ));
    }
    lines.push(Line::raw(""));
    lines.push(Line::raw(format!(
        "{} container(s) can be migrated.",
        discovery.plan.candidates.len()
    )));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn label(field: Field) -> (&'static str, &'static str) {
    match field {
        Field::Domain => (
            "Domain",
            "The dashboard's address, https://<domain>/ (its A record must point here); remote agents dial it too.",
        ),
        Field::AcmeEmail => (
            "ACME email",
            "Let's Encrypt account email for the certificates (optional).",
        ),
        Field::DataDir => ("Data directory", "Empty: /var/lib/zefir."),
        Field::Cp => (
            "Control Plane",
            "The gRPC URL printed by `zefir nodes token create`, https://host:8444.",
        ),
        Field::Token => (
            "Enrollment token",
            "The one-time token (or set ZEFIR_ENROLL_TOKEN before starting).",
        ),
        Field::CaSha256 => (
            "CA SHA-256",
            "The fleet CA fingerprint printed with the token.",
        ),
        Field::Name => ("Node name", "Optional when the token sets it."),
        Field::Tags | Field::Migrate | Field::NginxPort | Field::Mode => ("", ""),
    }
}

fn config(frame: &mut Frame<'_>, area: Rect, wizard: &Wizard) {
    let mut lines = vec![
        Line::styled(format!("Mode: {}", wizard.mode), bold()),
        Line::raw(""),
    ];
    let fields = fields(wizard.mode);
    for (i, field) in fields.iter().enumerate() {
        let focused = i == wizard.focus;
        let raw = value(&wizard.raw, *field);
        let shown = if *field == Field::Token {
            "•".repeat(raw.chars().count())
        } else {
            raw.to_owned()
        };
        let (name, help) = label(*field);
        let style = if focused { selected() } else { Style::new() };
        lines.push(Line::from(vec![
            Span::styled(format!("{name:>17}: "), bold()),
            Span::styled(format!("{shown}{}", if focused { "▏" } else { "" }), style),
        ]));
        if focused {
            lines.push(Line::styled(format!("{:>19}{help}", ""), dim()));
        }
    }
    if let Some((_, error)) = &wizard.form_error {
        lines.push(Line::raw(""));
        lines.push(Line::styled(error.clone(), level_style(Level::Fail)));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn migration(frame: &mut Frame<'_>, area: Rect, wizard: &Wizard) {
    let Some(discovery) = &wizard.discovery else {
        return;
    };
    let [top, rest] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(area);
    let mut answers: Vec<Span<'_>> = Vec::new();
    for mode in MigrateMode::ALL {
        let style = if wizard.migration.mode == mode {
            selected()
        } else {
            Style::new()
        };
        answers.push(Span::styled(format!(" {} ", mode.label()), style));
        answers.push(Span::raw("  "));
    }
    let nginx = match &discovery.nginx {
        Some(nginx) => format!("nginx runs on {nginx}; a migrated service takes its sites along."),
        None => "No nginx found: containers are migrated without domains.".to_owned(),
    };
    frame.render_widget(
        Paragraph::new(vec![Line::from(answers), Line::styled(nginx, dim())]),
        top,
    );

    let [list, details] =
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(rest);
    let chosen = wizard.selected();
    let rows: Vec<Line<'_>> = discovery
        .plan
        .candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mark = if !c.is_importable() {
                "[-]"
            } else if chosen.contains(&i) {
                "[x]"
            } else {
                "[ ]"
            };
            let cursor = i == wizard.migration.cursor;
            Line::from(vec![
                Span::styled(
                    format!("{mark} {}", c.container_name),
                    if cursor { selected() } else { Style::new() },
                ),
                Span::styled(
                    format!(" {}", badge(c.classification)),
                    class_style(c.classification),
                ),
            ])
        })
        .collect();
    frame.render_widget(
        Paragraph::new(rows).block(Block::bordered().title(" Containers ")),
        list,
    );

    let mut lines = Vec::new();
    if let Some(candidate) = discovery.plan.candidates.get(wizard.migration.cursor) {
        lines.push(Line::from(vec![
            Span::styled(candidate.container_name.clone(), bold()),
            Span::styled(
                format!("  {}", candidate.classification),
                class_style(candidate.classification),
            ),
        ]));
        for (name, text) in describe(candidate) {
            lines.push(Line::from(vec![
                Span::styled(format!("{name:<8} "), dim()),
                Span::raw(text),
            ]));
        }
        if !candidate.findings.is_empty() {
            lines.push(Line::raw(""));
        }
        for finding in &candidate.findings {
            lines.push(Line::styled(
                format!("• {finding}"),
                class_style(finding.level),
            ));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(" Details ")),
        details,
    );
}

fn summary(frame: &mut Frame<'_>, area: Rect, wizard: &Wizard) {
    let Some(summary) = &wizard.summary else {
        return;
    };
    let options = &summary.options;
    let mut lines = vec![
        Line::styled(
            format!(
                "{} → {} ({})",
                options.mode,
                paths::service(options.mode),
                options.data_dir.display()
            ),
            bold(),
        ),
        match &summary.preflight {
            None => Line::styled("Checking the migration…", dim()),
            Some(Ok(())) => Line::styled(
                "Press Enter to apply these changes.",
                level_style(Level::Pass),
            ),
            Some(Err(error)) => Line::styled(error.clone(), level_style(Level::Fail)),
        },
    ];
    match &summary.dns {
        None => lines.push(Line::styled("Checking the domain…", dim())),
        Some(checks) => {
            for check in checks {
                lines.push(Line::styled(
                    format!("[{}] {}: {}", check.level, check.name, check.detail),
                    level_style(check.level),
                ));
            }
        }
    }
    if summary.selection.is_empty() {
        lines.push(Line::raw("Migration: nothing is migrated."));
    } else {
        let names: Vec<&str> = summary
            .selection
            .candidates()
            .map(|c| c.container_name.as_str())
            .collect();
        lines.push(Line::raw(format!("Migration: {}", names.join(", "))));
        for note in super::migrate::summary_notes(&summary.selection) {
            lines.push(Line::styled(note, Style::new().fg(Color::Yellow)));
        }
        for site in summary.selection.kept_sites() {
            for finding in site.findings_if_kept() {
                lines.push(Line::styled(
                    format!("kept in nginx: {finding}"),
                    class_style(finding.level),
                ));
            }
        }
    }
    for note in &summary.plan.notes {
        lines.push(Line::styled(
            format!("note: {note}"),
            Style::new().fg(Color::Cyan),
        ));
    }
    lines.push(Line::raw(""));
    for (i, step) in summary.plan.steps.iter().enumerate() {
        lines.push(Line::from(vec![
            Span::raw(format!("{:>2}. {}  ", i + 1, step.title)),
            Span::styled(step.action.to_string(), dim()),
        ]));
    }
    // Long lines are cut at the right edge: one step per line.
    frame.render_widget(Paragraph::new(lines), area);
}

fn progress(frame: &mut Frame<'_>, area: Rect, wizard: &Wizard) {
    let rows = u16::try_from(wizard.progress.steps.len()).unwrap_or(u16::MAX);
    let [steps, log] = Layout::vertical([
        Constraint::Length(rows.saturating_add(1).min(area.height / 2)),
        Constraint::Min(3),
    ])
    .areas(area);
    let lines: Vec<Line<'_>> = wizard
        .progress
        .steps
        .iter()
        .map(|(title, state)| {
            let (mark, style) = match state {
                StepState::Pending => ("[ ]", dim()),
                StepState::Running => ("[>]", Style::new().fg(Color::Cyan)),
                StepState::Done => ("[✓]", Style::new().fg(Color::Green)),
                StepState::Failed => ("[x]", level_style(Level::Fail)),
            };
            Line::styled(format!("{mark} {title}"), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), steps);

    let height = usize::from(log.height.saturating_sub(2));
    let mut text: Vec<Line<'_>> = wizard.progress.log[wizard
        .progress
        .log
        .len()
        .saturating_sub(height.saturating_sub(1))..]
        .iter()
        .map(|l| Line::raw(l.clone()))
        .collect();
    match &wizard.progress.outcome {
        None => {}
        Some(Ok(message)) => text.extend(
            message
                .lines()
                .map(|l| Line::styled(l.to_owned(), level_style(Level::Pass))),
        ),
        Some(Err(error)) => text.push(Line::styled(error.clone(), level_style(Level::Fail))),
    }
    frame.render_widget(
        Paragraph::new(Text::from(text)).block(Block::bordered().title(" Output ")),
        log,
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::install::Update;
    use crate::install::exec::ProgressEvent;
    use crate::install::options::RawOptions;
    use crate::install::wizard::tests::{at_all_in_one_config, at_config, discovery, resolved};
    use crate::install::wizard::{Key, Msg};

    fn render(wizard: &Wizard) -> String {
        let mut terminal = Terminal::new(TestBackend::new(110, 40)).unwrap();
        terminal.draw(|frame| draw(frame, wizard)).unwrap();
        let buffer = terminal.backend().buffer();
        let mut screen = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                screen.push_str(buffer[(x, y)].symbol());
            }
            screen.push('\n');
        }
        screen
    }

    #[test]
    fn draws_the_welcome_screen() {
        let screen = render(&Wizard::new(RawOptions {
            dry_run: true,
            ..RawOptions::default()
        }));
        assert!(screen.contains("Zefir installer"), "{screen}");
        assert!(screen.contains("1/6  Welcome"));
        assert!(screen.contains("dry run"));
        assert!(screen.contains("● All-in-one"));
        assert!(screen.contains("○ Agent"));
    }

    #[test]
    fn draws_the_checks() {
        let mut wizard = Wizard::new(RawOptions::default());
        wizard.update(Msg::Key(Key::Enter));
        assert!(render(&wizard).contains("Checking the host"));
        let mut broken = discovery();
        broken.facts.docker = Err("connection refused".into());
        broken.nginx_error = Some("nginx -T failed".into());
        wizard.update(Msg::Discovered(Box::new(broken)));
        let screen = render(&wizard);
        assert!(screen.contains("[FAIL] docker"), "{screen}");
        assert!(screen.contains("unreachable: connection refused"));
        assert!(screen.contains("[ ok ] port 443"));
        assert!(screen.contains("nginx -T failed"));
    }

    #[test]
    fn the_form_masks_the_token() {
        let mut wizard = at_config(Mode::Agent, discovery());
        wizard.update(Msg::Key(Key::Tab));
        for c in "zfe_secret".chars() {
            wizard.update(Msg::Key(Key::Char(c)));
        }
        let screen = render(&wizard);
        assert!(!screen.contains("zfe_secret"), "{screen}");
        assert!(screen.contains("Enrollment token: ••••••••••"));
        assert!(screen.contains("one-time token"));
    }

    #[test]
    fn draws_candidates_with_their_findings() {
        let mut wizard = at_all_in_one_config(discovery());
        for key in [
            Key::Enter,
            Key::Enter,
            Key::Enter,
            Key::Down,
            Key::Char('a'),
        ] {
            wizard.update(Msg::Key(key));
        }
        let screen = render(&wizard);
        assert!(screen.contains(" Migrate all "), "{screen}");
        assert!(screen.contains("[x] api"));
        assert!(screen.contains("[-] root unsupported"));
        assert!(screen.contains("[x] web"));
        // The details of the candidate under the cursor (`root`).
        assert!(screen.contains("image    busybox:1"));
        assert!(screen.contains("privileged"), "{screen}");
        assert!(screen.contains("No nginx found"));
    }

    #[test]
    fn draws_the_summary_and_the_progress() {
        let mut wizard = at_all_in_one_config(discovery());
        for key in [
            Key::Enter,
            Key::Enter,
            Key::Enter,
            Key::Char('a'),
            Key::Enter,
        ] {
            wizard.update(Msg::Key(key));
        }
        let screen = render(&wizard);
        assert!(screen.contains("Create the service user"), "{screen}");
        assert!(screen.contains("Migration: api, web"));
        assert!(screen.contains("Checking the migration"));
        assert!(screen.contains("Checking the domain"));
        wizard.update(resolved());
        let screen = render(&wizard);
        assert!(
            screen.contains("[warn] dns: cp.example.com resolves to 203.0.113.7"),
            "{screen}"
        );
        wizard.update(Msg::Preflight(
            Err("the migration cannot run: later".into()),
        ));
        assert!(render(&wizard).contains("the migration cannot run: later"));
        wizard.update(Msg::Preflight(Ok(())));
        wizard.update(Msg::Key(Key::Enter));
        wizard.update(Msg::Update(Update::Step(ProgressEvent::Started(0))));
        wizard.update(Msg::Update(Update::Step(ProgressEvent::Done(0))));
        wizard.update(Msg::Update(Update::Step(ProgressEvent::Started(1))));
        wizard.update(Msg::Update(Update::Step(ProgressEvent::Log(
            "created /etc/zefir".into(),
        ))));
        let screen = render(&wizard);
        assert!(screen.contains("[✓] Create the service user"), "{screen}");
        assert!(screen.contains("[>] Create the configuration directory"));
        assert!(screen.contains("created /etc/zefir"));
        assert!(screen.contains("installing…"));
        wizard.update(Msg::Update(Update::Waiting(
            "waiting for zefir-control on http://127.0.0.1:8443/healthz".into(),
        )));
        let banner = crate::install::ready::banner(&crate::install::ready::Ready {
            domain: Some(zefir_domain::Hostname::new("cp.example.com").unwrap()),
            setup: crate::install::ready::Setup::Token("Jq3-token".into()),
            token_file: "/var/lib/zefir/setup-token".into(),
            certificate: Some(Ok(())),
        });
        wizard.update(Msg::Update(Update::Finished(Ok(format!(
            "zefir-control is installed and running.\n\n{banner}"
        )))));
        let screen = render(&wizard);
        assert!(screen.contains("zefir-control is installed and running."));
        assert!(screen.contains("waiting for zefir-control on http://127.0.0.1:8443/healthz"));
        // The banner, one line per line.
        assert!(
            screen.contains("│  Dashboard:    https://cp.example.com/"),
            "{screen}"
        );
        assert!(screen.contains("│  Setup token:  Jq3-token"), "{screen}");
        assert!(screen.contains("│(read it again with: sudo cat /var/lib/zefir/setup-token)."));
        assert!(screen.contains("Enter/q quit"));
    }
}
