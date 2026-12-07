//! Flag and badge images. Discord only shows images from a public web
//! address, so the game's flags and icons are converted to PNG once and served
//! from this repository's GitHub Pages site.

const SITE: &str = "https://nightbuffer.github.io/hoi4-presence/";
const BASE_URL: &str = "https://nightbuffer.github.io/hoi4-presence/flags/vanilla/";

/// Ideologies with a hosted icon, written by `tools/export-flags`. Mods with
/// ideologies of their own get no badge rather than a question mark.
const IDEOLOGY_ICONS: [&str; 5] = ["fascism", "democratic", "communism", "neutrality", "anarchism"];

pub fn ideology_icon(ideology: &str) -> Option<String> {
    IDEOLOGY_ICONS.contains(&ideology).then(|| format!("{SITE}icons/{ideology}.png"))
}

pub fn ironman_icon() -> String {
    format!("{SITE}icons/ironman.png")
}

/// Names of every hosted flag, sorted, one per line. Written by `tools/export-flags`.
const INDEX: &str = include_str!("../docs/flags/vanilla/index.txt");

fn hosted(name: &str) -> bool {
    // A lookup happens once per save, so a scan of the built-in list is
    // cheaper overall than keeping a set of 2,000 names in memory.
    INDEX.lines().any(|l| l == name)
}

/// The best hosted flag for a country, falling back from the most specific name.
pub fn flag_url(tag: &str, cosmetic: Option<&str>, ideology: &str) -> Option<String> {
    let mut names = Vec::with_capacity(4);
    if let Some(c) = cosmetic {
        names.push(format!("{c}_{ideology}"));
        names.push(c.to_string());
    }
    names.push(format!("{tag}_{ideology}"));
    names.push(tag.to_string());
    names.into_iter().find(|n| hosted(n)).map(|n| format!("{BASE_URL}{n}.png"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_from_most_specific() {
        let url = flag_url("GER", Some("NO_SUCH_COSMETIC"), "fascism").unwrap();
        assert!(url.ends_with("/GER_fascism.png"), "{url}");
        assert_eq!(flag_url("ZZZ", None, "fascism"), None);
    }

    #[test]
    fn icons_exist_for_every_name_the_app_uses() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/icons");
        for name in IDEOLOGY_ICONS.iter().chain(&["ironman"]) {
            assert!(dir.join(format!("{name}.png")).is_file(), "{name}");
        }
        assert_eq!(ideology_icon("social_conservative"), None);
        assert!(BASE_URL.starts_with(SITE));
    }

    #[test]
    fn index_is_sorted_and_clean() {
        let lines: Vec<&str> = INDEX.lines().collect();
        assert!(lines.len() > 1000);
        assert!(lines.windows(2).all(|w| w[0] < w[1]), "index.txt must be sorted and unique");
        assert!(lines.iter().all(|l| !l.is_empty() && !l.contains(['/', '\\', ' '])));
    }
}
