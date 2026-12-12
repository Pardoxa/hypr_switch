use std::{borrow::Cow, process::Command};

use crate::config::Config;

pub fn hyprctl_monitors_all(config: &'_ Config) -> Cow<'_, str> {
    match &config.monitors_all_replacement {
        Some(replacement) => Cow::Borrowed(replacement.as_str()),
        None => {
            let output = match Command::new("hyprctl").args(["monitors", "all"]).output() {
                Ok(output) => output,
                Err(err) => {
                    eprintln!("Kann hyprctl nicht ausführen: {err}");
                    std::process::exit(1);
                }
            };
            Cow::Owned(String::from_utf8_lossy(&output.stdout).into_owned())
        }
    }
}
