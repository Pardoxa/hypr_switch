use serde::{Deserialize, Serialize};

use crate::CONFIG_DIR;

#[derive(Serialize, Deserialize, Debug, Clone, Hash, Default)]
// Fehlende Felder bekommen ihren Standardwert (auch eine leere Datei ist ok)
#[serde(default)]
pub struct Config {
    pub monitors_all_replacement: Option<String>,
    pub ignore_monitor_type: bool,
}

impl Config {
    pub fn parse_from_config_file() -> Self {
        let path = CONFIG_DIR.join("hypr_switch").join("config.toml");

        match std::fs::read_to_string(&path) {
            Ok(content) => match toml::from_str(&content) {
                Ok(config) => config,
                Err(err) => {
                    eprintln!("Fehler in der Config {}:\n{err}", path.display());
                    std::process::exit(1);
                }
            },
            // Nur wenn es die Datei wirklich nicht gibt, eine Standard-Config
            // anlegen; bei anderen Fehlern (Rechte, ...) nichts überschreiben
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let default_config = Config::default();
                let written = std::fs::create_dir_all(path.parent().unwrap()).and_then(|()| {
                    let toml_string = toml::to_string_pretty(&default_config)
                        .expect("default config is always serializable");
                    std::fs::write(&path, toml_string)
                });
                match written {
                    Ok(()) => println!("INFO: Standard-Config angelegt: {}", path.display()),
                    Err(err) => eprintln!(
                        "INFO: Konnte keine Standard-Config anlegen ({err}), nutze Standardwerte"
                    ),
                }
                default_config
            }
            Err(err) => {
                eprintln!("Kann die Config {} nicht lesen: {err}", path.display());
                std::process::exit(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_use_defaults() {
        let config: Config = toml::from_str("").unwrap();
        assert!(!config.ignore_monitor_type);
        let config: Config = toml::from_str("monitors_all_replacement = 'x'").unwrap();
        assert_eq!(config.monitors_all_replacement.as_deref(), Some("x"));
    }
}
