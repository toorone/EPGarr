//! TheSportsDB (free tier) for sports programmes without a poster: match
//! titles such as "Premier League: Arsenal v Chelsea" or "Lakers at Celtics"
//! are looked up as events, and the event's poster or thumbnail is used.
//! Results are kept in the sportsdb_cache table. The free tier allows about
//! 30 requests a minute; we stay below that.
//!
//! The lookups run in the background job (enrich), next to TMDB; builds only
//! use what is in the cache. Connections to the site hang at times, so a
//! request is given up early, tried once more, and after several failures in
//! a row the lookups pause for a few minutes.

use anyhow::Result;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::Duration;

use crate::timeutil;

const FOUND_TTL: i64 = 3 * 86_400;
const NOT_FOUND_TTL: i64 = 14 * 86_400;
/// Progress for the Activity page, in the data dir.
pub const STATUS_FILE: &str = "sports_status.json";
const MAX_LOGGED: usize = 20;
/// Given up for now: the schedule tries again after this many seconds.
const TRY_AGAIN: i64 = 30 * 60;

/// How patient the lookups are (tests use shorter times).
#[derive(Clone)]
pub struct Pace {
    /// Time between requests (about 27 a minute).
    pub gap: Duration,
    /// One request may take this long.
    pub request: Duration,
    /// A request that failed is tried once more after this.
    pub retry: Duration,
    /// The site said "too many requests": wait this long (longer when it says so again),
    /// and go slower from then on, up to `gap_max` between requests.
    pub limited: Duration,
    pub gap_max: Duration,
    /// Make room for new TMDB titles and a rebuild after this long; the schedule goes on from there.
    pub run_for: Duration,
    /// After this many lookups in a row without an answer ...
    pub in_a_row: usize,
    /// ... wait this long, at most `pauses` times.
    pub pause: Duration,
    pub pauses: usize,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            gap: Duration::from_millis(2_200),
            request: Duration::from_secs(10),
            retry: Duration::from_secs(3),
            limited: Duration::from_secs(60),
            gap_max: Duration::from_secs(15),
            run_for: Duration::from_secs(3600),
            in_a_row: 3,
            pause: Duration::from_secs(300),
            pauses: 3,
        }
    }
}

/// How the lookups are doing (sports_status.json).
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    /// "", running, paused, done, stopped or failed
    pub state: String,
    pub message: String,
    /// Looked up and found in this (or the last) run.
    pub done: usize,
    pub found: usize,
    pub total: usize,
    /// The time between requests that worked (the next run starts near it).
    pub gap_ms: u64,
    /// The schedule leaves it alone until then (unix time).
    pub retry_at: i64,
    pub updated_unix: i64,
}

pub fn read_status(dir: &Path) -> Status {
    std::fs::read(dir.join(STATUS_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_status(dir: &Path, st: &mut Status) {
    st.updated_unix = timeutil::now_unix();
    let r = serde_json::to_vec_pretty(st)
        .map_err(anyhow::Error::from)
        .and_then(|b| crate::output::write_atomic(&dir.join(STATUS_FILE), &b));
    if let Err(e) = r {
        eprintln!("warning: could not write {STATUS_FILE}: {e:#}");
    }
}

#[derive(Debug, Clone, Default)]
pub struct Event {
    pub found: bool,
    pub poster: Option<String>,
    pub fetched_at: i64,
    /// Kick-off times (Unix) of the events found, for LIVE.
    pub starts: Vec<i64>,
}

pub struct Cache {
    entries: HashMap<String, Event>,
    pending: Vec<(String, Event)>,
}

impl Cache {
    pub fn load(conn: &Connection) -> Result<Cache> {
        let mut st = conn.prepare("SELECT query, found, poster, fetched_at, starts FROM sportsdb_cache")?;
        let rows = st.query_map([], |r| {
            let starts: String = r.get(4)?;
            Ok((
                r.get::<_, String>(0)?,
                Event {
                    found: r.get::<_, i64>(1)? != 0,
                    poster: r.get(2)?,
                    fetched_at: r.get(3)?,
                    starts: starts.split_whitespace().filter_map(|s| s.parse().ok()).collect(),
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

    /// The poster for this event query, if one was found.
    pub fn poster(&self, query: &str) -> Option<&str> {
        self.entries.get(query).filter(|e| e.found).and_then(|e| e.poster.as_deref())
    }

    /// Is a programme from `start` to `stop` this match, live? Its kick-off is
    /// within the programme, at most two hours in (pre-match shows), or just before it.
    pub fn live(&self, query: &str, start: i64, stop: Option<i64>) -> bool {
        let end = stop.filter(|&s| s > start).unwrap_or(start + 3 * 3600);
        self.entries.get(query).is_some_and(|e| e.starts.iter().any(|&k| k >= start - 30 * 60 && k <= start + 2 * 3600 && k < end))
    }

    fn has_starts(&self, query: &str, starts: &[i64]) -> bool {
        self.entries.get(query).is_some_and(|e| e.starts == starts)
    }

    /// (wanted, looked up, found) for these queries.
    pub fn counts(&self, wanted: &[String], now: i64) -> (usize, usize, usize) {
        let fresh: Vec<&String> = wanted.iter().filter(|q| self.is_fresh(q, now)).collect();
        (wanted.len(), fresh.len(), fresh.iter().filter(|q| self.poster(q).is_some()).count())
    }

    pub fn is_fresh(&self, query: &str, now: i64) -> bool {
        self.entries
            .get(query)
            .is_some_and(|e| now - e.fetched_at < (if e.found { FOUND_TTL } else { NOT_FOUND_TTL }))
    }

    fn insert(&mut self, query: String, e: Event) {
        self.entries.insert(query.clone(), e.clone());
        self.pending.push((query, e));
    }

    pub fn save(&mut self, conn: &Connection) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let tx = crate::db::write_tx(conn)?;
        {
            let mut st = tx.prepare(
                "INSERT OR REPLACE INTO sportsdb_cache (query, found, poster, fetched_at, starts, wanted_at) VALUES (?1, ?2, ?3, ?4, ?5, CAST(strftime('%s', 'now') AS INTEGER))",
            )?;
            for (k, e) in &self.pending {
                let starts = e.starts.iter().map(i64::to_string).collect::<Vec<_>>().join(" ");
                st.execute(params![k, e.found, e.poster, e.fetched_at, starts])?;
            }
        }
        tx.commit()?;
        self.pending.clear();
        Ok(())
    }
}

/// "Premier League: Arsenal v Chelsea" -> "Arsenal_vs_Chelsea"; "Lakers at Celtics" ->
/// "Celtics_vs_Lakers" (the home team first). None when the title is not a match.
pub fn event_query(title: &str) -> Option<String> {
    // Drop a competition prefix ("Premier League: ") and a trailing note ("(Live)", " - Live").
    let t = title.rsplit_once(": ").map_or(title, |(_, rest)| rest);
    let t = t.split(" - ").next().unwrap_or(t);
    let t = t.split(" (").next().unwrap_or(t).trim();
    let lower = t.to_lowercase();
    let mut found: Option<(usize, usize, bool)> = None;
    for (sep, away_first) in [(" vs. ", false), (" vs ", false), (" v ", false), (" at ", true), (" @ ", true)] {
        if let Some(i) = lower.find(sep) {
            found = Some((i, sep.len(), away_first));
            break;
        }
    }
    let (i, len, away_first) = found?;
    let a = t[..i].trim();
    let b = t[i + len..].trim();
    let ok = |s: &str| s.len() >= 2 && s.len() <= 40 && s.chars().any(char::is_alphabetic);
    if !ok(a) || !ok(b) {
        return None;
    }
    let (home, away) = if away_first { (b, a) } else { (a, b) };
    let clean = |s: &str| s.split_whitespace().collect::<Vec<_>>().join("_");
    Some(format!("{}_vs_{}", clean(home), clean(away)))
}

/// The best image among the events found: the latest event with a poster or thumbnail.
fn pick_event(v: &Value, now: i64) -> Event {
    let events = v.get("event").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut best: Option<(String, String)> = None; // (dateEvent, url)
    let starts: Vec<i64> = events.iter().filter_map(kick_off).collect();
    for e in &events {
        let url = ["strPoster", "strThumb", "strBanner"]
            .iter()
            .filter_map(|k| e.get(*k).and_then(Value::as_str))
            .find(|u| crate::source::is_web_link(u));
        let Some(url) = url else { continue };
        let date = e.get("dateEvent").and_then(Value::as_str).unwrap_or("").to_string();
        if best.as_ref().map_or(true, |(d, _)| date > *d) {
            best = Some((date, url.to_string()));
        }
    }
    match best {
        Some((_, url)) => Event { found: true, poster: Some(url), fetched_at: now, starts },
        None => Event { found: false, poster: None, fetched_at: now, starts },
    }
}

/// An event's kick-off in Unix seconds: strTimestamp ("2024-05-01T19:00:00", UTC), else dateEvent + strTime.
fn kick_off(e: &Value) -> Option<i64> {
    let stamp = e.get("strTimestamp").and_then(Value::as_str).filter(|s| s.len() >= 19).map(String::from).or_else(|| {
        let d = e.get("dateEvent").and_then(Value::as_str).filter(|d| d.len() == 10)?;
        let t = e.get("strTime").and_then(Value::as_str).filter(|t| t.len() >= 8 && *t != "00:00:00")?;
        Some(format!("{d}T{}", &t[..8]))
    })?;
    let n = |r: std::ops::Range<usize>| stamp.get(r)?.parse::<i64>().ok();
    let days = timeutil::days_from_civil(n(0..4)?, n(5..7)? as u32, n(8..10)? as u32);
    Some(days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

#[derive(Debug)]
enum Failed {
    /// 429
    Limited,
    /// 401 or 403
    Refused(u16),
    /// No usable answer, in words (never the address: it holds the key).
    Trouble(String),
}

fn why(e: &reqwest::Error, p: &Pace) -> String {
    if e.is_timeout() {
        format!("timed out after {} s", p.request.as_secs())
    } else if e.is_connect() {
        "could not connect".into()
    } else {
        "the connection broke".into()
    }
}

async fn request(client: &reqwest::Client, url: &str, query: &str, p: &Pace) -> Result<Event, Failed> {
    let now = timeutil::now_unix();
    let r = client.get(url).query(&[("e", query)]).send().await.map_err(|e| Failed::Trouble(why(&e, p)))?;
    match r.status().as_u16() {
        429 => Err(Failed::Limited),
        s @ (401 | 403) => Err(Failed::Refused(s)),
        s if !(200..300).contains(&s) => Err(Failed::Trouble(format!("HTTP {s}"))),
        _ => {
            let body = r.bytes().await.map_err(|e| Failed::Trouble(why(&e, p)))?;
            // The free tier answers an unknown event with an empty body or {"event":null}.
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            Ok(pick_event(&v, now))
        }
    }
}

/// One lookup: a request without an answer is tried once more.
async fn lookup(client: &reqwest::Client, url: &str, query: &str, p: &Pace) -> Result<Event, Failed> {
    match request(client, url, query, p).await {
        Err(Failed::Trouble(_)) => {
            tokio::time::sleep(p.retry).await;
            request(client, url, query, p).await
        }
        r => r,
    }
}

/// Look up every match the guides need that is not in the cache yet, saving
/// each result at once. Returns how many posters are new or changed.
pub async fn run(conn: &Connection, dir: &Path, url: &str, p: &Pace) -> Result<usize> {
    let mut st = Status { state: "running".into(), gap_ms: read_status(dir).gap_ms, ..Default::default() };
    let r = tokio::select! {
        r = work(conn, dir, url, p, &mut st) => Some(r),
        _ = crate::cancel_requested() => None,
    };
    match r {
        Some(Ok(n)) => Ok(n),
        Some(Err(e)) => {
            st.state = "failed".into();
            st.message = format!("{e:#}");
            st.retry_at = timeutil::now_unix() + TRY_AGAIN;
            write_status(dir, &mut st);
            Err(e)
        }
        None => {
            st.state = "stopped".into();
            st.message = "Stopped; the results so far are saved".into();
            write_status(dir, &mut st);
            crate::check_cancel()?;
            Ok(0)
        }
    }
}

async fn work(conn: &Connection, dir: &Path, url: &str, p: &Pace, st: &mut Status) -> Result<usize> {
    let mut cache = Cache::load(conn)?;
    let mut busy = crate::db::BusyNote::default();
    let now = timeutil::now_unix();
    let mut todo: VecDeque<String> = crate::db::sports_wanted(conn)?.into_iter().filter(|q| !cache.is_fresh(q, now)).collect();
    st.total = todo.len();
    if todo.is_empty() {
        st.state = "done".into();
        st.message = "Every match is already looked up".into();
        write_status(dir, st);
        return Ok(0);
    }
    st.message = format!("Looking up {} matches", st.total);
    write_status(dir, st);
    println!("TheSportsDB: {} matches to look up in the background", st.total);
    let client = reqwest::Client::builder()
        .user_agent(concat!("epg-loader/", env!("CARGO_PKG_VERSION")))
        .timeout(p.request)
        // A connection that works is kept for the next lookups.
        .pool_idle_timeout(Duration::from_secs(90))
        .build()?;
    let (mut new, mut in_a_row, mut pauses, mut logged) = (0usize, 0usize, 0usize, 0usize);
    let mut again: HashMap<String, usize> = HashMap::new();
    let mut left_over = 0usize;
    // A little faster than where the last run ended up, in case the limit allows it now.
    let mut gap = Duration::from_millis(st.gap_ms * 3 / 4).clamp(p.gap, p.gap_max);
    let mut limits = 0u32;
    let started = std::time::Instant::now();
    while let Some(q) = todo.pop_front() {
        if started.elapsed() >= p.run_for {
            st.state = "done".into();
            st.message = format!("Looked up {} of {} matches, {} found; the rest follows shortly", st.done, st.total, st.found);
            println!("TheSportsDB: {}", st.message);
            write_status(dir, st);
            return Ok(new);
        }
        tokio::time::sleep(gap).await;
        st.gap_ms = gap.as_millis() as u64;
        let failed = match lookup(&client, url, &q, p).await {
            Ok(e) => {
                in_a_row = 0;
                limits = 0;
                st.state = "running".into();
                st.done += 1;
                if e.found {
                    st.found += 1;
                    if cache.poster(&q) != e.poster.as_deref() {
                        new += 1;
                    }
                } else if !e.starts.is_empty() && !cache.has_starts(&q, &e.starts) {
                    // No picture, but kick-off times: LIVE needs a rebuild too.
                    new += 1;
                }
                cache.insert(q, e);
                // A busy database: the match stays and is saved with the next one.
                let r = cache.save(conn);
                if busy.check("TheSportsDB cache", &r) {
                    r?;
                }
                st.message = format!("Looked up {} of {} matches, {} found", st.done, st.total, st.found);
                if st.done % 100 == 0 {
                    println!("TheSportsDB: {} of {} looked up, {} found", st.done, st.total, st.found);
                }
                write_status(dir, st);
                continue;
            }
            Err(f) => f,
        };
        match failed {
            Failed::Refused(code) => {
                st.state = "failed".into();
                st.message = format!("TheSportsDB refused the API key (HTTP {code}); check it in Settings › Artwork & info");
                st.retry_at = timeutil::now_unix() + TRY_AGAIN;
                eprintln!("warning: {}", st.message);
                write_status(dir, st);
                return Ok(new);
            }
            Failed::Limited => {
                limits += 1;
                if limits > 10 {
                    st.state = "failed".into();
                    st.message = format!("The request limit stays reached; {} of {} looked up, the rest is tried again later", st.done, st.total);
                    st.retry_at = timeutil::now_unix() + TRY_AGAIN;
                    eprintln!("warning: TheSportsDB: {}", st.message);
                    write_status(dir, st);
                    return Ok(new);
                }
                // Said once per step down, not at every wait (the Activity page shows those).
                let slower = (gap * 2).min(p.gap_max);
                if slower > gap {
                    gap = slower;
                    println!("TheSportsDB: request limit reached; going slower, one lookup every {} s", gap.as_secs_f64().round());
                }
                let wait = p.limited * limits.min(5);
                st.state = "paused".into();
                st.message = format!("Looked up {} of {} matches, {} found; request limit reached, waiting {} s", st.done, st.total, st.found, wait.as_secs());
                write_status(dir, st);
                tokio::time::sleep(wait).await;
                // Not this match's fault: it is next again.
                todo.push_front(q);
                continue;
            }
            Failed::Trouble(why) => {
                in_a_row += 1;
                logged += 1;
                if logged <= MAX_LOGGED {
                    eprintln!("warning: TheSportsDB: {why}, also on a second try ({})", q.replace('_', " "));
                }
            }
        }
        // To the back of the line, three times at most.
        let n = again.entry(q.clone()).or_default();
        *n += 1;
        if *n < 3 {
            todo.push_back(q);
        } else {
            left_over += 1;
        }
        if in_a_row >= p.in_a_row {
            if pauses >= p.pauses {
                st.state = "failed".into();
                st.message = format!("TheSportsDB does not answer; {} of {} looked up, the rest is tried again later", st.done, st.total);
                st.retry_at = timeutil::now_unix() + TRY_AGAIN;
                eprintln!("warning: {}", st.message);
                write_status(dir, st);
                return Ok(new);
            }
            pauses += 1;
            in_a_row = 0;
            let mins = p.pause.as_secs().div_ceil(60);
            st.state = "paused".into();
            st.message = format!("No answer {} times in a row; pausing for {mins} minutes", p.in_a_row);
            println!("TheSportsDB: {}", st.message);
            write_status(dir, st);
            tokio::time::sleep(p.pause).await;
        }
        st.state = "running".into();
    }
    st.state = "done".into();
    st.message = format!("Looked up {} matches, {} found", st.done, st.found);
    if left_over > 0 {
        st.message = format!("{}; {left_over} failed and are tried again later", st.message);
        st.retry_at = timeutil::now_unix() + TRY_AGAIN;
    }
    println!("TheSportsDB: {}", st.message);
    write_status(dir, st);
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_match_titles() {
        assert_eq!(event_query("Premier League: Arsenal v Chelsea").as_deref(), Some("Arsenal_vs_Chelsea"));
        assert_eq!(event_query("Los Angeles Lakers at Boston Celtics").as_deref(), Some("Boston_Celtics_vs_Los_Angeles_Lakers"));
        assert_eq!(event_query("NFL: Bears vs. Packers (Live)").as_deref(), Some("Bears_vs_Packers"));
        assert_eq!(event_query("Liverpool vs Everton - Live").as_deref(), Some("Liverpool_vs_Everton"));
        assert_eq!(event_query("SportsCenter"), None);
        assert_eq!(event_query("Match of the Day"), None);
    }

    /// A site that answers (true) or hangs (false) per connection, in turn.
    async fn site(plan: Vec<bool>) -> String {
        site_with(plan.into_iter().map(|ok| if ok { 1 } else { 0 }).collect()).await
    }

    /// 0: hangs, 1: answers, 2: says "too many requests"; answers when the plan is done.
    async fn site_with(plan: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/searchevents.php", l.local_addr().unwrap());
        tokio::spawn(async move {
            let mut n = 0;
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let what = plan.get(n).copied().unwrap_or(1);
                n += 1;
                tokio::spawn(async move {
                    let mut b = [0; 1024];
                    let _ = s.read(&mut b).await;
                    if what == 2 {
                        let _ = s.write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        return;
                    }
                    if what == 0 {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    let body = r#"{"event":[{"dateEvent":"2024-05-01","strPoster":"https://p/new.jpg"}]}"#;
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                });
            }
        });
        url
    }

    fn quick() -> Pace {
        let ms = Duration::from_millis;
        Pace { gap: ms(1), request: ms(300), retry: ms(5), limited: ms(5), gap_max: ms(8), run_for: Duration::from_secs(60), in_a_row: 2, pause: ms(400), pauses: 1 }
    }

    fn wanting(n: usize, name: &str) -> (Connection, std::path::PathBuf) {
        let conn = crate::db::open_memory();
        conn.execute("INSERT INTO guides (name, slug, sort_order, enabled) VALUES ('A', 'a', 0, 1)", []).unwrap();
        let w = (0..n).map(|i| (format!("H{i}_vs_A{i}"), i as i64)).collect();
        crate::db::set_sports_wanted(&conn, 1, &w).unwrap();
        let dir = std::env::temp_dir().join(format!("epgarr-sdb-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        (conn, dir)
    }

    #[tokio::test]
    async fn hanging_connections_are_retried_then_paused() {
        // 1st lookup: hangs, second try works. 2nd and 3rd: hang twice each -> pause. Then all works.
        let url = site(vec![false, true, false, false, false, false]).await;
        let (conn, dir) = wanting(4, "ok");
        let t = std::time::Instant::now();
        assert_eq!(run(&conn, &dir, &url, &quick()).await.unwrap(), 4);
        assert!(t.elapsed() >= Duration::from_millis(5 * 300 + 400), "{:?}", t.elapsed());
        let st = read_status(&dir);
        assert_eq!((st.state.as_str(), st.done, st.found, st.total, st.retry_at), ("done", 4, 4, 4, 0));
        let wanted = crate::db::sports_wanted(&conn).unwrap();
        assert_eq!(wanted[0], "H0_vs_A0", "soonest first");
        assert_eq!(Cache::load(&conn).unwrap().counts(&wanted, timeutil::now_unix()), (4, 4, 4));
        // Nothing left to do, and nothing new to build for.
        assert_eq!(run(&conn, &dir, &url, &quick()).await.unwrap(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn the_request_limit_slows_it_down_and_loses_nothing() {
        let url = site_with(vec![1, 2, 2, 2, 2, 1, 2, 1]).await;
        let (conn, dir) = wanting(5, "limit");
        assert_eq!(run(&conn, &dir, &url, &quick()).await.unwrap(), 5);
        let st = read_status(&dir);
        assert_eq!((st.state.as_str(), st.done, st.retry_at, st.gap_ms), ("done", 5, 0, 8));
        // It never stops saying so: left alone for a while, what was found is kept.
        let mut plan = vec![1];
        plan.extend(vec![2; 30]);
        let url = site_with(plan).await;
        let (conn, dir) = wanting(3, "limit2");
        assert_eq!(run(&conn, &dir, &url, &quick()).await.unwrap(), 1);
        assert!(read_status(&dir).state == "failed" && read_status(&dir).retry_at > 0);
        // After `run_for` it makes room, and is due again at once.
        let (conn, dir) = wanting(3, "room");
        let url = site_with(vec![]).await;
        assert_eq!(run(&conn, &dir, &url, &Pace { run_for: Duration::ZERO, ..quick() }).await.unwrap(), 0);
        assert!(read_status(&dir).state == "done" && read_status(&dir).retry_at == 0);
    }

    #[tokio::test]
    async fn a_dead_site_is_left_alone_and_results_are_kept() {
        let mut plan = vec![true];
        plan.extend(vec![false; 50]);
        let url = site(plan).await;
        let (conn, dir) = wanting(6, "dead");
        assert_eq!(run(&conn, &dir, &url, &quick()).await.unwrap(), 1);
        let st = read_status(&dir);
        assert_eq!((st.state.as_str(), st.done), ("failed", 1));
        assert!(st.retry_at > timeutil::now_unix());
        assert_eq!(Cache::load(&conn).unwrap().entries.len(), 1, "saved as it goes");
        let e = request(&reqwest::Client::builder().timeout(Duration::from_millis(100)).build().unwrap(), &url, "x", &Pace::default()).await;
        assert!(matches!(e, Err(Failed::Trouble(m)) if m == "timed out after 10 s"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn picks_the_latest_event_with_an_image() {
        let v: Value = serde_json::from_str(
            r#"{"event":[
                {"dateEvent":"2023-01-01","strThumb":"https://t/old.jpg"},
                {"dateEvent":"2024-05-01","strPoster":"https://p/new.jpg","strThumb":"https://t/new.jpg"},
                {"dateEvent":"2025-01-01"}
            ]}"#,
        )
        .unwrap();
        let e = pick_event(&v, 1);
        assert!(e.found);
        assert_eq!(e.poster.as_deref(), Some("https://p/new.jpg"));
        assert!(!pick_event(&Value::Null, 1).found);
    }

    #[test]
    fn a_match_at_its_kick_off_is_live() {
        let v: Value = serde_json::from_str(
            r#"{"event":[
                {"dateEvent":"2026-12-12","strTimestamp":"2026-12-12T15:00:00","strThumb":"https://t/a.jpg"},
                {"dateEvent":"2025-04-01","strTime":"19:45:00"},
                {"dateEvent":"2024-01-01","strTime":"00:00:00"}
            ]}"#,
        )
        .unwrap();
        let e = pick_event(&v, 1);
        let ko = timeutil::days_from_civil(2026, 12, 12) * 86_400 + 15 * 3600;
        assert_eq!(e.starts, vec![ko, timeutil::days_from_civil(2025, 4, 1) * 86_400 + 19 * 3600 + 45 * 60]);
        let conn = crate::db::open_memory();
        let mut c = Cache::load(&conn).unwrap();
        c.insert("A_vs_B".into(), e);
        c.save(&conn).unwrap();
        let c = Cache::load(&conn).unwrap();
        // The broadcast with the pre-match show, and one that starts at kick-off: live.
        assert!(c.live("A_vs_B", ko - 3600, Some(ko + 2 * 3600)));
        assert!(c.live("A_vs_B", ko, None));
        // The replay in the evening, and the day before: not live.
        assert!(!c.live("A_vs_B", ko + 5 * 3600, Some(ko + 7 * 3600)));
        assert!(!c.live("A_vs_B", ko - 86_400, Some(ko - 86_400 + 7200)));
        assert!(!c.live("C_vs_D", ko, None));
    }
}
