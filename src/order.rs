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

fn load_state() -> OrderState {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|content| toml::from_str(&content).ok())
        .unwrap_or_default()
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

/// Scale, mit dem der Monitor betrieben wird: der gespeicherte, wenn er zur
/// nativen Auflösung passt, sonst der automatische.
pub fn effective_scale(monitor: &Monitor) -> Scale {
    let auto = auto_scale(monitor);
    let Some(mode) = monitor.native_mode() else {
        return auto;
    };
    load_state()
        .scales
        .get(monitor.identity())
        .map(|&v| Scale::from_f64(v))
        .filter(|s| s.is_valid(u32::from(mode.x), u32::from(mode.y)))
        .unwrap_or(auto)
}

/// Speichert den Scale eines Monitors. Entspricht er dem automatischen Wert,
/// wird der Eintrag stattdessen gelöscht.
#[allow(dead_code)] // wird erst vom TUI (AP2) benutzt
pub fn set_scale(monitor: &Monitor, scale: Scale) {
    if scale == auto_scale(monitor) {
        return clear_scale(monitor);
    }
    let mut state = load_state();
    state
        .scales
        .insert(monitor.identity().to_owned(), scale.as_f64());
    save_state(&state);
}

/// Löscht den gespeicherten Scale, danach gilt wieder der automatische.
#[allow(dead_code)] // wird erst vom TUI (AP2) benutzt
pub fn clear_scale(monitor: &Monitor) {
    let mut state = load_state();
    if state.scales.remove(monitor.identity()).is_some() {
        save_state(&state);
    }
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
#[allow(dead_code)] // wird erst vom TUI (AP2) benutzt
pub fn save_alignment(externals: &[Monitor], alignment: Alignment) {
    let mut state = load_state();
    state.alignments.insert(key(externals), alignment);
    save_state(&state);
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
    let mut state = load_state();
    state.orders.insert(key.clone(), index);
    if let Some(laptop_position) = laptop_position {
        state.laptop_positions.insert(key, laptop_position);
    }
    save_state(&state);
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
    let mut state = load_state();
    let key = key(&monitors);
    let current = state.orders.get(&key).copied().unwrap_or(0);
    let current = current % perms.len();
    let step = if is_currently_shown(&monitors, &perms[current], reversed) {
        step
    } else {
        0
    };
    let index = (current as isize + step).rem_euclid(perms.len() as isize) as usize;

    if step != 0 {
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
