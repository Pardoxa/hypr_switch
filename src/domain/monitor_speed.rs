use std::fmt::Display;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MonitorSpeed {
    // Reihenfolge wichtig: derive(Ord) vergleicht die Felder von oben nach
    // unten, die ganzen Hz müssen also vor den Nachkommastellen stehen
    pub speed_high: u16,
    /// Nachkommastellen in Hundertsteln (60.5 Hz -> 50)
    pub speed_low: u16,
}

impl Display for MonitorSpeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{:02}", self.speed_high, self.speed_low)
    }
}
