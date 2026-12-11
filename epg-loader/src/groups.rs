//! Choosing a main group (category) for each programme.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::Path;

use crate::tmdb::TmdbInfo;
use crate::tvmaze::Show;

pub const GROUPS: [&str; 8] = ["Movie", "Series", "News", "Weather", "Sports", "Kids", "Music", "Documentary"];

/// Shipped rules, used when rules.toml is missing.
pub const DEFAULT_RULES: &str = include_str!("../rules.toml");

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Rules {
    pub category_rule: Vec<Rule>,
    pub keyword_rule: Vec<Rule>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Rule {
    pub group: String,
    #[serde(rename = "match")]
    pub matches: Vec<String>,
}

impl Rules {
    pub fn load(path: &Path) -> Result<Rules> {
        if path.exists() {
            let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            Self::parse(&text).with_context(|| format!("parsing {}", path.display()))
        } else {
            Self::parse(DEFAULT_RULES).context("parsing built-in rules")
        }
    }

    pub fn parse(text: &str) -> Result<Rules> {
        let mut r: Rules = toml::from_str(text)?;
        for rule in r.category_rule.iter_mut().chain(r.keyword_rule.iter_mut()) {
            rule.group = canonical_group(&rule.group);
            rule.matches = rule.matches.iter().map(|m| normalize_words(m)).filter(|m| !m.is_empty()).collect();
        }
        Ok(r)
    }
}

/// The rules without comments or blank lines, to tell an untouched copy from an edited one.
fn rules_body(text: &str) -> String {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect::<Vec<_>>().join("\n")
}

/// SHA-256 of the rules (without comments) of earlier built-in versions.
const OLD_DEFAULT_BODIES: [&str; 1] = [
    // Before Weather (up to 0.15.25).
    "22e45a5b11cf97cb6ad3dff4ff4c6e00bcdda7324310680f38e717709fe3ab83",
];

/// What `upgrade_rules` did.
#[derive(Debug, PartialEq)]
pub enum RulesUpgrade {
    /// Already the current rules, edited or not.
    Current,
    /// An untouched copy of earlier built-in rules: replaced with the current ones.
    Replaced,
    /// Edited by hand and without the Weather rules: left as it is.
    Edited,
}

/// Replace a rules.toml that is an untouched copy of earlier built-in rules with the
/// current ones; a copy edited by hand is never changed.
pub fn upgrade_rules(path: &Path) -> Result<RulesUpgrade> {
    use sha2::{Digest, Sha256};
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let body = rules_body(&text);
    if body == rules_body(DEFAULT_RULES) {
        return Ok(RulesUpgrade::Current);
    }
    let hash: String = Sha256::digest(body.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    if OLD_DEFAULT_BODIES.contains(&hash.as_str()) {
        std::fs::write(path, DEFAULT_RULES).with_context(|| format!("writing {}", path.display()))?;
        return Ok(RulesUpgrade::Replaced);
    }
    let has_weather = Rules::parse(&text).map(|r| r.category_rule.iter().chain(&r.keyword_rule).any(|x| x.group == "Weather")).unwrap_or(true);
    Ok(if has_weather { RulesUpgrade::Current } else { RulesUpgrade::Edited })
}

/// Lowercase words separated by single spaces; "&" becomes "and".
/// "Grey's Anatomy!" -> "grey s anatomy"
pub fn normalize_words(s: &str) -> String {
    fn push_word_char(out: &mut String, gap: &mut bool, c: char) {
        if *gap && !out.is_empty() {
            out.push(' ');
        }
        *gap = false;
        out.extend(c.to_lowercase());
    }
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.chars() {
        if c == '&' {
            gap = true;
            for a in "and".chars() {
                push_word_char(&mut out, &mut gap, a);
            }
            gap = true;
        } else if c.is_alphanumeric() {
            push_word_char(&mut out, &mut gap, c);
        } else {
            gap = true;
        }
    }
    out
}

/// Whole-word / whole-phrase match. `phrases` must already be normalised.
fn has_phrase(text: &str, phrases: &[String]) -> bool {
    let hay = format!(" {} ", normalize_words(text));
    phrases.iter().any(|p| hay.contains(&format!(" {p} ")))
}

/// "kids" -> "Kids"; unknown names are kept as typed.
pub fn canonical_group(g: &str) -> String {
    let t = g.trim();
    GROUPS
        .iter()
        .find(|x| x.eq_ignore_ascii_case(t))
        .map(|x| x.to_string())
        .unwrap_or_else(|| t.to_string())
}

pub struct GroupInput<'a> {
    pub override_group: Option<&'a str>,
    pub categories: &'a [String],
    pub tmdb: Option<&'a TmdbInfo>,
    /// The TVmaze show the title matched (only used when nothing else gives a group).
    pub tvmaze: Option<&'a Show>,
    pub title: &'a str,
    pub is_tv: bool,
}

/// Steps 1 and 2: the channel override's group, then the source's own categories.
pub fn source_group(override_group: Option<&str>, categories: &[String], rules: &Rules) -> Option<String> {
    if let Some(g) = override_group.map(str::trim).filter(|g| !g.is_empty()) {
        return Some(canonical_group(g));
    }
    // Weather is narrower than News, which sources often give it as well.
    if categories.iter().any(|c| c.trim().eq_ignore_ascii_case("Weather")) {
        return Some("Weather".to_string());
    }
    for c in categories {
        if let Some(g) = GROUPS.iter().find(|x| x.eq_ignore_ascii_case(c.trim())) {
            return Some(g.to_string());
        }
    }
    for rule in &rules.category_rule {
        if categories.iter().any(|c| has_phrase(c, &rule.matches)) {
            return Some(rule.group.clone());
        }
    }
    None
}

// TMDB genre ids (the same in every language).
const G_ANIMATION: u64 = 16;
const G_DOCUMENTARY: u64 = 99;
const G_MUSIC: u64 = 10402;
const G_FAMILY: u64 = 10751;
const G_KIDS: u64 = 10762;
const G_NEWS: u64 = 10763;

/// Step 3: TMDB genres, then media type.
pub fn tmdb_group(info: &TmdbInfo) -> Option<&'static str> {
    if !info.found {
        return None;
    }
    let has = |g: u64| info.genre_ids.contains(&g);
    if has(G_KIDS) || (has(G_ANIMATION) && has(G_FAMILY)) {
        return Some("Kids");
    }
    if has(G_DOCUMENTARY) {
        return Some("Documentary");
    }
    if has(G_NEWS) {
        return Some("News");
    }
    if has(G_MUSIC) {
        return Some("Music");
    }
    match info.media_type.as_str() {
        "movie" => Some("Movie"),
        "tv" => Some("Series"),
        "sports" | "team" => Some("Sports"),
        _ => None,
    }
}

/// Step 4: the TVmaze show's type and genres. TVmaze only lists TV shows, so a
/// match that fits nothing narrower is a Series. TVmaze has no weather type: a
/// news show named like a forecast is Weather.
pub fn tvmaze_group(show: &Show) -> Option<&'static str> {
    if !show.found {
        return None;
    }
    let genre = |g: &str| show.genres.iter().any(|x| x.eq_ignore_ascii_case(g));
    let kind = |k: &str| show.kind.eq_ignore_ascii_case(k);
    let name = format!(" {} ", normalize_words(&show.name));
    if (kind("News") || genre("Nature")) && WEATHER_WORDS.iter().any(|w| name.contains(&format!(" {w} "))) {
        return Some("Weather");
    }
    if genre("Children") {
        return Some("Kids");
    }
    if kind("Documentary") {
        return Some("Documentary");
    }
    if kind("News") {
        return Some("News");
    }
    if kind("Sports") || genre("Sports") {
        return Some("Sports");
    }
    if genre("Music") {
        return Some("Music");
    }
    Some("Series")
}

/// Words that make a TVmaze news show a weather show.
const WEATHER_WORDS: [&str; 5] = ["weather", "forecast", "accuweather", "weathernation", "storm"];

pub fn choose_group(input: &GroupInput, rules: &Rules) -> Option<String> {
    if let Some(g) = source_group(input.override_group, input.categories, rules) {
        return Some(g);
    }
    if let Some(g) = input.tmdb.and_then(tmdb_group) {
        return Some(g.to_string());
    }
    for rule in &rules.keyword_rule {
        if has_phrase(input.title, &rule.matches) {
            return Some(rule.group.clone());
        }
    }
    if let Some(g) = input.tvmaze.and_then(tvmaze_group) {
        return Some(g.to_string());
    }
    if input.is_tv {
        return Some("Series".to_string());
    }
    None
}

/// True unless the programme already has this category (case-insensitive).
pub fn needs_category(group: &str, existing: &[String]) -> bool {
    !existing.iter().any(|c| c.trim().eq_ignore_ascii_case(group))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Rules {
        Rules::parse(DEFAULT_RULES).unwrap()
    }

    fn cats(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn info(media: &str, genres: &[u64]) -> TmdbInfo {
        TmdbInfo { found: true, media_type: media.into(), genre_ids: genres.to_vec(), ..Default::default() }
    }

    fn pick(over: Option<&str>, c: &[&str], t: Option<&TmdbInfo>, title: &str, tv: bool) -> Option<String> {
        let c = cats(c);
        choose_group(&GroupInput { override_group: over, categories: &c, tmdb: t, tvmaze: None, title, is_tv: tv }, &rules())
    }

    #[test]
    fn normalises_words() {
        assert_eq!(normalize_words("Grey's Anatomy!"), "grey s anatomy");
        assert_eq!(normalize_words("Law & Order"), "law and order");
        assert_eq!(normalize_words("  NEWS  at   Ten "), "news at ten");
    }

    #[test]
    fn maps_source_categories() {
        assert_eq!(pick(None, &["Film"], None, "x", false).as_deref(), Some("Movie"));
        assert_eq!(pick(None, &["series"], None, "x", false).as_deref(), Some("Series"));
        assert_eq!(pick(None, &["Sports event"], None, "x", false).as_deref(), Some("Sports"));
        assert_eq!(pick(None, &["Movie / Drama"], None, "x", false).as_deref(), Some("Movie"));
        assert_eq!(pick(None, &["Children's"], None, "x", false).as_deref(), Some("Kids"));
        // "Newsroom" is not the word "news".
        assert_eq!(pick(None, &["Newsroom"], None, "x", false), None);
    }

    #[test]
    fn channel_override_wins() {
        assert_eq!(pick(Some("kids"), &["Film"], Some(&info("movie", &[])), "x", false).as_deref(), Some("Kids"));
        assert_eq!(pick(Some("  "), &["Film"], None, "x", false).as_deref(), Some("Movie"));
    }

    #[test]
    fn uses_tmdb_genres_then_media_type() {
        assert_eq!(pick(None, &[], Some(&info("movie", &[18])), "x", false).as_deref(), Some("Movie"));
        assert_eq!(pick(None, &[], Some(&info("tv", &[18])), "x", false).as_deref(), Some("Series"));
        assert_eq!(pick(None, &[], Some(&info("movie", &[99])), "x", false).as_deref(), Some("Documentary"));
        assert_eq!(pick(None, &[], Some(&info("tv", &[10762, 16])), "x", true).as_deref(), Some("Kids"));
        assert_eq!(pick(None, &[], Some(&info("tv", &[10763])), "x", true).as_deref(), Some("News"));
        let not_found = TmdbInfo::default();
        assert_eq!(pick(None, &[], Some(&not_found), "x", false), None);
    }

    #[test]
    fn falls_back_to_title_keywords_then_series() {
        assert_eq!(pick(None, &[], None, "Premier League Football", false).as_deref(), Some("Sports"));
        assert_eq!(pick(None, &[], None, "Evening News", false).as_deref(), Some("News"));
        assert_eq!(pick(None, &[], None, "Some Drama", true).as_deref(), Some("Series"));
        assert_eq!(pick(None, &[], None, "Some Drama", false), None);
    }

    fn show(kind: &str, genres: &[&str], name: &str) -> Show {
        Show { found: true, kind: kind.into(), name: name.into(), genres: genres.iter().map(|g| g.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn tvmaze_type_and_genres_give_a_group_last() {
        assert_eq!(tvmaze_group(&show("News", &[], "Dateline")), Some("News"));
        assert_eq!(tvmaze_group(&show("Sports", &[], "Inside the NBA")), Some("Sports"));
        assert_eq!(tvmaze_group(&show("Scripted", &["Children", "Comedy"], "Bluey")), Some("Kids"));
        assert_eq!(tvmaze_group(&show("Animation", &["Comedy"], "The Simpsons")), Some("Series"));
        assert_eq!(tvmaze_group(&show("Documentary", &["History"], "Ancient Aliens")), Some("Documentary"));
        assert_eq!(tvmaze_group(&show("Variety", &["Music"], "Austin City Limits")), Some("Music"));
        assert_eq!(tvmaze_group(&show("Talk Show", &[], "Comics Unleashed")), Some("Series"));
        assert_eq!(tvmaze_group(&show("News", &[], "AccuWeather Early")), Some("Weather"));
        assert_eq!(tvmaze_group(&Show::default()), None);
        // Only when nothing else fits: source, match and title words come first; then Series for episodes.
        let rules = rules();
        let kids = show("Scripted", &["Children"], "Bluey");
        let pick = |cs: &[&str], title: &str, tv: bool| {
            let c = cats(cs);
            choose_group(&GroupInput { override_group: None, categories: &c, tmdb: None, tvmaze: Some(&kids), title, is_tv: tv }, &rules)
        };
        assert_eq!(pick(&[], "Bluey", false).as_deref(), Some("Kids"));
        assert_eq!(pick(&[], "Bluey", true).as_deref(), Some("Kids"));
        assert_eq!(pick(&["Film"], "Bluey", false).as_deref(), Some("Movie"));
        assert_eq!(pick(&[], "Bluey News", false).as_deref(), Some("News"));
    }

    #[test]
    fn weather_from_categories_and_titles() {
        assert_eq!(pick(None, &["Weather"], None, "x", false).as_deref(), Some("Weather"));
        assert_eq!(pick(None, &["News / Weather"], None, "x", false).as_deref(), Some("Weather"));
        assert_eq!(pick(None, &[], None, "Local Forecast", false).as_deref(), Some("Weather"));
        assert_eq!(pick(None, &[], None, "AccuWeather Early", true).as_deref(), Some("Weather"));
        assert_eq!(pick(None, &[], None, "Weather Center Live", false).as_deref(), Some("Weather"));
        // News that only mentions the weather is still News.
        assert_eq!(pick(None, &["News"], None, "News and Weather", false).as_deref(), Some("News"));
        assert_eq!(pick(None, &[], None, "Evening News", false).as_deref(), Some("News"));
    }

    #[test]
    fn untouched_old_rules_are_replaced_and_edited_ones_kept() {
        let dir = std::env::temp_dir().join(format!("epgarr-rules-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rules.toml");
        // The rules before Weather, with other comments and Windows line ends: replaced.
        let old = DEFAULT_RULES
            .replace("[[category_rule]]\ngroup = \"Weather\"\nmatch = [\"weather\", \"forecast\", \"meteorology\"]\n\n", "")
            .replace("[[keyword_rule]]\ngroup = \"Weather\"\nmatch = [\"weather\", \"forecast\", \"accuweather\", \"weathernation\", \"weatherscan\", \"weather channel\", \"storm tracker\"]\n\n", "")
            .replace("[\"news\", \"current affairs\", \"newsmagazine\"", "[\"news\", \"current affairs\", \"weather\", \"newsmagazine\"")
            .replace("\"bulletin\", \"breakfast news\"", "\"bulletin\", \"weather\", \"breakfast news\"")
            .replace("# Category rules.", "# My notes\n# Category rules.")
            .replace('\n', "\r\n");
        std::fs::write(&path, &old).unwrap();
        assert_eq!(upgrade_rules(&path).unwrap(), RulesUpgrade::Replaced);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_RULES);
        assert_eq!(upgrade_rules(&path).unwrap(), RulesUpgrade::Current);
        // Edited by hand: never changed.
        let edited = old.replace("\"unplugged\"", "\"unplugged\", \"big band\"");
        std::fs::write(&path, &edited).unwrap();
        assert_eq!(upgrade_rules(&path).unwrap(), RulesUpgrade::Edited);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn never_duplicates_a_category() {
        assert!(!needs_category("Movie", &cats(&["Film", " movie "])));
        assert!(needs_category("Movie", &cats(&["Film"])));
    }
}
