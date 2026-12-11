//! TVmaze's daily schedule: which episodes air for the first time on a day.
//!
//! For programmes with no episode number, episode title or description that tells the episode,
//! the schedule still says when a series shows a new episode: an airing of a scheduled show
//! within a few hours of its airtime is NEW (PREMIERE for S01E01); any other airing of a known
//! series is a REPEAT. `/schedule?country=US` gives US broadcast and cable, `/schedule/web` the
//! streaming services (all countries: Netflix and the like have none). The episode match in
//! `episodes` wins when it finds the episode.

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use crate::groups::normalize_words;
use crate::timeutil;
#[cfg(test)]
use crate::xmltv::{TAG_LIVE, TAG_NEW, TAG_PREMIERE, TAG_REPEAT};

/// The schedule's days are US days: a day starts at midnight Eastern (UTC-5; an hour off in
/// summer changes nothing at the "few hours" this works with).
const DAY_OFFSET: i64 = 5 * 3600;
/// An airing this close to the scheduled airtime is that airing (the West Coast feed is 3 hours later).
pub const NEAR: i64 = 4 * 3600;
/// Days ahead that are fetched at most, and days back that are kept.
pub const DAYS_AHEAD: i64 = 14;
pub const DAYS_BACK: i64 = 2;
/// A day still to come is asked for again after this long (TVmaze adds and moves episodes).
const REFRESH: i64 = 6 * 3600;
/// Between two requests (TVmaze allows 20 in 10 seconds; the episode lookups run too).
const GAP: Duration = Duration::from_millis(600);

/// A News or Sports show this close to its scheduled airtime is on live (the feeds in the
/// network's own time zone and the next one; further west it is usually shown later).
pub const LIVE_NEAR: i64 = 90 * 60;

/// The lists per day: one per country (TVmaze's code: "US", "GB", …) and streaming.
fn kinds(countries: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = countries
        .iter()
        .map(|c| country_code(c))
        .map(|cc| (cc.to_ascii_lowercase(), format!("/schedule?country={cc}&date=")))
        .collect();
    out.dedup();
    out.push(("web".into(), "/schedule/web?date=".into()));
    out
}

/// Countries with at most this many schedules per guide; a country needs this share of the channels.
pub const MAX_COUNTRIES: usize = 8;
const MIN_SHARE: f64 = 0.01;

/// The countries a guide's channels are in, from their ids ("bbcone.uk", "WGNTV.us"), most
/// channels first, plus the guide's own country setting. Countries with only a few channels
/// (under 1%, or under 5 channels) are left out.
pub fn countries_of<'a>(channel_ids: impl IntoIterator<Item = &'a str>, own: &str) -> Vec<String> {
    let mut count: HashMap<String, usize> = HashMap::new();
    let mut total = 0usize;
    for id in channel_ids {
        total += 1;
        if let Some((_, cc)) = id.rsplit_once('.') {
            if cc.len() == 2 && cc.chars().all(|c| c.is_ascii_alphabetic()) {
                *count.entry(country_code(cc)).or_default() += 1;
            }
        }
    }
    let mut v: Vec<(String, usize)> = count.into_iter().filter(|(_, n)| *n >= 5 && *n as f64 >= total as f64 * MIN_SHARE).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut out = vec![country_code(own)];
    for (cc, _) in v {
        if out.len() >= MAX_COUNTRIES {
            break;
        }
        if !out.contains(&cc) {
            out.push(cc);
        }
    }
    out
}

/// The guide's country setting ("us", "uk") as TVmaze writes it ("US", "GB").
pub fn country_code(country: &str) -> String {
    match country.trim().to_ascii_uppercase().as_str() {
        "UK" => "GB".into(),
        c if c.len() == 2 && c.chars().all(|x| x.is_ascii_uppercase()) => c.into(),
        _ => "US".into(),
    }
}

/// The US day (days since 1970-01-01) a moment falls on.
pub fn day_of(t: i64) -> i64 {
    (t - DAY_OFFSET).div_euclid(86_400)
}

fn day_name(day: i64) -> String {
    let (y, m, d) = timeutil::civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// One scheduled first airing.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Slot {
    at: i64,
    season: u32,
    number: u32,
    /// A News or Sports show (TVmaze's type): live at its airtime.
    live: bool,
}

/// A scheduled first airing near a programme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    /// How long after the scheduled airtime the programme starts (negative: before).
    pub after: i64,
    /// A season's first episode (not news, sports or seasons that are years).
    pub premiere: bool,
    /// Shown live at its airtime (sports, daily and morning news).
    pub live: bool,
}

/// The schedules of the guide's days, by normalised show name.
#[derive(Default)]
pub struct Schedule {
    shows: HashMap<String, Vec<Slot>>,
    /// The days whose schedules are here: only their programmes are tagged.
    days: HashSet<i64>,
}

impl Schedule {
    pub fn load(conn: &Connection, days: &BTreeSet<i64>, countries: &[String]) -> Result<Schedule> {
        let mut s = Schedule::default();
        let kinds: Vec<String> = kinds(countries).into_iter().map(|(k, _)| k).collect();
        let mut st = conn.prepare("SELECT kind, shows FROM tvmaze_schedule WHERE day = ?1")?;
        for &day in days {
            let rows = st.query_map(params![day_name(day)], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut any = false;
            for row in rows {
                let (kind, text) = row?;
                if kinds.contains(&kind) {
                    s.add_lines(&text);
                    any = true;
                }
            }
            if any {
                s.days.insert(day);
            }
        }
        Ok(s)
    }

    fn add_lines(&mut self, text: &str) {
        for line in text.lines() {
            let mut f = line.split('\t');
            let (Some(norm), Some(at), Some(season), Some(number)) = (f.next(), f.next(), f.next(), f.next()) else { continue };
            let (Ok(at), Ok(season), Ok(number)) = (at.parse(), season.parse(), number.parse()) else { continue };
            let live = f.next() == Some("live");
            self.shows.entry(norm.to_string()).or_default().push(Slot { at, season, number, live });
        }
    }

    /// A schedule from TVmaze's lists, for tests elsewhere.
    #[cfg(test)]
    pub fn from_lists(lists: &[Value], days: impl IntoIterator<Item = i64>) -> Schedule {
        let mut s = Schedule::default();
        for v in lists {
            s.add_lines(&lines_from(v));
        }
        s.days.extend(days);
        s
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.shows.is_empty()
    }

    /// Is this series in the schedule at all (on any of the days)?
    pub fn knows(&self, norm: &str) -> bool {
        self.shows.contains_key(norm)
    }

    /// The scheduled first airing of `norm` nearest to `start`, within a day; None when there is
    /// none or that day's schedule is not here.
    pub fn find(&self, norm: &str, start: i64) -> Option<Found> {
        if !self.days.contains(&day_of(start)) && !self.days.contains(&day_of(start - NEAR)) {
            return None;
        }
        let s = self.shows.get(norm)?.iter().filter(|s| (start - s.at).abs() < 86_400).min_by_key(|s| (s.at - start).abs())?;
        Some(Found {
            after: start - s.at,
            premiere: s.number == 1 && !s.live && s.season < crate::episodes::YEAR_SEASON,
            live: s.live,
        })
    }

    /// The tags for an airing of `norm` at `start`: NEW near a scheduled airtime (PREMIERE too
    /// for a season's first episode, LIVE too for news and sports right at it), REPEAT for another
    /// airing of a series known here or elsewhere (`known`), else none. Only for days whose
    /// schedule is here.
    #[cfg(test)]
    pub fn tags(&self, norm: &str, start: i64, known: bool) -> u8 {
        if !self.days.contains(&day_of(start)) && !self.days.contains(&day_of(start - NEAR)) {
            return 0;
        }
        let slots = self.shows.get(norm);
        if let Some(s) = slots.and_then(|v| v.iter().filter(|s| (s.at - start).abs() <= NEAR).min_by_key(|s| (s.at - start).abs())) {
            let mut t = TAG_NEW;
            // A season's first episode; not for news and sports, nor shows whose "seasons" are years.
            if s.number == 1 && !s.live && s.season < crate::episodes::YEAR_SEASON {
                t |= TAG_PREMIERE;
            }
            if s.live && (s.at - start).abs() <= LIVE_NEAR {
                t |= TAG_LIVE;
            }
            return t;
        }
        if slots.is_some() || known {
            TAG_REPEAT
        } else {
            0
        }
    }
}

/// One day's list from TVmaze -> "norm\tairstamp\tseason\tnumber\tlive" lines ("live" for
/// shows on live, see `is_live`, else "-"). Specials (no number) count as episode 0, so they are never
/// a PREMIERE.
fn lines_from(v: &Value) -> String {
    let mut out = String::new();
    for e in v.as_array().map(Vec::as_slice).unwrap_or_default() {
        let show = e.get("show").or_else(|| e.pointer("/_embedded/show"));
        let Some(name) = show.and_then(|s| s["name"].as_str()) else { continue };
        let Some(at) = e["airstamp"].as_str().and_then(crate::episodes::parse_stamp) else { continue };
        let norm = normalize_words(name);
        if norm.chars().count() < 2 {
            continue;
        }
        let season = e["season"].as_u64().unwrap_or(0);
        let number = e["number"].as_u64().unwrap_or(0);
        let live = if is_live(show, e["airtime"].as_str()) { "live" } else { "-" };
        out.push_str(&format!("{norm}\t{at}\t{season}\t{number}\t{live}\n"));
    }
    out
}

/// Is this show on live at its airtime? Sports, yes. News: the daily programmes (on 5 days a
/// week or more) and the morning ones (Meet the Press, Face the Nation), not the weekly evening
/// magazines (60 Minutes, Dateline), which are taped.
fn is_live(show: Option<&Value>, airtime: Option<&str>) -> bool {
    let Some(show) = show else { return false };
    match show["type"].as_str() {
        Some("Sports") => true,
        Some("News") => {
            let days = show.pointer("/schedule/days").and_then(Value::as_array).map_or(0, Vec::len);
            let morning = airtime.and_then(|t| t.get(0..2)?.parse::<u32>().ok()).is_some_and(|h| h < 12);
            days >= 5 || morning
        }
        _ => false,
    }
}

/// Note the days a programme starting at `t` needs: its day and the one before (a late-night
/// airing belongs to the evening before).
pub fn note_days(days: &mut BTreeSet<i64>, t: i64) {
    days.insert(day_of(t));
    days.insert(day_of(t - NEAR));
    // Countries east of New York start their day earlier.
    days.insert(day_of(t + NEAR));
}

/// The noted days worth fetching: from `DAYS_BACK` days ago to `DAYS_AHEAD` days ahead.
pub fn days_to_fetch(days: &BTreeSet<i64>, now: i64) -> BTreeSet<i64> {
    let today = day_of(now);
    days.range(today - DAYS_BACK..=today + DAYS_AHEAD).copied().collect()
}

/// Fetch the days that are missing or due again. Returns how many lists were fetched. Several
/// guides build at once: one fetches, the others wait and then find them saved.
pub async fn refresh(conn: &Connection, client: &reqwest::Client, base: &str, countries: &[String], days: &BTreeSet<i64>, now: i64) -> Result<usize> {
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE_AT_A_TIME.lock().await;
    let today = day_of(now);
    let mut have: HashMap<(String, String), i64> = HashMap::new();
    {
        let mut st = conn.prepare("SELECT day, kind, fetched_at FROM tvmaze_schedule")?;
        for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))? {
            let (d, k, at) = r?;
            have.insert((d, k), at);
        }
    }
    let mut fetched = 0;
    let mut first = true;
    for &day in days {
        let name = day_name(day);
        for (kind, path) in kinds(countries) {
            let due = match have.get(&(name.clone(), kind.clone())) {
                None => true,
                // A day that is over does not change any more once it was fetched after it ended.
                Some(&at) => day >= today - 1 && now - at >= REFRESH,
            };
            if !due {
                continue;
            }
            if !first {
                tokio::time::sleep(GAP).await;
            }
            first = false;
            let url = format!("{}{path}{name}", base.trim_end_matches('/'));
            let mut tries = 0;
            let body = loop {
                let r = client.get(&url).timeout(Duration::from_secs(30)).send().await.map_err(|e| anyhow!("TVmaze schedule: {}", e.without_url()))?;
                match r.status().as_u16() {
                    429 if tries < 2 => {
                        tries += 1;
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                    s if !(200..300).contains(&s) => return Err(anyhow!("TVmaze schedule {name}: HTTP {s}")),
                    _ => break r.bytes().await.map_err(|e| anyhow!("TVmaze schedule: {}", e.without_url()))?,
                }
            };
            let v: Value = serde_json::from_slice(&body).map_err(|e| anyhow!("TVmaze schedule {name}: {e}"))?;
            let lines = lines_from(&v);
            crate::db::retry_busy("TVmaze schedule", || {
                conn.execute(
                    "INSERT OR REPLACE INTO tvmaze_schedule (day, kind, fetched_at, shows) VALUES (?1, ?2, ?3, ?4)",
                    params![name, kind, now, lines],
                )?;
                Ok(())
            })
            .await?;
            fetched += 1;
        }
    }
    // Days long past are of no use any more.
    let _ = conn.execute("DELETE FROM tvmaze_schedule WHERE day < ?1", params![day_name(today - DAYS_BACK)]);
    Ok(fetched)
}

/// The site's address from the configured TVmaze lookup address ("https://api.tvmaze.com/singlesearch/shows").
pub fn base_of(tvmaze_url: &str) -> &str {
    tvmaze_url.trim_end_matches('/').trim_end_matches("/singlesearch/shows")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn days_are_us_days() {
        // 2026-12-11 03:00 UTC is still the 10th in New York.
        let t = timeutil::days_from_civil(2026, 12, 11) * 86_400 + 3 * 3600;
        assert_eq!(day_name(day_of(t)), "2026-12-10");
        assert_eq!(day_name(day_of(t + 3 * 3600)), "2026-12-11");
        let mut noted = BTreeSet::new();
        note_days(&mut noted, t + 86_400 * 30);
        note_days(&mut noted, t + 3 * 3600);
        let days = days_to_fetch(&noted, t);
        assert_eq!(days.iter().map(|d| day_name(*d)).collect::<Vec<_>>(), vec!["2026-12-10", "2026-12-11"], "the far future is left out");
        let ids = ["a.uk", "b.uk", "c.uk", "d.uk", "e.uk", "f.us", "g.ca", "h", "i.uk"];
        assert_eq!(countries_of(ids, "us"), vec!["US", "GB"], "few Canadian channels: left out");
    }

    #[test]
    fn tags_from_the_schedule() {
        let day = timeutil::days_from_civil(2026, 12, 11);
        let eight_pm_et = day * 86_400 + 25 * 3600; // 20:00 EST = 01:00 UTC the next day
        let us = json!([
            {"airstamp": "2026-12-12T01:00:00+00:00", "season": 3, "number": 7, "show": {"name": "The Rookie"}},
            {"airstamp": "2026-12-12T02:00:00+00:00", "season": 1, "number": 1, "show": {"name": "Brand New Show"}},
            {"airstamp": "bad", "season": 1, "number": 1, "show": {"name": "Broken"}},
            {"airstamp": "2026-12-11T23:30:00+00:00", "airtime": "18:30", "season": 2026, "number": 1, "show": {"name": "Evening News", "type": "News", "schedule": {"days": ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday"]}}},
            {"airstamp": "2026-12-12T00:00:00+00:00", "airtime": "19:00", "season": 58, "number": 12, "show": {"name": "Weekly Magazine", "type": "News", "schedule": {"days": ["Sunday"]}}},
            {"airstamp": "2026-12-11T14:00:00+00:00", "airtime": "09:00", "season": 78, "number": 10, "show": {"name": "Sunday Talk", "type": "News", "schedule": {"days": ["Sunday"]}}}
        ]);
        let web = json!([{"airstamp": "2026-12-11T08:00:00+00:00", "season": 2, "number": 1, "_embedded": {"show": {"name": "Streamed!"}}}]);
        let mut s = Schedule::default();
        s.add_lines(&lines_from(&us));
        s.add_lines(&lines_from(&web));
        s.days.insert(day);
        assert!(s.knows("rookie") || s.knows("the rookie"));
        let rookie = normalize_words("The Rookie");
        assert_eq!(s.tags(&rookie, eight_pm_et, false), TAG_NEW, "at its airtime");
        assert_eq!(s.tags(&rookie, eight_pm_et + 3 * 3600, false), TAG_NEW, "the West Coast feed");
        assert_eq!(s.tags(&rookie, eight_pm_et - 10 * 3600, false), TAG_REPEAT, "the same day, hours before");
        assert_eq!(s.tags(&normalize_words("Brand New Show"), eight_pm_et + 3600, false), TAG_NEW | TAG_PREMIERE);
        assert_eq!(s.tags(&normalize_words("Streamed!"), day * 86_400 + 9 * 3600, false), TAG_NEW | TAG_PREMIERE, "a season premiere");
        assert_eq!(s.tags(&normalize_words("Broken"), eight_pm_et, false), 0, "no airtime, not in it");
        assert_eq!(s.tags("friends", eight_pm_et, true), TAG_REPEAT, "a known series not on the schedule");
        assert_eq!(s.tags("friends", eight_pm_et, false), 0, "not known: nothing");
        assert_eq!(s.tags(&rookie, eight_pm_et + 5 * 86_400, true), 0, "a day without its schedule");
        // News and sports are on live at their airtime; the West Coast's later showing is not.
        let news = normalize_words("Evening News");
        let at = day * 86_400 + 23 * 3600 + 1800;
        assert_eq!(s.tags(&news, at, false), TAG_NEW | TAG_LIVE, "no PREMIERE for news");
        assert_eq!(s.tags(&normalize_words("Weekly Magazine"), day * 86_400 + 86_400, false), TAG_NEW, "an evening magazine is taped");
        assert_eq!(s.tags(&normalize_words("Sunday Talk"), day * 86_400 + 14 * 3600, false), TAG_NEW | TAG_LIVE, "a morning one is live");
        assert_eq!(s.tags(&news, at + 3600, false), TAG_NEW | TAG_LIVE, "Central");
        assert_eq!(s.tags(&news, at + 3 * 3600, false), TAG_NEW, "Pacific: later");
        assert_eq!(country_code("uk"), "GB");
        assert_eq!(country_code("ca"), "CA");
        assert_eq!(country_code(""), "US");
    }

    #[test]
    fn saved_and_loaded() {
        let conn = crate::db::open_memory();
        let day = timeutil::days_from_civil(2026, 12, 11);
        conn.execute(
            "INSERT INTO tvmaze_schedule (day, kind, fetched_at, shows) VALUES ('2026-12-11', 'us', 1, ?1)",
            [lines_from(&json!([{"airstamp": "2026-12-12T01:00:00+00:00", "season": 3, "number": 7, "show": {"name": "The Rookie"}}]))],
        )
        .unwrap();
        let s = Schedule::load(&conn, &BTreeSet::from([day, day + 1]), &["us".to_string()]).unwrap();
        assert!(s.knows(&normalize_words("The Rookie")));
        assert!(s.days.contains(&day) && !s.days.contains(&(day + 1)));
        assert_eq!(base_of("https://api.tvmaze.com/singlesearch/shows"), "https://api.tvmaze.com");
    }
}
