use std::fmt::Display;

use super::*;

/// Scale als Vielfaches von 1/120 (`Scale(240)` ist 2.0), so wie Hyprland ihn prüft.
#[derive(PartialEq, Eq, PartialOrd, Ord, Debug, Clone, Copy)]
pub struct Scale(pub u16);

/// "Schöne" Werte, aus denen `auto_scale` wählt (Scale · 120)
const NICE_SCALES: [u16; 8] = [120, 150, 160, 180, 200, 240, 300, 360];

impl Scale {
    pub const ONE: Scale = Scale(120);

    pub fn from_f64(value: f64) -> Scale {
        Scale((value * 120.0).round().clamp(1.0, f64::from(u16::MAX)) as u16)
    }

    pub fn as_f64(self) -> f64 {
        f64::from(self.0) / 120.0
    }

    /// Hyprland akzeptiert nur Scales, bei denen Breite und Höhe ganze Zahlen ergeben
    pub fn is_valid(self, w: u32, h: u32) -> bool {
        let n = u32::from(self.0);
        n != 0 && (w * 120).is_multiple_of(n) && (h * 120).is_multiple_of(n)
    }

    /// Alle gültigen Scales von 1 bis 3, aufsteigend
    pub fn valid_scales(w: u32, h: u32) -> Vec<Scale> {
        (120..=360)
            .map(Scale)
            .filter(|s| s.is_valid(w, h))
            .collect()
    }

    /// Logische Größe (Pixel geteilt durch den Scale)
    pub fn logical(self, w: u32, h: u32) -> (u32, u32) {
        let n = u32::from(self.0).max(1);
        (w * 120 / n, h * 120 / n)
    }

    /// Schreibweise für die Hyprland-Config: ganze Zahlen kurz, sonst 6 Nachkommastellen
    pub fn config_string(self) -> String {
        if self.0.is_multiple_of(120) {
            (self.0 / 120).to_string()
        } else {
            format!("{:.6}", self.as_f64())
        }
    }
}

/// Kurz fürs TUI: `1.67`, `1.5`, `2`
impl Display for Scale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = format!("{:.2}", self.as_f64());
        write!(f, "{}", s.trim_end_matches('0').trim_end_matches('.'))
    }
}

/// Automatischer Startwert für einen Monitor
pub fn auto_scale(monitor: &Monitor) -> Scale {
    if monitor.is_laptop() {
        return Scale(240);
    }
    let (Some((w_mm, h_mm)), Some((w, h))) = (monitor.physical_size(), monitor.native_size())
    else {
        return Scale::ONE;
    };
    let diagonal_px = f64::from(w * w + h * h).sqrt();
    let diagonal_mm = f64::from(w_mm * w_mm + h_mm * h_mm).sqrt();
    // Unter 10 Zoll ist bei einem Monitor das EDID unplausibel (z.B. cm statt mm)
    if diagonal_mm < 254.0 {
        return Scale::ONE;
    }
    let target = diagonal_px / (diagonal_mm / 25.4) / 96.0;
    if target < 1.2 {
        return Scale::ONE;
    }
    NICE_SCALES
        .iter()
        .map(|&n| Scale(n))
        .filter(|s| s.is_valid(w, h))
        .min_by(|a, b| {
            (a.as_f64() - target)
                .abs()
                .total_cmp(&(b.as_f64() - target).abs())
        })
        .unwrap_or(Scale::ONE)
}

/// Wie die Monitore eines Satzes mit unterschiedlicher Höhe zueinander stehen
#[derive(serde::Serialize, serde::Deserialize, Default, PartialEq, Eq, Debug, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Alignment {
    #[default]
    Top,
    Center,
    Bottom,
}

impl Alignment {
    /// y-Position für einen Monitor der Höhe `h`, wenn der höchste `max_h` hat
    pub fn y(self, max_h: u32, h: u32) -> u32 {
        match self {
            Alignment::Top => 0,
            Alignment::Center => (max_h - h) / 2,
            Alignment::Bottom => max_h - h,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::parse_monitors;

    fn auto(name: &str, mode: &str, size: &str) -> Scale {
        let physical = if size.is_empty() {
            String::new()
        } else {
            format!("\n\tphysical size (mm): {size}")
        };
        let m = parse_monitors(&format!(
            "Monitor {name} (ID 0):\n\t{mode}@60.00000 at 0x0{physical}\n\tavailableModes: {mode}@60.00Hz"
        ));
        auto_scale(&m[0])
    }

    #[test]
    fn auto_values() {
        assert_eq!(auto("DP-1", "3840x2160", "598x336").to_string(), "1.67");
        assert_eq!(auto("DP-1", "3840x2160", "598x336"), Scale(200));
        assert_eq!(auto("DP-1", "3840x2160", "531x299"), Scale(240));
        assert_eq!(auto("DP-1", "1920x1080", "531x299"), Scale(120));
        assert_eq!(auto("DP-1", "1920x1080", ""), Scale(120));
        assert_eq!(auto("DP-1", "1920x1080", "0x0"), Scale(120));
        assert_eq!(auto("DP-1", "2560x1440", "597x336"), Scale(120));
        assert_eq!(auto("DP-1", "3440x1440", "800x335"), Scale(120));
        assert_eq!(auto("DP-1", "3840x2160", "60x34"), Scale(120));
        assert_eq!(auto("eDP-1", "2880x1800", "300x190"), Scale(240));
    }

    #[test]
    fn valid_scale_lists() {
        let s = |w, h| -> Vec<String> {
            Scale::valid_scales(w, h)
                .iter()
                .map(|s| s.to_string())
                .collect()
        };
        let uhd = s(3840, 2160);
        for v in [
            "1", "1.2", "1.25", "1.33", "1.5", "1.6", "1.67", "1.88", "2", "2.4", "2.5", "2.67",
            "3",
        ] {
            assert!(uhd.contains(&v.to_owned()), "{v} fehlt: {uhd:?}");
        }
        assert!(!Scale(210).is_valid(3840, 2160));
        assert!(!Scale(210).is_valid(1920, 1080));
        assert!(Scale::valid_scales(3840, 2160).contains(&Scale(128)));
        assert!(!Scale::valid_scales(1920, 1080).contains(&Scale(128)));
        assert!(Scale::valid_scales(1920, 1080).contains(&Scale(150)));
    }

    #[test]
    fn formats_and_logical() {
        assert_eq!(Scale(200).config_string(), "1.666667");
        assert_eq!(Scale(240).config_string(), "2");
        assert_eq!(Scale(180).to_string(), "1.5");
        assert_eq!(Scale(180).logical(3840, 2160), (2560, 1440));
    }
}
