//! TVmaze (free, no key) as a fallback for series: when TMDB has no match for
//! a TV title, or a match without a poster, TVmaze's best match gives the
//! poster and a short description. Results are kept in the tvmaze_cache
//! table. TVmaze allows about 20 requests per 10 seconds; we stay below that.
//!
//! It also gives a group (News, Kids, …) from the show's type and genres to
//! programmes nothing else gave one, when the show's name is the title.

use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::groups::normalize_words;
use crate::timeutil;
use crate::tmdb::{LookupKey, TmdbCache};

/// Time between requests (about 1.8 per second).
const GAP: Duration = Duration::from_millis(550);
/// After HTTP 429, wait this long before going on.
const BACKOFF: Duration = Duration::from_secs(10);
const FOUND_TTL: i64 = 30 * 86_400;
const NOT_FOUND_TTL: i64 = 14 * 86_400;
const SAVE_BATCH: usize = 50;

#[derive(Debug, Clone, Default)]
pub struct Show {
    pub found: bool,
    pub poster: Option<String>,
    pub summary: Option<String>,
    pub genres: Vec<String>,
    /// TVmaze's type: Scripted, News, Sports, Documentary, Animation, Talk Show, …
    pub kind: String,
    /// The show's name, to tell a real match from a near one.
    pub name: String,
    /// The year it started.
    pub year: Option<i32>,
    /// A typical episode's minutes.
    pub runtime: Option<u32>,
    pub fetched_at: i64,
}

pub struct Cache {
    entries: HashMap<String, Show>,
    pending: Vec<(String, Show)>,
}

impl Cache {
    pub fn load(conn: &Connection) -> Result<Cache> {
        let mut st = conn.prepare("SELECT norm_title, found, poster, summary, genres, fetched_at, kind, name, year, runtime FROM tvmaze_cache")?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Show {
                    found: r.get::<_, i64>(1)? != 0,
                    poster: r.get(2)?,
                    summary: r.get(3)?,
                    genres: r
                        .get::<_, String>(4)?
                        .split('|')
                        .filter(|g| !g.is_empty())
                        .map(String::from)
                        .collect(),
                    fetched_at: r.get(5)?,
                    kind: r.get(6)?,
                    name: r.get(7)?,
                    year: r.get(8)?,
                    runtime: r.get(9)?,
                },
            ))
        })?;
        let mut entries = HashMap::new();
        for row in rows {
            let (k, v) = row?;
            entries.insert(k, v);
        }
        Ok(Cache { entries, pending: Vec::new() })
    }

    pub fn get(&self, norm: &str) -> Option<&Show> {
        self.entries.get(norm)
    }

    /// The show to take a group from: found, and named like the title.
    pub fn group_show(&self, k: &LookupKey) -> Option<&Show> {
        self.entries.get(&k.norm).filter(|s| s.found && same_show(&k.norm, &s.name))
    }

    fn is_fresh(&self, norm: &str, now: i64) -> bool {
        self.entries
            .get(norm)
            .is_some_and(|s| now - s.fetched_at < (if s.found { FOUND_TTL } else { NOT_FOUND_TTL }))
    }

    fn insert(&mut self, norm: String, show: Show) {
        self.entries.insert(norm.clone(), show.clone());
        self.pending.push((norm, show));
    }

    pub fn save(&mut self, conn: &Connection) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let tx = crate::db::write_tx(conn)?;
        {
            let mut st = tx.prepare(
                "INSERT OR REPLACE INTO tvmaze_cache (norm_title, found, poster, summary, genres, fetched_at, kind, name, year, runtime, wanted_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, CAST(strftime('%s', 'now') AS INTEGER))",
            )?;
            for (k, s) in &self.pending {
                st.execute(params![k, s.found, s.poster, s.summary, s.genres.join("|"), s.fetched_at, s.kind, s.name, s.year, s.runtime])?;
            }
        }
        tx.commit()?;
        self.pending.clear();
        Ok(())
    }
}

/// Titles worth asking TVmaze about: TV titles TMDB has no match for, or a
/// match without a poster; and titles nothing gave a group, that TMDB gives
/// none either. TVmaze was not asked recently. Soonest first is up to the caller.
pub fn candidates<'a>(keys: impl IntoIterator<Item = &'a LookupKey>, tmdb: &TmdbCache, tvm: &Cache) -> Vec<LookupKey> {
    let now = timeutil::now_unix();
    let mut seen = std::collections::HashSet::new();
    keys.into_iter()
        .filter(|k| {
            let info = tmdb.get(&k.key);
            (k.is_tv && info.is_none_or(|i| !i.found || i.poster_url().is_none()))
                || (k.group && info.is_none_or(|i| crate::groups::tmdb_group(i).is_none()))
        })
        .filter(|k| !tvm.is_fresh(&k.norm, now))
        .filter(|k| seen.insert(k.norm.clone()))
        .cloned()
        .collect()
}

/// The show's name is the title, or one starts with the other ("Dateline" for
/// "Dateline NBC"), so a near match ("Dates" for "Dateline") gives no group.
pub fn same_show(norm: &str, name: &str) -> bool {
    let n = normalize_words(name);
    if n.is_empty() || norm.is_empty() {
        return false;
    }
    if n == norm {
        return true;
    }
    let (short, long) = if n.len() < norm.len() { (n.as_str(), norm) } else { (norm, n.as_str()) };
    short.chars().count() >= 6 && long.starts_with(&format!("{short} "))
}

/// "<p>A <b>great</b> show &amp; more</p>" -> "A great show & more"
pub fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn show_from(v: &Value, now: i64) -> Show {
    let img = v.get("image");
    let poster = img
        .and_then(|i| i.get("original").or_else(|| i.get("medium")))
        .and_then(Value::as_str)
        .filter(|u| crate::source::is_web_link(u))
        .map(String::from);
    let summary = v
        .get("summary")
        .and_then(Value::as_str)
        .map(strip_html)
        .filter(|s| !s.is_empty());
    let genres = v
        .get("genres")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default();
    let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let year = v.get("premiered").and_then(Value::as_str).and_then(crate::tmdb::parse_year);
    let runtime = ["averageRuntime", "runtime"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_u64))
        .filter(|&m| (1..=1000).contains(&m))
        .map(|m| m as u32);
    Show { found: true, poster, summary, genres, kind: text("type"), name: text("name"), year, runtime, fetched_at: now }
}

enum Answer {
    Show(Show),
    RateLimited,
}

async fn lookup(client: &reqwest::Client, url: &str, query: &str) -> Result<Answer> {
    let now = timeutil::now_unix();
    let r = client
        .get(url)
        .query(&[("q", query)])
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| anyhow!("TVmaze: {}", e.without_url()))?;
    match r.status().as_u16() {
        404 => Ok(Answer::Show(Show { found: false, fetched_at: now, ..Default::default() })),
        429 => Ok(Answer::RateLimited),
        s if !(200..300).contains(&s) => bail!("TVmaze: HTTP {s}"),
        _ => {
            let body = r.bytes().await.map_err(|e| anyhow!("TVmaze: {}", e.without_url()))?;
            let v: Value = serde_json::from_slice(&body).map_err(|e| anyhow!("TVmaze: {e}"))?;
            Ok(Answer::Show(show_from(&v, now)))
        }
    }
}

/// Look the titles up one by one, politely, until done, `deadline` or a
/// cancel. Saves as it goes. Returns (looked up, found).
pub async fn lookup_all(
    client: &reqwest::Client,
    url: &str,
    cache: &mut Cache,
    conn: &Connection,
    titles: Vec<LookupKey>,
    deadline: Option<Instant>,
    cancel: &AtomicBool,
) -> (usize, usize) {
    let (mut done, mut found, mut errors) = (0usize, 0usize, 0usize);
    let total = titles.len();
    let mut last_log = Instant::now();
    let mut busy = crate::db::BusyNote::default();
    for k in titles {
        if cancel.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
        tokio::time::sleep(GAP).await;
        let mut answer = lookup(client, url, &k.query).await;
        if matches!(answer, Ok(Answer::RateLimited)) {
            tokio::time::sleep(BACKOFF).await;
            answer = lookup(client, url, &k.query).await;
        }
        match answer {
            Ok(Answer::Show(s)) => {
                done += 1;
                if s.found {
                    found += 1;
                }
                cache.insert(k.norm.clone(), s);
            }
            Ok(Answer::RateLimited) => {}
            Err(e) => {
                errors += 1;
                if errors <= 5 {
                    eprintln!("warning: {e:#}");
                }
            }
        }
        if cache.pending.len() >= SAVE_BATCH {
            // A busy database: what was found stays and is saved with the next ones.
            let r = cache.save(conn);
            if busy.check("TVmaze cache", &r) {
                if let Err(e) = r {
                    eprintln!("warning: saving the TVmaze cache: {e:#}");
                }
            }
        }
        if last_log.elapsed() >= Duration::from_secs(10) {
            last_log = Instant::now();
            println!("TVmaze: {done}/{total} titles, {found} found");
        }
    }
    if let Err(e) = crate::db::retry_busy("TVmaze cache", || cache.save(conn)).await {
        eprintln!("warning: saving the TVmaze cache: {e:#}");
    }
    (done, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_html() {
        assert_eq!(strip_html("<p>A <b>great</b> show &amp; more</p>"), "A great show & more");
        assert_eq!(strip_html("No tags"), "No tags");
    }

    #[test]
    fn reads_a_show() {
        let v: Value = serde_json::from_str(
            r#"{"name":"X","type":"Scripted","premiered":"2008-01-20","averageRuntime":47,"genres":["Drama"],"image":{"medium":"https://m/x.jpg","original":"https://o/x.jpg"},"summary":"<p>Hi</p>"}"#,
        )
        .unwrap();
        let s = show_from(&v, 5);
        assert!(s.found);
        assert_eq!(s.poster.as_deref(), Some("https://o/x.jpg"));
        assert_eq!(s.summary.as_deref(), Some("Hi"));
        assert_eq!(s.genres, vec!["Drama"]);
        assert_eq!((s.kind.as_str(), s.name.as_str()), ("Scripted", "X"));
        assert_eq!((s.year, s.runtime), (Some(2008), Some(47)));
    }

    #[test]
    fn a_group_needs_the_show_named_like_the_title() {
        assert!(same_show("dateline nbc", "Dateline NBC"));
        assert!(same_show("dateline nbc", "Dateline"));
        assert!(same_show("the wire", "The Wire"));
        assert!(!same_show("dateline", "Dates"));
        assert!(!same_show("news at ten", "News"));
        assert!(!same_show("some film", ""));
    }

    #[test]
    fn titles_without_a_group_are_asked_too() {
        let conn = crate::db::open_memory();
        let tmdb = TmdbCache::load_for(&conn, "en", "US", &HashMap::new()).unwrap();
        let tvm = Cache::load(&conn).unwrap();
        let key = |t: &str, tv: bool, group: bool| LookupKey { group, ..crate::tmdb::make_key(t, None, tv).unwrap() };
        let keys = [key("A Series", true, false), key("A Film", false, false), key("No Group", false, true)];
        let got: Vec<String> = candidates(keys.iter(), &tmdb, &tvm).into_iter().map(|k| k.norm).collect();
        assert_eq!(got, vec!["a series", "no group"]);
    }

    #[test]
    fn cache_round_trip() {
        let conn = crate::db::open_memory();
        let mut c = Cache::load(&conn).unwrap();
        c.insert(
            "show a".into(),
            Show { found: true, poster: Some("https://p".into()), kind: "News".into(), name: "Show A".into(), fetched_at: timeutil::now_unix(), ..Default::default() },
        );
        c.save(&conn).unwrap();
        let c = Cache::load(&conn).unwrap();
        assert_eq!(c.get("show a").unwrap().poster.as_deref(), Some("https://p"));
        assert_eq!(c.get("show a").unwrap().kind, "News");
        let k = crate::tmdb::make_key("Show A", None, false).unwrap();
        assert_eq!(c.group_show(&k).map(|s| s.name.as_str()), Some("Show A"));
        assert!(c.is_fresh("show a", timeutil::now_unix()));
    }
}
