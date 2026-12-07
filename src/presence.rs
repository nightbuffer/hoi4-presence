//! Sends the activity to the Discord app on this computer, over its local pipe.

use crate::config::Config;
use crate::monitor::State;
use crate::tracker::{Activity as Doing, Campaign};
use discord_rich_presence::activity::{Activity, Assets, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
use std::time::{Duration, Instant};

const APPLICATION_ID: &str = "1579475049268646008";
/// Discord allows five updates per 20 seconds.
const MIN_GAP: Duration = Duration::from_secs(4);
const RETRY: Duration = Duration::from_secs(10);
/// Discord forgets the activity when it restarts, and a dead pipe only shows
/// up when written to, so the current activity is sent again this often.
const REFRESH: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
struct View {
    details: Option<String>,
    state: Option<String>,
    image: Option<String>,
    image_text: Option<String>,
    since_ms: i64,
}

pub struct Presence {
    client: Option<DiscordIpcClient>,
    last_try: Option<Instant>,
    last_sent: Option<Instant>,
    shown: Option<Option<View>>,
}

impl Presence {
    pub fn new() -> Presence {
        Presence { client: None, last_try: None, last_sent: None, shown: None }
    }

    /// True while an update is waiting for Discord's rate limit.
    pub fn pending(&self, state: &State, cfg: &Config) -> bool {
        self.shown.as_ref() != Some(&view(state, cfg))
    }

    /// Call after every look at the game; sends only when something changed
    /// (or to refresh) and Discord allows it.
    pub fn update(&mut self, state: &State, cfg: &Config) {
        let want = view(state, cfg);
        let stale = want.is_some() && self.last_sent.is_some_and(|t| t.elapsed() > REFRESH);
        if self.shown.as_ref() == Some(&want) && !stale {
            return;
        }
        if want.is_none() && self.client.is_none() {
            self.shown = Some(None);
            return;
        }
        if self.last_sent.is_some_and(|t| t.elapsed() < MIN_GAP) {
            return;
        }
        if !self.connect() {
            return;
        }
        let client = self.client.as_mut().unwrap();
        let result = match &want {
            Some(v) => client.set_activity(activity(v)),
            None => client.clear_activity(),
        };
        self.last_sent = Some(Instant::now());
        match result {
            Ok(()) => {
                if self.shown.as_ref() != Some(&want) {
                    crate::log!("presence: {want:?}");
                }
                self.shown = Some(want.clone());
                if want.is_none() {
                    // Game closed: let go of Discord until it starts again.
                    let _ = client.close();
                    self.client = None;
                }
            }
            Err(e) => {
                crate::log!("discord: {e}");
                self.client = None;
            }
        }
    }

    fn connect(&mut self) -> bool {
        if self.client.is_some() {
            return true;
        }
        if self.last_try.is_some_and(|t| t.elapsed() < RETRY) {
            return false;
        }
        self.last_try = Some(Instant::now());
        let mut c = DiscordIpcClient::new(APPLICATION_ID);
        match c.connect() {
            Ok(()) => {
                self.client = Some(c);
                true
            }
            Err(_) => false, // Discord isn't running; try again later.
        }
    }
}

fn view(state: &State, cfg: &Config) -> Option<View> {
    match state {
        State::NotRunning => None,
        State::Running { since_ms, activity } => {
            let since_ms = *since_ms;
            let text = |details: &str, state: Option<String>| View {
                details: Some(details.to_string()),
                state,
                image: None,
                image_text: None,
                since_ms,
            };
            Some(match activity {
                Doing::Unknown => View { details: None, state: None, image: None, image_text: None, since_ms },
                Doing::Starting { percent } => text("Loading...", Some(format!("{percent}%"))),
                Doing::MainMenu => text("In the main menu", None),
                Doing::ChoosingCountry => text("Starting a new campaign", None),
                Doing::MultiplayerMenu => text("In the multiplayer menu", None),
                Doing::MultiplayerLobby => text("In a multiplayer game", None),
                Doing::Playing(None) => text("In a campaign", None),
                Doing::Playing(Some(c)) => playing(c, cfg, since_ms),
                Doing::Loading { percent, campaign } => {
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
            })
        }
    }
}

fn playing(c: &Campaign, cfg: &Config, since_ms: i64) -> View {
    let country = cfg.show_country.then(|| c.country.clone());
    let date = c.date.filter(|_| cfg.show_date).map(|d| format!("{} {}", d.month_name(), d.year));
    let ideology = cfg.show_ideology.then(|| c.ideology.clone());
    let state = match (ideology, date) {
        (Some(i), Some(d)) => Some(format!("{i} · {d}")),
        (i, d) => i.or(d),
    };
    let image = if cfg.show_flag && cfg.show_country { c.flag_url.clone() } else { None };
    View { image_text: image.as_ref().and(country.clone()), details: country, state, image, since_ms }
}

fn activity(v: &View) -> Activity<'_> {
    let mut a = Activity::new().timestamps(Timestamps::new().start(v.since_ms));
    if let Some(d) = &v.details {
        a = a.details(d.as_str());
    }
    if let Some(s) = &v.state {
        a = a.state(s.as_str());
    }
    if let Some(img) = &v.image {
        let mut assets = Assets::new().large_image(img.as_str());
        if let Some(t) = &v.image_text {
            assets = assets.large_text(t.as_str());
        }
        a = a.assets(assets);
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save::GameDate;

    fn campaign() -> Campaign {
        Campaign {
            tag: "GER".into(),
            country: "Greater Germanic Reich".into(),
            ideology: "Fascism".into(),
            date: Some(GameDate { year: 1936, month: 1, day: 1, hour: 12 }),
            flag_url: Some("https://example.org/GER_fascism.png".into()),
        }
    }

    #[test]
    fn full_view() {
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
}
