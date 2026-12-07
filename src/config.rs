//! The app's few settings, as `name = true` lines (valid TOML, readable by hand).

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Set once the start-with-system question has been answered.
    pub first_run_done: bool,
    pub show_country: bool,
    pub show_ideology: bool,
    pub show_date: bool,
    pub show_flag: bool,
    pub show_difficulty: bool,
    /// The leader's ideology (Nazism) instead of the party's (Fascism).
    pub show_sub_ideology: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            first_run_done: false,
            show_country: true,
            show_ideology: true,
            show_date: true,
            show_flag: true,
            show_difficulty: true,
            show_sub_ideology: true,
        }
    }
}

fn file() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("config.toml"))
}

impl Config {
    pub fn load() -> Config {
        file().and_then(|f| std::fs::read_to_string(f).ok()).map(|s| Config::parse(&s)).unwrap_or_default()
    }

    /// Unknown names and bad values are ignored, keeping the default for them.
    fn parse(text: &str) -> Config {
        let mut c = Config::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = match v.trim() {
                "true" => true,
                "false" => false,
                _ => continue,
            };
            match k.trim() {
                "first_run_done" => c.first_run_done = v,
                "show_country" => c.show_country = v,
                "show_ideology" => c.show_ideology = v,
                "show_date" => c.show_date = v,
                "show_flag" => c.show_flag = v,
                "show_difficulty" => c.show_difficulty = v,
                "show_sub_ideology" => c.show_sub_ideology = v,
                _ => {}
            }
        }
        c
    }

    fn render(&self) -> String {
        format!(
            "first_run_done = {}\nshow_country = {}\nshow_ideology = {}\nshow_date = {}\nshow_flag = {}\n\
             show_difficulty = {}\nshow_sub_ideology = {}\n",
            self.first_run_done,
            self.show_country,
            self.show_ideology,
            self.show_date,
            self.show_flag,
            self.show_difficulty,
            self.show_sub_ideology
        )
    }

    /// Written to a temporary file and renamed, so a crash mid-write can't
    /// leave a half-written file behind.
    pub fn save(&self) {
        let Some(f) = file() else { return };
        let tmp = f.with_extension("toml.tmp");
        if std::fs::write(&tmp, self.render()).is_ok() && std::fs::rename(&tmp, &f).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let c = Config { first_run_done: true, show_flag: false, ..Config::default() };
        assert_eq!(Config::parse(&c.render()), c);
    }

    #[test]
    fn damaged_file_falls_back_per_setting() {
        let c = Config::parse("show_date = maybe\nshow_flag=false\n[x]\ngarbage\nshow_country = true # hi");
        assert!(c.show_date);
        assert!(!c.show_flag);
        assert!(c.show_country);
        assert_eq!(Config::parse(""), Config::default());
    }
}
