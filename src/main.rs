use clap::{Parser, ValueEnum};
use std::collections::BTreeSet;
use std::io::{BufWriter, Write};
use std::num::NonZeroUsize;
use std::ops::Deref;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::LazyLock;

mod arrange;
mod config;
mod domain;
mod order;
mod overlay;
mod parsing;
use domain::*;

use crate::config::Config;

static CONFIG_DIR: LazyLock<PathBuf> =
    LazyLock::new(|| dirs::config_dir().expect("could not determine config directory"));
static CURRENT_CONF: LazyLock<PathBuf> =
    LazyLock::new(|| CONFIG_DIR.join("hypr").join("current_conf.lua"));
static TMP_CURRENT_CONF: LazyLock<PathBuf> =
    LazyLock::new(|| CURRENT_CONF.with_added_extension("tmp"));

/// Simple CLI to configure the monitors (multi, next, prev or mirror)
#[derive(Parser)]
#[command(author, version, about)]
struct Cli {
    #[arg(value_enum)]
    mode: Mode,

    /// Nur für mirror: die wievielt-beste gemeinsame Auflösung (1 = beste, Standard)
    #[arg(long, short)]
    aufloesung: Option<NonZeroUsize>,

    #[arg(long, short)]
    reverse: bool,

    /// Wo der Laptop steht. Ohne Angabe: die mit `arrange` gespeicherte Stelle,
    /// sonst rechts.
    #[arg(long, value_enum)]
    direction: Option<Direction>,
}

#[derive(ValueEnum, Clone)]
enum Mode {
    Multi,
    /// Wie multi, aber schaltet die externen Monitore eine Anordnung weiter
    Next,
    /// Wie multi, aber schaltet die externen Monitore eine Anordnung zurück
    Prev,
    /// Interaktiv anordnen: zeigt die aktuelle Anordnung und speichert die neue
    Arrange,
    Mirror,
}

fn main() {
    let cli = Cli::parse();
    // 1-basiert auf der Kommandozeile, 0-basiert intern
    let resolution_counter = cli.aufloesung.map_or(0, |r| r.get() - 1);
    let config = config::Config::parse_from_config_file();
    match cli.mode {
        Mode::Multi => {
            switch_to_multi(&config, cli.reverse, cli.direction, 0);
        }
        Mode::Next => {
            switch_to_multi(&config, cli.reverse, cli.direction, 1);
        }
        Mode::Prev => {
            switch_to_multi(&config, cli.reverse, cli.direction, -1);
        }
        Mode::Arrange => {
            arrange::run(&config, cli.reverse, cli.direction);
        }
        Mode::Mirror => {
            switch_to_mirror(&config, resolution_counter);
        }
    }
}

/// Liest die Monitore aus `hyprctl monitors all`. Kommt keiner zurück (z.B.
/// weil hyprctl nur eine Fehlermeldung liefert), mit Meldung abbrechen, bevor
/// irgendetwas geschrieben wird.
fn read_monitors(config: &Config) -> Vec<Monitor> {
    let output = parsing::hyprctl_monitors_all(config);
    let (monitors, without_modes): (Vec<_>, Vec<_>) = parsing::parse_monitors(&output)
        .into_iter()
        .partition(|m| m.native_mode().is_some());
    // Z.B. virtuelle Ausgänge (Sunshine, wayvnc): nichts, was man einstellen könnte
    for monitor in without_modes {
        eprintln!("Überspringe {} (keine Modi)", monitor.name());
    }
    if monitors.is_empty() {
        eprintln!("Keine Monitore gefunden. Ausgabe von hyprctl monitors all:\n{output}");
        std::process::exit(1);
    }
    monitors
}

/// Alle Monitore zeigen exakt das gleiche Bild: gleiche Auflösung (die beste,
/// die alle gemeinsam können), Skalierung 1, und alle spiegeln den Laptop
/// (bzw. den ersten Monitor, falls kein Laptop-Bildschirm da ist).
fn switch_to_mirror(config: &Config, resolution_counter: usize) {
    let all_monitors = read_monitors(config);
    // Zugeklappten Laptop nicht spiegeln, sondern aus lassen
    let any_external = all_monitors.iter().any(|m| !m.is_laptop());
    let (off, monitors): (Vec<_>, Vec<_>) = all_monitors
        .iter()
        .partition(|m| m.is_laptop() && laptop_should_be_off(m, any_external));
    let monitors: Vec<Monitor> = monitors.into_iter().cloned().collect();

    let common = common_modes(&monitors);
    let Some(&best) = common.get(resolution_counter) else {
        if common.is_empty() {
            eprintln!("Die Monitore haben keine gemeinsame Auflösung, spiegeln geht nicht.");
        } else {
            eprintln!(
                "Es gibt nur {} gemeinsame Auflösungen: {}",
                common.len(),
                common
                    .iter()
                    .map(|m| m.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        std::process::exit(1);
    };

    let main_monitor = monitors
        .iter()
        .find(|m| m.is_laptop())
        .unwrap_or(&monitors[0]);

    let file = std::fs::File::create(TMP_CURRENT_CONF.deref()).unwrap();
    let mut settings = BufWriter::new(file);

    writeln!(settings, "local monitor_list = {{").unwrap();
    writeln!(settings, "\t\"{}\",", main_monitor.name()).unwrap();
    writeln!(settings, "}}\n").unwrap();

    for monitor in monitors.iter() {
        let mut monitor_settings = MonitorSettings::new(monitor, best);
        if monitor.name() != main_monitor.name() {
            monitor_settings.mirror(main_monitor);
        }
        writeln!(settings, "{monitor_settings}").unwrap();
    }
    for monitor in off {
        let mut monitor_settings = MonitorSettings::new(monitor, best);
        monitor_settings.disable();
        writeln!(settings, "{monitor_settings}").unwrap();
    }

    write_workspace_rules(&mut settings, 1);

    drop(settings);
    std::fs::rename(TMP_CURRENT_CONF.deref(), CURRENT_CONF.deref()).unwrap();
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum MonitorType {
    /// Bekommt Workspaces
    Main,
    /// Keine eigenen Workspaces (der Laptop neben externen Monitoren)
    Sub,
    /// Ausgeschaltet (zugeklappter Laptop am Dock)
    Disabled,
}

/// Deckel zu? None, wenn das System es nicht verrät (z.B. Desktop).
fn lid_closed() -> Option<bool> {
    let entries = std::fs::read_dir("/proc/acpi/button/lid").ok()?;
    let mut closed = None;
    for entry in entries.flatten() {
        let state = std::fs::read_to_string(entry.path().join("state")).ok()?;
        closed = Some(closed.unwrap_or(false) || state.contains("closed"));
    }
    closed
}

/// Soll der Laptop-Bildschirm aus bleiben? Nur wenn externe Monitore da sind
/// (sonst wäre alles schwarz) und der Deckel zu ist. Verrät das System den
/// Deckel nicht, bleibt es, wie es ist: ausgeschaltet bleibt ausgeschaltet.
///
/// Direkt den Deckel zu fragen ist wichtig: sonst bliebe der Laptop nach dem
/// Aufklappen dauerhaft aus, weil jede neue Config ihn wieder ausschaltet.
pub fn laptop_should_be_off(laptop: &Monitor, any_external: bool) -> bool {
    any_external && lid_closed().unwrap_or_else(|| laptop.disabled())
}

/// all_monitors: Monitors in order from left to right.
/// main_monitors: Which of the monitors are main monitors?
pub fn write_monitor_configs(all_monitors: &mut [(Monitor, MonitorType)], config: &Config) {
    let externals = order::externals_of(all_monitors.iter().map(|(m, _)| m));
    let alignment = order::stored_alignment(&externals);
    write_monitor_configs_with(all_monitors, config, alignment, order::effective_scale);
}

/// Wie [`write_monitor_configs`], aber mit vorgegebener Ausrichtung und Scales
/// (das TUI schreibt, was es zeigt, nicht das, was auf der Platte steht)
pub fn write_monitor_configs_with(
    all_monitors: &mut [(Monitor, MonitorType)],
    config: &Config,
    alignment: Alignment,
    scale_of: impl Fn(&Monitor) -> Scale,
) {
    let file = std::fs::File::create(TMP_CURRENT_CONF.deref()).unwrap();
    let mut settings = BufWriter::new(file);
    render_monitor_configs(&mut settings, all_monitors, config, alignment, scale_of);
    drop(settings);
    std::fs::rename(TMP_CURRENT_CONF.deref(), CURRENT_CONF.deref()).unwrap();
}

/// Wendet `ignore_monitor_type` an und macht den einzigen aktiven Monitor zum Main
fn normalize_types(all_monitors: &mut [(Monitor, MonitorType)], config: &Config) {
    if config.ignore_monitor_type {
        all_monitors
            .iter_mut()
            .filter(|(_, monitor_type)| *monitor_type == MonitorType::Sub)
            .for_each(|(_, monitor_type)| *monitor_type = MonitorType::Main);
    }

    // Wenn wir nur einen aktiven Monitor haben, dann ist der main :)
    let mut active = all_monitors
        .iter_mut()
        .filter(|(_, monitor_type)| *monitor_type != MonitorType::Disabled);
    if let (Some(only), None) = (active.next(), active.next()) {
        only.1 = MonitorType::Main;
    }
}

/// Nur die `hl.monitor`-Blöcke, genau so wie sie in `current_conf.lua` stehen.
/// Die Live-Vorschau im TUI schickt diesen Text an Hyprland.
pub fn render_monitor_blocks(
    all_monitors: &mut [(Monitor, MonitorType)],
    config: &Config,
    alignment: Alignment,
    scale_of: impl Fn(&Monitor) -> Scale,
) -> String {
    normalize_types(all_monitors, config);
    render_blocks(all_monitors, alignment, scale_of)
}

fn render_blocks(
    all_monitors: &[(Monitor, MonitorType)],
    alignment: Alignment,
    scale_of: impl Fn(&Monitor) -> Scale,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut offset = 0;
    // Größte logische Höhe der eingeschalteten Monitore (für die Ausrichtung)
    let logical_size = |monitor: &Monitor| {
        let (w, h) = monitor.native_size().expect("monitor has modes");
        scale_of(monitor).logical(w, h)
    };
    let max_height = all_monitors
        .iter()
        .filter(|(_, t)| *t != MonitorType::Disabled)
        .map(|(m, _)| logical_size(m).1)
        .max()
        .unwrap_or(0);

    for (monitor, r#type) in all_monitors {
        // read_monitors lässt nur Monitore mit Modi durch
        let mode = monitor.native_mode().expect("monitor has modes");
        let mut monitor_settings = MonitorSettings::new(monitor, mode);
        if *r#type == MonitorType::Disabled {
            monitor_settings.disable();
            writeln!(out, "{monitor_settings}").unwrap();
            continue;
        }
        // Skalierung hängt am Panel, nicht daran, ob es Workspaces bekommt
        let scale = scale_of(monitor);
        monitor_settings.set_scale(scale.config_string());
        let (width, height) = logical_size(monitor);
        monitor_settings.set_position(offset, alignment.y(max_height, height));
        offset += width;
        writeln!(out, "{monitor_settings}").unwrap();
    }
    out
}

/// Schreibt Monitore, Workspace-Regeln und Keybinds (ohne Dateien anzufassen)
fn render_monitor_configs(
    settings: &mut impl Write,
    all_monitors: &mut [(Monitor, MonitorType)],
    config: &Config,
    alignment: Alignment,
    scale_of: impl Fn(&Monitor) -> Scale,
) {
    normalize_types(all_monitors, config);

    let mut main_monitor_counter = 0;
    writeln!(settings, "local monitor_list = {{").unwrap();
    for (monitor, _) in all_monitors
        .iter()
        .filter(|(_, monitor_typ)| *monitor_typ == MonitorType::Main)
    {
        writeln!(settings, "\t\"{}\",", monitor.name()).unwrap();
        main_monitor_counter += 1;
    }
    writeln!(settings, "}}\n").unwrap();

    write!(
        settings,
        "{}",
        render_blocks(all_monitors, alignment, scale_of)
    )
    .unwrap();

    write_workspace_rules(settings, main_monitor_counter);
}

/// Workspace-Regeln, Keybinds und Wallpaper-Binds für die ersten
/// `main_monitor_counter` Einträge aus `monitor_list`
fn write_workspace_rules(settings: &mut impl Write, main_monitor_counter: usize) {
    if main_monitor_counter == 0 {
        return;
    }
    let ranges = split_range(1..=10, main_monitor_counter);

    let mut moving_settings = String::new();
    let mut wallpaper_settings = String::new();

    for (monitor_idx, range) in ranges.enumerate() {
        let lua_monitor_idx = monitor_idx + 1;
        {
            use std::fmt::Write;
            writeln!(moving_settings, "-- Moving for monitor {monitor_idx}").unwrap();

            writeln!(wallpaper_settings, "-- Wallpaper for monitor {monitor_idx}").unwrap();
        }

        writeln!(settings, "-- Workspace rules for monitor {monitor_idx}").unwrap();

        let mut first = true;
        let range_start = *range.start();
        for workspace_idx in range {
            //
            //
            {
                let normal_key = workspace_idx % 10;
                // ALT+k: k-ter Workspace dieses Monitors (alle Monitore gleichzeitig)
                let alt_key = workspace_idx - range_start + 1;
                let alt_key_with_modulo = alt_key % 10;
                use std::fmt::Write;
                writeln!(
                    moving_settings,
                    r#"hl.bind(mainMod .. " + {normal_key}", hl.dsp.focus({{ workspace = "{workspace_idx}" }}))"#
                ).unwrap();
                writeln!(
                    moving_settings,
                    r#"hl.bind(mainMod .. " + SHIFT + {normal_key}", hl.dsp.window.move({{ workspace = "{workspace_idx}" }}))"#
                ).unwrap();
                writeln!(
                    moving_settings,
                    r#"hl.bind(mainMod .. " + ALT + {alt_key_with_modulo}", hl.dsp.focus({{ workspace = "{workspace_idx}" }}))"#
                ).unwrap();

                // Wallpaper
                let wallpaper_idx = ((alt_key - 1) % 5) + 1;
                writeln!(
                    wallpaper_settings,
                    r#"hl.bind(mainMod .. " + {normal_key}", hl.dsp.exec_cmd("hyprctl hyprpaper wallpaper \"" .. monitor_list[{lua_monitor_idx}] .. ", " .. wallpaper[{wallpaper_idx}] .. "\""))"#
                ).unwrap();
                writeln!(
                    wallpaper_settings,
                    r#"hl.bind(mainMod .. " + ALT + {alt_key_with_modulo}", hl.dsp.exec_cmd("hyprctl hyprpaper wallpaper \"" .. monitor_list[{lua_monitor_idx}] .. ", " .. wallpaper[{wallpaper_idx}] .. "\""))"#
                ).unwrap();
                writeln!(
                    wallpaper_settings,
                    r#"hl.bind(mainMod .. " + SHIFT + {normal_key}", hl.dsp.exec_cmd("hyprctl hyprpaper wallpaper \"" .. monitor_list[{lua_monitor_idx}] .. ", " .. wallpaper[{wallpaper_idx}] .. "\""))"#
                ).unwrap();
            }

            writeln!(
                settings,
                "hl.workspace_rule({{
    workspace = {workspace_idx},
    monitor = monitor_list[{lua_monitor_idx}],
    persistent = true,
    default = {first},
}})"
            )
            .unwrap();
            first = false;
        }
    }

    writeln!(settings, "{moving_settings}").unwrap();
    writeln!(settings, "{wallpaper_settings}").unwrap();
}

fn split_range(
    range: RangeInclusive<usize>,
    parts: usize,
) -> impl Iterator<Item = RangeInclusive<usize>> {
    let start = *range.start();
    let end = *range.end();

    let length = end - start + 1;
    let size = length / parts;
    let remainder = length % parts;

    let mut current = start;

    (1..=parts).map(move |index| {
        let current_size = if index == parts {
            size + remainder
        } else {
            size
        };

        // Bei mehr Teilen als Workspaces bleiben die vorderen leer (start..=start-1)
        let range = current..=current + current_size - 1;
        current += current_size;
        range
    })
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Direction {
    Left,
    Right,
}

pub fn switch_to_multi(
    config: &Config,
    reverse_main_monitor_order: bool,
    laptop_direction: Option<Direction>,
    order_step: isize,
) -> Vec<String> {
    let mut monitors: Vec<_> = read_monitors(config)
        .into_iter()
        .map(|monitor| {
            let r#type = if monitor.is_laptop() {
                MonitorType::Sub
            } else {
                MonitorType::Main
            };
            (monitor, r#type)
        })
        .collect();

    // Now correct ordering of monitors:

    // First remove laptop
    let laptop = monitors
        .iter()
        .position(|(_, r#type)| *r#type == MonitorType::Sub)
        .map(|laptop_index| monitors.remove(laptop_index));

    let externals: Vec<_> = monitors.into_iter().map(|(monitor, _)| monitor).collect();
    let stored_laptop_position = order::stored_laptop_position(&externals);
    let mut monitors: Vec<_> =
        order::apply_stored_order(externals, order_step, reverse_main_monitor_order)
            .into_iter()
            .map(|monitor| (monitor, MonitorType::Main))
            .collect();

    if reverse_main_monitor_order {
        monitors.reverse();
    }

    if let Some((laptop, _)) = laptop {
        let r#type = if laptop_should_be_off(&laptop, !monitors.is_empty()) {
            MonitorType::Disabled
        } else {
            MonitorType::Sub
        };
        let laptop = (laptop, r#type);
        let position = match laptop_direction {
            Some(Direction::Left) => 0,
            Some(Direction::Right) => monitors.len(),
            None => stored_laptop_position.unwrap_or(monitors.len()),
        };
        monitors.insert(position.min(monitors.len()), laptop);
    }

    write_monitor_configs(&mut monitors, config);

    // Hier vielleicht ein command ausführen, damit der Laptop ein Wallpaper hat
    // hyprctl hyprpaper wallpaper "eDP-1, /home/yannick/Pictures/wallpaper/1.png"

    monitors
        .iter()
        .map(|(monitor, _)| monitor.name().to_owned())
        .collect()
}

/// Gemeinsame Modi aller Monitore, beste zuerst (nach Fläche, dann Breite).
fn common_modes(monitors: &[Monitor]) -> Vec<MonitorMode> {
    let mut common: BTreeSet<MonitorMode> = monitors[0].modes().clone();
    for other in &monitors[1..] {
        common = common.intersection(other.modes()).copied().collect();
    }
    let mut common: Vec<_> = common.into_iter().collect();
    common.sort_by_key(|m| std::cmp::Reverse((u32::from(m.x) * u32::from(m.y), m.x)));
    common
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::parse_monitors;
    #[test]
    fn example_monitors() {
        let monitor_str = "Monitor eDP-1 (ID 0):
	1920x1200@120.00000 at 3840x0
	description: China Star Optoelectronics Technology Co. Ltd MNE007ZA3-2
	make: China Star Optoelectronics Technology Co., Ltd
	model: MNE007ZA3-2
	physical size (mm): 300x190
	serial:
	active workspace: 1 (1)
	special workspace: 0 ()
	reserved: 0 35 0 0
	scale: 1.00
	transform: 0
	focused: yes
	dpmsStatus: 1
	vrr: true
	solitary: 0
	solitaryBlockedBy: windowed mode,missing candidate
	activelyTearing: false
	tearingBlockedBy: next frame is not torn,user settings,missing candidate
	directScanoutTo: 0
	directScanoutBlockedBy: user settings,missing candidate
	disabled: false
	currentFormat: XRGB2101010
	mirrorOf: none
	availableModes: 2880x1800@120.00Hz 2880x1800@60.00Hz 2880x1800@48.00Hz 1920x1200@120.00Hz 1920x1080@120.00Hz 1600x1200@120.00Hz 1680x1050@120.00Hz 1280x1024@120.00Hz 1440x900@120.00Hz 1280x800@120.00Hz 1280x720@120.00Hz 1024x768@120.00Hz 800x600@120.00Hz 640x480@120.00Hz

    Monitor eDP-2 (ID 0):
	1920x1200@120.00000 at 3840x0
	description: China Star Optoelectronics Technology Co. Ltd MNE007ZA3-2
	make: China Star Optoelectronics Technology Co., Ltd
	model: MNE007ZA3-2
	physical size (mm): 300x190
	serial:
	active workspace: 1 (1)
	special workspace: 0 ()
	reserved: 0 35 0 0
	scale: 1.00
	transform: 0
	focused: yes
	dpmsStatus: 1
	vrr: true
	solitary: 0
	solitaryBlockedBy: windowed mode,missing candidate
	activelyTearing: false
	tearingBlockedBy: next frame is not torn,user settings,missing candidate
	directScanoutTo: 0
	directScanoutBlockedBy: user settings,missing candidate
	disabled: false
	currentFormat: XRGB2101010
	mirrorOf: none
	availableModes: 1920x1200@120.00Hz 1920x1080@120.00Hz 1600x1200@120.00Hz 1680x1050@120.00Hz 1280x1024@120.00Hz 1440x900@120.00Hz 1280x800@120.00Hz 1280x720@120.00Hz 1024x768@120.00Hz 800x600@120.00Hz 640x480@120.00Hz";

        let monitors = parse_monitors(monitor_str);
        // Beide können 1920x1200, eDP-1 zusätzlich mehr
        assert_eq!(common_modes(&monitors)[0].to_string(), "1920x1200");
    }

    fn monitors(s: &str) -> Vec<(Monitor, MonitorType)> {
        parse_monitors(s)
            .into_iter()
            .map(|m| {
                let t = if m.is_laptop() {
                    MonitorType::Sub
                } else {
                    MonitorType::Main
                };
                (m, t)
            })
            .collect()
    }

    fn render(monitors: &mut [(Monitor, MonitorType)]) -> String {
        let mut out = Vec::new();
        render_monitor_configs(
            &mut out,
            monitors,
            &Config::default(),
            Alignment::Top,
            auto_scale,
        );
        String::from_utf8(out).unwrap()
    }

    const LAPTOP: &str = "Monitor eDP-1 (ID 0):
\t2880x1800@120.00000 at 0x0
\tavailableModes: 2880x1800@60.01Hz 2880x1800@120.00Hz";

    #[test]
    fn laptop_alone_keeps_scale_2_and_highest_rate() {
        let config = render(&mut monitors(LAPTOP));
        assert!(config.contains(r#"scale = "2""#), "{config}");
        assert!(config.contains("2880x1800@120.00Hz"), "{config}");
        // allein bekommt er die Workspaces
        assert!(config.contains("\t\"eDP-1\","), "{config}");
    }

    #[test]
    fn disabled_monitor_is_written_as_disabled() {
        let mut monitors = monitors(&format!(
            "{LAPTOP}\nMonitor DP-5 (ID 1):\n\t2560x1440@60.00000 at 0x0\n\tavailableModes: 2560x1440@60.00Hz"
        ));
        monitors[0].1 = MonitorType::Disabled;
        let config = render(&mut monitors);
        assert!(config.contains("disabled = true"), "{config}");
        // DP-5 rückt ganz nach links, der Laptop bekommt keine Workspaces
        assert!(config.contains(r#"position = "0x0""#), "{config}");
        assert!(!config.contains("\t\"eDP-1\","), "{config}");
    }

    #[test]
    fn alt_keys_are_position_within_monitor() {
        for parts in 1..=12 {
            let mut out = Vec::new();
            write_workspace_rules(&mut out, parts);
            let out = String::from_utf8(out).unwrap();
            // Pro Monitor muss jede ALT-Taste höchstens einmal vorkommen
            for block in out.split("-- Moving for monitor").skip(1) {
                let block = block.split("-- Wallpaper").next().unwrap();
                let mut keys: Vec<&str> = block
                    .lines()
                    .filter(|l| l.contains("\" + ALT + "))
                    .collect();
                let len = keys.len();
                keys.sort();
                keys.dedup();
                assert_eq!(keys.len(), len, "parts={parts}\n{block}");
            }
        }
        // 4 Monitore: 1-2, 3-4, 5-6, 7-10 -> letzter hat ALT+1..4
        let mut out = Vec::new();
        write_workspace_rules(&mut out, 4);
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains(r#"ALT + 4", hl.dsp.focus({ workspace = "10" })"#),
            "{out}"
        );
    }

    fn positions(alignment: Alignment) -> String {
        let mut monitors = monitors(
            "Monitor DP-1 (ID 0):\n\t3840x2160@60.00000 at 0x0\n\tavailableModes: 3840x2160@60.00Hz
Monitor DP-2 (ID 1):\n\t1920x1080@60.00000 at 0x0\n\tavailableModes: 1920x1080@60.00Hz",
        );
        let mut out = Vec::new();
        let scale = |m: &Monitor| {
            if m.name() == "DP-1" {
                Scale(180)
            } else {
                Scale(120)
            }
        };
        render_monitor_configs(
            &mut out,
            &mut monitors,
            &Config::default(),
            alignment,
            scale,
        );
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn alignment_sets_y_position() {
        // 4K mit 1.5 = 2560x1440 neben 1080p: x = 2560, Höhenunterschied 360
        for (alignment, y) in [
            (Alignment::Top, 0),
            (Alignment::Center, 180),
            (Alignment::Bottom, 360),
        ] {
            let config = positions(alignment);
            assert!(config.contains(r#"position = "0x0""#), "{config}");
            assert!(
                config.contains(&format!(r#"position = "2560x{y}""#)),
                "{config}"
            );
            assert!(
                config.contains(r#"scale = "1.5""#) || config.contains(r#"scale = "1.500000""#),
                "{config}"
            );
        }
    }

    #[test]
    fn no_common_mode_for_mirror() {
        let monitors = parse_monitors(&format!(
            "{LAPTOP}\nMonitor DP-5 (ID 1):\n\tavailableModes: 2560x1440@60.00Hz"
        ));
        assert!(common_modes(&monitors).is_empty());
    }
}
