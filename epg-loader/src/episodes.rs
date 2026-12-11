//! NEW, REPEAT and PREMIERE tags from episode air dates, for guides whose
//! source does not mark its programmes. TVmaze (free, no key) lists every
//! episode of a series with the time it first aired; a programme with a season
//! and episode number is NEW when it airs at that time (give or take a few
//! hours, for the time zones), a REPEAT when it airs later, and S01E01 airing
//! new is a PREMIERE as well. A programme without a season and episode number
//! but with an episode title (<sub-title>) is matched to the episode of that
//! name, when exactly one episode of the series has it. Without either, its
//! description is compared with TVmaze's episode summaries: the episode that
//! shares the most telling words with it, by a clear margin, is the one.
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
/// Seasons numbered from here on are years (talk shows, award shows): their episode 1 is no premiere.
pub const YEAR_SEASON: u32 = 1900;
pub const AIRING_TAGS: u8 = TAG_LIVE | TAG_NEW | TAG_REPEAT | TAG_PREMIERE;

/// Which episode a programme is.
#[derive(Debug, Clone, PartialEq)]
pub enum Which {
    /// Season and episode number.
    Number(u32, u32),
    /// The episode title (normalised), when there is no number.
    Name(String),
    /// The telling words of the description, when there is neither.
    Desc(Vec<String>),
}

/// Words too common to tell episodes apart (descriptions are mostly English).
const STOP_WORDS: &[&str] = &[
    "about", "after", "again", "also", "another", "back", "been", "before", "being", "both", "came", "come", "comes", "could", "does",
    "doing", "done", "down", "each", "even", "ever", "find", "finds", "first", "found", "from", "gets", "goes", "going", "have", "help",
    "helps", "here", "into", "just", "last", "make", "makes", "many", "more", "most", "much", "must", "next", "night", "once", "only",
    "other", "others", "over", "same", "season", "series", "should", "show", "some", "still", "such", "take", "takes", "than", "that",
    "their", "them", "then", "there", "these", "they", "this", "those", "time", "tries", "under", "very", "were", "what", "when",
    "where", "which", "while", "will", "with", "would", "year", "years", "your", "episode",
];
/// At most this many words are kept per episode summary.
const WORDS_PER_EPISODE: usize = 20;
/// A description needs at least this many words in common with the episode,
const MIN_SHARED: usize = 3;
/// and a score at least this many times the next best episode's.
const MARGIN: f64 = 2.0;

/// The telling words of a description or summary: lowercase, 4 letters or more,
/// no common words, each once, in order.
pub fn desc_words(text: &str) -> Vec<String> {
    let lower = crate::tvmaze::strip_html(text).to_lowercase();
    let mut out: Vec<String> = Vec::new();
    for w in lower.split(|c: char| !c.is_alphanumeric()) {
        if w.chars().count() >= 4 && !STOP_WORDS.contains(&w) && !w.chars().all(|c| c.is_ascii_digit()) && !out.iter().any(|x| x == w) {
            out.push(w.to_string());
        }
    }
    out
}

/// "S02 E07 Pretty Much Dead Already …" or "S2E7: …": an episode number at the start of a description.
fn number_in_desc(desc: &str) -> Option<(u32, u32)> {
    let mut it = desc.split_whitespace();
    let a = it.next()?.trim_end_matches([':', '.', ',', '-']);
    if let Some(se) = season_episode(a) {
        return Some(se);
    }
    let b = it.next()?.trim_end_matches([':', '.', ',', '-']);
    let (a_up, b_up) = (a.to_ascii_uppercase(), b.to_ascii_uppercase());
    if a.len() > 4 || b.len() > 5 || !a_up.starts_with('S') || !b_up.starts_with('E') {
        return None;
    }
    season_episode(&format!("{a}{b}"))
}

/// What a programme wants dates for: (normalised series title, title as written, which episode).
/// It needs a season and episode number, or else an episode title or a description. (Also when
/// the source has its own NEW or REPEAT: the episode's title, summary and first airing are wanted too.)
pub fn wants(p: &ProgInfo) -> Option<(String, String, Which)> {
    let title = p.title.as_deref()?.trim();
    let norm = normalize_words(title);
    if norm.chars().count() < 2 {
        return None;
    }
    let number = p.episode.as_deref().filter(|_| p.is_tv).and_then(season_episode).or_else(|| p.desc.as_deref().and_then(number_in_desc));
    // An episode title that only repeats the series title says nothing.
    let name = p.sub_title.as_deref().map(normalize_words).filter(|n| n.chars().count() >= 2 && *n != norm);
    let which = match (number, name) {
        (Some((s, e)), _) => Which::Number(s, e),
        (None, Some(n)) => Which::Name(n),
        (None, None) => {
            let words = desc_words(p.desc.as_deref()?);
            if words.len() < MIN_SHARED {
                return None;
            }
            Which::Desc(words)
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
        // A season's first episode is a (season) premiere; not where TVmaze numbers seasons by year.
        if episode == 1 && season < YEAR_SEASON {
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
    /// (season, episode) -> the telling words of its summary.
    pub words: HashMap<(u32, u32), Vec<String>>,
    /// (season, episode) -> its title, summary and minutes, as TVmaze writes them.
    pub info: HashMap<(u32, u32), EpInfo>,
    pub fetched_at: i64,
}

/// The tags for a programme that is this episode (0 when the source has its own).
pub fn tags_of(p: &ProgInfo, ep: Option<&Episode>, start: Option<i64>) -> u8 {
    if p.tags & AIRING_TAGS != 0 {
        return 0;
    }
    match (ep, start) {
        (Some(ep), Some(start)) => tags_for(start, ep.aired, ep.approx, ep.season, ep.episode),
        _ => 0,
    }
}

impl Episode<'_> {
    /// The day it first aired, as XMLTV writes it ("20080120"): TVmaze's day where it was
    /// shown, else the day in UTC.
    pub fn aired_day(&self) -> Option<String> {
        if let Some(d) = self.info.map(|i| i.airdate.as_str()).filter(|d| d.len() == 10 && parse_day(d).is_some()) {
            return Some(d.replace('-', ""));
        }
        if self.aired <= 0 {
            return None;
        }
        let (y, m, d) = timeutil::civil_from_days(self.aired.div_euclid(86_400));
        Some(format!("{y:04}{m:02}{d:02}"))
    }

    pub fn aired_year(&self) -> Option<i32> {
        self.aired_day()?.get(..4)?.parse().ok()
    }
}

/// One episode as TVmaze describes it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EpInfo {
    pub name: String,
    pub summary: String,
    pub runtime: Option<u32>,
    /// "2008-01-20": the day it aired where it was shown.
    pub airdate: String,
}

/// An episode's summary is kept up to this many characters.
const SUMMARY_MAX: usize = 300;

/// Text for one field of a line: no tabs or line breaks.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The episode a programme is, found in the dates.
#[derive(Debug, Clone, PartialEq)]
pub struct Episode<'a> {
    pub season: u32,
    pub episode: u32,
    /// First aired (Unix time); `approx`: only the day was known.
    pub aired: i64,
    pub approx: bool,
    pub info: Option<&'a EpInfo>,
}

impl Dates {
    /// One line per episode: "2.5=1700000000<TAB>episode title<TAB>summary words" ("~" before
    /// the time when only the day is known).
    fn encode(&self) -> String {
        let by_ep: HashMap<(u32, u32), &str> = self.names.iter().map(|(n, k)| (*k, n.as_str())).collect();
        let mut v: Vec<_> = self.episodes.iter().collect();
        v.sort_by_key(|(k, _)| **k);
        v.iter()
            .map(|((s, e), (t, approx))| {
                let name = by_ep.get(&(*s, *e)).copied().unwrap_or("");
                let words = self.words.get(&(*s, *e)).map(|w| w.join(" ")).unwrap_or_default();
                let (title, summary, minutes, day) = match self.info.get(&(*s, *e)) {
                    Some(i) => (one_line(&i.name), one_line(&i.summary), i.runtime.map(|m| m.to_string()).unwrap_or_default(), one_line(&i.airdate)),
                    None => Default::default(),
                };
                format!("{s}.{e}={}{t}\t{name}\t{words}\t{title}\t{summary}\t{minutes}\t{day}", if *approx { "~" } else { "" })
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn decode(found: bool, text: &str, fetched_at: i64) -> Dates {
        let mut d = Dates { found, fetched_at, ..Default::default() };
        // Lines with names; the first version kept only "2.5=1700000000" separated by spaces.
        let items: Vec<&str> = if text.contains('\t') || text.contains('\n') { text.lines().collect() } else { text.split_whitespace().collect() };
        for x in items {
            let mut parts = x.splitn(7, '\t');
            let head = parts.next().unwrap_or("");
            let name = parts.next().unwrap_or("");
            let words: Vec<String> = parts.next().unwrap_or("").split_whitespace().map(String::from).collect();
            let info = EpInfo {
                name: parts.next().unwrap_or("").to_string(),
                summary: parts.next().unwrap_or("").to_string(),
                runtime: parts.next().and_then(|m| m.trim().parse().ok()),
                airdate: parts.next().unwrap_or("").trim().to_string(),
            };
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
            if !words.is_empty() {
                d.words.insert((s, e), words);
            }
            if info != EpInfo::default() {
                d.info.insert((s, e), info);
            }
        }
        d
    }
}

/// The episodes of one series by summary word, to find an episode by its description.
#[derive(Default)]
struct WordIndex {
    /// word -> the episodes whose summary has it
    episodes: HashMap<String, Vec<(u32, u32)>>,
    /// Episodes with a summary.
    count: usize,
}

impl WordIndex {
    fn new(d: &Dates) -> WordIndex {
        let mut idx = WordIndex { count: d.words.len(), ..Default::default() };
        for (k, ws) in &d.words {
            for w in ws {
                idx.episodes.entry(w.clone()).or_default().push(*k);
            }
        }
        idx
    }

    /// The episode a description is about: the most shared words (rare ones weigh more), at least
    /// MIN_SHARED of them, and well ahead of the next best. Words in more than a tenth of the
    /// episodes (the main characters, the setting) are not counted.
    fn find(&self, words: &[String]) -> Option<(u32, u32)> {
        let n = self.count as f64;
        let common = (self.count / 10).max(2);
        let mut score: HashMap<(u32, u32), (f64, usize)> = HashMap::new();
        for w in words {
            let Some(eps) = self.episodes.get(w).filter(|e| e.len() <= common) else { continue };
            let weight = (n / eps.len() as f64).ln();
            for k in eps {
                let s = score.entry(*k).or_default();
                s.0 += weight;
                s.1 += 1;
            }
        }
        let mut best: Option<((u32, u32), f64, usize)> = None;
        let mut second = 0.0f64;
        for (k, (s, shared)) in score {
            match best {
                Some((_, b, _)) if s <= b => second = second.max(s),
                _ => {
                    if let Some((_, b, _)) = best {
                        second = second.max(b);
                    }
                    best = Some((k, s, shared));
                }
            }
        }
        let (k, b, shared) = best?;
        (shared >= MIN_SHARED && b >= MARGIN * second).then_some(k)
    }
}

/// The dates the builds use: only the series a guide wants.
#[derive(Default)]
pub struct Cache {
    entries: HashMap<String, Dates>,
    index: HashMap<String, WordIndex>,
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
        Ok(Cache::from_entries(entries))
    }

    fn from_entries(entries: HashMap<String, Dates>) -> Cache {
        let index = entries.iter().filter(|(_, d)| !d.words.is_empty()).map(|(n, d)| (n.clone(), WordIndex::new(d))).collect();
        Cache { entries, index }
    }

    /// Is this series known to TVmaze (its episode list was found)?
    pub fn knows(&self, norm: &str) -> bool {
        self.entries.get(norm).is_some_and(|d| d.found)
    }

    /// The episode this programme is, when it can be told: by its number, its episode title or its description.
    pub fn episode(&self, p: &ProgInfo) -> Option<Episode<'_>> {
        let (norm, _, which) = wants(p)?;
        let d = self.entries.get(&norm).filter(|d| d.found)?;
        let (s, e) = match which {
            Which::Number(s, e) => (s, e),
            Which::Name(n) => *d.names.get(&n)?,
            Which::Desc(words) => self.index.get(&norm)?.find(&words)?,
        };
        let &(aired, approx) = d.episodes.get(&(s, e))?;
        Some(Episode { season: s, episode: e, aired, approx, info: d.info.get(&(s, e)) })
    }

    /// The tags to add to this programme, from the dates (0 when there is nothing to say, or
    /// the source has its own).
    #[cfg(test)]
    pub fn tags(&self, p: &ProgInfo, start: Option<i64>) -> u8 {
        tags_of(p, self.episode(p).as_ref(), start)
    }
}

/// "2008-01-21T03:00:00+00:00" (TVmaze's airstamp) -> Unix seconds.
pub fn parse_stamp(s: &str) -> Option<i64> {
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
    // Summary words, without those in more than a tenth of the episodes (they tell none apart).
    let mut words: HashMap<(u32, u32), Vec<String>> = HashMap::new();
    let mut info: HashMap<(u32, u32), EpInfo> = HashMap::new();
    for ep in v.pointer("/_embedded/episodes").and_then(Value::as_array).into_iter().flatten() {
        let (Some(s), Some(e)) = (ep["season"].as_u64(), ep["number"].as_u64()) else { continue };
        let key = (s as u32, e as u32);
        if episodes.contains_key(&key) && !info.contains_key(&key) {
            let summary = crate::tvmaze::strip_html(ep["summary"].as_str().unwrap_or(""));
            let w = desc_words(&summary);
            if !w.is_empty() {
                words.insert(key, w);
            }
            let i = EpInfo {
                name: one_line(ep["name"].as_str().unwrap_or("")),
                summary: one_line(&crate::tmdb::short_desc(&summary, SUMMARY_MAX)),
                runtime: ep["runtime"].as_u64().filter(|&m| (1..=1000).contains(&m)).map(|m| m as u32),
                airdate: ep["airdate"].as_str().filter(|d| parse_day(d).is_some()).unwrap_or("").to_string(),
            };
            if i != EpInfo::default() {
                info.insert(key, i);
            }
        }
    }
    let common = (words.len() / 10).max(2);
    let mut df: HashMap<&str, usize> = HashMap::new();
    for ws in words.values() {
        for w in ws {
            *df.entry(w.as_str()).or_default() += 1;
        }
    }
    let keep: HashMap<(u32, u32), Vec<String>> = words
        .iter()
        .map(|(k, ws)| (*k, ws.iter().filter(|w| df[w.as_str()] <= common).take(WORDS_PER_EPISODE).cloned().collect::<Vec<_>>()))
        .filter(|(_, ws)| !ws.is_empty())
        .collect();
    Dates { found: !episodes.is_empty(), episodes, names, words: keep, info, fetched_at: now }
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
    let tx = crate::db::write_tx(conn)?;
    {
        let mut st = tx.prepare("INSERT OR REPLACE INTO episode_dates (norm, found, dates, fetched_at, wanted_at) VALUES (?1, ?2, ?3, ?4, CAST(strftime('%s', 'now') AS INTEGER))")?;
        for (n, d) in rows {
            st.execute(params![n, d.found, d.encode(), d.fetched_at])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// The builds' list of series they want dates for.
pub fn set_wanted(conn: &Connection, guide_id: i64, wanted: &HashMap<String, (String, i64)>) -> Result<()> {
    let tx = crate::db::write_tx(conn)?;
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
    Dates(Box<Dates>),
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
        404 => Ok(Answer::Dates(Box::new(Dates { found: false, fetched_at: now, ..Default::default() }))),
        429 => Ok(Answer::Limited),
        s if !(200..300).contains(&s) => bail!("TVmaze episodes: HTTP {s}"),
        _ => {
            let body = r.bytes().await.map_err(|e| anyhow!("TVmaze episodes: {}", e.without_url()))?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| anyhow!("TVmaze episodes: {e}"))?;
            Ok(Answer::Dates(Box::new(dates_from(&v, now))))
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
    let mut busy = crate::db::BusyNote::default();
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
                batch.push((norm, *d));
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
            // A busy database: the batch stays and is saved with the next ones.
            let r = save(conn, &batch);
            if busy.check("Episode dates", &r) {
                r?;
            } else if r.is_ok() {
                batch.clear();
            }
        }
        if last_log.elapsed() >= Duration::from_secs(10) {
            last_log = std::time::Instant::now();
            println!("Episode dates: {done}/{total} series, {found} found");
        }
    }
    crate::db::retry_busy("Episode dates", || save(conn, &batch)).await?;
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
        // With the source's own NEW the episode is still wanted (for its title, summary, …), its tags are not.
        let tagged = ProgInfo { tags: TAG_NEW, ..named("Pilot") };
        assert!(wants(&tagged).is_some());
        assert_eq!(tags_of(&tagged, None, Some(0)), 0);
    }

    #[test]
    fn finds_numbers_and_words_in_descriptions() {
        assert_eq!(number_in_desc("S02 E07 Pretty Much Dead Already Secrets are told"), Some((2, 7)));
        assert_eq!(number_in_desc("S9E17: The One With the Memorial Service"), Some((9, 17)));
        assert_eq!(number_in_desc("S1 — It's A Spongebob Christmas"), None);
        assert_eq!(number_in_desc("Sheldon and Amy are devastated"), None);
        assert_eq!(desc_words("<p>Sheldon goes to Vegas to win money for science; Sheldon's 2019 plan.</p>"), vec!["sheldon", "vegas", "money", "science", "plan"]);
        // A number at the start of the description counts as one.
        let p = ProgInfo { title: Some("The Show".into()), desc: Some("S02 E05 Things happen.".into()), ..Default::default() };
        assert_eq!(wants(&p).map(|w| w.2), Some(Which::Number(2, 5)));
        let p = ProgInfo { title: Some("The Show".into()), desc: Some("Raj tries to cure his social anxiety.".into()), ..Default::default() };
        assert_eq!(wants(&p).map(|w| w.2), Some(Which::Desc(vec!["cure".into(), "social".into(), "anxiety".into()])));
        // Too short to tell.
        let p = ProgInfo { title: Some("The Show".into()), desc: Some("A rerun.".into()), ..Default::default() };
        assert_eq!(wants(&p), None);
    }

    #[test]
    fn an_episode_is_found_by_its_description() {
        // Twelve episodes; "penny", "leonard" and "sheldon" are in most and tell none apart.
        let summaries = [
            "Sheldon goes to Vegas to win money for science while Penny and Leonard plan a wedding.",
            "Raj attempts to cure his social anxiety disorder while Penny uses Bernadette to spy on Leonard.",
            "Sheldon teaches Leonard how to understand football while a kite-fighting incident threatens Howard.",
            "Leonard's idea for a smartphone app derails his friendship with Sheldon.",
            "When someone hacks Sheldon's online game account, the guys go on a quest to find the culprit.",
            "Penny's home hair products business becomes a nightmare when a caffeine-addled Sheldon takes over.",
            "The guys find a use for Penny's new boyfriend, Zack, when they enter a costume contest.",
            "Leonard and Penny struggle to recover from an awkward hookup while Sheldon and Howard argue.",
            "Sheldon and Penny argue about a parking space at the apartment building.",
            "Leonard buys a telescope and Sheldon builds a robot arm in the kitchen.",
            "Penny gets a part in a commercial and Leonard helps her rehearse lines.",
            "Sheldon and Leonard get stuck in a broken elevator on the stairs.",
        ];
        let eps: Vec<_> = summaries
            .iter()
            .enumerate()
            .map(|(i, s)| json!({ "season": 1, "number": i + 1, "name": format!("Ep {i}"), "airstamp": "2010-01-01T01:00:00+00:00", "summary": format!("<p>{s}</p>") }))
            .collect();
        let d = dates_from(&json!({ "_embedded": { "episodes": eps } }), 5);
        assert!(!d.words[&(1, 2)].contains(&"sheldon".to_string()), "words in most episodes are dropped");
        assert_eq!(Dates::decode(true, &d.encode(), 5), d);
        let cache = Cache::from_entries(HashMap::from([("the show".to_string(), d)]));
        let later = Some(1_262_307_600 + 400 * 86_400);
        let by_desc = |desc: &str| ProgInfo { title: Some("The Show".into()), desc: Some(desc.into()), ..Default::default() };
        // Other words, the same episode.
        assert_eq!(cache.tags(&by_desc("Raj tries to cure his social anxiety; Penny spies on Leonard and his girlfriend through Bernadette."), later), TAG_REPEAT);
        assert_eq!(cache.tags(&by_desc("Penny's home business turns into a nightmare when Sheldon, full of caffeine, takes over her hair products."), later), TAG_REPEAT);
        // Too few telling words, or as close to two episodes: nothing.
        assert_eq!(cache.tags(&by_desc("Sheldon and Leonard argue with Penny about science."), later), 0);
        assert_eq!(cache.tags(&by_desc("Penny argues about the costume contest and the parking space."), later), 0);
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
            { "season": 1, "number": 1, "name": "Pilot", "airdate": "2008-01-20", "airstamp": "2008-01-21T03:00:00+00:00", "runtime": 58,
              "summary": "<p>A chemistry\tteacher\nlearns he has cancer.</p>" },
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

        // The episode itself: its title, summary (one line, no markup), minutes and the day it aired there.
        let ep = cache.episode(&named("Pilot")).unwrap();
        assert_eq!((ep.season, ep.episode), (1, 1));
        let i = ep.info.unwrap();
        assert_eq!((i.name.as_str(), i.summary.as_str(), i.runtime), ("Pilot", "A chemistry teacher learns he has cancer.", Some(58)));
        assert_eq!(ep.aired_day().as_deref(), Some("20080120"), "TVmaze's day, not the UTC one (the 21st)");
        assert_eq!(ep.aired_year(), Some(2008));
        // Without TVmaze's day, the day in UTC.
        let bare = Episode { season: 1, episode: 1, aired: day(2009, 3, 8) + 12 * 3600, approx: true, info: None };
        assert_eq!(bare.aired_day().as_deref(), Some("20090308"));
        // The source's own NEW: the episode is still known, it just gets no tags.
        let tagged = ProgInfo { tags: TAG_NEW, ..named("Pilot") };
        assert!(cache.episode(&tagged).is_some());
        assert_eq!(tags_of(&tagged, cache.episode(&tagged).as_ref(), Some(s11)), 0);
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

#[cfg(test)]
mod premiere_tests {
    use super::*;

    #[test]
    fn a_seasons_first_episode_is_a_premiere() {
        assert_eq!(tags_for(100, 100, false, 1, 1), TAG_NEW | TAG_PREMIERE);
        assert_eq!(tags_for(100, 100, false, 4, 1), TAG_NEW | TAG_PREMIERE, "season premiere");
        assert_eq!(tags_for(100, 100, false, 4, 2), TAG_NEW);
        assert_eq!(tags_for(100, 100, false, 2026, 1), TAG_NEW, "a season that is a year");
        assert_eq!(tags_for(100 + 86_400 * 30, 100, false, 4, 1), TAG_REPEAT, "a rerun of it is not");
    }
}
