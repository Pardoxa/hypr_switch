use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::domain::{Alignment, Monitor, Scale, auto_scale};

/// Speichert pro Monitor-Kombination, welche Permutation zuletzt gewählt wurde
/// und (optional) an welcher Stelle der Laptop-Bildschirm steht.
/// Key: sortierte Beschreibungen (Hersteller, Modell, Seriennummer) der externen
/// Monitore, getrennt durch " | ". So bekommen z.B. Arbeit und Zuhause eigene
/// Einträge, obwohl die Anschlüsse dort gleich heißen.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct OrderState {
    #[serde(default)]
    orders: BTreeMap<String, usize>,
    /// Stelle des Laptops in der fertigen Anordnung (0 = ganz links).
    /// Fehlt der Eintrag, entscheidet `--direction`.
    #[serde(default)]
    laptop_positions: BTreeMap<String, usize>,
    /// Von Hand gewählte Scales pro Monitor (Identität), als Dezimalzahl.
    /// Nur Abweichungen vom automatischen Wert, sonst fehlt der Eintrag.
    #[serde(default)]
    scales: BTreeMap<String, f64>,
    /// Vertikale Ausrichtung pro Monitor-Satz (wie `orders`). Fehlt sie: oben bündig.
    #[serde(default)]
    alignments: BTreeMap<String, Alignment>,
}

fn state_path() -> PathBuf {
    dirs::state_dir()
        .expect("could not determine state directory")
        .join("hypr_switch")
        .join("orders.toml")
}

/// Fehlende Datei = leerer Zustand. None, wenn die Datei existiert, aber nicht
/// lesbar ist: dann wird nie gespeichert, sonst gingen die anderen Einträge verloren.
fn try_load_state() -> Option<OrderState> {
    let path = state_path();
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(OrderState::default()),
        Err(e) => {
            eprintln!(
                "Warnung: {} nicht lesbar ({e}), es wird nichts gespeichert",
                path.display()
            );
            return None;
        }
    };
    toml::from_str(&content)
        .map_err(|e| {
            eprintln!(
                "Warnung: {} fehlerhaft ({e}), es wird nichts gespeichert",
                path.display()
            );
        })
        .ok()
}

fn load_state() -> OrderState {
    try_load_state().unwrap_or_default()
}

/// Lädt, ändert und speichert den Zustand; bei kaputter Datei passiert nichts.
fn update_state(f: impl FnOnce(&mut OrderState)) {
    if let Some(mut state) = try_load_state() {
        f(&mut state);
        save_state(&state);
    }
}

fn save_state(state: &OrderState) {
    let path = state_path();
    std::fs::create_dir_all(path.parent().unwrap()).expect("Could not create state directory");
    let content = toml::to_string_pretty(state).expect("Could not serialize order state");
    std::fs::write(path, content).expect("Could not write order state");
}

fn key<'a>(monitors: impl IntoIterator<Item = &'a Monitor>) -> String {
    let mut ids: Vec<_> = monitors.into_iter().map(|m| m.identity()).collect();
    ids.sort();
    ids.join(" | ")
}

/// Alle Permutationen von 0..n in "plain changes"-Reihenfolge (Steinhaus-Johnson-Trotter):
/// Zwei aufeinanderfolgende Permutationen unterscheiden sich nur durch einen Tausch
/// zweier benachbarter Elemente (auch vom letzten zurück zum ersten).
/// Beim Durchschalten ändert sich also immer nur ein Monitorpaar.
fn plain_changes(n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return vec![vec![]];
    }
    let mut out = Vec::new();
    for (i, perm) in plain_changes(n - 1).into_iter().enumerate() {
        let positions: Box<dyn Iterator<Item = usize>> = if i % 2 == 0 {
            Box::new((0..n).rev())
        } else {
            Box::new(0..n)
        };
        for pos in positions {
            let mut next = perm.clone();
            next.insert(pos, n - 1);
            out.push(next);
        }
    }
    out
}

/// Deterministische Reihenfolge der externen Monitore (nach Beschreibung, dann
/// Namen). Darauf beziehen sich die gespeicherten Permutationen, und daraus
/// ergeben sich die Nummern 1, 2, 3, ... in `arrange`.
pub fn sort_externals(monitors: &mut [Monitor]) {
    monitors.sort_by(|a, b| (a.identity(), a.name()).cmp(&(b.identity(), b.name())));
}

/// Gespeicherter Scale des Monitors, auch wenn er nicht zur Auflösung passt.
pub fn stored_scale(monitor: &Monitor) -> Option<Scale> {
    load_state()
        .scales
        .get(monitor.identity())
        .map(|&v| Scale::from_f64(v))
}

/// Alle Monitore außer dem ersten Laptop-Panel (wie in `switch_to_multi`):
/// darauf beziehen sich `orders`, `laptop_positions` und `alignments`.
pub fn externals_of<'a>(monitors: impl IntoIterator<Item = &'a Monitor>) -> Vec<Monitor> {
    let mut laptop_seen = false;
    monitors
        .into_iter()
        .filter(|m| !(m.is_laptop() && !std::mem::replace(&mut laptop_seen, true)))
        .cloned()
        .collect()
}

/// Gespeicherter Scale -> verwendeter Scale. Der gespeicherte gilt nur, wenn er
/// zwischen 1 und 3 liegt und zur nativen Auflösung passt, sonst der automatische.
/// Das `bool` sagt, ob ein gespeicherter Wert verworfen wurde.
pub fn resolve_scale(monitor: &Monitor, stored: Option<Scale>) -> (Scale, bool) {
    let auto = auto_scale(monitor);
    match (stored, monitor.native_size()) {
        (Some(s), Some((w, h))) if !((120..=360).contains(&s.0) && s.is_valid(w, h)) => {
            (auto, true)
        }
        (Some(s), Some(_)) => (s, false),
        _ => (auto, false),
    }
}

/// Scale, mit dem der Monitor betrieben wird.
pub fn effective_scale(monitor: &Monitor) -> Scale {
    resolve_scale(monitor, stored_scale(monitor)).0
}

/// Speichert den Scale eines Monitors. Entspricht er dem automatischen Wert,
/// wird der Eintrag stattdessen gelöscht.
pub fn set_scale(monitor: &Monitor, scale: Scale) {
    update_state(|state| {
        if scale == auto_scale(monitor) {
            state.scales.remove(monitor.identity());
        } else {
            state
                .scales
                .insert(monitor.identity().to_owned(), scale.as_f64());
        }
    });
}

/// Gespeicherte Ausrichtung für diese externen Monitore (Standard: oben bündig).
pub fn stored_alignment(externals: &[Monitor]) -> Alignment {
    load_state()
        .alignments
        .get(&key(externals))
        .copied()
        .unwrap_or_default()
}

/// Speichert die Ausrichtung für diese externen Monitore.
pub fn save_alignment(externals: &[Monitor], alignment: Alignment) {
    update_state(|state| {
        state.alignments.insert(key(externals), alignment);
    });
}

/// Gespeicherte Stelle des Laptops für diese externen Monitore.
pub fn stored_laptop_position(externals: &[Monitor]) -> Option<usize> {
    load_state().laptop_positions.get(&key(externals)).copied()
}

/// Speichert eine fest gewählte Anordnung (aus `arrange`).
/// `sorted_externals`: externe Monitore in der Reihenfolge von [`sort_externals`],
/// `perm`: ihre neue Reihenfolge als Indizes darin.
/// `laptop_position`: None, wenn kein Laptop-Bildschirm da ist (dann bleibt die
/// gespeicherte Stelle erhalten).
pub fn save_order(sorted_externals: &[&Monitor], perm: &[usize], laptop_position: Option<usize>) {
    let index = plain_changes(sorted_externals.len())
        .iter()
        .position(|p| p == perm)
        .expect("perm must be a permutation of the externals");
    let key = key(sorted_externals.iter().copied());
    update_state(|state| {
        state.orders.insert(key.clone(), index);
        if let Some(laptop_position) = laptop_position {
            state.laptop_positions.insert(key, laptop_position);
        }
    });
}

/// Ist die Permutation `perm` (über die sortierten `monitors`) gerade
/// so auf dem Bildschirm zu sehen (von links nach rechts, bei `reversed` von
/// rechts nach links)? Grundlage ist die x-Position aus `hyprctl monitors all`.
fn is_currently_shown(monitors: &[Monitor], perm: &[usize], reversed: bool) -> bool {
    let positions: Option<Vec<i64>> = perm.iter().map(|&i| monitors[i].position_x()).collect();
    positions.is_some_and(|p| {
        p.windows(2)
            .all(|w| if reversed { w[0] > w[1] } else { w[0] < w[1] })
    })
}

/// Sortiert die Monitore mit [`sort_externals`] und wendet dann die
/// gespeicherte Permutation an. `step` verschiebt die gespeicherte Permutation
/// vorher (z.B. +1 für "next", -1 für "prev") und speichert das Ergebnis.
///
/// Weitergeschaltet wird aber nur, wenn die gespeicherte Anordnung gerade schon
/// aktiv ist. Sonst (z.B. direkt nach dem Anstecken der Monitore) wird erst
/// einmal die gespeicherte, also zuletzt gewählte Anordnung angewendet.
/// `reversed`: Die Anordnung wird danach umgedreht (`--reverse`).
pub fn apply_stored_order(mut monitors: Vec<Monitor>, step: isize, reversed: bool) -> Vec<Monitor> {
    sort_externals(&mut monitors);

    let perms = plain_changes(monitors.len());
    let loaded = try_load_state();
    let can_save = loaded.is_some();
    let mut state = loaded.unwrap_or_default();
    let key = key(&monitors);
    let current = state.orders.get(&key).copied().unwrap_or(0);
    let current = current % perms.len();
    let step = if is_currently_shown(&monitors, &perms[current], reversed) {
        step
    } else {
        0
    };
    let index = (current as isize + step).rem_euclid(perms.len() as isize) as usize;

    if step != 0 && can_save {
        state.orders.insert(key, index);
        save_state(&state);
    }

    let mut slots: Vec<Option<Monitor>> = monitors.into_iter().map(Some).collect();
    let ordered: Vec<Monitor> = perms[index]
        .iter()
        .map(|&i| slots[i].take().unwrap())
        .collect();

    let names: Vec<_> = ordered.iter().map(|m| m.name()).collect();
    let summary = format!(
        "Anordnung {}/{}: {}",
        index + 1,
        perms.len(),
        names.join(" | ")
    );
    println!("{summary}");
    // Feedback beim Durchtappen per Keybind; Fehler (kein notify-send) sind egal
    let _ = std::process::Command::new("notify-send")
        .args(["-t", "2000", "hypr_switch", &summary])
        .status();

    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn externals_skip_only_first_laptop_panel() {
        let monitors = crate::parsing::parse_monitors(
            "Monitor eDP-1 (ID 0):\n\t1920x1080@60.0 at 0x0\nMonitor eDP-2 (ID 1):\n\t1920x1080@60.0 at 0x0\nMonitor DP-1 (ID 2):\n\t1920x1080@60.0 at 0x0",
        );
        let names: Vec<_> = externals_of(&monitors)
            .iter()
            .map(|m| m.name().to_owned())
            .collect();
        assert_eq!(names, ["eDP-2", "DP-1"]);
    }

    #[test]
    fn stored_scale_outside_range_is_rejected() {
        let monitors = crate::parsing::parse_monitors(
            "Monitor DP-1 (ID 0):\n\t3840x2160@60.0 at 0x0\n\tavailableModes: 3840x2160@60.00Hz",
        );
        assert_eq!(
            resolve_scale(&monitors[0], Some(Scale(240))),
            (Scale(240), false)
        );
        assert_eq!(
            resolve_scale(&monitors[0], Some(Scale(60))),
            (Scale::ONE, true)
        );
        assert_eq!(
            resolve_scale(&monitors[0], Some(Scale(480))),
            (Scale::ONE, true)
        );
        assert_eq!(resolve_scale(&monitors[0], None), (Scale::ONE, false));
    }

    #[test]
    fn detects_currently_shown_order() {
        let monitors = crate::parsing::parse_monitors(
            "Monitor DP-2 (ID 0):
	2560x1440@144.00200 at 2560x0
	disabled: false
Monitor HDMI-A-1 (ID 1):
	2560x1440@144.00200 at 0x0
	disabled: false
Monitor DP-3 (ID 2):
	2560x1440@144.00200 at 0x0
	disabled: true",
        );
        assert_eq!(monitors[0].position_x(), Some(2560));
        assert!(is_currently_shown(&monitors[..2], &[1, 0], false));
        assert!(!is_currently_shown(&monitors[..2], &[0, 1], false));
        // mit --reverse ist es genau andersrum
        assert!(is_currently_shown(&monitors[..2], &[0, 1], true));
        assert!(!is_currently_shown(&monitors[..2], &[1, 0], true));
        // deaktivierter Monitor -> Anordnung ist nicht aktiv
        assert!(!is_currently_shown(&monitors, &[1, 0, 2], false));
    }

    #[test]
    fn plain_changes_are_complete_and_adjacent() {
        for n in 1..=5 {
            let perms = plain_changes(n);
            let expected: usize = (1..=n).product();
            assert_eq!(perms.len(), expected);
            assert_eq!(perms.iter().collect::<BTreeSet<_>>().len(), expected);

            if n < 2 {
                continue;
            }
            for i in 0..perms.len() {
                let a = &perms[i];
                let b = &perms[(i + 1) % perms.len()];
                let diff: Vec<_> = (0..n).filter(|&j| a[j] != b[j]).collect();
                assert_eq!(diff.len(), 2, "{a:?} -> {b:?}");
                assert_eq!(diff[1] - diff[0], 1, "{a:?} -> {b:?}");
            }
        }
    }
}
