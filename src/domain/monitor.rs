use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub struct Monitor {
    name: String,
    vrr: bool,
    modes: BTreeSet<MonitorMode>,
    speed_map: BTreeMap<MonitorMode, BTreeSet<MonitorSpeed>>,
    /// Aktuelle x-Position in Hyprland (None, wenn deaktiviert oder unbekannt)
    position_x: Option<i64>,
    /// "description" aus hyprctl (Hersteller, Modell, Seriennummer)
    description: String,
}

impl Monitor {
    pub fn new(
        name: String,
        vrr: bool,
        modes: BTreeSet<MonitorMode>,
        speed_map: BTreeMap<MonitorMode, BTreeSet<MonitorSpeed>>,
        position_x: Option<i64>,
        description: String,
    ) -> Self {
        Self {
            name,
            vrr,
            speed_map,
            modes,
            position_x,
            description,
        }
    }

    /// Identifiziert den physischen Monitor unabhängig vom Anschluss (Port-Namen
    /// wie DP-5 sind z.B. zu Hause und auf der Arbeit gleich). Fällt auf den
    /// Namen zurück, wenn hyprctl keine Beschreibung liefert.
    pub fn identity(&self) -> &str {
        if self.description.is_empty() {
            &self.name
        } else {
            &self.description
        }
    }

    pub fn position_x(&self) -> Option<i64> {
        self.position_x
    }

    pub fn monitor_resolution_and_speed_string(&self, best_mode: MonitorMode) -> String {
        let speed = self.speed_map.get(&best_mode).unwrap();
        let highest_speed = speed.last().unwrap();
        format!("{best_mode}@{highest_speed}Hz")
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_laptop(&self) -> bool {
        self.name() == "eDP-1"
    }

    pub fn vrr(&self) -> bool {
        self.vrr
    }

    pub fn modes(&self) -> &BTreeSet<MonitorMode> {
        &self.modes
    }
}
