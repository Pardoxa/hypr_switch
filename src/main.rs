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
    let resolution_counter = cli.aufloesung.map(|r| r.get()).unwrap_or_default();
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
    let monitors = parsing::parse_monitors(&output);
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
    let monitors = read_monitors(config);
    let best = best_monitor_mode(&monitors, resolution_counter);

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

    write_workspace_rules(&mut settings, 1);

    drop(settings);
    std::fs::rename(TMP_CURRENT_CONF.deref(), CURRENT_CONF.deref()).unwrap();
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum MonitorType {
    Main,
    Sub,
}

/// all_monitors: Monitors in order from left to right.
/// main_monitors: Which of the monitors are main monitors?
pub fn write_monitor_configs(all_monitors: &mut [(Monitor, MonitorType)], config: &Config) {
    if config.ignore_monitor_type {
        all_monitors
            .iter_mut()
            .for_each(|(_, monitor_type)| *monitor_type = MonitorType::Main);
    }

    // Wenn wir nur einen Monitor haben, dann ist der main :)
    // Auch wenn ich hier gegen Programmierprinzipien verstoße mit dem mut, mir egal :D
    if all_monitors.len() == 1 {
        all_monitors[0].1 = MonitorType::Main;
    }
    let file = std::fs::File::create(TMP_CURRENT_CONF.deref()).unwrap();
    let mut settings = BufWriter::new(file);
    let mut offset = 0;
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

    for (monitor, r#type) in all_monitors {
        let mode = monitor.modes().last().unwrap();
        let mut offset_denominator = 1;
        let mut monitor_settings = MonitorSettings::new(monitor, *mode);
        if *r#type == MonitorType::Sub {
            monitor_settings.set_scale("2".to_owned());
            offset_denominator = 2;
        }

        monitor_settings.set_position_offset_x(offset);
        offset += monitor_settings.offset_for_next_monitor() / offset_denominator;
        writeln!(settings, "{monitor_settings}").unwrap();
    }

    write_workspace_rules(&mut settings, main_monitor_counter);

    drop(settings);
    std::fs::rename(TMP_CURRENT_CONF.deref(), CURRENT_CONF.deref()).unwrap();
}

/// Workspace-Regeln, Keybinds und Wallpaper-Binds für die ersten
/// `main_monitor_counter` Einträge aus `monitor_list`
fn write_workspace_rules(settings: &mut impl Write, main_monitor_counter: usize) {
    let (usual_part_size, ranges) = split_range(1..=10, main_monitor_counter);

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
        let mut first_1 = true;
        for workspace_idx in range {
            //
            //
            {
                let normal_key = workspace_idx % 10;
                let mut alt_key = workspace_idx % usual_part_size;
                if alt_key == 0 {
                    alt_key = usual_part_size;
                }
                if alt_key == 1 {
                    if first_1 {
                        first_1 = false;
                    } else {
                        alt_key += usual_part_size;
                    }
                }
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
) -> (usize, impl Iterator<Item = RangeInclusive<usize>>) {
    let start = *range.start();
    let end = *range.end();

    let length = end - start + 1;
    let size = length / parts;
    let remainder = length % parts;

    let mut current = start;

    (
        size,
        (1..=parts).map(move |index| {
            let current_size = if index == parts {
                size + remainder
            } else {
                size
            };

            let range_end = current + current_size - 1;
            let range = current..=range_end;
            current = range_end + 1;
            range
        }),
    )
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

    if let Some(laptop) = laptop {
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

fn best_monitor_mode(monitors: &[Monitor], nth: usize) -> MonitorMode {
    let set = if monitors.len() > 1 {
        let (first_2, rest) = monitors.split_at(2);

        let mut set: BTreeSet<_> = first_2[0]
            .modes()
            .intersection(first_2[1].modes())
            .cloned()
            .collect();

        for other in rest {
            set = set.intersection(other.modes()).cloned().collect();
        }
        set
    } else {
        // ich ignoriere den Fall das 0 Monitore da sind, wir sollten immer mindestens 1 monitor haben
        // und da wir returned hätten, wenn wir genau 1 monitor haben,
        // gehe ich von mindestens 2 aus
        monitors[0].modes().clone()
    };

    dbg!(&set);

    set.into_iter().rev().nth(nth).unwrap()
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
        dbg!(&monitors);
        let best = best_monitor_mode(&monitors, 0);
        println!("{best}");
    }
}
