//! How an activity reads: the Discord card and the status line in the menu.

use crate::config::Config;
use crate::tracker::{Activity, Campaign};

/// What Discord shows. `None` everywhere means the game name alone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Card {
    pub details: Option<String>,
    pub state: Option<String>,
    pub image: Option<String>,
    pub image_text: Option<String>,
    /// The small icon in the corner of `image`: ideology, or ironman.
    pub badge: Option<String>,
    pub badge_text: Option<String>,
    /// When the game started, in Unix milliseconds; Discord counts up from it.
    pub since_ms: i64,
}

pub fn card(activity: &Activity, since_ms: i64, cfg: &Config) -> Card {
    let text = |details: &str, state: Option<String>| Card {
        details: Some(details.to_string()),
        state,
        since_ms,
        ..Card::default()
    };
    match activity {
        Activity::Unknown => Card { since_ms, ..Card::default() },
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
    let ideology = c.sub_ideology.as_ref().filter(|_| cfg.show_sub_ideology).unwrap_or(&c.ideology);
    let country = cfg.show_country.then(|| c.country.clone());
    let image = if cfg.show_flag && cfg.show_country { c.flag_url.clone() } else { None };
    // The badge sits on the flag: ironman when it applies, since it's the
    // rarer fact, otherwise the ideology. Discord shows no badge without a flag.
    let (badge, badge_text) = match (&image, &c.ironman) {
        (None, _) => (None, None),
        (Some(_), Some(word)) => (Some(crate::flags::ironman_icon()), Some(word.clone())),
        (Some(_), None) if cfg.show_ideology => (c.ideology_icon.clone(), Some(ideology.clone())),
        _ => (None, None),
    };
    let difficulty = c.difficulty.clone().filter(|_| cfg.show_difficulty);
    // With no badge to show it, ironman goes in the text.
    let ironman = c.ironman.clone().filter(|_| badge.is_none() && cfg.show_difficulty);
    let parts =
        [cfg.show_ideology.then(|| ideology.clone()), c.date.clone().filter(|_| cfg.show_date), difficulty, ironman];
    let state = parts.into_iter().flatten().collect::<Vec<_>>().join(" · ");
    Card {
        image_text: image.as_ref().and(country.clone()),
        details: country,
        state: Some(state).filter(|s| !s.is_empty()),
        image,
        badge: badge_text.as_ref().and(badge),
        badge_text,
        since_ms,
    }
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
            difficulty: Some("Elite".into()),
            flag_url: Some("https://example.org/GER_fascism.png".into()),
            ideology_icon: Some("https://example.org/fascism.png".into()),
            ..Campaign::default()
        }
    }

    #[test]
    fn full_card() {
        let v = playing(&campaign(), &Config::default(), 0);
        assert_eq!(v.details.as_deref(), Some("Greater Germanic Reich"));
        assert_eq!(v.state.as_deref(), Some("Fascism · January 1936 · Elite"));
        assert!(v.image.is_some());
        assert_eq!(v.badge.as_deref(), Some("https://example.org/fascism.png"));
        assert_eq!(v.badge_text.as_deref(), Some("Fascism"));
    }

    #[test]
    fn ironman_takes_the_badge_or_the_text() {
        let c = Campaign { ironman: Some("Ironman".into()), ..campaign() };
        let v = playing(&c, &Config::default(), 0);
        assert!(v.badge.unwrap().ends_with("/icons/ironman.png"));
        assert_eq!(v.state.as_deref(), Some("Fascism · January 1936 · Elite"));
        // No flag for this country: no badge, so it's written out.
        let c = Campaign { flag_url: None, ..c };
        let v = playing(&c, &Config::default(), 0);
        assert_eq!(v.badge, None);
        assert_eq!(v.state.as_deref(), Some("Fascism · January 1936 · Elite · Ironman"));
    }

    #[test]
    fn leader_ideology_or_party() {
        let c = Campaign { sub_ideology: Some("Nazism".into()), ..campaign() };
        let v = playing(&c, &Config::default(), 0);
        assert_eq!(v.state.as_deref(), Some("Nazism · January 1936 · Elite"));
        assert_eq!(v.badge_text.as_deref(), Some("Nazism"));
        let cfg = Config { show_sub_ideology: false, ..Config::default() };
        assert_eq!(playing(&c, &cfg, 0).state.as_deref(), Some("Fascism · January 1936 · Elite"));
    }

    #[test]
    fn options_switch_parts_off() {
        let cfg = Config { show_ideology: false, show_difficulty: false, ..Config::default() };
        let v = playing(&campaign(), &cfg, 0);
        assert_eq!(v.state.as_deref(), Some("January 1936"));
        assert_eq!(v.badge, None);
        let cfg = Config { show_ideology: false, show_date: false, show_difficulty: false, ..Config::default() };
        assert_eq!(playing(&campaign(), &cfg, 0).state, None);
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
