//! What was found on which service: the table and the lists of the Activity page.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{json, Shared};

/// The titles the enabled guides want, each once. Those set by hand are not looked up.
const WANTED: &str = "SELECT DISTINCT w.cache_key FROM tmdb_wanted w JOIN guides g ON g.id = w.guide_id AND g.enabled = 1
    WHERE w.norm NOT IN (SELECT norm_title FROM tmdb_manual)";
/// Series TVmaze is asked about: TMDB has no match, or one without a poster.
const FOR_TVMAZE: &str = "SELECT w.norm, MIN(w.query) AS title FROM tmdb_wanted w JOIN guides g ON g.id = w.guide_id AND g.enabled = 1
    LEFT JOIN tmdb_cache c ON c.cache_key = w.cache_key
    WHERE w.is_tv = 1 AND (c.found IS NULL OR c.found = 0 OR COALESCE(c.poster_path, '') = '')
      AND w.norm NOT IN (SELECT norm_title FROM tmdb_manual) GROUP BY w.norm";

/// (asked or to ask, found, not found)
fn three(conn: &Connection, sql: &str) -> (i64, i64, i64) {
    conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get::<_, Option<i64>>(2)?.unwrap_or(0))))
        .unwrap_or((0, 0, 0))
}

/// The figures. Counting reads every title, so it is done on the side every half
/// minute (while someone looks), and the last figures are shown meanwhile.
pub fn services(app: &Shared) -> Value {
    static LAST: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
    static COUNTING: AtomicBool = AtomicBool::new(false);
    let last = LAST.lock().unwrap().clone();
    match last {
        Some((at, v)) => {
            if at.elapsed() >= Duration::from_secs(30) && !COUNTING.swap(true, Ordering::Relaxed) {
                let app = app.clone();
                std::thread::spawn(move || {
                    if let Ok(conn) = app.db() {
                        let v = count(&conn);
                        *LAST.lock().unwrap() = Some((Instant::now(), v));
                    }
                    COUNTING.store(false, Ordering::Relaxed);
                });
            }
            v
        }
        None => {
            let Ok(conn) = app.db() else { return Value::Null };
            let v = count(&conn);
            *LAST.lock().unwrap() = Some((Instant::now(), v.clone()));
            v
        }
    }
}

fn count(conn: &Connection) -> Value {
    let tmdb = three(
        conn,
        &format!("SELECT COUNT(*), SUM(c.found = 1), SUM(c.found = 0) FROM ({WANTED}) w LEFT JOIN tmdb_cache c ON c.cache_key = w.cache_key"),
    );
    let tvmaze = three(
        conn,
        &format!("SELECT COUNT(*), SUM(t.found = 1), SUM(t.found = 0) FROM ({FOR_TVMAZE}) w LEFT JOIN tvmaze_cache t ON t.norm_title = w.norm"),
    );
    let sports = three(
        conn,
        "SELECT COUNT(*), SUM(s.found = 1), SUM(s.found = 0)
         FROM (SELECT DISTINCT w.query FROM sports_wanted w JOIN guides g ON g.id = w.guide_id AND g.enabled = 1) w
         LEFT JOIN sportsdb_cache s ON s.query = w.query",
    );
    // IMDb: titles with an IMDb id, and those IMDb has a rating for.
    let imdb = three(
        conn,
        &format!(
            "SELECT COUNT(*), SUM(r.tconst IS NOT NULL), SUM(r.tconst IS NULL)
             FROM ({WANTED}) w JOIN tmdb_cache c ON c.cache_key = w.cache_key AND c.found = 1 AND COALESCE(c.imdb_id, '') <> ''
             LEFT JOIN imdb_ratings r ON r.tconst = c.imdb_id"
        ),
    );
    let mut by_hand: Vec<Value> = Vec::new();
    let mut hand_total = 0;
    if let Ok(mut st) = conn.prepare("SELECT service, COUNT(*) FROM tmdb_manual GROUP BY service ORDER BY COUNT(*) DESC") {
        if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
            for (s, n) in rows.flatten() {
                hand_total += n;
                by_hand.push(json!({ "service": super::identify::service_name(&s), "n": n }));
            }
        }
    }
    // Programmes: from the last successful build of each enabled guide.
    let mut sum: HashMap<&str, i64> = HashMap::new();
    let mut complete = true;
    const KEYS: [&str; 16] = [
        "programmes", "posters_added", "posters_from_tvmaze", "posters_from_sportsdb", "posters_by_hand", "ratings_added", "ratings_by_hand", "descs_added",
        "descs_from_tvmaze", "descs_by_hand", "imdb_ratings_added", "posters_in_source", "ratings_in_source", "descs_in_source", "stars_in_source", "categories_added",
    ];
    if let Ok(mut st) = conn.prepare(
        "SELECT r.summary FROM guides g JOIN runs r ON r.id = (SELECT MAX(x.id) FROM runs x WHERE x.guide_id = g.id AND x.ok = 1) WHERE g.enabled = 1",
    ) {
        if let Ok(rows) = st.query_map([], |r| r.get::<_, Option<String>>(0)) {
            for s in rows.flatten().flatten() {
                let v: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
                // Builds before 0.13.4 did not count these.
                complete &= v.get("posters_in_source").is_some();
                for k in KEYS {
                    *sum.entry(k).or_default() += v.get(k).and_then(Value::as_i64).unwrap_or(0);
                }
            }
        }
    }
    let n = |k: &str| sum.get(k).copied().unwrap_or(0);
    let row = |id: &str, name: &str, asked: Option<(i64, i64, i64)>, posters: Option<i64>, ratings: Option<i64>, stars: Option<i64>, descs: Option<i64>| {
        json!({
            "id": id, "name": name,
            "asked": asked.map(|a| a.0), "found": asked.map(|a| a.1), "missing": asked.map(|a| a.2), "waiting": asked.map(|a| (a.0 - a.1 - a.2).max(0)),
            "posters": posters, "ratings": ratings, "stars": stars, "descs": descs,
        })
    };
    let src = |k: &str| complete.then(|| n(k));
    // Schedules Direct: the programmes of the guides made from it (its details come in the guide itself).
    let sd_where = "FROM guide_programmes p JOIN guides g ON g.id = p.guide_id AND g.enabled = 1 AND (g.source_url LIKE 'sd:%' OR g.source_url LIKE 'gn:%')";
    let sd_titles = three(conn, &format!("SELECT COUNT(*), SUM(d), SUM(1 - d) FROM (SELECT p.title, MAX(p.descr IS NOT NULL) AS d {sd_where} GROUP BY p.title)"));
    let sd_n = |cond: &str| conn.query_row(&format!("SELECT COUNT(*) {sd_where} WHERE {cond}"), [], |r| r.get::<_, i64>(0)).unwrap_or(0);
    let sd_row = (sd_titles.0 > 0).then(|| {
        row("sd", "Schedules Direct", Some(sd_titles), Some(sd_n("p.icon LIKE '%/sdart/%'")), Some(sd_n("p.rating IS NOT NULL")), None, Some(sd_n("p.descr IS NOT NULL")))
    });
    json!({
        "programmes": n("programmes"),
        "complete": complete,
        "by_hand": by_hand,
        "rows": [
            row("source", "Your sources", None, src("posters_in_source"), src("ratings_in_source"), src("stars_in_source"), src("descs_in_source")),
            row("tmdb", "TMDB", Some(tmdb), Some((n("posters_added") - n("posters_from_tvmaze") - n("posters_from_sportsdb") - n("posters_by_hand")).max(0)),
                Some((n("ratings_added") - n("ratings_by_hand")).max(0)), None, Some((n("descs_added") - n("descs_from_tvmaze") - n("descs_by_hand")).max(0))),
            row("tvmaze", "TVmaze", Some(tvmaze), Some(n("posters_from_tvmaze")), None, None, src("descs_from_tvmaze")),
            row("sportsdb", "TheSportsDB", Some(sports), Some(n("posters_from_sportsdb")), None, None, None),
            row("imdb", "IMDb", Some(imdb), None, None, Some(n("imdb_ratings_added")), None),
            sd_row.unwrap_or(Value::Null),
            row("hand", "Set by you", Some((hand_total, hand_total, 0)), src("posters_by_hand"), src("ratings_by_hand"), None, src("descs_by_hand")),
        ],
    })
}

const PAGE: usize = 60;

/// api/found?service=..&found=1|0&q=..: the titles found (or not) on a service.
pub async fn found(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let ctx = app.ctx(&headers);
    if ctx.user.is_none() {
        return json(&ctx, StatusCode::UNAUTHORIZED, json!({ "error": "Log in first." }));
    }
    if !ctx.admin {
        return json(&ctx, StatusCode::FORBIDDEN, json!({ "error": "Only admins can do that." }));
    }
    let get = |k: &str| q.get(k).map(|s| s.trim().chars().take(100).collect::<String>()).unwrap_or_default();
    let r = app.db().and_then(|c| list(&c, &get("service"), get("found") != "0", &get("q")));
    match r {
        Ok((total, items)) => json(&ctx, StatusCode::OK, json!({ "total": total, "items": items })),
        Err(e) => json(&ctx, StatusCode::OK, json!({ "error": format!("The list could not be read: {e:#}") })),
    }
}

fn list(conn: &Connection, service: &str, found: bool, q: &str) -> anyhow::Result<(i64, Vec<Value>)> {
    // Each gives: title, name at the service, poster, note.
    let f = if found { 1 } else { 0 };
    let sql = match service {
        "tvmaze" => format!("SELECT w.title AS title, w.title AS name, t.poster AS poster, '' AS note FROM ({FOR_TVMAZE}) w JOIN tvmaze_cache t ON t.norm_title = w.norm AND t.found = {f}"),
        "sportsdb" => format!(
            "SELECT REPLACE(w.query, '_', ' ') AS title, REPLACE(w.query, '_', ' ') AS name, s.poster AS poster, '' AS note
             FROM (SELECT DISTINCT w.query FROM sports_wanted w JOIN guides g ON g.id = w.guide_id AND g.enabled = 1) w
             JOIN sportsdb_cache s ON s.query = w.query AND s.found = {f}"
        ),
        "imdb" => format!(
            "SELECT t.query AS title, c.name AS name, c.poster_path AS poster, COALESCE(r.rating || '/10', '') AS note
             FROM (SELECT w.cache_key, MIN(w.query) AS query FROM tmdb_wanted w JOIN guides g ON g.id = w.guide_id AND g.enabled = 1
                   WHERE w.norm NOT IN (SELECT norm_title FROM tmdb_manual) GROUP BY w.cache_key) t
             JOIN tmdb_cache c ON c.cache_key = t.cache_key AND c.found = 1 AND COALESCE(c.imdb_id, '') <> ''
             LEFT JOIN imdb_ratings r ON r.tconst = c.imdb_id WHERE {}",
            if found { "r.tconst IS NOT NULL" } else { "r.tconst IS NULL" }
        ),
        "hand" => format!("SELECT title, name, poster_path AS poster, service AS note FROM tmdb_manual WHERE {f} = 1"),
        "sd" => format!(
            "SELECT p.title AS title, p.title AS name, MAX(p.icon) AS poster, '' AS note
             FROM guide_programmes p JOIN guides g ON g.id = p.guide_id AND g.enabled = 1 AND (g.source_url LIKE 'sd:%' OR g.source_url LIKE 'gn:%')
             GROUP BY p.title HAVING MAX(p.descr IS NOT NULL) = {f}"
        ),
        _ => format!(
            "SELECT t.query AS title, CASE WHEN c.found = 1 THEN c.name ELSE t.query END AS name, c.poster_path AS poster, CASE WHEN c.found = 1 THEN c.media_type ELSE '' END AS note
             FROM (SELECT w.cache_key, MIN(w.query) AS query FROM tmdb_wanted w JOIN guides g ON g.id = w.guide_id AND g.enabled = 1
                   WHERE w.norm NOT IN (SELECT norm_title FROM tmdb_manual) GROUP BY w.cache_key) t
             JOIN tmdb_cache c ON c.cache_key = t.cache_key AND c.found = {f}"
        ),
    };
    let like = format!("%{}%", q.replace('!', "!!").replace('%', "!%").replace('_', "!_"));
    let filter = "WHERE title LIKE ?1 ESCAPE '!' OR name LIKE ?1 ESCAPE '!'";
    let total = conn.query_row(&format!("SELECT COUNT(*) FROM ({sql}) {filter}"), params![like], |r| r.get(0))?;
    let mut st = conn.prepare(&format!("SELECT title, name, poster, note FROM ({sql}) {filter} ORDER BY title COLLATE NOCASE, name LIMIT {PAGE}"))?;
    let items = st
        .query_map(params![like], |r| {
            let note: String = r.get::<_, Option<String>>(3)?.unwrap_or_default();
            let info = crate::tmdb::TmdbInfo { poster_path: r.get(2)?, ..Default::default() };
            Ok(json!({
                "title": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "poster": if service == "sd" { info.poster_path.clone().filter(|p| crate::source::is_web_link(p)) } else { info.poster_url().map(|u| u.replace("/t/p/w500/", "/t/p/w185/")) },
                "note": match (service, note.as_str()) {
                    ("hand", s) => super::identify::service_name(s).to_string(),
                    (_, "movie") => "Movie".to_string(),
                    (_, "tv") => "Series".to_string(),
                    _ => note,
                },
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((total, items))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn counts_and_lists_what_each_service_found() {
        let conn = db::open_memory();
        conn.execute_batch(
            r#"INSERT INTO guides (id, name, slug, sort_order, enabled) VALUES (1, 'A', 'a', 0, 1), (2, 'B', 'b', 1, 1), (3, 'Off', 'off', 2, 0);
               INSERT INTO tmdb_wanted (guide_id, cache_key, query, norm, is_tv, first_start) VALUES
                 (1, 'one|any|', 'One', 'one', 0, 1), (2, 'one|any|', 'One', 'one', 0, 1), (1, 'two|tv|', 'Two', 'two', 1, 1), (2, 'six|tv|', 'Six', 'six', 1, 1),
                 (1, 'wait|any|', 'Wait', 'wait', 0, 1), (3, 'off|any|', 'Off', 'off', 0, 1);
               INSERT INTO tmdb_cache (cache_key, norm_title, is_tv, found, media_type, tmdb_id, name, poster_path, genres, language, rating_country, fetched_at, expires_at, imdb_id)
                 VALUES ('one|any|', 'one', 0, 1, 'movie', 5, 'The One', '/one.jpg', '', 'en-US', 'US', 1, 9, 'tt0000001'),
                        ('two|tv|', 'two', 1, 0, '', 0, '', NULL, '', 'en-US', 'US', 1, 9, NULL), ('six|tv|', 'six', 1, 0, '', 0, '', NULL, '', 'en-US', 'US', 1, 9, NULL);
               INSERT INTO tvmaze_cache (norm_title, found, poster, fetched_at) VALUES ('two', 1, 'https://s/two.jpg', 1);
               INSERT INTO imdb_ratings VALUES ('tt0000001', 7.8, 900);
               INSERT INTO sports_wanted VALUES (1, 'X_vs_Y', 1), (2, 'X_vs_Y', 1), (1, 'P_vs_Q', 1);
               INSERT INTO sportsdb_cache (query, found, poster, fetched_at) VALUES ('X_vs_Y', 0, NULL, 1);
               INSERT INTO runs (started_at, finished_at, ok, guide_id, summary) VALUES
                 (1, 2, 1, 1, '{"programmes":99}'),
                 (3, 4, 1, 1, '{"programmes":10,"posters_added":8,"posters_from_tvmaze":2,"posters_from_sportsdb":1,"posters_by_hand":1,"posters_in_source":2,"descs_added":5,"descs_from_tvmaze":1,"imdb_ratings_added":3}'),
                 (3, 4, 1, 2, '{"programmes":5,"posters_added":1,"posters_in_source":0}'), (3, 4, 1, 3, '{"programmes":500}');"#,
        )
        .unwrap();
        let hand = crate::tmdb::TmdbInfo { found: true, service: "tvmaze".into(), media_type: "tv".into(), id: 9, name: "Mine".into(), poster_path: Some("https://s/m.jpg".into()), ..Default::default() };
        crate::tmdb::save_manual(&conn, "Wait", &hand).unwrap();
        let v = count(&conn);
        assert_eq!((v["programmes"].as_i64(), v["complete"].as_bool()), (Some(15), Some(true)));
        let row = |id: &str| v["rows"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap().clone();
        let nums = |id: &str| ["asked", "found", "missing", "waiting", "posters"].map(|k| row(id)[k].as_i64());
        assert_eq!(nums("tmdb"), [Some(3), Some(1), Some(2), Some(0), Some(5)]);
        assert_eq!(nums("tvmaze"), [Some(2), Some(1), Some(0), Some(1), Some(2)]);
        assert_eq!(nums("sportsdb"), [Some(2), Some(0), Some(1), Some(1), Some(1)]);
        assert_eq!(nums("imdb"), [Some(1), Some(1), Some(0), Some(0), None]);
        assert_eq!(nums("hand"), [Some(1), Some(1), Some(0), Some(0), Some(1)]);
        assert_eq!((row("source")["posters"].as_i64(), row("tmdb")["descs"].as_i64(), row("imdb")["stars"].as_i64()), (Some(2), Some(4), Some(3)));
        let l = |s: &str, f: bool, q: &str| list(&conn, s, f, q).unwrap();
        assert_eq!(l("tmdb", true, "").1[0]["poster"], "https://image.tmdb.org/t/p/w185/one.jpg");
        assert_eq!(l("tmdb", false, "").0, 2);
        assert_eq!((l("tmdb", false, "tw").0, l("tmdb", true, "the on").0, l("tmdb", true, "%").0), (1, 1, 0));
        assert_eq!(l("tvmaze", true, "").1[0]["title"], "Two");
        assert_eq!(l("sportsdb", false, "x vs").1[0]["title"], "X vs Y");
        assert_eq!(l("imdb", true, "").1[0]["note"], "7.8/10");
        assert_eq!((l("hand", true, "").1[0]["note"].clone(), l("hand", false, "").0), (json!("TVmaze"), 0));
    }
}
