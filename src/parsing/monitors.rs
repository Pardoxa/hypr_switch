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
            let (monitor_name, rest) = monitor.split_once(" ").unwrap();
            let mut vrr = false;
            let mut modes: BTreeSet<MonitorMode> = BTreeSet::new();
            let mut speed_map = BTreeMap::new();
            let mut position_x = None;
            let mut disabled = false;
            let mut description = String::new();
            for (i, line) in rest.lines().enumerate() {
                let line = line.trim_start();
                // Zweite Zeile: "2560x1440@144.00200 at 0x0"
                if i == 1 {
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
                if let Some(vrr_str) = line.strip_prefix("vrr: ") {
                    vrr = vrr_str.parse().unwrap_or(false);
                    continue;
                }
                if let Some(available_modes) = line.strip_prefix("availableModes: ") {
                    for mode in available_modes.split_ascii_whitespace() {
                        let (mode, speed) = monitor_mode_and_speed(mode);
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
            )
        })
        .collect();
    monitors
}

fn monitor_mode_and_speed(s: &str) -> (MonitorMode, MonitorSpeed) {
    let (x, rest) = s.split_once('x').unwrap();
    let (y, rest) = rest.split_once('@').unwrap();

    let (speed_high, rest) = rest.split_once('.').unwrap();
    let speed_low = rest.strip_suffix("Hz").unwrap();

    (
        MonitorMode {
            x: x.parse().unwrap(),
            y: y.parse().unwrap(),
        },
        MonitorSpeed {
            speed_high: speed_high.parse().unwrap(),
            speed_low: speed_low.parse().unwrap(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
