//! `hypr_switch arrange`: zeigt die aktuelle Anordnung der Monitore und lässt
//! sie interaktiv umstellen.
//!
//! Der Laptop heißt `L`, die externen Monitore `1`, `2`, `3`, ... (in der
//! Reihenfolge von [`order::sort_externals`], also stabil pro Monitor-Satz).
//! Neue Anordnung entweder eintippen (z.B. `L21`) oder mit den Pfeiltasten
//! umstellen. Enter übernimmt und speichert sie, sodass `multi` sie wieder
//! herstellt.

use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::Line,
    widgets::{Block, BorderType, Paragraph, Wrap},
};

use std::io::IsTerminal;
use std::ops::Deref;

use crate::overlay::{self, Overlay};
use crate::{CURRENT_CONF, Direction, MonitorType, config::Config, domain::Monitor, order};

const LAPTOP_LABEL: char = 'L';

fn labels_string(labels: impl Iterator<Item = char>) -> String {
    labels.map(String::from).collect::<Vec<_>>().join(" ")
}

struct Entry {
    label: char,
    monitor: Monitor,
    /// Bleibt ausgeschaltet (zugeklappter Laptop am Dock)
    off: bool,
}

impl Entry {
    fn is_laptop(&self) -> bool {
        self.label == LAPTOP_LABEL
    }

    /// Breite auf dem Bildschirm in logischen Pixeln (mit dem wirksamen Scale)
    fn logical_width(&self) -> u32 {
        self.monitor.native_mode().map_or(1920, |mode| {
            let (x, y) = (u32::from(mode.x), u32::from(mode.y));
            order::effective_scale(&self.monitor).logical(x, y).0
        })
    }
}

struct App {
    /// In der angezeigten Reihenfolge, von links nach rechts
    entries: Vec<Entry>,
    /// Die Anordnung beim Start (Labels), wird zum Vergleich oben angezeigt
    initial: Vec<char>,
    selected: usize,
    /// Ausgewählten Monitor mit den Pfeiltasten verschieben statt die Auswahl
    grabbed: bool,
    /// Bisher eingetippte Labels
    typed: Vec<char>,
    message: Option<String>,
    /// Labels groß auf den Monitoren selbst; mit `o` ein-/ausschaltbar
    overlay: Option<Overlay>,
    /// `--reverse`: `multi` dreht die gespeicherte Reihenfolge der externen
    /// Monitore um, also muss sie umgedreht gespeichert werden
    reverse: bool,
}

enum Outcome {
    Apply,
    Cancel,
}

pub fn run(config: &Config, reverse: bool, direction: Option<Direction>) {
    // Vor allem anderen: ohne Terminal (z.B. per Keybind gestartet) gar nicht
    // erst anfangen, sonst würde evtl. schon die Startanordnung geschrieben
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("hypr_switch arrange braucht ein Terminal.");
        std::process::exit(1);
    }
    let monitors = crate::read_monitors(config);

    // Fehlen Monitore in der aktuellen Config (z.B. frisch angesteckt), gibt
    // es keine sinnvolle "Vorher"-Anordnung. Dann einmal wie `multi` die
    // gespeicherte Anordnung anwenden und von dort aus starten.
    let configured = std::fs::read_to_string(CURRENT_CONF.deref()).unwrap_or_default();
    let start_order = (!all_configured(&monitors, &configured))
        .then(|| crate::switch_to_multi(config, reverse, direction, 0));

    let mut app = App::new(monitors, start_order.as_deref(), reverse);
    // Zugeklappten Laptop nicht einschalten, sondern aus lassen und anzeigen
    let any_external = app.entries.iter().any(|e| !e.is_laptop());
    for entry in app.entries.iter_mut().filter(|e| e.is_laptop()) {
        entry.off = crate::laptop_should_be_off(&entry.monitor, any_external);
    }

    let mut terminal = ratatui::init();
    // Erst nach ratatui::init, das selbst einen Panic-Hook setzt: Panics im
    // Overlay-Thread dürfen das Terminal nicht zurücksetzen
    overlay::silence_overlay_panics();
    // Nummern auf den Monitoren standardmäßig an (eigener Thread, siehe overlay.rs)
    app.toggle_overlay();
    let outcome = app.event_loop(&mut terminal);
    ratatui::restore();

    match outcome {
        Outcome::Apply => app.apply(config),
        Outcome::Cancel if start_order.is_some() => {
            println!("Abgebrochen. Die Startanordnung ist schon angewendet, sonst nichts geändert.")
        }
        Outcome::Cancel => println!("Abgebrochen, nichts geändert."),
    }
}

/// Steht jeder Monitor in der aktuellen Config? Deaktivierte zählen mit (z.B.
/// zugeklappter Laptop am Dock), die sollen nicht wieder eingeschaltet werden.
fn all_configured(monitors: &[Monitor], configured: &str) -> bool {
    monitors
        .iter()
        .all(|m| configured.contains(&format!("output = \"{}\"", m.name())))
}

impl App {
    /// `start_order`: Namen von links nach rechts, falls gerade eine Startanordnung
    /// angewendet wurde. Sonst gilt, wie es laut `hyprctl` auf dem Bildschirm steht.
    fn new(monitors: Vec<Monitor>, start_order: Option<&[String]>, reverse: bool) -> Self {
        let (laptops, mut externals): (Vec<_>, Vec<_>) =
            monitors.into_iter().partition(|m| m.is_laptop());
        // Wie in switch_to_multi: nur das erste Panel ist "der Laptop", weitere
        // (z.B. zwei Panels) werden wie externe Monitore behandelt
        let mut laptops = laptops.into_iter();
        let laptop = laptops.next();
        externals.extend(laptops);
        order::sort_externals(&mut externals);

        let mut entries: Vec<Entry> = externals
            .into_iter()
            .zip('1'..='9')
            .map(|(monitor, label)| Entry {
                label,
                monitor,
                off: false,
            })
            .collect();
        if let Some(laptop) = laptop {
            entries.push(Entry {
                label: LAPTOP_LABEL,
                monitor: laptop,
                off: false,
            });
        }

        match start_order {
            Some(order) => entries.sort_by_key(|e| {
                order
                    .iter()
                    .position(|name| name == e.monitor.name())
                    .unwrap_or(usize::MAX)
            }),
            // So, wie es gerade auf dem Bildschirm aussieht; deaktivierte ans Ende
            None => entries.sort_by_key(|e| e.monitor.position_x().unwrap_or(i64::MAX)),
        }

        let mut app = Self {
            entries,
            initial: Vec::new(),
            selected: 0,
            grabbed: false,
            typed: Vec::new(),
            overlay: None,
            reverse,
            message: start_order.map(|_| {
                "Noch nicht alle Monitore konfiguriert: Startanordnung angewendet".to_owned()
            }),
        };
        app.initial = app.entries.iter().map(|e| e.label).collect();
        app
    }

    fn order_string(&self) -> String {
        labels_string(self.entries.iter().map(|e| e.label))
    }

    fn is_changed(&self) -> bool {
        self.entries
            .iter()
            .map(|e| e.label)
            .ne(self.initial.iter().copied())
    }

    fn event_loop(&mut self, terminal: &mut DefaultTerminal) -> Outcome {
        loop {
            terminal
                .draw(|frame| self.draw(frame))
                .expect("could not draw terminal");
            if let Event::Key(key) = event::read().expect("could not read terminal event")
                && key.kind == KeyEventKind::Press
                && let Some(outcome) = self.handle_key(key)
            {
                return outcome;
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Option<Outcome> {
        self.message = None;
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Enter if !self.typed.is_empty() => {
                let missing: Vec<char> = self
                    .entries
                    .iter()
                    .map(|e| e.label)
                    .filter(|l| !self.typed.contains(l))
                    .collect();
                self.message = Some(format!(
                    "Eingabe unvollständig, es fehlt noch: {} (Esc verwirft die Eingabe)",
                    labels_string(missing.into_iter())
                ));
            }
            KeyCode::Enter => return Some(Outcome::Apply),
            KeyCode::Char('q') => return Some(Outcome::Cancel),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Some(Outcome::Cancel);
            }
            KeyCode::Esc if !self.typed.is_empty() => self.typed.clear(),
            KeyCode::Esc if self.grabbed => self.grabbed = false,
            KeyCode::Esc => return Some(Outcome::Cancel),
            KeyCode::Backspace => {
                self.typed.pop();
            }
            KeyCode::Char(' ') => self.grabbed = !self.grabbed,
            KeyCode::Char('o') => self.toggle_overlay(),
            KeyCode::Left => self.step(-1, shift || self.grabbed),
            KeyCode::Right => self.step(1, shift || self.grabbed),
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.type_label(c.to_ascii_uppercase())
            }
            _ => {}
        }
        if let Some(overlay) = &self.overlay {
            overlay.update(self.overlay_view());
        }
        None
    }

    fn overlay_view(&self) -> overlay::View {
        overlay::View {
            labels: self
                .entries
                .iter()
                .map(|e| (e.monitor.name().to_owned(), e.label))
                .collect(),
            selected: self
                .entries
                .get(self.selected)
                .map(|e| e.monitor.name().to_owned()),
            grabbed: self.grabbed,
        }
    }

    fn toggle_overlay(&mut self) {
        // Drop beendet das Overlay wieder
        self.overlay = match self.overlay.take() {
            Some(_) => None,
            None => Some(Overlay::start(self.overlay_view())),
        };
    }

    /// Auswahl verschieben, oder mit `move_monitor` den ausgewählten Monitor selbst
    fn step(&mut self, delta: isize, move_monitor: bool) {
        let len = self.entries.len() as isize;
        if len == 0 {
            return;
        }
        let target = (self.selected as isize + delta).rem_euclid(len) as usize;
        if move_monitor {
            self.entries.swap(self.selected, target);
        }
        self.selected = target;
    }

    fn type_label(&mut self, label: char) {
        if !self.entries.iter().any(|e| e.label == label) {
            self.message = Some(format!("Keinen Monitor „{label}“"));
            return;
        }
        if self.typed.contains(&label) {
            self.message = Some(format!("„{label}“ ist schon dran"));
            return;
        }
        self.typed.push(label);
        if self.typed.len() == self.entries.len() {
            let typed = std::mem::take(&mut self.typed);
            self.entries
                .sort_by_key(|e| typed.iter().position(|&l| l == e.label));
            self.selected = 0;
        }
    }

    fn draw(&self, frame: &mut Frame) {
        let [input, old_title, old_row, new_title, new_row, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Length(6),
            Constraint::Length(1),
            Constraint::Length(6),
            Constraint::Length(4),
        ])
        .flex(Flex::Center)
        .areas(frame.area());

        let mut input_lines = vec![if self.typed.is_empty() {
            Line::from("Tippe die neue Reihenfolge, z.B. L21".dim())
        } else {
            let mut typed: Vec<String> = self.typed.iter().map(char::to_string).collect();
            typed.extend(std::iter::repeat_n(
                "_".to_owned(),
                self.entries.len() - self.typed.len(),
            ));
            Line::from(vec!["Eingabe: ".dim(), typed.join(" ").yellow().bold()])
        }];
        if let Some(message) = &self.message {
            input_lines.push(Line::from(message.as_str().red()));
        }
        frame.render_widget(Paragraph::new(input_lines).centered(), input);

        // Oben: wie es beim Start war (fest), unten: die neue Anordnung (bearbeitbar)
        let old: Vec<&Entry> = self
            .initial
            .iter()
            .filter_map(|l| self.entries.iter().find(|e| e.label == *l))
            .collect();
        let old_line = Line::from(vec![
            "Vorher  ".dim(),
            labels_string(self.initial.iter().copied()).into(),
        ]);
        frame.render_widget(Paragraph::new(old_line).centered(), old_title);
        Self::draw_row(frame, old_row, &old, None);

        let state = if self.is_changed() {
            "  geändert".yellow()
        } else {
            "  unverändert".dim()
        };
        let new_line = Line::from(vec!["Neu  ".dim(), self.order_string().bold(), state]);
        frame.render_widget(Paragraph::new(new_line).centered(), new_title);
        let new: Vec<&Entry> = self.entries.iter().collect();
        Self::draw_row(frame, new_row, &new, Some((self.selected, self.grabbed)));

        let help = vec![
            Line::default(),
            Line::from("←/→ auswählen   Shift+←/→ oder Leertaste+←/→ verschieben".dim()),
            Line::from("L, 1, 2, … tippen   Enter übernehmen   Esc/q abbrechen".dim()),
            Line::from(vec![
                "o Nummern auf den Monitoren: ".dim(),
                if self.overlay.is_some() {
                    "an".green()
                } else {
                    "aus".dim()
                },
            ]),
        ];
        frame.render_widget(Paragraph::new(help).centered(), footer);
    }

    /// Eine Reihe Monitore. `selection`: (ausgewählter Index, verschieben aktiv)
    fn draw_row(
        frame: &mut Frame,
        area: Rect,
        entries: &[&Entry],
        selection: Option<(usize, bool)>,
    ) {
        let constraints = entries
            .iter()
            .map(|e| Constraint::Fill((e.logical_width() / 160).max(1) as u16));
        let areas = Layout::horizontal(constraints)
            .spacing(1)
            .horizontal_margin(2)
            .split(area);

        for (i, (entry, area)) in entries.iter().zip(areas.iter()).enumerate() {
            let (color, border) = match selection {
                Some((selected, true)) if selected == i => (Color::Green, BorderType::Double),
                Some((selected, false)) if selected == i => (Color::Yellow, BorderType::Thick),
                Some(_) => (Color::Reset, BorderType::Rounded),
                // Die alte Anordnung nur zum Vergleich, daher gedämpft
                None => (Color::DarkGray, BorderType::Rounded),
            };
            let title = if entry.is_laptop() {
                " L · Laptop ".to_owned()
            } else {
                format!(" {} ", entry.label)
            };
            let block = Block::bordered()
                .border_type(border)
                .border_style(Style::new().fg(color))
                .title(Line::from(title).centered().add_modifier(Modifier::BOLD));

            let mode = entry
                .monitor
                .native_mode()
                .map(|m| m.to_string())
                .unwrap_or_default();
            let mut lines = vec![
                Line::from(entry.monitor.name().bold()),
                Line::from(mode.dim()),
            ];
            if entry.off {
                lines.push(Line::from("aus (Deckel zu)".yellow()));
            } else if !entry.is_laptop() {
                lines.push(Line::from(entry.monitor.identity().dim()));
            }
            let paragraph = Paragraph::new(lines)
                .centered()
                .wrap(Wrap { trim: true })
                .block(block);
            frame.render_widget(paragraph, *area);
        }
    }

    /// Schreibt die Config und speichert die Anordnung für `multi`/`next`/`prev`.
    /// Was gespeichert wird: Permutation der externen Monitore (Indizes in die
    /// sortierte Liste) und Stelle des Laptops (None ohne Laptop-Bildschirm).
    fn to_store(&self) -> (Vec<usize>, Option<usize>) {
        let laptop_position = self.entries.iter().position(Entry::is_laptop);
        // Nummer - 1 = Index in der sortierten Liste der externen Monitore
        let mut perm: Vec<usize> = self
            .entries
            .iter()
            .filter(|e| !e.is_laptop())
            .map(|e| e.label.to_digit(10).unwrap() as usize - 1)
            .collect();
        // `multi --reverse` dreht die gespeicherte Reihenfolge um und setzt den
        // Laptop erst danach ein; so kommt dort genau das hier Gewählte heraus
        if self.reverse {
            perm.reverse();
        }
        (perm, laptop_position)
    }

    fn apply(self, config: &Config) {
        let order = self.order_string();
        let (perm, laptop_position) = self.to_store();
        let mut sorted_externals: Vec<Option<&Monitor>> = vec![None; perm.len()];
        for entry in self.entries.iter().filter(|e| !e.is_laptop()) {
            sorted_externals[entry.label.to_digit(10).unwrap() as usize - 1] = Some(&entry.monitor);
        }
        let sorted_externals: Vec<&Monitor> = sorted_externals.into_iter().flatten().collect();
        // Ohne Laptop-Bildschirm die gespeicherte Laptop-Stelle nicht überschreiben
        order::save_order(&sorted_externals, &perm, laptop_position);

        let mut monitors: Vec<(Monitor, MonitorType)> = self
            .entries
            .into_iter()
            .map(|e| {
                let r#type = match (e.is_laptop(), e.off) {
                    (true, true) => MonitorType::Disabled,
                    (true, false) => MonitorType::Sub,
                    (false, _) => MonitorType::Main,
                };
                (e.monitor, r#type)
            })
            .collect();
        crate::write_monitor_configs(&mut monitors, config);
        println!("Anordnung übernommen: {order}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing;

    fn app() -> App {
        // Absichtlich nicht nach Position sortiert: B steht links, Laptop rechts
        App::new(
            parsing::parse_monitors(
                "Monitor eDP-1 (ID 0):
\t1920x1200@120.00000 at 5120x0
\tdescription: Laptop Panel
\tavailableModes: 2880x1800@120.00Hz
Monitor DP-5 (ID 1):
\t2560x1440@60.00000 at 2560x0
\tdescription: Monitor A
\tavailableModes: 2560x1440@60.00Hz
Monitor DP-6 (ID 2):
\t2560x1440@60.00000 at 0x0
\tdescription: Monitor B
\tavailableModes: 2560x1440@60.00Hz",
            ),
            None,
            false,
        )
    }

    #[test]
    fn shows_current_arrangement() {
        // A ist "1", B ist "2" (nach Beschreibung sortiert), Anordnung nach x-Position
        assert_eq!(app().order_string(), "2 1 L");
    }

    #[test]
    fn detects_unconfigured_monitors() {
        let monitors = app()
            .entries
            .into_iter()
            .map(|e| e.monitor)
            .collect::<Vec<_>>();
        let all = r#"output = "eDP-1", output = "DP-5", output = "DP-6","#;
        assert!(all_configured(&monitors, all));
        assert!(!all_configured(&monitors, r#"output = "eDP-1","#));
    }

    #[test]
    fn start_order_wins_over_positions() {
        let monitors = app()
            .entries
            .into_iter()
            .map(|e| e.monitor)
            .collect::<Vec<_>>();
        let order = ["eDP-1", "DP-5", "DP-6"].map(String::from);
        let app = App::new(monitors, Some(&order), false);
        assert_eq!(app.order_string(), "L 1 2");
        assert_eq!(app.initial, vec!['L', '1', '2']);
        assert!(app.message.is_some());
    }

    /// Was `multi` (siehe switch_to_multi) aus dem Gespeicherten macht, als Labels
    fn as_multi_would(perm: &[usize], laptop: Option<usize>, reverse: bool) -> String {
        let mut order: Vec<char> = perm
            .iter()
            .map(|&i| char::from_digit(i as u32 + 1, 10).unwrap())
            .collect();
        if reverse {
            order.reverse();
        }
        let len = order.len();
        order.insert(laptop.unwrap_or(len).min(len), LAPTOP_LABEL);
        labels_string(order.into_iter())
    }

    #[test]
    fn multi_reproduces_arrangement() {
        for reverse in [false, true] {
            for typed in ["L12", "1L2", "21L", "2L1"] {
                let monitors = app().entries.into_iter().map(|e| e.monitor).collect();
                let mut app = App::new(monitors, None, reverse);
                typed.chars().for_each(|c| app.type_label(c));
                let (perm, laptop) = app.to_store();
                assert_eq!(
                    as_multi_would(&perm, laptop, reverse),
                    app.order_string(),
                    "reverse={reverse} typed={typed}"
                );
            }
        }
    }

    #[test]
    fn enter_with_partial_input_does_not_apply() {
        let mut app = app();
        app.type_label('L');
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.handle_key(enter).is_none());
        assert!(app.message.as_deref().unwrap().contains("2 1"));
        assert_eq!(app.typed, vec!['L']);
    }

    #[test]
    fn ctrl_letters_are_not_typed() {
        let mut app = app();
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert!(app.typed.is_empty());
    }

    #[test]
    fn disabled_monitor_counts_as_configured() {
        // Zugeklappter Laptop: deaktiviert, steht aber in der Config
        let monitors = parsing::parse_monitors(
            "Monitor eDP-1 (ID 0):
\t2880x1800@120.00000 at 0x0
\tdisabled: true
\tavailableModes: 2880x1800@120.00Hz",
        );
        assert!(all_configured(&monitors, r#"output = "eDP-1","#));
    }

    #[test]
    fn typing_reorders() {
        let mut app = app();
        for c in ['l', '1', '2'] {
            app.type_label(c.to_ascii_uppercase());
        }
        assert_eq!(app.order_string(), "L 1 2");
        assert!(app.typed.is_empty());
    }

    #[test]
    fn typing_rejects_unknown_and_duplicates() {
        let mut app = app();
        app.type_label('3');
        app.type_label('L');
        app.type_label('L');
        assert_eq!(app.typed, vec!['L']);
        assert!(app.message.is_some());
    }

    #[test]
    fn shift_moves_selected_monitor() {
        let mut app = app();
        app.step(1, true);
        assert_eq!(app.order_string(), "1 2 L");
        assert_eq!(app.selected, 1);
        // Die alte Anordnung bleibt zum Vergleich erhalten
        assert_eq!(app.initial, vec!['2', '1', 'L']);
        assert!(app.is_changed());
        app.step(-1, true);
        assert!(!app.is_changed());
    }
}
