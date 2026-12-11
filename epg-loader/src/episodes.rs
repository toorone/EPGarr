//! NEW, REPEAT and PREMIERE tags from episode air dates, for guides whose
//! source does not mark its programmes. TVmaze (free, no key) lists every
//! episode of a series with the time it first aired; a programme with a season
//! and episode number is NEW when it airs at that time (give or take a few
//! hours, for the time zones), a REPEAT when it airs later, and S01E01 airing
//! new is a PREMIERE as well. A programme without a season and episode number
//! but with an episode title (<sub-title>) is matched to the episode of that
//! name, when exactly one episode of the series has it.
//!
//! The builds note the series they want dates for (episodes_wanted); the
//! background lookups fetch them (one request per series, kept in
//! episode_dates); builds only use what is in the cache. Tags from the source
//! always win: a programme that already says Live, New, Repeat or Premiere is
//! left as it is.

use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::groups::normalize_words;
use crate::timeutil;
use crate::xmltv::{ProgInfo, TAG_LIVE, TAG_NEW, TAG_PREMIERE, TAG_REPEAT};

/// Time between requests (TVmaze allows about 20 per 10 seconds).
const GAP: Duration = Duration::from_millis(550);
/// After HTTP 429, wait this long before trying once more.
const BACKOFF: Duration = Duration::from_secs(10);
/// Series get new episodes: ask again after a week. Not found: after two.
const FOUND_TTL: i64 = 7 * 86_400;
const NOT_FOUND_TTL: i64 = 14 * 86_400;
/// After this many failed requests in a row, stop and try again later.
const FAILS_IN_A_ROW: usize = 5;
const TRY_AGAIN: i64 = 30 * 60;
const SAVE_BATCH: usize = 25;
/// NEW when the programme starts this close to the episode's first airing.
const SAME_AIRING: i64 = 4 * 3600;
/// The same when only the day is known (taken as 12:00 UTC).
const SAME_DAY: i64 = 18 * 3600;
pub const STATUS_FILE: &str = "episodes_status.json";

/// The tags a programme can get here; one that has any of them is left alone.
const AIRING_TAGS: u8 = TAG_LIVE | TAG_NEW | TAG_REPEAT | TAG_PREMIERE;

/// Which episode a programme is.
#[derive(Debug, Clone, PartialEq)]
pub enum Which {
    /// Season and episode number.
    Number(u32, u32),
    /// The episode title (normalised), when there is no number.
    Name(String),
}

/// What a programme wants dates for: (normalised series title, title as written, which episode).
/// It needs a season and episode number, or else an episode title.
pub fn wants(p: &ProgInfo) -> Option<(String, String, Which)> {
    if p.tags & AIRING_TAGS != 0 {
        return None;
    }
    let title = p.title.as_deref()?.trim();
    let norm = normalize_words(title);
    if norm.chars().count() < 2 {
        return None;
    }
    let number = p.episode.as_deref().filter(|_| p.is_tv).and_then(season_episode);
    let which = match number {
        Some((s, e)) => Which::Number(s, e),
        None => {
            let name = normalize_words(p.sub_title.as_deref()?);
            // An episode title that only repeats the series title says nothing.
            if name.chars().count() < 2 || name == norm {
                return None;
            }
            Which::Name(name)
        }
    };
    Some((norm, title.to_string(), which))
}

/// "S01E05", "S1 E5" or "s01e05" (as sources write them on screen) -> (1, 5).
pub fn season_episode(label: &str) -> Option<(u32, u32)> {
    let compact: String = label.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
    let rest = compact.strip_prefix('S')?;
    let (s, e) = rest.split_once('E')?;
    let digits = |x: &str| -> Option<u32> {
        let d: String = x.chars().take_while(char::is_ascii_digit).collect();
        (!d.is_empty() && d.len() <= 4).then(|| d.parse().ok()).flatten()
    };
    // Nothing but the numbers (a trailing part such as "/10" or "P2" is not an episode).
    if !s.chars().all(|c| c.is_ascii_digit()) || !e.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (s, e) = (digits(s)?, digits(e)?);
    (s > 0 && e > 0).then_some((s, e))
}

/// The tags for an airing at `start` of an episode first aired at `aired`
/// (`approx`: only the day was known).
pub fn tags_for(start: i64, aired: i64, approx: bool, season: u32, episode: u32) -> u8 {
    let near = if approx { SAME_DAY } else { SAME_AIRING };
    if (start - aired).abs() <= near {
        if season == 1 && episode == 1 {
            TAG_NEW | TAG_PREMIERE
        } else {
            TAG_NEW
        }
    } else if start > aired {
        TAG_REPEAT
    } else {
        // Before its first airing anywhere: the numbers or the match are off.
        0
    }
}

/// The first airing of every episode of one series.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dates {
    pub found: bool,
    /// (season, episode) -> (unix time, only the day was known)
    pub episodes: HashMap<(u32, u32), (i64, bool)>,
    /// Normalised episode title -> (season, episode), for titles only one episode has.
    pub names: HashMap<String, (u32, u32)>,
    pub fetched_at: i64,
}

impl Dates {
    /// One line per episode: "2.5=1700000000<TAB>episode title" ("~" before the time when only the day is known).
    fn encode(&self) -> String {
        let by_ep: HashMap<(u32, u32), &str> = self.names.iter().map(|(n, k)| (*k, n.as_str())).collect();
        let mut v: Vec<_> = self.episodes.iter().collect();
        v.sort_by_key(|(k, _)| **k);
        v.iter()
            .map(|((s, e), (t, approx))| {
                let name = by_ep.get(&(*s, *e)).copied().unwrap_or("");
                format!("{s}.{e}={}{t}\t{name}", if *approx { "~" } else { "" })
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn decode(found: bool, text: &str, fetched_at: i64) -> Dates {
        let mut d = Dates { found, fetched_at, ..Default::default() };
        // Lines with names; the first version kept only "2.5=1700000000" separated by spaces.
        let items: Vec<&str> = if text.contains('\t') || text.contains('\n') { text.lines().collect() } else { text.split_whitespace().collect() };
        for x in items {
            let (head, name) = x.split_once('\t').unwrap_or((x, ""));
            let Some((se, t)) = head.split_once('=') else { continue };
            let Some((s, e)) = se.split_once('.') else { continue };
            let (approx, t) = match t.strip_prefix('~') {
                Some(t) => (true, t),
                None => (false, t),
            };
            let (Ok(s), Ok(e), Ok(t)) = (s.parse::<u32>(), e.parse::<u32>(), t.parse::<i64>()) else { continue };
            d.episodes.insert((s, e), (t, approx));
            if !name.is_empty() {
                d.names.insert(name.to_string(), (s, e));
            }
        }
        d
    }
}

/// The dates the builds use: only the series a guide wants.
#[derive(Default)]
pub struct Cache {
    entries: HashMap<String, Dates>,
}

impl Cache {
    pub fn load_for<'a>(conn: &Connection, norms: impl IntoIterator<Item = &'a String>) -> Result<Cache> {
        let mut st = conn.prepare("SELECT found, dates, fetched_at FROM episode_dates WHERE norm = ?1")?;
        let mut entries = HashMap::new();
        for n in norms {
            let row = st.query_row(params![n], |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)));
            if let Ok((found, text, at)) = row {
                entries.insert(n.clone(), Dates::decode(found, &text, at));
            }
        }
        Ok(Cache { entries })
    }

    /// The tags to add to this programme, from the dates (0 when there is nothing to say).
    pub fn tags(&self, p: &ProgInfo, start: Option<i64>) -> u8 {
        let (Some((norm, _, which)), Some(start)) = (wants(p), start) else { return 0 };
        let Some(d) = self.entries.get(&norm).filter(|d| d.found) else { return 0 };
        let (s, e) = match which {
            Which::Number(s, e) => (s, e),
            Which::Name(n) => match d.names.get(&n) {
                Some(&k) => k,
                None => return 0,
            },
        };
        match d.episodes.get(&(s, e)) {
            Some(&(aired, approx)) => tags_for(start, aired, approx, s, e),
            None => 0,
        }
    }
}

/// "2008-01-21T03:00:00+00:00" (TVmaze's airstamp) -> Unix seconds.
fn parse_stamp(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let days = timeutil::days_from_civil(n(0..4)?, n(5..7)? as u32, n(8..10)? as u32);
    let mut t = days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?;
    let zone = &s[19..];
    let zone = zone.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign) = zone.chars().next().filter(|c| *c == '+' || *c == '-') {
        let z = zone[1..].replace(':', "");
        let (h, m) = (z.get(0..2)?.parse::<i64>().ok()?, z.get(2..4).and_then(|m| m.parse::<i64>().ok()).unwrap_or(0));
        let off = h * 3600 + m * 60;
        t -= if sign == '+' { off } else { -off };
    }
    Some(t)
}

/// "2008-01-20" -> 12:00 UTC that day.
fn parse_day(s: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    if s.len() != 10 {
        return None;
    }
    Some(timeutil::days_from_civil(n(0..4)?, n(5..7)? as u32, n(8..10)? as u32) * 86_400 + 12 * 3600)
}

/// A TVmaze show with its embedded episodes.
pub fn dates_from(v: &Value, now: i64) -> Dates {
    let mut episodes = HashMap::new();
    // Episode titles, and how many episodes have each (only unique ones are kept).
    let mut names: HashMap<String, ((u32, u32), usize)> = HashMap::new();
    for ep in v.pointer("/_embedded/episodes").and_then(Value::as_array).into_iter().flatten() {
        let (Some(s), Some(e)) = (ep["season"].as_u64(), ep["number"].as_u64()) else { continue };
        let at = ep["airstamp"].as_str().and_then(parse_stamp).map(|t| (t, false)).or_else(|| ep["airdate"].as_str().and_then(parse_day).map(|t| (t, true)));
        let Some(at) = at else { continue };
        let key = (s as u32, e as u32);
        if episodes.insert(key, at).is_none() {
            let n = normalize_words(ep["name"].as_str().unwrap_or(""));
            if n.chars().count() >= 2 {
                names.entry(n).and_modify(|x| x.1 += 1).or_insert((key, 1));
            }
        }
    }
    let names = names.into_iter().filter(|(_, (_, count))| *count == 1).map(|(n, (k, _))| (n, k)).collect();
    Dates { found: !episodes.is_empty(), episodes, names, fetched_at: now }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    /// Left alone until then after repeated failures.
    pub retry_at: i64,
}

pub fn read_status(dir: &Path) -> Status {
    std::fs::read(dir.join(STATUS_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_status(dir: &Path, st: &Status) {
    if let Ok(b) = serde_json::to_vec(st) {
        let _ = crate::output::write_atomic(&dir.join(STATUS_FILE), &b);
    }
}

/// The series to look up now: wanted by an enabled guide and not fresh, soonest first.
pub fn todo(conn: &Connection, now: i64) -> Result<Vec<(String, String)>> {
    let mut st = conn.prepare(
        "SELECT w.norm, MIN(w.query) FROM episodes_wanted w JOIN guides g ON g.id = w.guide_id AND g.enabled = 1
         LEFT JOIN episode_dates d ON d.norm = w.norm
         WHERE d.norm IS NULL OR ?1 - d.fetched_at >= CASE WHEN d.found = 1 THEN ?2 ELSE ?3 END
         GROUP BY w.norm ORDER BY MIN(w.first_start), w.norm",
    )?;
    let v = st
        .query_map(params![now, FOUND_TTL, NOT_FOUND_TTL], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
    Ok(v)
}

/// Is there anything to look up (and is it not being left alone for now)?
pub fn due(conn: &Connection, dir: &Path) -> bool {
    let now = timeutil::now_unix();
    read_status(dir).retry_at <= now && todo(conn, now).is_ok_and(|v| !v.is_empty())
}

pub fn save(conn: &Connection, rows: &[(String, Dates)]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut st = tx.prepare("INSERT OR REPLACE INTO episode_dates (norm, found, dates, fetched_at) VALUES (?1, ?2, ?3, ?4)")?;
        for (n, d) in rows {
            st.execute(params![n, d.found, d.encode(), d.fetched_at])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// The builds' list of series they want dates for.
pub fn set_wanted(conn: &Connection, guide_id: i64, wanted: &HashMap<String, (String, i64)>) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM episodes_wanted WHERE guide_id = ?1", params![guide_id])?;
    {
        let mut st = tx.prepare("INSERT INTO episodes_wanted (guide_id, norm, query, first_start) VALUES (?1, ?2, ?3, ?4)")?;
        for (n, (q, s)) in wanted {
            st.execute(params![guide_id, n, q, s])?;
        }
    }
    tx.commit()?;
    Ok(())
}

enum Answer {
    Dates(Dates),
    Limited,
}

async fn lookup(client: &reqwest::Client, url: &str, query: &str) -> Result<Answer> {
    let now = timeutil::now_unix();
    let r = client
        .get(url)
        .query(&[("q", query), ("embed", "episodes")])
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| anyhow!("TVmaze episodes: {}", e.without_url()))?;
    match r.status().as_u16() {
        404 => Ok(Answer::Dates(Dates { found: false, fetched_at: now, ..Default::default() })),
        429 => Ok(Answer::Limited),
        s if !(200..300).contains(&s) => bail!("TVmaze episodes: HTTP {s}"),
        _ => {
            let body = r.bytes().await.map_err(|e| anyhow!("TVmaze episodes: {}", e.without_url()))?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| anyhow!("TVmaze episodes: {e}"))?;
            Ok(Answer::Dates(dates_from(&v, now)))
        }
    }
}

/// Look up every series that is due, politely, until done or a cancel.
/// Returns how many series were found with dates.
pub async fn run(conn: &Connection, dir: &Path, url: &str, cancel: &AtomicBool) -> Result<usize> {
    let todo = todo(conn, timeutil::now_unix())?;
    if todo.is_empty() {
        return Ok(0);
    }
    println!("Episode dates (TVmaze): {} series to look up", todo.len());
    let client = reqwest::Client::builder()
        .user_agent(concat!("epg-loader/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .build()?;
    let (mut done, mut found, mut fails) = (0usize, 0usize, 0usize);
    let mut batch: Vec<(String, Dates)> = Vec::new();
    let total = todo.len();
    let mut last_log = std::time::Instant::now();
    for (norm, query) in todo {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        tokio::time::sleep(GAP).await;
        let mut answer = lookup(&client, url, &query).await;
        if matches!(answer, Ok(Answer::Limited)) {
            tokio::time::sleep(BACKOFF).await;
            answer = lookup(&client, url, &query).await;
        }
        match answer {
            Ok(Answer::Dates(d)) => {
                fails = 0;
                done += 1;
                found += d.found as usize;
                batch.push((norm, d));
            }
            Ok(Answer::Limited) => {}
            Err(e) => {
                fails += 1;
                eprintln!("warning: {e:#}");
                if fails >= FAILS_IN_A_ROW {
                    eprintln!("warning: TVmaze episode lookups failed {fails} times in a row; trying again in {} min", TRY_AGAIN / 60);
                    write_status(dir, &Status { retry_at: timeutil::now_unix() + TRY_AGAIN });
                    break;
                }
            }
        }
        if batch.len() >= SAVE_BATCH {
            save(conn, &batch)?;
            batch.clear();
        }
        if last_log.elapsed() >= Duration::from_secs(10) {
            last_log = std::time::Instant::now();
            println!("Episode dates: {done}/{total} series, {found} found");
        }
    }
    save(conn, &batch)?;
    println!("Episode dates: {done} series looked up, {found} found");
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prog(ep: &str, tags: u8) -> ProgInfo {
        ProgInfo { title: Some("The Show".into()), episode: Some(ep.into()), is_tv: true, tags, ..Default::default() }
    }

    fn named(sub: &str) -> ProgInfo {
        ProgInfo { title: Some("The Show".into()), sub_title: Some(sub.into()), ..Default::default() }
    }

    #[test]
    fn reads_season_and_episode() {
        assert_eq!(season_episode("S01E05"), Some((1, 5)));
        assert_eq!(season_episode("S12E101"), Some((12, 101)));
        assert_eq!(season_episode("E05"), None);
        assert_eq!(season_episode("S00E01"), None);
        assert_eq!(season_episode("S3 E2"), Some((3, 2)));
        assert_eq!(season_episode("s03e07"), Some((3, 7)));
        assert_eq!(season_episode("Season 3"), None);
        assert_eq!(season_episode("S3 E2 P1"), None);
    }

    #[test]
    fn programmes_want_dates_for_a_number_or_an_episode_title() {
        assert_eq!(wants(&prog("S02E05", 0)).map(|w| w.2), Some(Which::Number(2, 5)));
        assert_eq!(wants(&named("The One Where")).map(|w| (w.0, w.2)), Some(("the show".into(), Which::Name("the one where".into()))));
        // A number wins over the title; neither, or the series title again: nothing wanted.
        let both = ProgInfo { sub_title: Some("Pilot".into()), ..prog("S01E01", 0) };
        assert_eq!(wants(&both).map(|w| w.2), Some(Which::Number(1, 1)));
        assert_eq!(wants(&ProgInfo { title: Some("The Show".into()), ..Default::default() }), None);
        assert_eq!(wants(&named("The Show")), None);
        // Tags from the source win.
        assert_eq!(wants(&ProgInfo { tags: TAG_NEW, ..named("Pilot") }), None);
    }

    #[test]
    fn new_repeat_and_premiere_from_the_first_airing() {
        let aired = 1_700_000_000;
        assert_eq!(tags_for(aired, aired, false, 2, 3), TAG_NEW);
        // The west coast feed, three hours later, is still the first airing.
        assert_eq!(tags_for(aired + 3 * 3600, aired, false, 2, 3), TAG_NEW);
        assert_eq!(tags_for(aired + 86_400, aired, false, 2, 3), TAG_REPEAT);
        assert_eq!(tags_for(aired, aired, false, 1, 1), TAG_NEW | TAG_PREMIERE);
        assert_eq!(tags_for(aired + 30 * 86_400, aired, false, 1, 1), TAG_REPEAT);
        assert_eq!(tags_for(aired - 86_400, aired, false, 2, 3), 0, "before it first aired");
        // Only the day known: the evening of that day still counts.
        assert_eq!(tags_for(aired + 14 * 3600, aired, true, 2, 3), TAG_NEW);
    }

    #[test]
    fn reads_tvmaze_episodes_and_keeps_them() {
        let v = json!({ "name": "The Show", "_embedded": { "episodes": [
            { "season": 1, "number": 1, "name": "Pilot", "airdate": "2008-01-20", "airstamp": "2008-01-21T03:00:00+00:00" },
            { "season": 1, "number": 2, "name": "Cat's in the Bag...", "airdate": "2008-01-27", "airstamp": "2008-01-27T22:00:00-05:00" },
            { "season": 2, "number": 1, "name": "Part 1", "airdate": "2009-03-08", "airstamp": null },
            { "season": 2, "number": 2, "name": "Part 1", "airdate": "", "airstamp": null },
            { "season": 2, "number": 3, "name": "Part 1", "airdate": "2009-03-22", "airstamp": null }
        ] } });
        let d = dates_from(&v, 5);
        assert!(d.found);
        let day = |y, m, dd| timeutil::days_from_civil(y, m, dd) * 86_400;
        assert_eq!(d.episodes[&(1, 1)], (day(2008, 1, 21) + 3 * 3600, false));
        assert_eq!(d.episodes[&(1, 2)], (day(2008, 1, 28) + 3 * 3600, false));
        assert_eq!(d.episodes[&(2, 1)], (day(2009, 3, 8) + 12 * 3600, true));
        assert!(!d.episodes.contains_key(&(2, 2)));
        // Titles one episode has are kept; a title two episodes share is not.
        assert_eq!(d.names.get("pilot"), Some(&(1, 1)));
        assert_eq!(d.names.get("cat s in the bag"), Some(&(1, 2)), "{:?}", d.names);
        assert!(!d.names.contains_key("part 1"));
        assert_eq!(Dates::decode(true, &d.encode(), 5), d);
        // The first version's rows (no titles) still read.
        let old = Dates::decode(true, "1.1=100 2.1=~200", 5);
        assert_eq!((old.episodes[&(1, 1)], old.episodes[&(2, 1)], old.names.len()), ((100, false), (200, true), 0));
        assert!(!dates_from(&json!({ "name": "No episodes" }), 5).found);

        let conn = crate::db::open_memory();
        save(&conn, &[("the show".into(), d.clone())]).unwrap();
        let cache = Cache::load_for(&conn, &["the show".to_string()]).unwrap();
        let s11 = d.episodes[&(1, 1)].0;
        assert_eq!(cache.tags(&prog("S01E01", 0), Some(s11)), TAG_NEW | TAG_PREMIERE);
        assert_eq!(cache.tags(&prog("S01E02", 0), Some(s11 + 400 * 86_400)), TAG_REPEAT);
        // The source's own tags win; unknown episodes get nothing.
        assert_eq!(cache.tags(&prog("S01E01", TAG_REPEAT), Some(s11)), 0);
        assert_eq!(cache.tags(&prog("S03E01", 0), Some(s11)), 0);
        // HD and CC from the source do not stop it.
        assert_eq!(cache.tags(&prog("S01E01", crate::xmltv::TAG_HD), Some(s11)), TAG_NEW | TAG_PREMIERE);
        // No number: the episode title finds it.
        assert_eq!(cache.tags(&named("Pilot"), Some(s11)), TAG_NEW | TAG_PREMIERE);
        assert_eq!(cache.tags(&named("Cat's in the Bag..."), Some(s11 + 400 * 86_400)), TAG_REPEAT);
        // A title two episodes share, an unknown one, or the series title again: nothing.
        assert_eq!(cache.tags(&named("Part 1"), Some(s11)), 0);
        assert_eq!(cache.tags(&named("Not an episode"), Some(s11)), 0);
        assert_eq!(cache.tags(&named("The Show"), Some(s11)), 0);
    }

    #[test]
    fn wanted_series_are_looked_up_when_stale() {
        let conn = crate::db::open_memory();
        conn.execute("INSERT INTO guides (id, slug, name, source_url) VALUES (1, 'a', 'A', 'x')", []).unwrap();
        let mut w = HashMap::new();
        w.insert("the show".to_string(), ("The Show".to_string(), 10));
        w.insert("other".to_string(), ("Other".to_string(), 5));
        set_wanted(&conn, 1, &w).unwrap();
        let now = 1_000_000;
        assert_eq!(todo(&conn, now).unwrap(), vec![("other".into(), "Other".into()), ("the show".into(), "The Show".into())]);
        save(&conn, &[("other".into(), Dates { found: true, fetched_at: now - 86_400, ..Default::default() })]).unwrap();
        assert_eq!(todo(&conn, now).unwrap().len(), 1);
        assert_eq!(todo(&conn, now + FOUND_TTL).unwrap().len(), 2);
    }
}
