//! The terminal UI: every VPN in a list, and a key for each thing to do. Each runs `vpn` itself in
//! the terminal with the list out of the way, so what it asks, a password among it, goes straight
//! to it, and the list works exactly as the command line does.

use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::measure::{self, Seen, Summary};
use crate::providers::{self, State, Target};
use crate::{lock, sites, sys};

const EVERY: Duration = Duration::from_secs(30);
const KEYS: &str = "↵ on/off  b best  l place  s sign in  a add a file  m measure  k kill switch  r refresh  q quit";

/// What a look at every VPN found.
struct Found {
    rows: Vec<(Target, State, Summary)>,
    seen: Option<Seen>,
}

fn look() -> Result<Found> {
    let targets = providers::all()?;
    let (states, seen) = thread::scope(|scope| {
        let seen = scope.spawn(|| measure::look(""));
        (providers::states(&targets), seen.join().unwrap_or(None))
    });
    let measured = measure::all()?;
    let rows = (targets.into_iter().zip(states))
        .map(|(target, state)| {
            let sum = measure::summary(&measured, target.id(), None);
            (target, state, sum)
        })
        .collect();
    Ok(Found { rows, seen })
}

#[derive(Default)]
struct App {
    found: Option<Found>,
    looking: Option<Receiver<Result<Found>>>,
    looked: Option<Instant>,
    list: TableState,
    said: String,
}

pub fn run() -> Result<()> {
    let mut terminal = ratatui::try_init()?;
    let done = App::default().run(&mut terminal);
    ratatui::restore();
    done
}

impl App {
    fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        self.list.select(Some(0));
        loop {
            self.tend();
            terminal.draw(|frame| self.draw(frame))?;
            if !event::poll(Duration::from_millis(200))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
                return Ok(());
            }
            if let Some(args) = self.on_key(key.code) {
                self.vpn(terminal, &args)?;
            }
        }
    }

    /// Takes what the last look found, and looks again when it's due.
    fn tend(&mut self) {
        if let Some(found) = self
            .looking
            .as_ref()
            .and_then(|looking| looking.try_recv().ok())
        {
            self.looking = None;
            match found {
                Ok(found) => self.found = Some(found),
                Err(why) => self.said = format!("{why:#}"),
            }
        }
        if self.looking.is_none() && self.looked.is_none_or(|at| at.elapsed() >= EVERY) {
            let (tx, looking) = channel();
            // Nobody's left to tell once the list is closed.
            thread::spawn(move || drop(tx.send(look())));
            self.looking = Some(looking);
            self.looked = Some(Instant::now());
        }
    }

    /// What to run `vpn` with for a key, if anything.
    fn on_key(&mut self, key: KeyCode) -> Option<Vec<String>> {
        self.said.clear();
        let args = |args: &[&str]| Some(args.iter().map(|arg| (*arg).to_owned()).collect());
        match key {
            KeyCode::Down | KeyCode::Char('j') => self.list.select_next(),
            KeyCode::Up => self.list.select_previous(),
            KeyCode::Home => self.list.select_first(),
            KeyCode::End => self.list.select_last(),
            KeyCode::Char('b') => return args(&["connect"]),
            KeyCode::Char('k') => return args(&["lock", if lock::is_on() { "off" } else { "on" }]),
            KeyCode::Char('a') => return args(&["add"]),
            KeyCode::Char('r') => {
                self.looked = None;
                self.said = "Looking again…".into();
            }
            KeyCode::Enter | KeyCode::Char('l' | 's' | 'm') => {
                let Some((target, state, _)) = self.selected() else {
                    self.said = "Still looking at which VPNs are installed…".into();
                    return None;
                };
                let id = target.id();
                return match (key, state) {
                    (_, State::NotInstalled) => args(&["install", id]),
                    (KeyCode::Enter, State::On) => match target {
                        Target::Saved(_) => args(&["disconnect", id]),
                        _ => args(&["disconnect"]),
                    },
                    (KeyCode::Char('s'), _) => args(&["login", id]),
                    (KeyCode::Char('m'), _) => args(&["bench", id]),
                    (KeyCode::Char('l'), _) => args(&["list", id]),
                    _ => args(&["connect", id]),
                };
            }
            _ => {}
        }
        None
    }

    fn selected(&self) -> Option<&(Target, State, Summary)> {
        self.found.as_ref()?.rows.get(self.list.selected()?)
    }

    /// Runs `vpn` in the terminal with the list out of the way, then comes back.
    fn vpn(&mut self, terminal: &mut DefaultTerminal, args: &[String]) -> Result<()> {
        ratatui::restore();
        let done = ask_and_run(args);
        if let Err(why) = &done {
            println!("{why:#}");
        }
        let _ = sys::ask("\nPress Enter to go back to the list.");
        *terminal = ratatui::try_init()?;
        (self.looking, self.looked) = (None, None);
        Ok(())
    }

    fn draw(&mut self, frame: &mut Frame) {
        let says = if self.said.is_empty() {
            KEYS
        } else {
            &self.said
        };
        // Two lines where one's too narrow for the keys.
        let lines = if Line::from(says).width() > frame.area().width.into() {
            2
        } else {
            1
        };
        let [top, middle, bottom] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
            Constraint::Length(lines),
        ])
        .areas(frame.area());
        frame.render_widget(Paragraph::new(self.header()), top);
        let muted = Style::new().fg(Color::DarkGray);
        let rows = self
            .found
            .iter()
            .flat_map(|found| &found.rows)
            .map(|(target, state, sum)| {
                let style = match state {
                    State::On => Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
                    State::Off => Style::new(),
                    State::NotInstalled | State::SignedOut => muted,
                };
                let mark = if *state == State::On { "●" } else { "○" };
                let score = if sum.tries > 0 {
                    format!("{:.0}", sum.score * 100.0)
                } else {
                    "-".into()
                };
                let latency = sum
                    .latency_ms
                    .map_or_else(|| "-".into(), |ms| format!("{ms} ms"));
                Row::new([
                    Cell::from(mark),
                    Cell::from(target.name().to_owned()),
                    Cell::from(state.says()),
                    Cell::from(target.cost()),
                    Cell::from(score),
                    Cell::from(latency),
                    Cell::from(target.about()).style(muted),
                ])
                .style(style)
            });
        let widths = [
            Constraint::Length(1),
            Constraint::Length(16),
            Constraint::Length(13),
            Constraint::Length(5),
            Constraint::Length(5),
            Constraint::Length(8),
            Constraint::Fill(1),
        ];
        let table = Table::new(rows, widths)
            .header(Row::new(["", "VPN", "", "", "score", "latency", ""]).style(muted))
            .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(table, middle, &mut self.list);
        let says = Paragraph::new(says).wrap(Wrap { trim: true });
        frame.render_widget(says.style(muted), bottom);
    }

    fn header(&self) -> Line<'static> {
        let Some(found) = &self.found else {
            return "Looking at your VPNs and where the internet sees you…".into();
        };
        let seen = found
            .seen
            .as_ref()
            .map_or_else(|| "no internet".to_owned(), Seen::says);
        let on = found
            .rows
            .iter()
            .filter(|(_, state, _)| *state == State::On);
        let on: Vec<&str> = on.map(|(target, _, _)| target.name()).collect();
        let on = if on.is_empty() {
            "no VPN on".into()
        } else {
            on.join(" and ")
        };
        let switch = |on| if on { "on" } else { "off" };
        format!(
            "Seen at {seen}  ·  {on}  ·  kill switch {}  ·  site rules {}",
            switch(lock::is_on()),
            switch(sites::is_on())
        )
        .into()
    }
}

/// Asks for what a command still needs, then runs it.
fn ask_and_run(args: &[String]) -> Result<()> {
    let own = std::env::current_exe()?;
    let run = |args: &[String]| sys::command(&own.to_string_lossy()).args(args).status();
    match args {
        [add] if add == "add" => {
            let file = sys::ask("A WireGuard .conf or OpenVPN .ovpn file, or just Enter:")?;
            if let Some(file) = file.filter(|file| !file.is_empty()) {
                let file = match (file.strip_prefix("~/"), std::env::home_dir()) {
                    (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
                    _ => file,
                };
                run(&["add".into(), file])?;
            }
        }
        [list, id] if list == "list" => {
            if run(args)?.success() {
                let place = sys::ask("\nWhere to, as listed above? Or just Enter:")?;
                if let Some(place) = place.filter(|place| !place.is_empty()) {
                    run(&["connect".into(), id.clone(), format!("--country={place}")])?;
                }
            }
        }
        _ => {
            run(args)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    fn app(states: &[State]) -> App {
        let rows = providers::VPNS.iter().zip(states);
        let rows = rows
            .map(|(vpn, state)| (Target::App(vpn), *state, Summary::default()))
            .collect();
        let mut app = App {
            found: Some(Found { rows, seen: None }),
            ..App::default()
        };
        app.list.select(Some(0));
        app
    }

    #[test]
    fn enter_does_what_comes_next_for_the_vpn_selected() {
        let mut app = app(&[State::On, State::Off, State::NotInstalled]);
        assert_eq!(app.on_key(KeyCode::Enter).unwrap(), ["disconnect"]);
        app.on_key(KeyCode::Down);
        assert_eq!(
            app.on_key(KeyCode::Enter).unwrap(),
            ["connect", "windscribe"]
        );
        assert_eq!(
            app.on_key(KeyCode::Char('m')).unwrap(),
            ["bench", "windscribe"]
        );
        app.on_key(KeyCode::Down);
        assert_eq!(
            app.on_key(KeyCode::Char('l')).unwrap(),
            ["install", "adguard"]
        );
        assert!(
            App::default().on_key(KeyCode::Enter).is_none(),
            "nothing's known yet"
        );
    }

    #[test]
    fn the_list_shows_which_is_on() {
        let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
        let mut app = app(&[State::On, State::Off]);
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let screen = terminal.backend().to_string();
        assert!(
            screen.contains("● Proton VPN") && screen.contains("○ Windscribe"),
            "{screen}"
        );
        assert!(screen.contains("no internet  ·  Proton VPN"), "{screen}");
    }
}
