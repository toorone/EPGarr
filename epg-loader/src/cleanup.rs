//! Cache cleanup, with the background lookups (at most once a day): what the
//! lookups saved for titles no guide has wanted for KEEP_DAYS goes, and so do
//! Schedules Direct pictures no guide has used for as long.
//!
//! "Wanted" is what the guides' last builds asked for (tmdb_wanted,
//! episodes_wanted, sports_wanted, of every guide, on or off). Matches made by
//! hand (Identify) and channel overrides are never touched.

use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::HashSet;
use std::path::Path;

use crate::{db, timeutil};

/// Entries no guide has wanted for this long are removed.
pub const KEEP_DAYS: i64 = 30;
/// The cleanup runs at most this often.
const EVERY_SECS: i64 = 86_400;
/// Names listed in the log per kind.
const LOG_NAMES: usize = 10;

/// What one cleanup removed.
#[derive(Debug, Default, PartialEq)]
pub struct Removed {
    /// (kind, names removed)
    pub lists: Vec<(&'static str, Vec<String>)>,
    /// IMDb ratings dropped (only when IMDb star ratings are off).
    pub imdb: usize,
    pub sd_pictures: usize,
    pub sd_bytes: u64,
}

impl Removed {
    pub fn total(&self) -> usize {
        self.lists.iter().map(|(_, l)| l.len()).sum::<usize>() + self.imdb + self.sd_pictures
    }

    /// The lines for the log.
    pub fn log_lines(&self) -> Vec<String> {
        if self.total() == 0 {
            return vec![format!("Cache cleanup: nothing to remove (entries no guide has wanted for {KEEP_DAYS} days go)")];
        }
        let mut out = Vec::new();
        let counts: Vec<String> = self
            .lists
            .iter()
            .filter(|(_, l)| !l.is_empty())
            .map(|(k, l)| format!("{} {k}", l.len()))
            .chain((self.imdb > 0).then(|| format!("{} IMDb ratings (IMDb star ratings are off)", self.imdb)))
            .chain((self.sd_pictures > 0).then(|| format!("{} Schedules Direct pictures ({:.1} MB)", self.sd_pictures, self.sd_bytes as f64 / 1e6)))
            .collect();
        out.push(format!("Cache cleanup: removed {}, not wanted by any guide for {KEEP_DAYS} days", counts.join(", ")));
        for (k, l) in &self.lists {
            if l.is_empty() {
                continue;
            }
            let mut shown: Vec<&str> = l.iter().take(LOG_NAMES).map(String::as_str).collect();
            let more = l.len().saturating_sub(LOG_NAMES);
            let tail = if more > 0 { format!(" and {more} more") } else { String::new() };
            shown.sort_unstable();
            out.push(format!("Cache cleanup: {k}: {}{tail}", shown.join(", ")));
        }
        out
    }
}

/// Run the cleanup if the last one was a day ago or more. None when it was not due.
pub fn run_if_due(conn: &Connection, data_dir: &Path, imdb_on: bool) -> Result<Option<Removed>> {
    let now = timeutil::now_unix();
    let last: i64 = db::meta_get(conn, "cache_cleanup_at")?.and_then(|v| v.parse().ok()).unwrap_or(0);
    if now - last < EVERY_SECS {
        return Ok(None);
    }
    let r = run(conn, data_dir, imdb_on, now)?;
    db::meta_set(conn, "cache_cleanup_at", &now.to_string())?;
    Ok(Some(r))
}

/// Mark what the guides want now, then remove what no guide has wanted since `now - KEEP_DAYS`.
pub fn run(conn: &Connection, data_dir: &Path, imdb_on: bool, now: i64) -> Result<Removed> {
    let cut = now - KEEP_DAYS * 86_400;
    let mut r = Removed::default();
    let tx = conn.unchecked_transaction()?;
    // What the guides want now (their last builds' lists).
    tx.execute("UPDATE tmdb_cache SET wanted_at = ?1 WHERE cache_key IN (SELECT cache_key FROM tmdb_wanted)", [now])?;
    tx.execute(
        "UPDATE tvmaze_cache SET wanted_at = ?1 WHERE norm_title IN (SELECT norm FROM tmdb_wanted UNION SELECT norm FROM episodes_wanted)",
        [now],
    )?;
    tx.execute("UPDATE episode_dates SET wanted_at = ?1 WHERE norm IN (SELECT norm FROM episodes_wanted)", [now])?;
    tx.execute("UPDATE sportsdb_cache SET wanted_at = ?1 WHERE query IN (SELECT query FROM sports_wanted)", [now])?;
    // Each kind: (name in the log, table, key, name shown); titles matched by hand stay.
    let kinds: [(&'static str, &str, &str, &str); 4] = [
        ("TMDB titles", "tmdb_cache", "norm_title", "CASE WHEN name <> '' THEN name ELSE norm_title END"),
        ("TVmaze shows", "tvmaze_cache", "norm_title", "CASE WHEN name <> '' THEN name ELSE norm_title END"),
        ("episode lists", "episode_dates", "norm", "norm"),
        ("TheSportsDB matches", "sportsdb_cache", "query", "replace(query, '_', ' ')"),
    ];
    for (label, table, key, shown) in kinds {
        let manual = if table == "sportsdb_cache" { String::new() } else { format!(" AND {key} NOT IN (SELECT norm_title FROM tmdb_manual)") };
        let filter = format!("wanted_at < ?1{manual}");
        let names: Vec<String> = {
            let mut st = tx.prepare(&format!("SELECT {shown} FROM {table} WHERE {filter} ORDER BY wanted_at, {key}"))?;
            let rows = st.query_map(params![cut], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        tx.execute(&format!("DELETE FROM {table} WHERE {filter}"), params![cut])?;
        r.lists.push((label, names));
    }
    // IMDb's ratings are its whole file, replaced every day: kept as one while star ratings are on.
    if !imdb_on {
        r.imdb = tx.execute("DELETE FROM imdb_ratings", [])?;
        tx.execute("DELETE FROM meta WHERE key IN ('imdb_checked_at', 'imdb_last_modified')", [])?;
    }
    // Schedules Direct pictures the guides link to now.
    let used: HashSet<String> = {
        let mut st = tx.prepare("SELECT DISTINCT icon FROM guide_programmes WHERE icon LIKE '%/sdart/%'")?;
        let rows = st.query_map([], |row| row.get::<_, String>(0))?;
        rows.filter_map(|x| x.ok()).filter_map(|u| u.rsplit('/').next().map(String::from)).collect()
    };
    tx.commit()?;
    let (n, bytes) = remove_unused_pictures(&data_dir.join("sdart"), &used, cut);
    r.sd_pictures = n;
    r.sd_bytes = bytes;
    Ok(r)
}

/// Pictures in `dir` that no guide uses and that were not used (or saved) since `cut`.
/// Builds mark a picture used by touching it.
fn remove_unused_pictures(dir: &Path, used: &HashSet<String>, cut: i64) -> (usize, u64) {
    let Ok(list) = std::fs::read_dir(dir) else { return (0, 0) };
    let (mut n, mut bytes) = (0usize, 0u64);
    for e in list.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() || used.contains(&name) {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(i64::MAX);
        if modified < cut && std::fs::remove_file(e.path()).is_ok() {
            n += 1;
            bytes += meta.len();
        }
    }
    (n, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;

    #[test]
    fn removes_only_what_no_guide_wanted_for_30_days() {
        let conn = db::open_memory();
        let now = 1_800_000_000i64;
        let old = now - 40 * DAY;
        conn.execute_batch(&format!(
            "INSERT INTO tmdb_cache (cache_key, norm_title, found, name, language, rating_country, fetched_at, expires_at, wanted_at) VALUES
               ('gone|', 'gone', 1, 'Gone Film', 'en-US', 'US', 0, 0, {old}),
               ('kept|', 'kept', 1, 'Kept', 'en-US', 'US', 0, 0, {old}),
               ('recent|', 'recent', 0, '', 'en-US', 'US', 0, 0, {r}),
               ('mine|', 'mine', 1, 'Mine', 'en-US', 'US', 0, 0, {old});
             INSERT INTO tmdb_wanted (guide_id, cache_key, query, norm, is_tv, first_start) VALUES (7, 'kept|', 'Kept', 'kept', 0, 1);
             INSERT INTO tmdb_manual (norm_title, title, media_type, tmdb_id, set_at) VALUES ('mine', 'Mine', 'movie', 1, 1);
             INSERT INTO tvmaze_cache (norm_title, found, fetched_at, name, wanted_at) VALUES ('gone', 1, 0, 'Gone Show', {old}), ('series', 1, 0, 'Series', {old});
             INSERT INTO episode_dates (norm, found, fetched_at, wanted_at) VALUES ('gone', 1, 0, {old}), ('series', 1, 0, {old});
             INSERT INTO episodes_wanted (guide_id, norm, query, first_start) VALUES (7, 'series', 'Series', 1);
             INSERT INTO sportsdb_cache (query, found, fetched_at, wanted_at) VALUES ('A_vs_B', 1, 0, {old}), ('C_vs_D', 1, 0, {old});
             INSERT INTO sports_wanted (guide_id, query, first_start) VALUES (7, 'C_vs_D', 1);
             INSERT INTO imdb_ratings VALUES ('tt1', 7.0, 100);",
            r = now - 5 * DAY
        ))
        .unwrap();
        let dir = std::env::temp_dir().join(format!("epgarr-cleanup-{}", std::process::id()));
        let r = run(&conn, &dir, true, now).unwrap();
        let names = |k: &str| r.lists.iter().find(|(l, _)| *l == k).map(|(_, n)| n.clone()).unwrap();
        assert_eq!(names("TMDB titles"), vec!["Gone Film"]);
        assert_eq!(names("TVmaze shows"), vec!["Gone Show"]);
        assert_eq!(names("episode lists"), vec!["gone"]);
        assert_eq!(names("TheSportsDB matches"), vec!["A vs B"]);
        assert_eq!(r.imdb, 0, "IMDb is kept while its ratings are on");
        let left = |sql: &str| conn.query_row(sql, [], |x| x.get::<_, i64>(0)).unwrap();
        assert_eq!(left("SELECT COUNT(*) FROM tmdb_cache"), 3, "wanted, recent and made by hand stay");
        assert_eq!(left("SELECT COUNT(*) FROM tmdb_manual"), 1);
        assert_eq!(left("SELECT wanted_at FROM tmdb_cache WHERE cache_key = 'kept|'"), now, "wanted now");
        assert_eq!(left("SELECT COUNT(*) FROM tvmaze_cache") + left("SELECT COUNT(*) FROM episode_dates") + left("SELECT COUNT(*) FROM sportsdb_cache"), 3);
        let lines = r.log_lines();
        assert!(lines[0].contains("1 TMDB titles") && lines[0].contains("1 TheSportsDB matches"), "{lines:?}");
        assert!(lines.iter().any(|l| l == "Cache cleanup: TMDB titles: Gone Film"), "{lines:?}");
        // Again: nothing left to remove. With IMDb ratings off, its copy goes.
        let again = run(&conn, &dir, false, now).unwrap();
        assert_eq!((again.total(), again.imdb), (1, 1));
    }

    #[test]
    fn unused_pictures_go_after_30_days() {
        let dir = std::env::temp_dir().join(format!("epgarr-sdart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["EP1.jpg", "EP2.jpg", "EP3.jpg"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let now = timeutil::now_unix();
        let used: HashSet<String> = ["EP1.jpg".to_string()].into();
        // Fresh files stay even when unused.
        assert_eq!(remove_unused_pictures(&dir, &used, now - 30 * DAY), (0, 0));
        // Unused and older than the cut: EP2 and EP3 go, EP1 is in use.
        assert_eq!(remove_unused_pictures(&dir, &used, now + DAY), (2, 2));
        assert!(dir.join("EP1.jpg").exists() && !dir.join("EP2.jpg").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn runs_once_a_day() {
        let conn = db::open_memory();
        let dir = std::env::temp_dir().join("epgarr-no-such-dir");
        assert!(run_if_due(&conn, &dir, true).unwrap().is_some());
        assert!(run_if_due(&conn, &dir, true).unwrap().is_none());
    }
}
