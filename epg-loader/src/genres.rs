//! Genres from the lookups (Thriller, Crime, Comedy, …), added as extra
//! <category> elements next to the main group. TMDB gives genre ids; their
//! names come from TMDB's genre lists in the configured language (kept in the
//! tmdb_genres table, with English built in). TVmaze gives English genre names;
//! those TMDB also has are shown in the configured language as well.

use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::HashMap;

use crate::timeutil;
use crate::tmdb::TmdbInfo;
use crate::tvmaze::Show;

/// TMDB's genres in English (films and series; an id means the same in both lists).
const TMDB_EN: &[(u64, &str)] = &[
    (28, "Action"),
    (12, "Adventure"),
    (16, "Animation"),
    (35, "Comedy"),
    (80, "Crime"),
    (99, "Documentary"),
    (18, "Drama"),
    (10751, "Family"),
    (14, "Fantasy"),
    (36, "History"),
    (27, "Horror"),
    (10402, "Music"),
    (9648, "Mystery"),
    (10749, "Romance"),
    (878, "Science Fiction"),
    (10770, "TV Movie"),
    (53, "Thriller"),
    (10752, "War"),
    (37, "Western"),
    (10759, "Action & Adventure"),
    (10762, "Kids"),
    (10763, "News"),
    (10764, "Reality"),
    (10765, "Sci-Fi & Fantasy"),
    (10766, "Soap"),
    (10767, "Talk"),
    (10768, "War & Politics"),
];

/// Ask TMDB for the names again after this long.
pub const REFRESH: i64 = 30 * 86_400;
/// At most this many genres are added to a programme (TMDB's first, they come most telling first).
pub const MAX_PER_PROGRAMME: usize = 3;

/// TVmaze genre -> the TMDB genre with the same meaning, so it gets the same (translated) name.
pub fn tvmaze_to_tmdb(genre: &str) -> Option<u64> {
    Some(match genre.to_ascii_lowercase().as_str() {
        "action" => 28,
        "adventure" => 12,
        "anime" => 16,
        "comedy" => 35,
        "crime" => 80,
        "drama" => 18,
        "family" => 10751,
        "fantasy" => 14,
        "history" => 36,
        "horror" => 27,
        "music" => 10402,
        "mystery" => 9648,
        "romance" => 10749,
        "science-fiction" => 878,
        "thriller" => 53,
        "war" => 10752,
        "western" => 37,
        "children" => 10762,
        _ => return None,
    })
}

/// Genre names by TMDB id, in one language.
#[derive(Debug, Default)]
pub struct Names {
    names: HashMap<u64, String>,
    pub fetched_at: i64,
}

impl Names {
    /// The names kept for this language; English for any id missing.
    pub fn load(conn: &Connection, language: &str) -> Result<Names> {
        let mut names: HashMap<u64, String> = TMDB_EN.iter().map(|(id, n)| (*id, n.to_string())).collect();
        let mut st = conn.prepare("SELECT id, name, fetched_at FROM tmdb_genres WHERE language = ?1")?;
        let mut fetched_at = 0;
        for row in st.query_map(params![language], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))? {
            let (id, name, at) = row?;
            if !name.trim().is_empty() {
                names.insert(id as u64, name.trim().to_string());
            }
            fetched_at = fetched_at.max(at);
        }
        Ok(Names { names, fetched_at })
    }

    pub fn is_stale(&self) -> bool {
        timeutil::now_unix() - self.fetched_at >= REFRESH
    }

    pub fn get(&self, id: u64) -> Option<&str> {
        self.names.get(&id).map(String::as_str)
    }

    /// The genres to add to a programme: TMDB's, then TVmaze's for a TV match, each once,
    /// leaving out what the source already has and the main group.
    pub fn for_programme(&self, tmdb: Option<&TmdbInfo>, show: Option<&Show>, existing: &[String], group: Option<&str>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push = |name: &str| {
            let name = name.trim();
            let taken = |x: &str| x.trim().eq_ignore_ascii_case(name);
            if out.len() < MAX_PER_PROGRAMME && !name.is_empty() && !existing.iter().any(|c| taken(c)) && !group.is_some_and(taken) && !out.iter().any(|c| taken(c)) {
                out.push(name.to_string());
            }
        };
        for id in tmdb.filter(|i| i.found).map(|i| i.genre_ids.as_slice()).unwrap_or(&[]) {
            if let Some(n) = self.get(*id) {
                push(n);
            }
        }
        for g in show.filter(|s| s.found).map(|s| s.genres.as_slice()).unwrap_or(&[]) {
            match tvmaze_to_tmdb(g).and_then(|id| self.get(id)) {
                Some(n) => push(n),
                // TMDB has no such genre (Medical, Legal, Travel, …): TVmaze's English name.
                None => push(g),
            }
        }
        out
    }
}

/// Keep TMDB's genre names for a language.
pub fn save(conn: &Connection, language: &str, names: &[(u64, String)]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    {
        let now = timeutil::now_unix();
        let mut st = tx.prepare("INSERT OR REPLACE INTO tmdb_genres (language, id, name, fetched_at) VALUES (?1, ?2, ?3, ?4)")?;
        for (id, n) in names {
            st.execute(params![language, *id as i64, n, now])?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(genres: &[u64]) -> TmdbInfo {
        TmdbInfo { found: true, media_type: "movie".into(), genre_ids: genres.to_vec(), ..Default::default() }
    }

    fn show(genres: &[&str]) -> Show {
        Show { found: true, genres: genres.iter().map(|g| g.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn genres_from_tmdb_and_tvmaze_each_once() {
        let conn = crate::db::open_memory();
        let n = Names::load(&conn, "en-US").unwrap();
        let none: Vec<String> = Vec::new();
        assert_eq!(n.for_programme(Some(&info(&[53, 80])), None, &none, Some("Movie")), vec!["Thriller", "Crime"]);
        // TVmaze's Crime is TMDB's; Medical has no TMDB genre and stays as TVmaze writes it.
        assert_eq!(n.for_programme(Some(&info(&[80, 18])), Some(&show(&["Crime", "Medical"])), &none, Some("Series")), vec!["Crime", "Drama", "Medical"]);
        // Not what the source already has, nor the main group.
        let src = vec!["drama".to_string()];
        assert_eq!(n.for_programme(Some(&info(&[18, 99, 36])), None, &src, Some("Documentary")), vec!["History"]);
        // Nothing found, nothing added.
        assert!(n.for_programme(Some(&TmdbInfo::default()), Some(&Show::default()), &none, None).is_empty());
        // At most three.
        assert_eq!(n.for_programme(Some(&info(&[28, 12, 878, 53])), Some(&show(&["Drama"])), &none, None), vec!["Action", "Adventure", "Science Fiction"]);
    }

    #[test]
    fn names_in_the_configured_language() {
        let conn = crate::db::open_memory();
        save(&conn, "de-DE", &[(53, "Thriller".into()), (80, "Krimi".into()), (35, "Komödie".into())]).unwrap();
        let de = Names::load(&conn, "de-DE").unwrap();
        assert!(!de.is_stale());
        let none: Vec<String> = Vec::new();
        assert_eq!(de.for_programme(None, Some(&show(&["Crime", "Comedy", "Travel"])), &none, None), vec!["Krimi", "Komödie", "Travel"]);
        // A name TMDB did not give in that language: English.
        assert_eq!(de.get(27), Some("Horror"));
        // Another language has its own names.
        let en = Names::load(&conn, "en-US").unwrap();
        assert_eq!(en.get(80), Some("Crime"));
        assert!(en.is_stale());
    }
}
