use crate::domain::*;
use std::collections::{BTreeMap, BTreeSet};

pub fn parse_monitors(to_parse: &str) -> Vec<Monitor> {
    // Neuer Monitor nur bei Zeilen, die mit "Monitor " anfangen, sonst würde
    // z.B. eine Beschreibung wie "Dell Monitor X" den Block zerteilen
    let mut blocks: Vec<String> = Vec::new();
    for line in to_parse.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("Monitor ") {
            blocks.push(rest.to_owned());
        } else if let Some(block) = blocks.last_mut() {
            block.push('\n');
            block.push_str(line);
        }
    }
    let monitors = blocks.iter();

    let monitors: Vec<_> = monitors
        .map(|monitor| {
            let (monitor_name, rest) = monitor.split_once(' ').unwrap_or((monitor, ""));
            let mut vrr = false;
            let mut modes: BTreeSet<MonitorMode> = BTreeSet::new();
            let mut speed_map = BTreeMap::new();
            let mut position_x = None;
            let mut disabled = false;
            let mut description = String::new();
            let mut preferred_mode = None;
            let mut physical_size = None;
            let mut current_scale = None;
            for (i, line) in rest.lines().enumerate() {
                let line = line.trim_start();
                // Zweite Zeile: "2560x1440@144.00200 at 0x0"
                if i == 1 && line.contains(" at ") {
                    position_x = line
                        .split_once(" at ")
                        .and_then(|(_, pos)| pos.split_once('x'))
                        .and_then(|(x, _)| x.trim().parse().ok());
                    continue;
                }
                if let Some(desc) = line.strip_prefix("description: ") {
                    description = desc.trim().to_owned();
                    continue;
                }
                if let Some(disabled_str) = line.strip_prefix("disabled: ") {
                    disabled = disabled_str.trim() == "true";
                    continue;
                }
                if let Some(size) = line.strip_prefix("physical size (mm): ") {
                    physical_size = size
                        .trim()
                        .split_once('x')
                        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                        .filter(|&(w, h)| w > 0 && h > 0);
                    continue;
                }
                if let Some(scale) = line.strip_prefix("scale: ") {
                    current_scale = scale.trim().parse().ok().map(Scale::from_f64);
                    continue;
                }
                if let Some(vrr_str) = line.strip_prefix("vrr: ") {
                    vrr = vrr_str.parse().unwrap_or(false);
                    continue;
                }
                if let Some(available_modes) = line.strip_prefix("availableModes: ") {
                    // Unverständliche Modi überspringen statt abzustürzen
                    for (mode, speed) in available_modes
                        .split_ascii_whitespace()
                        .filter_map(monitor_mode_and_speed)
                    {
                        preferred_mode.get_or_insert(mode);
                        modes.insert(mode);

                        speed_map
                            .entry(mode)
                            .or_insert_with(BTreeSet::new)
                            .insert(speed);
                    }
                }
            }
            let name = monitor_name.to_owned();
            Monitor::new(
                name,
                vrr,
                modes,
                speed_map,
                position_x.filter(|_| !disabled),
                description,
                preferred_mode,
                disabled,
                physical_size,
                current_scale,
            )
        })
        .collect();
    monitors
}

/// "2560x1440@59.97Hz" -> Modus und Rate. Auch "60Hz" und "59.9Hz" (= 59.90).
fn monitor_mode_and_speed(s: &str) -> Option<(MonitorMode, MonitorSpeed)> {
    let (x, rest) = s.split_once('x')?;
    let (y, rest) = rest.split_once('@')?;
    let speed = rest.strip_suffix("Hz").unwrap_or(rest);
    let (speed_high, speed_low) = speed.split_once('.').unwrap_or((speed, "0"));
    // Auf genau zwei Nachkommastellen bringen: "9" -> 90, "975" -> 97
    let speed_low: String = speed_low
        .chars()
        .chain(std::iter::repeat('0'))
        .take(2)
        .collect();

    Some((
        MonitorMode {
            x: x.parse().ok()?,
            y: y.parse().ok()?,
        },
        MonitorSpeed {
            speed_high: speed_high.parse().ok()?,
            speed_low: speed_low.parse().ok()?,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_speeds() {
        let speed = |s: &str| monitor_mode_and_speed(s).unwrap().1.to_string();
        assert_eq!(speed("2560x1440@59.97Hz"), "59.97");
        assert_eq!(speed("1920x1080@60Hz"), "60.00");
        assert_eq!(speed("1920x1080@59.9Hz"), "59.90");
        assert!(monitor_mode_and_speed("kaputt").is_none());
    }

    #[test]
    fn picks_native_mode_and_highest_rate() {
        // Wie DP-2 am Desktop: native 2560x1440 zuerst (mit 59.97), dazu 144 Hz
        // und ein breiterer, aber nicht nativer Modus
        let monitors = parse_monitors(
            "Monitor DP-2 (ID 0):
\t2560x1440@144.00200 at 0x0
\tavailableModes: 2560x1440@59.97Hz 2560x1440@144.00Hz 2560x1440@120.00Hz 3840x1080@60.00Hz 2048x1152@60.00Hz",
        );
        let mode = monitors[0].native_mode().unwrap();
        assert_eq!(mode.to_string(), "2560x1440");
        assert_eq!(
            monitors[0].monitor_resolution_and_speed_string(mode),
            "2560x1440@144.00Hz"
        );
    }

    #[test]
    fn parses_physical_size_and_scale() {
        let monitors = parse_monitors(
            "Monitor DP-1 (ID 0):
\t3840x2160@60.00000 at 0x0
\tphysical size (mm): 598x336
\tscale: 1.67
\tavailableModes: 3840x2160@60.00Hz
Monitor DP-2 (ID 1):
\t1920x1080@60.00000 at 0x0
\tphysical size (mm): 0x0
\tscale: 1.00
\tavailableModes: 1920x1080@60.00Hz",
        );
        assert_eq!(monitors[0].physical_size(), Some((598, 336)));
        assert_eq!(monitors[0].current_scale(), Some(Scale(200)));
        assert_eq!(monitors[1].physical_size(), None);
        assert_eq!(monitors[1].current_scale(), Some(Scale(120)));
    }

    #[test]
    fn laptop_panels() {
        let monitors =
            parse_monitors("Monitor eDP-2 (ID 0):\nMonitor DSI-1 (ID 1):\nMonitor DP-1 (ID 2):");
        let laptops: Vec<_> = monitors.iter().map(|m| m.is_laptop()).collect();
        assert_eq!(laptops, vec![true, true, false]);
    }

    #[test]
    fn monitor_in_description_does_not_split() {
        let monitors = parse_monitors(
            "Monitor DP-1 (ID 0):
\t2560x1440@60.00000 at 0x0
\tdescription: Dell Monitor X
\tavailableModes: 2560x1440@60.00Hz
Monitor DP-2 (ID 1):
\t1920x1080@60.00000 at 2560x0
\tdescription: Other
\tavailableModes: 1920x1080@60.00Hz",
        );
        assert_eq!(monitors.len(), 2);
        assert_eq!(monitors[0].identity(), "Dell Monitor X");
        assert_eq!(monitors[1].position_x(), Some(2560));
    }
}
