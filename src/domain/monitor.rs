use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct Monitor {
    name: String,
    vrr: bool,
    modes: BTreeSet<MonitorMode>,
    speed_map: BTreeMap<MonitorMode, BTreeSet<MonitorSpeed>>,
    /// Aktuelle x-Position in Hyprland (None, wenn deaktiviert oder unbekannt)
    position_x: Option<i64>,
    /// "description" aus hyprctl (Hersteller, Modell, Seriennummer)
    description: String,
    /// Erster Eintrag aus availableModes: der bevorzugte (native) Modus
    preferred_mode: Option<MonitorMode>,
    disabled: bool,
    /// Physische Größe in mm (None bei `0x0`, z.B. Beamer oder kaputtem EDID)
    physical_size: Option<(u32, u32)>,
    /// Scale, den Hyprland gerade benutzt
    current_scale: Option<Scale>,
}

impl Monitor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        vrr: bool,
        modes: BTreeSet<MonitorMode>,
        speed_map: BTreeMap<MonitorMode, BTreeSet<MonitorSpeed>>,
        position_x: Option<i64>,
        description: String,
        preferred_mode: Option<MonitorMode>,
        disabled: bool,
        physical_size: Option<(u32, u32)>,
        current_scale: Option<Scale>,
    ) -> Self {
        Self {
            name,
            vrr,
            speed_map,
            modes,
            position_x,
            description,
            preferred_mode,
            disabled,
            physical_size,
            current_scale,
        }
    }

    pub fn physical_size(&self) -> Option<(u32, u32)> {
        self.physical_size
    }

    pub fn current_scale(&self) -> Option<Scale> {
        self.current_scale
    }

    /// Auflösung, mit der der Monitor betrieben wird: die native (von Hyprland
    /// als erste gelistete), nicht die mit dem größten x. Sonst bekäme z.B. ein
    /// 1920x1200-Monitor, der auch 2048x1152 anbietet, eine unscharfe Auflösung.
    /// Die Bildwiederholrate ist dann die höchste für diese Auflösung.
    pub fn native_mode(&self) -> Option<MonitorMode> {
        self.preferred_mode
            .filter(|mode| self.modes.contains(mode))
            .or_else(|| self.modes.last().copied())
    }

    /// Native Auflösung in Pixeln
    pub fn native_size(&self) -> Option<(u32, u32)> {
        self.native_mode().map(|m| (u32::from(m.x), u32::from(m.y)))
    }

    pub fn disabled(&self) -> bool {
        self.disabled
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

    /// Eingebautes Panel: eDP-1, aber auch eDP-2 (Hybrid-/MUX-Laptops) sowie
    /// ältere (LVDS) und Tablet-Panels (DSI)
    pub fn is_laptop(&self) -> bool {
        ["eDP-", "LVDS-", "DSI-"]
            .iter()
            .any(|prefix| self.name.starts_with(prefix))
    }

    pub fn vrr(&self) -> bool {
        self.vrr
    }

    pub fn modes(&self) -> &BTreeSet<MonitorMode> {
        &self.modes
    }
}
