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

use std::cell::Cell;
use std::io::IsTerminal;
use std::ops::Deref;
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::domain::{Alignment, Scale, auto_scale};
use crate::overlay::{self, Overlay};
use crate::{CURRENT_CONF, Direction, MonitorType, config::Config, domain::Monitor, order};

const LAPTOP_LABEL: char = 'L';
/// Kleinste Höhe, bei der das TUI noch sinnvoll zeichnet
const MIN_HEIGHT: u16 = 16;
/// Kleinste Höhe einer Monitor-Box (Rahmen plus 3 Zeilen)
const BOX_MIN: u32 = 5;

fn labels_string(labels: impl Iterator<Item = char>) -> String {
    labels.map(String::from).collect::<Vec<_>>().join(" ")
}

struct Entry {
    label: char,
    monitor: Monitor,
    /// Bleibt ausgeschaltet (zugeklappter Laptop am Dock)
    off: bool,
    /// Gewählter Scale (beim Start geladen, gespeichert erst mit Enter)
    scale: Scale,
    /// Scale beim Start, zum Vergleich für "geändert"
    initial_scale: Scale,
}

impl Entry {
    fn is_laptop(&self) -> bool {
        self.label == LAPTOP_LABEL
    }

    /// Native Auflösung in Pixeln
    fn native_size(&self) -> (u32, u32) {
        self.monitor.native_size().unwrap_or((1920, 1080))
    }

    /// Größe auf dem Bildschirm in logischen Pixeln (mit dem gewählten Scale)
    fn logical_size(&self) -> (u32, u32) {
        let (w, h) = self.native_size();
        self.scale.logical(w, h)
    }

    fn auto(&self) -> Scale {
        auto_scale(&self.monitor)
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
    /// Ausrichtung des Monitor-Satzes (gespeichert erst mit Enter)
    alignment: Alignment,
    initial_alignment: Alignment,
    config: Config,
    preview: Preview,
    /// Von SIGHUP/SIGTERM gesetzt: abbrechen wie mit Esc
    stop: Arc<AtomicBool>,
}

/// Wie lange keine Taste kommen darf, bevor die Vorschau gesendet wird
const DEBOUNCE: Duration = Duration::from_millis(150);

/// Schickt Monitor-Blöcke an Hyprland (austauschbar, damit Tests nichts senden)
type Sender = Box<dyn FnMut(&str) -> Result<(), String>>;

struct Preview {
    send: Sender,
    /// Zuletzt gesendete (oder beim Start geltende) Blöcke
    last_sent: Option<String>,
    /// Wurde schon einmal etwas versucht zu senden? Dann muss `reload` zurücksetzen.
    dirty: Rc<Cell<bool>>,
    /// Einmaliger Hinweis schon gezeigt
    hinted: bool,
}

impl Preview {
    fn new(send: Sender, dirty: Rc<Cell<bool>>) -> Self {
        Self {
            send,
            last_sent: None,
            dirty,
            hinted: false,
        }
    }
}

/// Stellt beim Verlassen (auch bei Panic) den Startzustand wieder her, wenn
/// vorgeschaut, aber nicht übernommen wurde
struct ReloadGuard {
    dirty: Rc<Cell<bool>>,
    reload: Box<dyn FnMut()>,
}

impl Drop for ReloadGuard {
    fn drop(&mut self) {
        if self.dirty.replace(false) {
            (self.reload)();
        }
    }
}

/// Wie lange noch auf weitere Tasten warten? `None`: nichts zu senden
fn debounce_remaining(pending_since: Option<Instant>, now: Instant) -> Option<Duration> {
    pending_since.map(|since| DEBOUNCE.saturating_sub(now.saturating_duration_since(since)))
}

/// Adresse des gerade fokussierten Fensters (das Terminal) aus `hyprctl activewindow -j`
fn active_window_address() -> Option<String> {
    let out = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
        .ok()?;
    parse_address(&String::from_utf8_lossy(&out.stdout))
}

/// Nur `0x` + Hex, weil die Adresse in einen Lua-String kommt
fn parse_address(json: &str) -> Option<String> {
    let rest = json.split("\"address\":").nth(1)?.trim_start();
    let address = rest.strip_prefix('"')?.split('"').next()?;
    let hex = address.strip_prefix("0x")?;
    (!hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| address.to_owned())
}

/// Der echte Weg: `hyprctl eval`, danach das Terminal wieder fokussieren
/// (`follow_mouse` könnte den Fokus sonst auf ein anderes Fenster verschoben haben)
fn hyprctl_sender(terminal: Option<String>) -> Sender {
    Box::new(move |blocks| {
        let out = Command::new("hyprctl")
            .args(["eval", blocks])
            .output()
            .map_err(|e| format!("hyprctl nicht ausführbar: {e}"));
        if let Some(address) = &terminal {
            let _ = Command::new("hyprctl")
                .args([
                    "dispatch",
                    &format!("hl.dsp.focus({{ window = \"address:{address}\" }})"),
                ])
                .output();
        }
        let out = out?;
        if out.status.success() {
            Ok(())
        } else {
            let text = String::from_utf8_lossy(&out.stdout);
            let text = if text.trim().is_empty() {
                String::from_utf8_lossy(&out.stderr)
            } else {
                text
            };
            Err(text.trim().to_owned())
        }
    })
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

    let alignment = order::stored_alignment(&order::externals_of(&monitors));
    let mut app = App::new(
        monitors,
        start_order.as_deref(),
        reverse,
        alignment,
        order::stored_scale,
    );
    // Zugeklappten Laptop nicht einschalten, sondern aus lassen und anzeigen
    let any_external = app.entries.iter().any(|e| !e.is_laptop());
    for entry in app.entries.iter_mut().filter(|e| e.is_laptop()) {
        entry.off = crate::laptop_should_be_off(&entry.monitor, any_external);
    }

    // Vor ratatui::init anlegen, damit der Guard nach dem Terminal aufräumt
    let dirty = Rc::new(Cell::new(false));
    let reload_ok = Rc::new(Cell::new(true));
    let guard = ReloadGuard {
        dirty: dirty.clone(),
        reload: Box::new({
            let reload_ok = reload_ok.clone();
            move || {
                reload_ok.set(
                    Command::new("hyprctl")
                        .arg("reload")
                        .output()
                        .is_ok_and(|o| o.status.success()),
                )
            }
        }),
    };
    // SIGHUP (Terminal geschlossen) und SIGTERM beenden sonst ohne Aufräumen
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGHUP, signal_hook::consts::SIGTERM] {
        let _ = signal_hook::flag::register(signal, stop.clone());
    }
    app.config = config.clone();
    app.stop = stop;
    app.preview = Preview::new(hyprctl_sender(active_window_address()), dirty.clone());
    app.arm_preview();
    let mut terminal = ratatui::init();
    // Erst nach ratatui::init, das selbst einen Panic-Hook setzt: Panics im
    // Overlay-Thread dürfen das Terminal nicht zurücksetzen
    overlay::silence_overlay_panics();
    // Nummern auf den Monitoren standardmäßig an (eigener Thread, siehe overlay.rs)
    app.toggle_overlay();
    let outcome = app.event_loop(&mut terminal);
    ratatui::restore();

    match outcome {
        Outcome::Apply => {
            app.apply();
            // Die Vorschau gilt jetzt, kein Reload (erst nach erfolgreichem Schreiben)
            dirty.set(false);
        }
        Outcome::Cancel if dirty.get() => {
            drop(guard);
            if reload_ok.get() {
                println!("Verworfen, Startzustand wiederhergestellt")
            } else {
                println!(
                    "Verworfen, aber hyprctl reload ist fehlgeschlagen – bitte „hyprctl reload“ selbst ausführen"
                )
            }
        }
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
    /// `stored_scale`: gespeicherter Scale eines Monitors (auch ein unpassender)
    fn new(
        monitors: Vec<Monitor>,
        start_order: Option<&[String]>,
        reverse: bool,
        alignment: Alignment,
        stored_scale: impl Fn(&Monitor) -> Option<Scale>,
    ) -> Self {
        let (laptops, mut externals): (Vec<_>, Vec<_>) =
            monitors.into_iter().partition(|m| m.is_laptop());
        // Wie in switch_to_multi: nur das erste Panel ist "der Laptop", weitere
        // (z.B. zwei Panels) werden wie externe Monitore behandelt
        let mut laptops = laptops.into_iter();
        let laptop = laptops.next();
        externals.extend(laptops);
        order::sort_externals(&mut externals);

        let mut mismatch = Vec::new();
        let mut entry = |label: char, monitor: Monitor| {
            let (scale, rejected) = order::resolve_scale(&monitor, stored_scale(&monitor));
            if rejected {
                mismatch.push(format!(
                    "Gespeicherter Scale für {label} passt nicht zur Auflösung, nehme auto ({scale})"
                ));
            }
            Entry {
                label,
                monitor,
                off: false,
                scale,
                initial_scale: scale,
            }
        };
        let mut entries: Vec<Entry> = externals
            .into_iter()
            .zip('1'..='9')
            .map(|(monitor, label)| entry(label, monitor))
            .collect();
        if let Some(laptop) = laptop {
            entries.push(entry(LAPTOP_LABEL, laptop));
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
            alignment,
            initial_alignment: alignment,
            config: Config::default(),
            preview: Preview::new(Box::new(|_| Ok(())), Rc::default()),
            message: None,
            stop: Arc::default(),
        };
        let messages: Vec<String> = start_order
            .map(|_| "Noch nicht alle Monitore konfiguriert: Startanordnung angewendet".to_owned())
            .into_iter()
            .chain(mismatch)
            .collect();
        app.message = (!messages.is_empty()).then(|| messages.join("; "));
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
            || self.entries.iter().any(|e| e.scale != e.initial_scale)
            || self.alignment != self.initial_alignment
    }

    /// Zählt die Ausrichtung? Nicht, wenn nur ein Monitor eingeschaltet ist.
    fn alignment_matters(&self) -> bool {
        self.entries.iter().filter(|e| !e.off).count() > 1
    }

    /// Größte logische Höhe der eingeschalteten Monitore
    fn max_height(&self) -> u32 {
        self.entries
            .iter()
            .filter(|e| !e.off)
            .map(|e| e.logical_size().1)
            .max()
            .unwrap_or(1)
            .max(1)
    }

    /// Scale des ausgewählten Monitors eine Stufe weiter (`delta` = ±1);
    /// an den Enden der Liste bleibt er stehen.
    fn change_scale(&mut self, delta: isize) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        let (w, h) = entry.native_size();
        let valid = Scale::valid_scales(w, h);
        let pos = valid.partition_point(|s| *s < entry.scale);
        let target = if delta < 0 {
            pos.checked_sub(1)
        } else {
            let next = pos + usize::from(valid.get(pos) == Some(&entry.scale));
            (next < valid.len()).then_some(next)
        };
        let label = entry.label;
        let Some(&scale) = target.and_then(|i| valid.get(i)) else {
            let (word, end) = if delta < 0 {
                ("kleinster", valid.first())
            } else {
                ("größter", valid.last())
            };
            let shown = end.map_or(entry.scale, |s| *s);
            self.message = Some(format!("{label}: {word} Scale ({shown})"));
            return;
        };
        entry.scale = scale;
        self.after_scale_change();
    }

    /// Ausgewählten Monitor auf den automatischen Wert zurücksetzen
    fn reset_scale(&mut self) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.scale != entry.auto() {
            entry.scale = entry.auto();
            self.after_scale_change();
        }
    }

    fn after_scale_change(&mut self) {
        let entry = &self.entries[self.selected];
        self.message = entry.off.then(|| {
            format!(
                "{} ist aus, Scale gilt beim nächsten Einschalten",
                entry.label
            )
        });
    }

    /// Ausrichtung wechseln: `up` = Richtung "oben bündig"; an den Enden bleibt sie.
    fn change_alignment(&mut self, up: bool) {
        if !self.alignment_matters() {
            self.message = Some("Nur ein Monitor: Ausrichtung entfällt".to_owned());
            return;
        }
        const ALL: [Alignment; 3] = [Alignment::Top, Alignment::Center, Alignment::Bottom];
        let i = ALL.iter().position(|a| *a == self.alignment).unwrap_or(0);
        match (i, up) {
            (0, true) => self.message = Some("Schon oben bündig".to_owned()),
            (2, false) => self.message = Some("Schon unten bündig".to_owned()),
            (_, true) => self.alignment = ALL[i - 1],
            (_, false) => self.alignment = ALL[i + 1],
        }
    }

    fn event_loop(&mut self, terminal: &mut DefaultTerminal) -> Outcome {
        // Seit wann gibt es eine ungesendete Änderung? (Entprellen)
        let mut pending: Option<Instant> = None;
        loop {
            if self.stop.load(Ordering::Relaxed) || terminal.draw(|frame| self.draw(frame)).is_err()
            {
                return Outcome::Cancel;
            }
            // Immer mit Timeout, damit SIGHUP/SIGTERM bemerkt werden
            let wait = debounce_remaining(pending, Instant::now());
            match event::poll(wait.unwrap_or(Duration::from_millis(250))) {
                Err(_) => return Outcome::Cancel,
                Ok(false) => {
                    if wait.is_some() {
                        self.flush_preview();
                        pending = None;
                    }
                    continue;
                }
                Ok(true) => {}
            }
            match event::read() {
                Err(_) => return Outcome::Cancel,
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                    if let Some(outcome) = self.handle_key(key) {
                        if matches!(outcome, Outcome::Apply) {
                            // Live-Zustand = das, was gleich gespeichert wird
                            self.flush_preview();
                        }
                        return outcome;
                    }
                    pending = Some(Instant::now());
                }
                Ok(_) => {}
            }
        }
    }

    /// Schickt die Monitor-Blöcke an Hyprland, wenn sie sich seit dem letzten
    /// Senden geändert haben
    fn flush_preview(&mut self) {
        let blocks = self.blocks();
        if self.preview.last_sent.as_deref() == Some(blocks.as_str()) {
            return;
        }
        self.preview.dirty.set(true);
        match (self.preview.send)(&blocks) {
            Ok(()) => {
                self.preview.last_sent = Some(blocks);
                if !self.preview.hinted {
                    self.preview.hinted = true;
                    self.message = Some(
                        "Vorschau aktiv – Enter übernimmt, Esc stellt den Startzustand wieder her"
                            .to_owned(),
                    );
                }
            }
            Err(err) => {
                self.message = Some(format!(
                    "Vorschau fehlgeschlagen: {err} – Enter speichert trotzdem"
                ));
            }
        }
    }

    /// Die Blöcke für den aktuellen Zustand (wie sie in die Config kämen)
    fn blocks(&self) -> String {
        let (mut monitors, scale_of) = self.monitors_and_scales();
        crate::render_monitor_blocks(&mut monitors, &self.config, self.alignment, scale_of)
    }

    /// Ab jetzt zählt der aktuelle Zustand als schon gesendet (= Startzustand)
    fn arm_preview(&mut self) {
        self.preview.last_sent = Some(self.blocks());
    }

    fn monitors_and_scales(
        &self,
    ) -> (Vec<(Monitor, MonitorType)>, impl Fn(&Monitor) -> Scale + '_) {
        let monitors = self
            .entries
            .iter()
            .map(|e| {
                let r#type = match (e.is_laptop(), e.off) {
                    (true, true) => MonitorType::Disabled,
                    (true, false) => MonitorType::Sub,
                    (false, _) => MonitorType::Main,
                };
                (e.monitor.clone(), r#type)
            })
            .collect();
        (monitors, |m: &Monitor| {
            self.entries
                .iter()
                .find(|e| e.monitor.name() == m.name())
                .map(|e| e.scale)
                .expect("entry for every monitor")
        })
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
            KeyCode::Char('+' | '=') => self.change_scale(1),
            KeyCode::Char('-') => self.change_scale(-1),
            KeyCode::Char('a') => self.reset_scale(),
            KeyCode::Up => self.change_alignment(true),
            KeyCode::Down => self.change_alignment(false),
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
        let area = frame.area();
        if area.height < MIN_HEIGHT {
            let text = format!(
                "Fenster zu klein (mind. {MIN_HEIGHT} Zeilen) – „-“ verkleinert den Scale, Esc stellt zurück"
            );
            frame.render_widget(
                Paragraph::new(text).centered().wrap(Wrap { trim: true }),
                area,
            );
            return;
        }
        // Platz für die Reihen: zuerst die "Neu"-Reihe (mindestens 5, höchstens 12
        // Zeilen), die "Vorher"-Reihe nur dann hoch, wenn danach noch Platz bleibt
        let free = area.height - 8;
        let old_height = if free >= 6 + 5 { 6 } else { 3 };
        let new_height = (free - old_height).min(12);
        let [input, old_title, old_row, new_title, new_row, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Length(old_height),
            Constraint::Length(1),
            Constraint::Length(new_height),
            Constraint::Length(4),
        ])
        .flex(Flex::Center)
        .areas(area);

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
        // Mit dem Scale, den Hyprland gerade benutzt, damit der Vergleich stimmt
        let old_widths: Vec<u32> = old
            .iter()
            .map(|e| {
                let (w, h) = e.native_size();
                e.monitor
                    .current_scale()
                    .unwrap_or_else(|| e.auto())
                    .logical(w, h)
                    .0
            })
            .collect();
        for (entry, rect) in old.iter().zip(Self::row_rects(old_row, &old_widths)) {
            let mode = entry.monitor.native_mode().map(|m| m.to_string());
            let mut lines = vec![
                Line::from(entry.monitor.name().bold()),
                Line::from(mode.unwrap_or_default().dim()),
            ];
            if !entry.is_laptop() {
                lines.push(Line::from(entry.monitor.identity().dim()));
            }
            // Die alte Anordnung nur zum Vergleich, daher gedämpft
            Self::draw_box(
                frame,
                rect,
                entry,
                Color::DarkGray,
                BorderType::Rounded,
                lines,
            );
        }

        let state = if self.is_changed() {
            "  geändert".yellow()
        } else {
            "  unverändert".dim()
        };
        let mut new_line = vec!["Neu  ".dim(), self.order_string().bold()];
        if self.alignment_matters() {
            let name = self.alignment_name();
            new_line.push("  ·  ".dim());
            if self.all_same_height() {
                new_line.push(format!("{name} (alle gleich hoch)").dim());
            } else {
                new_line.push(name.into());
            }
        }
        new_line.push(state);
        frame.render_widget(Paragraph::new(Line::from(new_line)).centered(), new_title);
        self.draw_new_row(frame, new_row);

        let help = vec![
            Line::default(),
            Line::from("←/→ auswählen   Shift+←/→ oder Leertaste+←/→ verschieben".dim()),
            Line::from("+/- Scale   a auto   ↑/↓ Ausrichtung   L, 1, 2, … tippen".dim()),
            Line::from(vec![
                "Enter übernehmen   Esc/q verwerfen   ".dim(),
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

    /// Nur die Scales, die vom automatischen Wert abweichen (nur die werden gespeichert)
    fn custom_scales(&self) -> Vec<(char, Scale)> {
        self.entries
            .iter()
            .filter(|e| e.scale != e.auto())
            .map(|e| (e.label, e.scale))
            .collect()
    }

    fn alignment_name(&self) -> &'static str {
        match self.alignment {
            Alignment::Top => "oben bündig",
            Alignment::Center => "mittig",
            Alignment::Bottom => "unten bündig",
        }
    }

    /// Haben alle eingeschalteten Monitore dieselbe logische Höhe?
    fn all_same_height(&self) -> bool {
        let max = self.max_height();
        self.entries
            .iter()
            .filter(|e| !e.off)
            .all(|e| e.logical_size().1 == max)
    }

    /// Eine Fläche pro Monitor, nebeneinander und proportional zur Breite
    fn row_rects(area: Rect, widths: &[u32]) -> Vec<Rect> {
        let constraints = widths
            .iter()
            .map(|w| Constraint::Fill((w / 160).max(1) as u16));
        Layout::horizontal(constraints)
            .spacing(1)
            .horizontal_margin(2)
            .split(area)
            .to_vec()
    }

    /// Die "Neu"-Reihe: Höhe proportional zur logischen Höhe, Lage nach Ausrichtung
    fn draw_new_row(&self, frame: &mut Frame, area: Rect) {
        let widths: Vec<u32> = self.entries.iter().map(|e| e.logical_size().0).collect();
        let max = self.max_height();
        let full = u32::from(area.height);
        for (i, (entry, rect)) in self
            .entries
            .iter()
            .zip(Self::row_rects(area, &widths))
            .enumerate()
        {
            let (_, h) = entry.logical_size();
            let (height, offset) = if entry.off {
                (BOX_MIN.min(full), 0)
            } else {
                let mut height = (full * h + max / 2) / max;
                // Kleinere Monitore mindestens 2 Zeilen kürzer, sonst sähen
                // "mittig" und "oben bündig" gleich aus
                if h < max {
                    height = height.min(full.saturating_sub(2));
                }
                let height = height.max(BOX_MIN).min(full);
                (height, self.alignment.y(full, height))
            };
            let rect = Rect {
                y: area.y + offset as u16,
                height: height as u16,
                ..rect
            };

            let (color, border) = match (i == self.selected, self.grabbed) {
                (true, true) => (Color::Green, BorderType::Double),
                (true, false) => (Color::Yellow, BorderType::Thick),
                _ => (Color::Reset, BorderType::Rounded),
            };
            let lines = if entry.off {
                vec![
                    Line::from(entry.monitor.name().dim()),
                    Line::from("aus (Deckel zu)".yellow().dim()),
                ]
            } else {
                let (w, h) = entry.native_size();
                let (lw, lh) = entry.scale.logical(w, h);
                let auto = entry.auto();
                let auto_line = if entry.scale == auto {
                    Line::from("(auto)".dim())
                } else {
                    Line::from(format!("auto: {auto}").dim())
                };
                let mut lines = vec![
                    Line::from(format!("×{} → {lw}x{lh}", entry.scale).bold()),
                    auto_line,
                    Line::from(entry.monitor.name().bold()),
                ];
                if !entry.is_laptop() {
                    lines.push(Line::from(entry.monitor.identity().dim()));
                }
                lines
            };
            let color = if entry.off { Color::DarkGray } else { color };
            Self::draw_box(frame, rect, entry, color, border, lines);
        }
    }

    fn draw_box(
        frame: &mut Frame,
        area: Rect,
        entry: &Entry,
        color: Color,
        border: BorderType,
        lines: Vec<Line>,
    ) {
        let title = if entry.is_laptop() {
            " L · Laptop ".to_owned()
        } else {
            format!(" {} ", entry.label)
        };
        let block = Block::bordered()
            .border_type(border)
            .border_style(Style::new().fg(color))
            .title(Line::from(title).centered().add_modifier(Modifier::BOLD));
        frame.render_widget(Paragraph::new(lines).centered().block(block), area);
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

    fn apply(self) {
        let mut summary = vec![self.order_string()];
        if self.alignment_matters() {
            summary.push(self.alignment_name().to_owned());
        }
        for (label, scale) in self.custom_scales() {
            summary.push(format!("{label} ×{scale}"));
        }
        let order = summary.join(" · ");
        let (perm, laptop_position) = self.to_store();
        let mut sorted_externals: Vec<Option<&Monitor>> = vec![None; perm.len()];
        for entry in self.entries.iter().filter(|e| !e.is_laptop()) {
            sorted_externals[entry.label.to_digit(10).unwrap() as usize - 1] = Some(&entry.monitor);
        }
        let sorted_externals: Vec<&Monitor> = sorted_externals.into_iter().flatten().collect();
        // Ohne Laptop-Bildschirm die gespeicherte Laptop-Stelle nicht überschreiben
        order::save_order(&sorted_externals, &perm, laptop_position);
        // Scales nur als Abweichung vom automatischen Wert (set_scale löscht sonst)
        // und nur für geänderte, damit ein gerade unpassender gespeicherter Wert bleibt
        for e in self.entries.iter().filter(|e| e.scale != e.initial_scale) {
            order::set_scale(&e.monitor, e.scale);
        }
        let externals: Vec<Monitor> = sorted_externals.iter().map(|m| (*m).clone()).collect();
        if !externals.is_empty() {
            order::save_alignment(&externals, self.alignment);
        }
        let (mut monitors, scale_of) = self.monitors_and_scales();
        crate::write_monitor_configs_with(&mut monitors, &self.config, self.alignment, scale_of);
        println!("Übernommen: {order}");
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
            Alignment::Top,
            |_| None,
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
        let app = App::new(monitors, Some(&order), false, Alignment::Top, |_| None);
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
                let mut app = App::new(monitors, None, reverse, Alignment::Top, |_| None);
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

    const DOCK: &str = "Monitor eDP-1 (ID 0):
\t2880x1800@120.00000 at 5120x0
\tdescription: Laptop Panel
\tavailableModes: 2880x1800@120.00Hz
Monitor DP-5 (ID 1):
\t3840x2160@60.00000 at 2560x0
\tdescription: Monitor A
\tphysical size (mm): 598x336
\tavailableModes: 3840x2160@60.00Hz
Monitor DP-6 (ID 2):
\t1920x1080@60.00000 at 0x0
\tdescription: Monitor B
\tavailableModes: 1920x1080@60.00Hz";

    fn with(text: &str) -> App {
        App::new(
            parsing::parse_monitors(text),
            None,
            false,
            Alignment::Top,
            |_| None,
        )
    }

    fn dock() -> App {
        with(DOCK)
    }

    fn key(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Zeichnet in ein Terminal der Größe w x h, eine Zeichenkette pro Zeile
    fn render(app: &App, w: u16, h: u16) -> Vec<String> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    /// Zeile, in der die Box mit diesem Titel (zuletzt im Bild, also "Neu") oben beginnt
    fn top_of(lines: &[String], title: &str) -> usize {
        lines.iter().rposition(|l| l.contains(title)).unwrap()
    }

    #[test]
    fn scale_keys_stop_at_ends() {
        let mut app = dock();
        // Ausgewählt ist Eintrag 0: "2" (1080p, auto 1)
        assert_eq!(app.entries[app.selected].label, '2');
        assert_eq!(app.entries[0].scale, Scale::ONE);
        key(&mut app, KeyCode::Char('-'));
        assert_eq!(app.entries[0].scale, Scale::ONE);
        assert_eq!(app.message.as_deref(), Some("2: kleinster Scale (1)"));
        key(&mut app, KeyCode::Char('+'));
        assert!(app.entries[0].scale > Scale::ONE);
        assert_eq!(app.message, None);
        assert!(app.is_changed());
        for _ in 0..200 {
            key(&mut app, KeyCode::Char('='));
        }
        assert_eq!(app.entries[0].scale, Scale(360));
        assert_eq!(app.message.as_deref(), Some("2: größter Scale (3)"));
        // a: zurück auf auto, danach ist nichts mehr geändert und nichts zu speichern
        key(&mut app, KeyCode::Char('a'));
        assert_eq!(app.entries[0].scale, Scale::ONE);
        assert!(!app.is_changed());
        assert!(app.custom_scales().is_empty());
    }

    #[test]
    fn only_custom_scales_are_stored() {
        let mut app = dock();
        key(&mut app, KeyCode::Right);
        // "1" ist 4K mit auto 1.67
        assert_eq!(app.entries[1].label, '1');
        assert_eq!(app.entries[1].scale, Scale(200));
        assert!(app.custom_scales().is_empty());
        key(&mut app, KeyCode::Char('-'));
        assert_eq!(app.custom_scales(), vec![('1', app.entries[1].scale)]);
        assert!(app.entries[1].scale < Scale(200));
    }

    #[test]
    fn alignment_keys_stop_at_ends() {
        let mut app = dock();
        key(&mut app, KeyCode::Up);
        assert_eq!(app.message.as_deref(), Some("Schon oben bündig"));
        key(&mut app, KeyCode::Down);
        assert_eq!(app.alignment, Alignment::Center);
        assert!(app.is_changed());
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Down);
        assert_eq!(app.alignment, Alignment::Bottom);
        assert_eq!(app.message.as_deref(), Some("Schon unten bündig"));
        key(&mut app, KeyCode::Up);
        key(&mut app, KeyCode::Up);
        assert!(!app.is_changed());
    }

    #[test]
    fn stored_scale_that_does_not_fit_falls_back_to_auto() {
        let app = App::new(
            parsing::parse_monitors(DOCK),
            None,
            false,
            Alignment::Top,
            |m| (m.name() == "DP-6").then_some(Scale(210)),
        );
        let message = app.message.as_deref().unwrap();
        assert!(message.contains("Gespeicherter Scale für 2 passt nicht"));
        assert_eq!(app.entries[0].scale, Scale::ONE);
    }

    #[test]
    fn rows_follow_alignment() {
        let mut app = dock();
        // 4K mit 1.67 = 2304 x 1296, Laptop 1440x900, 1080p 1920x1080
        let mut tops = Vec::new();
        for alignment in [Alignment::Top, Alignment::Center, Alignment::Bottom] {
            app.alignment = alignment;
            let lines = render(&app, 120, 30);
            tops.push((top_of(&lines, " 2 "), top_of(&lines, " 1 ")));
        }
        // "1" ist am höchsten, bleibt also immer an derselben Stelle
        assert_eq!(tops[0].1, tops[1].1);
        assert_eq!(tops[1].1, tops[2].1);
        // "2" rutscht nach unten
        assert!(tops[0].0 < tops[1].0 && tops[1].0 < tops[2].0, "{tops:?}");
        assert_eq!(tops[0].0, tops[0].1);
    }

    #[test]
    fn title_shows_alignment_and_hides_for_single_monitor() {
        let lines = render(&dock(), 120, 30);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Neu  2 1 L  ·  oben bündig  unverändert"))
        );
        let mut single = with(
            "Monitor DP-5 (ID 1):\n\t2560x1440@60.00000 at 0x0\n\tavailableModes: 2560x1440@60.00Hz",
        );
        let lines = render(&single, 120, 30);
        assert!(lines.iter().any(|l| l.contains("Neu  1  unverändert")));
        assert!(!lines.iter().any(|l| l.contains("bündig")));
        key(&mut single, KeyCode::Down);
        assert_eq!(
            single.message.as_deref(),
            Some("Nur ein Monitor: Ausrichtung entfällt")
        );
    }

    #[test]
    fn equal_heights_are_noted() {
        let app = with(
            "Monitor DP-5 (ID 1):\n\t2560x1440@60.00000 at 0x0\n\tdescription: A\n\tavailableModes: 2560x1440@60.00Hz\nMonitor DP-6 (ID 2):\n\t2560x1440@60.00000 at 0x0\n\tdescription: B\n\tavailableModes: 2560x1440@60.00Hz",
        );
        let lines = render(&app, 100, 30);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("oben bündig (alle gleich hoch)"))
        );
    }

    #[test]
    fn box_content_and_small_window() {
        let mut app = dock();
        key(&mut app, KeyCode::Right);
        key(&mut app, KeyCode::Char('-'));
        let text = render(&app, 120, 30).join("\n");
        assert!(text.contains("×1.67 → 2304x1296") || text.contains("×1.6 → 2400x1350"));
        assert!(text.contains("auto: 1.67"), "{text}");
        assert!(text.contains("(auto)"), "{text}");
        let small = render(&app, 120, 15).join("\n");
        assert!(
            small.contains(
                "Fenster zu klein (mind. 16 Zeilen) – „-“ verkleinert den Scale, Esc stellt zurück"
            ),
            "{small}"
        );
        let min = render(&app, 120, 16).join("\n");
        assert!(min.contains("Neu") && !min.contains("zu klein"), "{min}");
    }

    #[test]
    fn closed_laptop_gets_dimmed_box_on_top() {
        let mut app = dock();
        for e in app.entries.iter_mut().filter(|e| e.is_laptop()) {
            e.off = true;
        }
        app.alignment = Alignment::Bottom;
        let lines = render(&app, 120, 30);
        assert!(lines.join("\n").contains("aus (Deckel zu)"));
        assert_eq!(top_of(&lines, " L · Laptop "), top_of(&lines, " 1 "));
        // Scale-Änderung am ausgeschalteten Laptop bleibt erlaubt, mit Hinweis
        app.selected = app.entries.iter().position(Entry::is_laptop).unwrap();
        key(&mut app, KeyCode::Char('-'));
        assert_eq!(
            app.message.as_deref(),
            Some("L ist aus, Scale gilt beim nächsten Einschalten")
        );
    }

    /// App mit einem Sender, der nur aufschreibt, was gesendet würde
    fn previewing(app: App) -> (App, Rc<std::cell::RefCell<Vec<String>>>) {
        let sent = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = sent.clone();
        let mut app = app;
        app.preview = Preview::new(
            Box::new(move |blocks| {
                log.borrow_mut().push(blocks.to_owned());
                Ok(())
            }),
            Rc::default(),
        );
        app.arm_preview();
        (app, sent)
    }

    #[test]
    fn preview_sends_only_on_geometry_change() {
        let (mut app, sent) = previewing(dock());
        let app_start = app.blocks();
        // Nur Auswahl: gleiche Blöcke, nichts senden
        key(&mut app, KeyCode::Right);
        app.flush_preview();
        assert!(sent.borrow().is_empty());
        assert!(!app.preview.dirty.get());
        // Scale
        key(&mut app, KeyCode::Char('+'));
        app.flush_preview();
        assert_eq!(sent.borrow().len(), 1);
        assert!(sent.borrow()[0].contains("hl.monitor"));
        assert!(app.preview.dirty.get());
        assert!(
            app.message
                .as_deref()
                .unwrap()
                .starts_with("Vorschau aktiv")
        );
        // Unverändert: nicht noch einmal
        app.flush_preview();
        assert_eq!(sent.borrow().len(), 1);
        // Zurück auf den Startzustand wird auch gesendet (letztes Senden war anders)
        key(&mut app, KeyCode::Char('-'));
        app.flush_preview();
        assert_eq!(sent.borrow().len(), 2);
        assert_eq!(sent.borrow().last(), Some(&app_start));
        key(&mut app, KeyCode::Char('+'));
        app.flush_preview();
        assert_eq!(sent.borrow().len(), 3);
        // Ausrichtung
        key(&mut app, KeyCode::Down);
        app.flush_preview();
        assert_eq!(sent.borrow().len(), 4);
        // Reihenfolge verschieben
        key(&mut app, KeyCode::Left);
        app.step(1, true);
        app.flush_preview();
        assert_eq!(sent.borrow().len(), 5);
    }

    #[test]
    fn preview_waits_for_complete_typed_order() {
        let (mut app, sent) = previewing(dock());
        let labels: Vec<char> = app.entries.iter().map(|e| e.label).collect();
        for l in labels.iter().rev().take(labels.len() - 1) {
            key(&mut app, KeyCode::Char(*l));
            app.flush_preview();
        }
        assert!(sent.borrow().is_empty());
        key(&mut app, KeyCode::Char(labels[0]));
        app.flush_preview();
        assert_eq!(sent.borrow().len(), 1);
    }

    #[test]
    fn preview_error_is_shown_and_retried() {
        let mut app = dock();
        app.preview = Preview::new(Box::new(|_| Err("kaputt".to_owned())), Rc::default());
        app.arm_preview();
        key(&mut app, KeyCode::Char('+'));
        app.flush_preview();
        assert_eq!(
            app.message.as_deref(),
            Some("Vorschau fehlgeschlagen: kaputt – Enter speichert trotzdem")
        );
        // nicht als gesendet gemerkt
        assert_ne!(app.preview.last_sent, Some(app.blocks()));
        assert!(app.preview.dirty.get());
    }

    #[test]
    fn preview_matches_written_blocks() {
        let app = dock();
        let blocks = app.blocks();
        assert_eq!(blocks.matches("hl.monitor").count(), app.entries.len());
        assert!(!blocks.contains("hl.bind"));
    }

    #[test]
    fn debounce_waits_until_quiet() {
        let t = Instant::now();
        assert_eq!(debounce_remaining(None, t), None);
        assert_eq!(debounce_remaining(Some(t), t), Some(DEBOUNCE));
        assert_eq!(
            debounce_remaining(Some(t), t + Duration::from_millis(100)),
            Some(Duration::from_millis(50))
        );
        assert_eq!(
            debounce_remaining(Some(t), t + Duration::from_millis(400)),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn guard_reloads_only_when_previewed() {
        let reloads = Rc::new(Cell::new(0));
        let make = |dirty: Rc<Cell<bool>>| {
            let reloads = reloads.clone();
            ReloadGuard {
                dirty,
                reload: Box::new(move || reloads.set(reloads.get() + 1)),
            }
        };
        drop(make(Rc::new(Cell::new(false))));
        assert_eq!(reloads.get(), 0);
        drop(make(Rc::new(Cell::new(true))));
        assert_eq!(reloads.get(), 1);
        // Übernommen: run setzt dirty zurück
        let dirty = Rc::new(Cell::new(true));
        let guard = make(dirty.clone());
        dirty.set(false);
        drop(guard);
        assert_eq!(reloads.get(), 1);
    }

    #[test]
    fn parses_only_plain_hex_addresses() {
        assert_eq!(
            parse_address(r#"{"address": "0x5581ab12", "x": 1}"#).as_deref(),
            Some("0x5581ab12")
        );
        assert_eq!(parse_address(r#"{"address": "0x1\" }) evil"}"#), None);
        assert_eq!(parse_address(r#"{"address": "0x"}"#), None);
        assert_eq!(parse_address("Invalid"), None);
    }
}
