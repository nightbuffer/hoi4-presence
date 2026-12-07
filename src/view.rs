//! How an activity reads: the Discord card and the status line in the menu.

use crate::config::Config;
use crate::tracker::{Activity, Campaign};

/// What Discord shows. `None` everywhere means the game name alone.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub details: Option<String>,
    pub state: Option<String>,
    pub image: Option<String>,
    pub image_text: Option<String>,
    /// When the game started, in Unix milliseconds; Discord counts up from it.
    pub since_ms: i64,
}

pub fn card(activity: &Activity, since_ms: i64, cfg: &Config) -> Card {
    let text = |details: &str, state: Option<String>| Card {
        details: Some(details.to_string()),
        state,
        image: None,
        image_text: None,
        since_ms,
    };
    match activity {
        Activity::Unknown => Card { details: None, state: None, image: None, image_text: None, since_ms },
        Activity::Starting { percent } => text("Loading...", Some(format!("{percent}%"))),
        Activity::MainMenu => text("In the main menu", None),
        Activity::ChoosingCountry => text("Starting a new campaign", None),
        Activity::MultiplayerMenu => text("In the multiplayer menu", None),
        Activity::MultiplayerLobby => text("In a multiplayer game", None),
        Activity::Playing(None) => text("In a campaign", None),
        Activity::Playing(Some(c)) => playing(c, cfg, since_ms),
        Activity::Loading { percent, campaign } => {
            let mut v = text("Loading...", Some(format!("{percent}%")));
            if let Some(c) = campaign.as_ref().filter(|_| cfg.show_country) {
                v.state = Some(format!("{} · {percent}%", c.country));
                if cfg.show_flag {
                    v.image = c.flag_url.clone();
                    v.image_text = Some(c.country.clone());
                }
            }
            v
        }
    }
}

fn playing(c: &Campaign, cfg: &Config, since_ms: i64) -> Card {
    let country = cfg.show_country.then(|| c.country.clone());
    let date = c.date.clone().filter(|_| cfg.show_date);
    let ideology = cfg.show_ideology.then(|| c.ideology.clone());
    let state = match (ideology, date) {
        (Some(i), Some(d)) => Some(format!("{i} · {d}")),
        (i, d) => i.or(d),
    };
    let image = if cfg.show_flag && cfg.show_country { c.flag_url.clone() } else { None };
    Card { image_text: image.as_ref().and(country.clone()), details: country, state, image, since_ms }
}

/// The first line of the notification area menu, and its tooltip.
pub fn status_line(activity: Option<&Activity>) -> String {
    let Some(activity) = activity else {
        return "Hearts of Iron IV isn't running".to_string();
    };
    match activity {
        Activity::Unknown => "Hearts of Iron IV is running".to_string(),
        Activity::Starting { percent } | Activity::Loading { percent, .. } => format!("Loading, {percent}%"),
        Activity::MainMenu => "In the main menu".to_string(),
        Activity::ChoosingCountry => "Starting a new campaign".to_string(),
        Activity::MultiplayerMenu => "In the multiplayer menu".to_string(),
        Activity::MultiplayerLobby => "In a multiplayer game".to_string(),
        Activity::Playing(None) => "In a campaign".to_string(),
        Activity::Playing(Some(c)) => match &c.date {
            Some(d) => format!("{}, {d}", c.country),
            None => c.country.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn campaign() -> Campaign {
        Campaign {
            tag: "GER".into(),
            country: "Greater Germanic Reich".into(),
            ideology: "Fascism".into(),
            date: Some("January 1936".into()),
            flag_url: Some("https://example.org/GER_fascism.png".into()),
        }
    }

    #[test]
    fn full_card() {
        let v = playing(&campaign(), &Config::default(), 0);
        assert_eq!(v.details.as_deref(), Some("Greater Germanic Reich"));
        assert_eq!(v.state.as_deref(), Some("Fascism · January 1936"));
        assert!(v.image.is_some());
    }

    #[test]
    fn hidden_country_hides_flag() {
        let cfg = Config { show_country: false, ..Config::default() };
        let v = playing(&campaign(), &cfg, 0);
        assert_eq!(v.details, None);
        assert_eq!(v.image, None);
    }

    #[test]
    fn status_lines() {
        assert_eq!(status_line(None), "Hearts of Iron IV isn't running");
        assert_eq!(status_line(Some(&Activity::Starting { percent: 40 })), "Loading, 40%");
        let c = campaign();
        assert_eq!(status_line(Some(&Activity::Playing(Some(c)))), "Greater Germanic Reich, January 1936");
    }
}
