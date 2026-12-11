//! epg.db: settings, channel overrides, TMDB cache, run history.
//!
//! The Rust binary owns the schema: it creates and migrates tables on
//! startup. The pages only read and write rows.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::config::{ChannelOverride, ChannelsFile, Config};

pub const DB_FILE: &str = "epg.db";

/// Each entry upgrades the schema by one version. Never edit a shipped
/// migration; append a new one.
const MIGRATIONS: &[&str] = &[
    // 1: the schema
    r#"
    CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL DEFAULT '');
    CREATE TABLE channel_overrides (
        channel_id TEXT PRIMARY KEY,
        logo_url   TEXT NOT NULL DEFAULT '',
        group_name TEXT NOT NULL DEFAULT '',
        updated_at INTEGER NOT NULL DEFAULT 0
    );

    -- Guides: each has its own source; its files are named after its slug.
    -- output_slug is the slug of the files it wrote last, so a rename can remove them.
    CREATE TABLE guides (
        id            INTEGER PRIMARY KEY AUTOINCREMENT,
        name          TEXT NOT NULL,
        slug          TEXT NOT NULL UNIQUE,
        source_url    TEXT NOT NULL DEFAULT '',
        days          INTEGER,
        refresh_hours REAL,
        logo_country  TEXT,
        enabled       INTEGER NOT NULL DEFAULT 1,
        created_at    INTEGER NOT NULL DEFAULT 0,
        sort_order    INTEGER NOT NULL DEFAULT 0,
        output_slug   TEXT
    );
    CREATE TABLE runs (
        id            INTEGER PRIMARY KEY AUTOINCREMENT,
        started_at    INTEGER NOT NULL,
        finished_at   INTEGER,
        ok            INTEGER,
        duration_secs REAL,
        channels      INTEGER,
        programmes    INTEGER,
        logos_missing INTEGER,
        posters_added INTEGER,
        ratings_added INTEGER,
        errors_total  INTEGER,
        error         TEXT,
        summary       TEXT,
        guide_id      INTEGER
    );
    CREATE INDEX runs_guide ON runs(guide_id, started_at);

    -- The enriched guides for the TV Guide page, replaced in one transaction per successful build.
    CREATE TABLE guide_channels (
        guide_id   INTEGER NOT NULL,
        pos        INTEGER NOT NULL,
        channel_id TEXT NOT NULL,
        name       TEXT NOT NULL DEFAULT '',
        logo       TEXT,
        group_name TEXT,
        PRIMARY KEY (guide_id, pos),
        UNIQUE (guide_id, channel_id)
    );
    CREATE TABLE guide_programmes (
        id          INTEGER PRIMARY KEY,
        guide_id    INTEGER NOT NULL,
        channel_pos INTEGER NOT NULL,
        start       INTEGER NOT NULL,
        stop        INTEGER NOT NULL,
        title       TEXT NOT NULL DEFAULT '',
        sub_title   TEXT,
        episode     TEXT,
        descr       TEXT,
        icon        TEXT,
        rating      TEXT,
        categories  TEXT NOT NULL DEFAULT '[]',
        group_name  TEXT,
        star        TEXT
    );
    CREATE INDEX guide_channels_group ON guide_channels(guide_id, group_name);
    CREATE INDEX guide_programmes_channel ON guide_programmes(guide_id, channel_pos, start);
    CREATE INDEX guide_programmes_start ON guide_programmes(guide_id, start);
    CREATE INDEX guide_programmes_stop ON guide_programmes(guide_id, stop);
    CREATE TABLE missing_logos (
        guide_id     INTEGER NOT NULL,
        channel_id   TEXT NOT NULL,
        display_name TEXT NOT NULL DEFAULT '',
        PRIMARY KEY (guide_id, channel_id)
    );

    -- Channel logos: the tv-logos file list, and which source gave each channel its logo.
    CREATE TABLE tv_logos (path TEXT PRIMARY KEY);
    CREATE TABLE channel_logo_sources (
        guide_id   INTEGER NOT NULL,
        channel_id TEXT NOT NULL,
        source     TEXT NOT NULL,
        PRIMARY KEY (guide_id, channel_id)
    );

    -- TMDB results, and the titles each guide needs (saved by its build, so the
    -- background lookups never have to read the sources again).
    CREATE TABLE tmdb_cache (
        cache_key      TEXT PRIMARY KEY,
        norm_title     TEXT NOT NULL,
        year           INTEGER,
        is_tv          INTEGER NOT NULL DEFAULT 0,
        found          INTEGER NOT NULL,
        media_type     TEXT NOT NULL DEFAULT '',
        tmdb_id        INTEGER NOT NULL DEFAULT 0,
        name           TEXT NOT NULL DEFAULT '',
        poster_path    TEXT,
        rating         TEXT,
        genres         TEXT NOT NULL DEFAULT '',
        overview       TEXT,
        language       TEXT NOT NULL,
        rating_country TEXT NOT NULL,
        fetched_at     INTEGER NOT NULL,
        expires_at     INTEGER NOT NULL,
        imdb_id        TEXT,
        imdb_checked   INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX tmdb_cache_title ON tmdb_cache(norm_title);
    CREATE TABLE tmdb_wanted (
        guide_id    INTEGER NOT NULL,
        cache_key   TEXT NOT NULL,
        query       TEXT NOT NULL,
        norm        TEXT NOT NULL,
        year        INTEGER,
        is_tv       INTEGER NOT NULL,
        first_start INTEGER NOT NULL,
        PRIMARY KEY (guide_id, cache_key)
    ) WITHOUT ROWID;

    -- IMDb's ratings file; TVmaze and TheSportsDB results.
    CREATE TABLE imdb_ratings (
        tconst TEXT PRIMARY KEY,
        rating REAL NOT NULL,
        votes  INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE tvmaze_cache (
        norm_title TEXT PRIMARY KEY,
        found      INTEGER NOT NULL,
        poster     TEXT,
        summary    TEXT,
        genres     TEXT NOT NULL DEFAULT '',
        fetched_at INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE sportsdb_cache (
        query      TEXT PRIMARY KEY,
        found      INTEGER NOT NULL,
        poster     TEXT,
        fetched_at INTEGER NOT NULL
    ) WITHOUT ROWID;
    "#,
    // 2: titles you identified on TMDB yourself (TV Guide › a programme › Identify on TMDB).
    // They win over the automatic search for every programme with that title.
    r#"
    CREATE TABLE tmdb_manual (
        norm_title   TEXT PRIMARY KEY,
        title        TEXT NOT NULL DEFAULT '',
        media_type   TEXT NOT NULL,
        tmdb_id      INTEGER NOT NULL,
        name         TEXT NOT NULL DEFAULT '',
        poster_path  TEXT,
        rating       TEXT,
        genres       TEXT NOT NULL DEFAULT '',
        overview     TEXT,
        imdb_id      TEXT,
        set_at       INTEGER NOT NULL
    ) WITHOUT ROWID;
    "#,
    // 3: the default rebuild interval is now 12 hours. A saved 6 was the old default
    // (the Settings page always saves it), so it follows the new one.
    r#"
    UPDATE settings SET value = '12' WHERE key = 'refresh_hours' AND value IN ('6', '6.0');
    "#,
    // 4: only http(s) logo and poster links are used; drop others stored by earlier builds.
    r#"
    UPDATE guide_channels SET logo = NULL WHERE logo NOT LIKE 'http://_%' AND logo NOT LIKE 'https://_%';
    UPDATE guide_programmes SET icon = NULL WHERE icon NOT LIKE 'http://_%' AND icon NOT LIKE 'https://_%';
    UPDATE channel_overrides SET logo_url = '' WHERE logo_url NOT LIKE 'http://_%' AND logo_url NOT LIKE 'https://_%';
    "#,
    // 5: matches the guides want a poster for, for the background lookups.
    r#"
    CREATE TABLE sports_wanted (
        guide_id    INTEGER NOT NULL,
        query       TEXT NOT NULL,
        first_start INTEGER NOT NULL,
        PRIMARY KEY (guide_id, query)
    ) WITHOUT ROWID;
    "#,
    // 6: matches made by hand come from any service.
    r#"
    ALTER TABLE tmdb_manual ADD COLUMN service TEXT NOT NULL DEFAULT 'tmdb';
    "#,
    // 7: Live, New, Repeat and the like, for the TV Guide.
    r#"
    ALTER TABLE guide_programmes ADD COLUMN tags TEXT;
    "#,
    // 8: first shown, and the cast and crew, for the TV Guide.
    r#"
    ALTER TABLE guide_programmes ADD COLUMN aired TEXT;
    ALTER TABLE guide_programmes ADD COLUMN credits TEXT;
    "#,
    // 9: tags from the lookups: episode air dates (NEW, REPEAT, PREMIERE) and match
    // kick-off times (LIVE).
    r#"
    CREATE TABLE episode_dates (
        norm       TEXT PRIMARY KEY,
        found      INTEGER NOT NULL,
        dates      TEXT NOT NULL DEFAULT '',
        fetched_at INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE episodes_wanted (
        guide_id    INTEGER NOT NULL,
        norm        TEXT NOT NULL,
        query       TEXT NOT NULL,
        first_start INTEGER NOT NULL,
        PRIMARY KEY (guide_id, norm)
    ) WITHOUT ROWID;
    ALTER TABLE sportsdb_cache ADD COLUMN starts TEXT NOT NULL DEFAULT '';
    "#,
    // 10: matches looked up before 0.15.25 have no kick-off times: look them up again (for LIVE).
    r#"
    UPDATE sportsdb_cache SET fetched_at = 0 WHERE starts = '';
    -- Episode dates are kept with the episode titles now: fetch them again.
    UPDATE episode_dates SET fetched_at = 0;
    "#,
    // 11: groups from TVmaze (its show type and name), and the titles that need one.
    r#"
    ALTER TABLE tvmaze_cache ADD COLUMN kind TEXT NOT NULL DEFAULT '';
    ALTER TABLE tvmaze_cache ADD COLUMN name TEXT NOT NULL DEFAULT '';
    UPDATE tvmaze_cache SET fetched_at = 0 WHERE found = 1;
    ALTER TABLE tmdb_wanted ADD COLUMN needs_group INTEGER NOT NULL DEFAULT 0;
    "#,
    // 12: genres (Thriller, Crime, …) as extra categories: TMDB's names per language, each
    // programme's genres and each guide's list for the TV Guide's genre chips.
    r#"
    CREATE TABLE tmdb_genres (
        language   TEXT NOT NULL,
        id         INTEGER NOT NULL,
        name       TEXT NOT NULL,
        fetched_at INTEGER NOT NULL,
        PRIMARY KEY (language, id)
    ) WITHOUT ROWID;
    ALTER TABLE guide_programmes ADD COLUMN genres TEXT;
    ALTER TABLE guides ADD COLUMN genres TEXT NOT NULL DEFAULT '[]';
    "#,
    // 13: what a TV provider's guide shows: cast and crew, year, runtime, country, language and
    // the wide picture from TMDB; year and runtime from TVmaze; and for the TV Guide page.
    r#"
    ALTER TABLE tmdb_cache ADD COLUMN extra TEXT NOT NULL DEFAULT '';
    ALTER TABLE tmdb_manual ADD COLUMN extra TEXT NOT NULL DEFAULT '';
    ALTER TABLE tvmaze_cache ADD COLUMN year INTEGER;
    ALTER TABLE tvmaze_cache ADD COLUMN runtime INTEGER;
    UPDATE tvmaze_cache SET fetched_at = 0 WHERE found = 1;
    UPDATE episode_dates SET fetched_at = 0;
    ALTER TABLE guide_programmes ADD COLUMN more TEXT;
    "#,
    // 14: when a guide last wanted each looked-up title, for the cache cleanup (the clock starts now).
    r#"
    ALTER TABLE tmdb_cache ADD COLUMN wanted_at INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE tvmaze_cache ADD COLUMN wanted_at INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE episode_dates ADD COLUMN wanted_at INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE sportsdb_cache ADD COLUMN wanted_at INTEGER NOT NULL DEFAULT 0;
    UPDATE tmdb_cache SET wanted_at = CAST(strftime('%s', 'now') AS INTEGER);
    UPDATE tvmaze_cache SET wanted_at = CAST(strftime('%s', 'now') AS INTEGER);
    UPDATE episode_dates SET wanted_at = CAST(strftime('%s', 'now') AS INTEGER);
    UPDATE sportsdb_cache SET wanted_at = CAST(strftime('%s', 'now') AS INTEGER);
    "#,
    // 15: TVmaze's daily schedules (US broadcast and streaming), for NEW / REPEAT without episode numbers.
    r#"
    CREATE TABLE tvmaze_schedule (
        day        TEXT NOT NULL,
        kind       TEXT NOT NULL,
        fetched_at INTEGER NOT NULL,
        shows      TEXT NOT NULL,
        PRIMARY KEY (day, kind)
    ) WITHOUT ROWID;
    "#,
];

/// A transaction that writes: it takes the write lock at the start (BEGIN IMMEDIATE), waiting
/// for other writers up to the busy timeout. A deferred one that reads first (even its own
/// schema, after another process changed it) fails at once with "database is locked" when another
/// connection wrote in between, without waiting.
pub fn write_tx(conn: &Connection) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
}

/// Is this "database is locked" / "database is busy": another writer held it past the busy timeout.
pub fn is_busy(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(
            c.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(f, _))
                if matches!(f.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        )
    })
}

/// Waits between tries when the database stays busy (each try already waits the busy timeout).
pub const BUSY_BACKOFF: [u64; 4] = [5, 15, 30, 60];

/// Run a save, trying again with growing waits while the database is busy (a large guide being
/// written). One line is logged for the first retry, not an error; other errors return at once.
pub async fn retry_busy<T>(what: &str, mut f: impl FnMut() -> Result<T>) -> Result<T> {
    retry_busy_with(what, &BUSY_BACKOFF.map(Duration::from_secs), &mut f).await
}

async fn retry_busy_with<T>(what: &str, waits: &[Duration], f: &mut impl FnMut() -> Result<T>) -> Result<T> {
    for (i, wait) in waits.iter().enumerate() {
        match f() {
            Err(e) if is_busy(&e) => {
                if i == 0 {
                    println!("{what}: the database is busy (a guide is being saved); trying again shortly");
                }
                tokio::time::sleep(*wait).await;
            }
            r => {
                if i > 0 && r.is_ok() {
                    println!("{what}: saved");
                }
                return r;
            }
        }
    }
    f()
}

/// For saves that happen every so often during a run: what could not be saved stays and goes in
/// with the next save. Logs one line the first time, and one when it worked again.
#[derive(Default)]
pub struct BusyNote {
    waiting: bool,
}

impl BusyNote {
    /// Look at a save's result: true when it should count as an error (not a busy database).
    pub fn check(&mut self, what: &str, r: &Result<()>) -> bool {
        match r {
            Ok(()) => {
                if std::mem::take(&mut self.waiting) {
                    println!("{what}: saved; nothing was lost");
                }
                false
            }
            Err(e) if is_busy(e) => {
                if !self.waiting {
                    println!("{what}: the database is busy (a guide is being saved); kept, saved with the next ones");
                }
                self.waiting = true;
                false
            }
            Err(_) => true,
        }
    }
}

pub fn open(data_dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
    let path = data_dir.join(DB_FILE);
    let conn = Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
    prepare(&conn).with_context(|| format!("preparing {}", path.display()))?;
    Ok(conn)
}

#[cfg(test)]
pub fn open_memory() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    prepare(&conn).unwrap();
    conn
}

fn prepare(conn: &Connection) -> Result<()> {
    // Builds of large guides write their programmes in one go: wait for them.
    conn.busy_timeout(Duration::from_secs(60))?;
    let _mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    // After a checkpoint the WAL file is cut back to this size, so a big guide's writes do not keep the disk.
    conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA journal_size_limit=67108864;")?;
    migrate(conn)
}

pub fn schema_version(conn: &Connection) -> Result<i64> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);")?;
    Ok(conn.query_row("SELECT COALESCE(MAX(version), 0) FROM schema_version", [], |r| r.get(0))?)
}

fn migrate(conn: &Connection) -> Result<()> {
    let current = schema_version(conn)?;
    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let version = i as i64 + 1;
        if version <= current {
            continue;
        }
        let tx = write_tx(conn)?;
        tx.execute_batch(sql).with_context(|| format!("schema migration {version}"))?;
        tx.execute("INSERT INTO schema_version (version) VALUES (?1)", params![version])?;
        tx.commit()?;
        println!("epg.db: migrated to schema version {version}");
    }
    Ok(())
}

// ---------------------------------------------------------------- settings

pub fn settings(conn: &Connection) -> Result<HashMap<String, String>> {
    let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = HashMap::new();
    for row in rows {
        let (k, v) = row?;
        out.insert(k, v);
    }
    Ok(out)
}

#[cfg(test)]
pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// Settings from the database. `output_dir`, when given (from --output-dir
/// or EPG_OUTPUT_DIR), wins over the stored output_dir.
pub fn load_config(conn: &Connection, data_dir: &Path, output_dir: Option<&Path>) -> Result<Config> {
    let mut s = settings(conn)?;
    if let Some(o) = output_dir {
        s.insert("output_dir".into(), o.to_string_lossy().into_owned());
    }
    Config::from_settings(&s, data_dir)
}

pub fn expected_schema_version() -> i64 {
    MIGRATIONS.len() as i64
}

// ---------------------------------------------------------------- overrides

pub fn channel_overrides(conn: &Connection) -> Result<ChannelsFile> {
    let mut stmt = conn.prepare("SELECT channel_id, logo_url, group_name FROM channel_overrides")?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    })?;
    let mut out = ChannelsFile::default();
    for row in rows {
        let (id, logo, group) = row?;
        let nz = |s: String| (!s.trim().is_empty()).then(|| s.trim().to_string());
        out.channels.insert(id, ChannelOverride { logo: nz(logo), group: nz(group) });
    }
    Ok(out)
}

pub fn set_missing_logos(conn: &Connection, guide_id: i64, missing: &[(String, String)]) -> Result<()> {
    let tx = write_tx(conn)?;
    tx.execute("DELETE FROM missing_logos WHERE guide_id = ?1", params![guide_id])?;
    {
        let mut stmt =
            tx.prepare("INSERT OR REPLACE INTO missing_logos (guide_id, channel_id, display_name) VALUES (?1, ?2, ?3)")?;
        for (id, name) in missing {
            stmt.execute(params![guide_id, id, name])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Which source gave each channel its logo (feed, override, tv-logos, iptv-org).
pub fn set_logo_sources(conn: &Connection, guide_id: i64, rows: &[(String, &str)]) -> Result<()> {
    let tx = write_tx(conn)?;
    tx.execute("DELETE FROM channel_logo_sources WHERE guide_id = ?1", params![guide_id])?;
    {
        let mut stmt = tx.prepare(
            "INSERT OR REPLACE INTO channel_logo_sources (guide_id, channel_id, source) VALUES (?1, ?2, ?3)",
        )?;
        for (id, src) in rows {
            stmt.execute(params![guide_id, id, *src])?;
        }
    }
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------- tv-logos list

const META_UPSERT: &str = "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value";

pub fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| r.get(0)).optional()?)
}

pub fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(META_UPSERT, params![key, value])?;
    Ok(())
}

/// The cached tv-logos file list: (paths, fetched_at unix time, partial list?).
pub fn tv_logo_list(conn: &Connection) -> Result<(Vec<String>, i64, bool)> {
    let mut stmt = conn.prepare("SELECT path FROM tv_logos ORDER BY path")?;
    let paths = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
    let fetched = meta_get(conn, "tv_logos_fetched_at")?.and_then(|v| v.parse().ok()).unwrap_or(0);
    let partial = meta_get(conn, "tv_logos_partial")?.as_deref() == Some("1");
    Ok((paths, fetched, partial))
}

pub fn set_tv_logo_list(conn: &Connection, paths: &[String], fetched_at: i64, partial: bool) -> Result<()> {
    let tx = write_tx(conn)?;
    tx.execute("DELETE FROM tv_logos", [])?;
    {
        let mut stmt = tx.prepare("INSERT OR IGNORE INTO tv_logos (path) VALUES (?1)")?;
        for p in paths {
            stmt.execute(params![p])?;
        }
    }
    tx.execute(META_UPSERT, params!["tv_logos_fetched_at", fetched_at.to_string()])?;
    tx.execute(META_UPSERT, params!["tv_logos_partial", if partial { "1" } else { "0" }])?;
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------- guide

#[derive(Clone)]
pub struct GuideChannel<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub logo: Option<&'a str>,
    pub group: Option<String>,
}

#[derive(Default)]
pub struct GuideProgramme<'a> {
    /// Index into the channel list.
    pub channel: usize,
    pub start: i64,
    /// 0 when the source does not say: until the channel's next programme.
    pub stop: i64,
    pub title: &'a str,
    pub sub_title: Option<&'a str>,
    pub episode: Option<&'a str>,
    pub desc: Option<&'a str>,
    pub icon: Option<&'a str>,
    pub rating: Option<&'a str>,
    pub categories: &'a [String],
    /// A category the build adds on top of `categories`.
    pub extra_category: Option<&'a str>,
    /// Genres the build adds on top of `categories` (and the main group).
    pub extra_genres: &'a [String],
    pub group: Option<&'a str>,
    /// Star rating shown in the TV Guide, e.g. "IMDb 7.8/10".
    pub star: Option<&'a str>,
    /// "Live,New", see `xmltv::tag_list`.
    pub tags: Option<&'a str>,
    /// When it was first shown (<previously-shown start>, or <date>), as in the guide.
    pub aired: Option<&'a str>,
    /// The cast and crew as JSON: [[kind, name, role], …].
    pub credits: Option<&'a str>,
    /// Year, length, country, language and wide picture, as JSON: {"year": "2008", …}.
    pub more: Option<&'a str>,
}

pub const SPOOL_PREFIX: &str = "spool-";
/// Rows written to the spool file at a time.
const SPOOL_BATCH: usize = 5_000;

/// The programmes of a guide being built, in a temporary file of their own: a
/// guide has millions of them. `replace_guide` moves them into the guide tables.
pub struct Spool {
    conn: Connection,
    path: std::path::PathBuf,
    pending: usize,
}

impl Drop for Spool {
    fn drop(&mut self) {
        // Windows removes a file only once it is closed.
        if let Ok(mem) = Connection::open_in_memory() {
            drop(std::mem::replace(&mut self.conn, mem));
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Spool {
    pub fn create(data_dir: &Path) -> Result<Spool> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = data_dir.join("cache");
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("{SPOOL_PREFIX}{}-{n}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let conn = Connection::open(&path).with_context(|| format!("creating {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF;
             CREATE TABLE p (id INTEGER PRIMARY KEY, channel INTEGER NOT NULL, start INTEGER NOT NULL, stop INTEGER NOT NULL, title TEXT NOT NULL,
                 sub_title TEXT, episode TEXT, descr TEXT, icon TEXT, rating TEXT, categories TEXT NOT NULL, group_name TEXT, star TEXT, tags TEXT, aired TEXT, credits TEXT,
                 genres TEXT, more TEXT);
             BEGIN;",
        )?;
        Ok(Spool { conn, path, pending: 0 })
    }

    pub fn add(&mut self, p: &GuideProgramme) -> Result<()> {
        let mut cats: Vec<&str> = p.categories.iter().map(String::as_str).collect();
        for extra in p.extra_category.into_iter().chain(p.extra_genres.iter().map(String::as_str)) {
            if !cats.iter().any(|c| c.eq_ignore_ascii_case(extra)) {
                cats.push(extra);
            }
        }
        // The genres, for the TV Guide's genre chips: every category but the main groups.
        let genres: Vec<&str> = cats
            .iter()
            .map(|c| c.trim())
            .filter(|c| !c.is_empty() && !c.contains(',') && !crate::groups::GROUPS.iter().any(|g| g.eq_ignore_ascii_case(c)))
            .collect();
        let genres = (!genres.is_empty()).then(|| genres.join(","));
        let cats = serde_json::to_string(&cats)?;
        self.conn
            .prepare_cached(
                "INSERT INTO p (channel, start, stop, title, sub_title, episode, descr, icon, rating, categories, group_name, star, tags, aired, credits, genres, more)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            )?
            .execute(params![
                p.channel as i64,
                p.start,
                p.stop,
                p.title,
                p.sub_title,
                p.episode,
                p.desc,
                p.icon,
                p.rating,
                cats,
                p.group,
                p.star,
                p.tags,
                p.aired,
                p.credits,
                genres,
                p.more
            ])?;
        self.pending += 1;
        if self.pending >= SPOOL_BATCH {
            self.conn.execute_batch("COMMIT; BEGIN;")?;
            self.pending = 0;
        }
        Ok(())
    }

    /// All programmes are in: fill in missing stop times (the start of the channel's
    /// next programme, else `default_secs` later) and forget those that ended before `cut`.
    pub fn finish(&mut self, default_secs: i64, cut: i64) -> Result<()> {
        self.conn.execute_batch("CREATE INDEX p_order ON p(channel, start, id);")?;
        self.conn.execute(
            "UPDATE p SET stop = COALESCE(
                 (SELECT CASE WHEN n.start > p.start THEN n.start END FROM p n
                  WHERE n.channel = p.channel AND (n.start, n.id) > (p.start, p.id) ORDER BY n.start, n.id LIMIT 1),
                 p.start + ?1)
             WHERE p.stop = 0",
            [default_secs],
        )?;
        self.conn.execute("DELETE FROM p WHERE stop <= ?1", [cut])?;
        self.conn.execute_batch("COMMIT;")?;
        Ok(())
    }

    /// The group most of each channel's programmes have.
    pub fn channel_groups(&self) -> Result<HashMap<usize, String>> {
        let mut st = self.conn.prepare(
            "SELECT channel, group_name, COUNT(*) AS n FROM p WHERE group_name IS NOT NULL GROUP BY channel, group_name ORDER BY channel, n DESC, group_name",
        )?;
        let mut out = HashMap::new();
        for row in st.query_map([], |r| Ok((r.get::<_, i64>(0)? as usize, r.get::<_, String>(1)?)))? {
            let (c, g) = row?;
            out.entry(c).or_insert(g);
        }
        Ok(out)
    }
}

/// The most common genres, as JSON for the TV Guide: [["Thriller", 1234], …]. Genres on only a
/// few programmes, and those past the first GENRE_CHIPS, are left out.
pub const GENRE_CHIPS: usize = 40;
fn genre_list(count: HashMap<String, i64>) -> String {
    let mut v: Vec<(String, i64)> = count.into_iter().filter(|(_, n)| *n >= 3).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(GENRE_CHIPS);
    serde_json::to_string(&v).unwrap_or_else(|_| "[]".into())
}

/// Programmes written per transaction when a guide is saved: other writers (the background
/// lookups, another guide) get the database in between.
pub const GUIDE_BATCH: i64 = 20_000;

/// Replace a guide's tables with what is in the spool. Returns how many programmes there are.
///
/// When the guide has the same channels as before (the usual case), it is written in short
/// transactions of about GUIDE_BATCH programmes, a few channels at a time: each channel shows
/// either its old or its new programmes, never none, and other writers wait seconds, not minutes.
/// When the channels changed, everything goes in one transaction, so no channel shows another's
/// programmes. On an error part way, the channels done so far are new and the rest old; the
/// next build puts it right.
pub fn replace_guide(conn: &Connection, guide_id: i64, channels: &[GuideChannel], spool: &Spool) -> Result<usize> {
    conn.execute("ATTACH DATABASE ?1 AS spool", [spool.path.to_string_lossy()])?;
    let r = (|| -> Result<usize> {
        let old: Vec<String> = conn
            .prepare("SELECT channel_id FROM guide_channels WHERE guide_id = ?1 ORDER BY pos")?
            .query_map(params![guide_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        // A new guide has nothing to show yet, so it can be written in parts too.
        let same = old.is_empty() || (old.len() == channels.len() && old.iter().zip(channels).all(|(o, c)| o == c.id));
        let per_channel: HashMap<i64, i64> = conn
            .prepare("SELECT channel, COUNT(*) FROM spool.p GROUP BY channel")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        // One range when the channels changed.
        let ranges = if same { batch_ranges(&per_channel, channels.len(), GUIDE_BATCH) } else { vec![(0, i64::MAX)] };
        let mut total = 0usize;
        for (i, (from, to)) in ranges.iter().enumerate() {
            let tx = write_tx(conn)?;
            if i == 0 {
                write_channels(&tx, guide_id, channels)?;
                if !same {
                    tx.execute("DELETE FROM guide_programmes WHERE guide_id = ?1", params![guide_id])?;
                }
            }
            if same {
                tx.execute(
                    "DELETE FROM guide_programmes WHERE guide_id = ?1 AND channel_pos BETWEEN ?2 AND ?3",
                    params![guide_id, from, to],
                )?;
            }
            total += tx.execute(
                "INSERT INTO guide_programmes (guide_id, channel_pos, start, stop, title, sub_title, episode, descr, icon, rating, categories, group_name, star, tags, aired, credits, genres, more)
                 SELECT ?1, channel, start, stop, title, sub_title, episode, descr, icon, rating, categories, group_name, star, tags, aired, credits, genres, more
                 FROM spool.p WHERE channel BETWEEN ?2 AND ?3 ORDER BY channel, start, id",
                params![guide_id, from, to],
            )?;
            tx.commit()?;
        }
        // The genres for the TV Guide's drop-down: the most common first.
        let mut count: HashMap<String, i64> = HashMap::new();
        {
            let mut st = conn.prepare("SELECT genres FROM spool.p WHERE genres IS NOT NULL")?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let g: String = r.get(0)?;
                for x in g.split(',') {
                    *count.entry(x.to_string()).or_default() += 1;
                }
            }
        }
        conn.execute("UPDATE guides SET genres = ?1 WHERE id = ?2", params![genre_list(count), guide_id])?;
        Ok(total)
    })();
    let _ = conn.execute_batch("DETACH DATABASE spool;");
    let n = r?;
    // Give the space the writes took in the WAL back, without waiting on anyone: a TRUNCATE
    // checkpoint would hold off every writer until all readers were done.
    let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
    Ok(n)
}

/// Channel ranges [from, to], every channel in one, of about `batch` programmes each.
fn batch_ranges(per_channel: &HashMap<i64, i64>, channels: usize, batch: i64) -> Vec<(i64, i64)> {
    let mut ranges = Vec::new();
    let (mut from, mut n) = (0i64, 0i64);
    for pos in 0..channels as i64 {
        n += per_channel.get(&pos).copied().unwrap_or(0);
        if n >= batch || pos == channels as i64 - 1 {
            ranges.push((from, pos));
            from = pos + 1;
            n = 0;
        }
    }
    if ranges.is_empty() {
        ranges.push((0, i64::MAX));
    }
    ranges
}

fn write_channels(tx: &rusqlite::Transaction<'_>, guide_id: i64, channels: &[GuideChannel]) -> Result<()> {
    tx.execute("DELETE FROM guide_channels WHERE guide_id = ?1", params![guide_id])?;
    let mut st = tx.prepare(
        "INSERT INTO guide_channels (guide_id, pos, channel_id, name, logo, group_name) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for (i, c) in channels.iter().enumerate() {
        st.execute(params![guide_id, i as i64, c.id, c.name, c.logo, c.group])?;
    }
    Ok(())
}

// ---------------------------------------------------------------- guides

/// One guide: its own XMLTV source and output (guides/<slug>.xml).
#[derive(Debug, Clone, PartialEq)]
pub struct Guide {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub source_url: String,
    pub days: Option<u32>,
    pub refresh_hours: Option<f64>,
    pub logo_country: Option<String>,
    pub enabled: bool,
    /// The slug of the files this guide wrote last, so a rename can remove them.
    pub output_slug: Option<String>,
}

pub fn guides(conn: &Connection) -> Result<Vec<Guide>> {
    let mut st = conn.prepare(
        "SELECT id, name, slug, source_url, days, refresh_hours, logo_country, enabled, output_slug
         FROM guides ORDER BY sort_order, id",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Guide {
            id: r.get(0)?,
            name: r.get(1)?,
            slug: r.get(2)?,
            source_url: r.get(3)?,
            days: r.get::<_, Option<i64>>(4)?.and_then(|d| u32::try_from(d).ok()),
            refresh_hours: r.get(5)?,
            logo_country: r.get(6)?,
            enabled: r.get::<_, i64>(7)? != 0,
            output_slug: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<Guide>>>()?)
}

/// "US Locals!" -> "us-locals": the guide's file name.
pub fn slugify(name: &str) -> String {
    let mut s = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    let s: String = s.trim_matches('-').chars().take(40).collect();
    if s.is_empty() {
        "guide".to_string()
    } else {
        s
    }
}

/// Give every guide the slug its name asks for (unique: "news", "news-2", ...).
/// Guides whose slug already fits keep it; the pages normally do this on rename.
pub fn sync_slugs(conn: &Connection) -> Result<()> {
    let all = guides(conn)?;
    let mut taken: std::collections::HashSet<String> =
        all.iter().filter(|g| g.slug == slugify(&g.name)).map(|g| g.slug.clone()).collect();
    for g in all.iter().filter(|g| g.slug != slugify(&g.name)) {
        let base = slugify(&g.name);
        let mut slug = base.clone();
        let mut i = 2;
        while taken.contains(&slug) {
            slug = format!("{base}-{i}");
            i += 1;
        }
        // A slug that only differs by its -N suffix from what is free stays as it is.
        if slug != g.slug {
            conn.execute("UPDATE guides SET slug = ?1 WHERE id = ?2", params![slug, g.id])?;
            println!("Guide \"{}\" is now written as guides/{slug}.xml", g.name);
        }
        taken.insert(slug);
    }
    Ok(())
}

/// Remember which files a guide wrote, after a successful build.
pub fn set_output_slug(conn: &Connection, guide_id: i64, slug: &str) -> Result<()> {
    conn.execute("UPDATE guides SET output_slug = ?1 WHERE id = ?2", params![slug, guide_id])?;
    Ok(())
}

/// True when another guide now writes files with this slug.
pub fn slug_in_use(conn: &Connection, slug: &str, except_id: i64) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM guides WHERE (slug = ?1 OR output_slug = ?1) AND id <> ?2",
        params![slug, except_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

// ---------------------------------------------------------------- titles wanted from TMDB

/// Save the titles this guide needs from TMDB (replacing its previous list).
pub fn set_wanted(
    conn: &Connection,
    guide_id: i64,
    wanted: &HashMap<String, crate::tmdb::LookupKey>,
    first_start: &HashMap<String, i64>,
) -> Result<()> {
    let tx = write_tx(conn)?;
    tx.execute("DELETE FROM tmdb_wanted WHERE guide_id = ?1", params![guide_id])?;
    {
        let mut st = tx.prepare(
            "INSERT OR REPLACE INTO tmdb_wanted (guide_id, cache_key, query, norm, year, is_tv, first_start, needs_group)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for k in wanted.values() {
            let s = first_start.get(&k.key).copied().unwrap_or(i64::MAX);
            st.execute(params![guide_id, k.key, k.query, k.norm, k.year, k.is_tv, s, k.group])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// The titles the given guides need: key -> lookup, and key -> earliest start.
pub fn wanted_for(
    conn: &Connection,
    guide_ids: &[i64],
) -> Result<(HashMap<String, crate::tmdb::LookupKey>, HashMap<String, i64>)> {
    let mut wanted = HashMap::new();
    let mut first = HashMap::new();
    let mut st = conn.prepare("SELECT cache_key, query, norm, year, is_tv, first_start, needs_group FROM tmdb_wanted WHERE guide_id = ?1")?;
    for id in guide_ids {
        let rows = st.query_map(params![id], |r| {
            Ok((
                crate::tmdb::LookupKey {
                    key: r.get(0)?,
                    query: r.get(1)?,
                    norm: r.get(2)?,
                    year: r.get(3)?,
                    is_tv: r.get::<_, i64>(4)? != 0,
                    group: r.get::<_, i64>(6)? != 0,
                },
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (k, s) = row?;
            first.entry(k.key.clone()).and_modify(|e: &mut i64| *e = (*e).min(s)).or_insert(s);
            // One guide's programme may need a group where another's has one.
            wanted.entry(k.key.clone()).and_modify(|e: &mut crate::tmdb::LookupKey| e.group |= k.group).or_insert(k);
        }
    }
    Ok((wanted, first))
}

/// Put logos and posters set by hand since `since` back into this guide's tables
/// (a build that was already running did not know them yet). Returns how many rows changed.
pub fn reapply_by_hand(conn: &Connection, guide_id: i64, since: i64) -> Result<usize> {
    let mut n = conn.execute(
        "UPDATE guide_channels SET logo = (SELECT o.logo_url FROM channel_overrides o WHERE o.channel_id = guide_channels.channel_id)
         WHERE guide_id = ?1 AND channel_id IN
             (SELECT channel_id FROM channel_overrides o WHERE o.updated_at >= ?2 AND o.logo_url LIKE '%/logos/custom/%' AND guide_channels.logo IS NOT o.logo_url)",
        params![guide_id, since],
    )?;
    let mut st = conn.prepare("SELECT title FROM tmdb_manual WHERE set_at >= ?1 AND poster_path IS NOT NULL")?;
    let titles = st.query_map([since], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for t in titles {
        if let Some(poster) = crate::tmdb::manual_for_title(conn, &t).and_then(|i| i.poster_url()) {
            n += conn.execute(
                "UPDATE guide_programmes SET icon = ?3 WHERE guide_id = ?1 AND title = ?2 COLLATE NOCASE AND icon IS NOT ?3",
                params![guide_id, t, poster],
            )?;
        }
    }
    Ok(n)
}

/// Save the matches this guide wants a poster for (replacing its previous list).
pub fn set_sports_wanted(conn: &Connection, guide_id: i64, wanted: &HashMap<String, i64>) -> Result<()> {
    let tx = write_tx(conn)?;
    tx.execute("DELETE FROM sports_wanted WHERE guide_id = ?1", params![guide_id])?;
    {
        let mut st = tx.prepare("INSERT INTO sports_wanted (guide_id, query, first_start) VALUES (?1, ?2, ?3)")?;
        for (q, s) in wanted {
            st.execute(params![guide_id, q, s])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// The matches the enabled guides want, soonest first.
pub fn sports_wanted(conn: &Connection) -> Result<Vec<String>> {
    let mut st = conn.prepare(
        "SELECT w.query FROM sports_wanted w JOIN guides g ON g.id = w.guide_id AND g.enabled = 1
         GROUP BY w.query ORDER BY MIN(w.first_start), w.query",
    )?;
    let v = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(v)
}

// ---------------------------------------------------------------- runs

/// No build runs: runs without an end were cut short.
pub fn close_open_runs(conn: &Connection, now: i64) -> Result<()> {
    conn.execute("UPDATE runs SET finished_at = ?1, ok = 0, error = 'interrupted' WHERE finished_at IS NULL", params![now])?;
    Ok(())
}

/// How many of the guide's last two runs, the last one first, were cut short in a row: 0, 1 or 2.
pub fn runs_cut_short(conn: &Connection, guide_id: i64) -> usize {
    let mut n = 0;
    if let Ok(mut st) = conn.prepare("SELECT finished_at IS NULL OR COALESCE(error, '') = 'interrupted' FROM runs WHERE guide_id = ?1 ORDER BY id DESC LIMIT 2") {
        if let Ok(rows) = st.query_map([guide_id], |r| r.get::<_, bool>(0)) {
            n = rows.flatten().take_while(|cut| *cut).count();
        }
    }
    n
}

/// The guides being built (call only while a build runs: an interrupted run looks the same).
pub fn building_guides(conn: &Connection) -> Vec<i64> {
    let Ok(mut st) = conn.prepare("SELECT DISTINCT guide_id FROM runs WHERE finished_at IS NULL AND guide_id IS NOT NULL ORDER BY guide_id") else {
        return Vec::new();
    };
    st.query_map([], |r| r.get(0)).map(|r| r.flatten().collect()).unwrap_or_default()
}

pub fn start_run(conn: &Connection, guide_id: i64, now: i64) -> Result<i64> {
    conn.execute("INSERT INTO runs (started_at, guide_id) VALUES (?1, ?2)", params![now, guide_id])?;
    Ok(conn.last_insert_rowid())
}

pub struct RunResult<'a> {
    pub ok: bool,
    pub duration_secs: f64,
    pub channels: usize,
    pub programmes: usize,
    pub logos_missing: usize,
    pub posters_added: usize,
    pub ratings_added: usize,
    pub errors_total: usize,
    pub error: Option<&'a str>,
    pub summary_json: &'a str,
}

pub fn finish_run(conn: &Connection, id: i64, now: i64, r: &RunResult) -> Result<()> {
    conn.execute(
        "UPDATE runs SET finished_at = ?2, ok = ?3, duration_secs = ?4, channels = ?5, programmes = ?6,
             logos_missing = ?7, posters_added = ?8, ratings_added = ?9, errors_total = ?10,
             error = ?11, summary = ?12
         WHERE id = ?1",
        params![
            id,
            now,
            r.ok,
            r.duration_secs,
            r.channels as i64,
            r.programmes as i64,
            r.logos_missing as i64,
            r.posters_added as i64,
            r.ratings_added as i64,
            r.errors_total as i64,
            r.error,
            r.summary_json
        ],
    )?;
    // Keep the history short.
    conn.execute("DELETE FROM runs WHERE id <= (SELECT MAX(id) FROM runs) - 200", [])?;
    Ok(())
}

/// Was the guide's last build cut short by a shutdown (container stopped, power lost)?
pub fn last_run_interrupted(conn: &Connection, guide_id: i64) -> bool {
    conn.query_row(
        "SELECT finished_at IS NULL OR error = 'interrupted' FROM runs WHERE guide_id = ?1 ORDER BY id DESC LIMIT 1",
        params![guide_id],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

pub fn last_run_started(conn: &Connection, guide_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT MAX(started_at) FROM runs WHERE guide_id = ?1", params![guide_id], |r| r.get::<_, Option<i64>>(0))
        .optional()?
        .flatten())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_idempotent() {
        let conn = open_memory();
        assert_eq!(schema_version(&conn).unwrap(), MIGRATIONS.len() as i64);
        migrate(&conn).unwrap();
        assert_eq!(schema_version(&conn).unwrap(), MIGRATIONS.len() as i64);
    }

    #[test]
    fn settings_round_trip_into_config() {
        let conn = open_memory();
        set_setting(&conn, "language", "fr-FR").unwrap();
        set_setting(&conn, "refresh_hours", "3").unwrap();
        set_setting(&conn, "refresh_hours", "4").unwrap();
        let cfg = load_config(&conn, Path::new("/data"), None).unwrap();
        assert_eq!(cfg.refresh_hours, 4.0);
        assert_eq!(cfg.language, "fr-FR");
        let cfg = load_config(&conn, Path::new("/data"), Some(Path::new("/elsewhere"))).unwrap();
        assert_eq!(cfg.output_dir, Path::new("/elsewhere"));
    }

    #[test]
    fn overrides_and_runs() {
        let conn = open_memory();
        conn.execute(
            "INSERT INTO channel_overrides (channel_id, logo_url, group_name) VALUES ('A.uk', 'http://l/a.png', ''), ('B.uk', '', 'News')",
            [],
        )
        .unwrap();
        let o = channel_overrides(&conn).unwrap();
        assert_eq!(o.channels["A.uk"].logo.as_deref(), Some("http://l/a.png"));
        assert_eq!(o.channels["A.uk"].group, None);
        assert_eq!(o.channels["B.uk"].group.as_deref(), Some("News"));

        let id = start_run(&conn, 1, 100).unwrap();
        close_open_runs(&conn, 200).unwrap();
        let id2 = start_run(&conn, 1, 200).unwrap();
        let err: Option<String> = conn.query_row("SELECT error FROM runs WHERE id = ?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(err.as_deref(), Some("interrupted"));
        finish_run(
            &conn,
            id2,
            260,
            &RunResult {
                ok: true,
                duration_secs: 60.0,
                channels: 3,
                programmes: 10,
                logos_missing: 1,
                posters_added: 2,
                ratings_added: 2,
                errors_total: 0,
                error: None,
                summary_json: "{}",
            },
        )
        .unwrap();
        assert_eq!(last_run_started(&conn, 1).unwrap(), Some(200));
        assert_eq!(last_run_started(&conn, 2).unwrap(), None);
        assert!(!last_run_interrupted(&conn, 1), "finished normally");
        start_run(&conn, 1, 300).unwrap();
        assert!(last_run_interrupted(&conn, 1), "never finished: the system went down");
        start_run(&conn, 2, 400).unwrap();
        assert!(last_run_interrupted(&conn, 1), "marked interrupted");
        assert!(!last_run_interrupted(&conn, 3), "no runs at all");

        set_missing_logos(&conn, 1, &[("C.ca".into(), "C".into())]).unwrap();
        set_missing_logos(&conn, 1, &[("D.ca".into(), "D".into())]).unwrap();
        set_missing_logos(&conn, 2, &[("E.ca".into(), "E".into())]).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM missing_logos WHERE guide_id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM missing_logos", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn guide_is_replaced_whole() {
        let conn = open_memory();
        let cats = vec!["Film".to_string()];
        let genres = vec!["Thriller".to_string(), "film".to_string()];
        let chans = [GuideChannel { id: "A.uk", name: "A", logo: None, group: Some("Movie".into()) }];
        let prog = |t: &'static str| GuideProgramme {
            channel: 0,
            start: 100,
            stop: 200,
            title: t,
            sub_title: None,
            episode: None,
            desc: None,
            icon: None,
            rating: None,
            categories: &cats,
            extra_category: Some("Movie"),
            extra_genres: &genres,
            group: Some("Movie"),
            star: None,
            tags: Some("Live"),
            aired: None,
            credits: None,
            more: Some(r#"{"year":"2008"}"#),
        };
        conn.execute("INSERT INTO guides (id, name, slug, source_url) VALUES (1, 'G', 'g', 'x')", []).unwrap();
        let dir = std::env::temp_dir().join(format!("epgarr-spool-{}", std::process::id()));
        let fill = |list: &[&'static str]| {
            let mut sp = Spool::create(&dir).unwrap();
            for t in list {
                sp.add(&prog(t)).unwrap();
            }
            sp.finish(1800, 0).unwrap();
            sp
        };
        assert_eq!(replace_guide(&conn, 1, &chans, &fill(&["One", "Two"])).unwrap(), 2);
        replace_guide(&conn, 2, &chans, &fill(&["Other"])).unwrap();
        replace_guide(&conn, 1, &chans, &fill(&["Three"])).unwrap();
        assert_eq!(std::fs::read_dir(dir.join("cache")).unwrap().count(), 0, "spool files are removed");
        std::fs::remove_dir_all(&dir).unwrap();
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM guide_programmes", [], |r| r.get(0)).unwrap();
        assert_eq!(total, 2, "each guide keeps its own programmes");
        let (n, c): (i64, String) = conn
            .query_row("SELECT COUNT(*), MAX(categories) FROM guide_programmes WHERE guide_id = 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((n, c.as_str()), (1, r#"["Film","Movie","Thriller"]"#));
        // The genres are every category but the main group; the guide counts them for its chips.
        let more: String = conn.query_row("SELECT more FROM guide_programmes WHERE guide_id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(more, r#"{"year":"2008"}"#);
        let g: String = conn.query_row("SELECT genres FROM guide_programmes WHERE guide_id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(g, "Film,Thriller");
        let list: String = conn.query_row("SELECT genres FROM guides WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(list, "[]", "a genre on fewer than 3 programmes gets no chip");
        let many = HashMap::from([("Thriller".to_string(), 9), ("Crime".to_string(), 12), ("Odd".to_string(), 1)]);
        assert_eq!(genre_list(many), r#"[["Crime",12],["Thriller",9]]"#);
    }

    #[test]
    fn changes_made_during_a_build_are_put_back() {
        let conn = open_memory();
        conn.execute_batch(
            "INSERT INTO guide_channels (guide_id, pos, channel_id, logo) VALUES (1, 0, 'A', 'http://f/a.png'), (1, 1, 'B', 'http://f/b.png'), (2, 0, 'A', 'http://f/a.png');
             INSERT INTO guide_programmes (guide_id, channel_pos, start, stop, title, icon) VALUES (1, 0, 1, 2, 'My Show', 'http://f/p.jpg'), (1, 0, 2, 3, 'Other', 'http://f/o.jpg');
             INSERT INTO channel_overrides (channel_id, logo_url, group_name, updated_at) VALUES ('A', 'http://me/logos/custom/a.png?v=1', '', 100), ('B', 'http://me/logos/custom/b.png', '', 10);",
        )
        .unwrap();
        let info = crate::tmdb::TmdbInfo { found: true, media_type: "tv".into(), id: 7, poster_path: Some("/mine.jpg".into()), ..Default::default() };
        crate::tmdb::save_manual(&conn, "my show", &info).unwrap();
        conn.execute("UPDATE tmdb_manual SET set_at = 100", []).unwrap();
        assert_eq!(reapply_by_hand(&conn, 1, 101).unwrap(), 0, "older than the build");
        assert_eq!(reapply_by_hand(&conn, 1, 100).unwrap(), 2);
        assert_eq!(reapply_by_hand(&conn, 1, 100).unwrap(), 0, "nothing left to change");
        let one = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(one("SELECT logo FROM guide_channels WHERE guide_id = 1 AND channel_id = 'A'"), "http://me/logos/custom/a.png?v=1");
        assert_eq!(one("SELECT logo FROM guide_channels WHERE guide_id = 1 AND channel_id = 'B'"), "http://f/b.png");
        assert_eq!(one("SELECT logo FROM guide_channels WHERE guide_id = 2"), "http://f/a.png");
        assert!(one("SELECT icon FROM guide_programmes WHERE title = 'My Show'").ends_with("/mine.jpg"));
        assert_eq!(one("SELECT icon FROM guide_programmes WHERE title = 'Other'"), "http://f/o.jpg");
    }

    #[test]
    fn the_spool_fills_in_stop_times_and_groups() {
        let dir = std::env::temp_dir().join(format!("epgarr-spool2-{}", std::process::id()));
        let mut sp = Spool::create(&dir).unwrap();
        let add = |sp: &mut Spool, channel: usize, start: i64, stop: i64, group: Option<&str>| {
            sp.add(&GuideProgramme { channel, start, stop, title: "T", sub_title: None, episode: None, desc: None, icon: None, rating: None,
                categories: &[], extra_category: None, extra_genres: &[], group, star: None, tags: None, aired: None, credits: None, more: None }).unwrap()
        };
        // Out of order; no stop: the next start, or half an hour (the last one, or the next starts at the same time).
        add(&mut sp, 0, 5000, 0, Some("News"));
        add(&mut sp, 0, 1000, 0, Some("Movie"));
        add(&mut sp, 0, 3000, 0, None);
        add(&mut sp, 0, 3000, 0, Some("Movie"));
        add(&mut sp, 1, 1000, 1500, Some("B"));
        add(&mut sp, 1, 4000, 4500, Some("A"));
        add(&mut sp, 1, 5000, 5500, Some("B"));
        sp.finish(1800, 1600).unwrap();
        let rows: Vec<(i64, i64, i64)> = sp.conn.prepare("SELECT channel, start, stop FROM p ORDER BY channel, start, id").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(rows, [(0, 1000, 3000), (0, 3000, 4800), (0, 3000, 5000), (0, 5000, 6800), (1, 4000, 4500), (1, 5000, 5500)]);
        let g = sp.channel_groups().unwrap();
        assert_eq!((g[&0].as_str(), g[&1].as_str()), ("Movie", "A"));
        drop(sp);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn runs_cut_short_are_counted() {
        let conn = open_memory();
        let add = |error: Option<&str>| conn.execute("INSERT INTO runs (started_at, finished_at, ok, error, guide_id) VALUES (1, 2, 0, ?1, 1)", [error]).unwrap();
        assert_eq!(runs_cut_short(&conn, 1), 0);
        add(Some("interrupted"));
        assert_eq!(runs_cut_short(&conn, 1), 1);
        start_run(&conn, 1, 5).unwrap();
        assert_eq!(runs_cut_short(&conn, 1), 2, "the running one, and the one before");
        close_open_runs(&conn, 6).unwrap();
        assert_eq!((runs_cut_short(&conn, 1), last_run_interrupted(&conn, 1)), (2, true));
        add(Some("HTTP 503"));
        assert_eq!(runs_cut_short(&conn, 1), 0);
        add(None);
        add(Some("interrupted"));
        assert_eq!(runs_cut_short(&conn, 1), 1);
        assert_eq!(runs_cut_short(&conn, 2), 0);
    }

    #[test]
    fn the_guide_being_built() {
        let conn = open_memory();
        conn.execute("INSERT INTO guides (name, slug, sort_order) VALUES ('A', 'a', 0), ('B', 'b', 1)", []).unwrap();
        assert!(building_guides(&conn).is_empty());
        let run = start_run(&conn, 2, 100).unwrap();
        assert_eq!(building_guides(&conn), [2]);
        let other = start_run(&conn, 1, 100).unwrap();
        assert_eq!(building_guides(&conn), [1, 2], "at the same time, and neither ends the other");
        conn.execute("DELETE FROM runs WHERE id = ?1", [other]).unwrap();
        conn.execute("UPDATE runs SET finished_at = 200, ok = 1 WHERE id = ?1", [run]).unwrap();
        assert!(building_guides(&conn).is_empty());
    }

    #[test]
    fn fresh_database_has_no_guides() {
        let conn = open_memory();
        assert!(guides(&conn).unwrap().is_empty());
    }

    #[test]
    fn slugs_follow_names() {
        assert_eq!(slugify("US Locals!"), "us-locals");
        assert_eq!(slugify("  BBC -- One  "), "bbc-one");
        assert_eq!(slugify("Café TV"), "caf-tv");
        assert_eq!(slugify("!!!"), "guide");
        assert_eq!(slugify(&"x".repeat(50)).len(), 40);
    }

    #[test]
    fn sync_slugs_keeps_them_unique() {
        let conn = open_memory();
        conn.execute("INSERT INTO guides (name, slug, sort_order) VALUES ('News', 'main', 0), ('News', 'other', 1), ('Sport', 'sport', 2)", [])
            .unwrap();
        sync_slugs(&conn).unwrap();
        sync_slugs(&conn).unwrap();
        let slugs: Vec<String> = guides(&conn).unwrap().into_iter().map(|g| g.slug).collect();
        assert_eq!(slugs, vec!["news", "news-2", "sport"]);
        assert!(slug_in_use(&conn, "sport", 1).unwrap());
        assert!(!slug_in_use(&conn, "sport", 3).unwrap());
    }

    #[test]
    fn a_write_transaction_never_fails_at_once_on_another_writer() {
        let dir = std::env::temp_dir().join(format!("epgarr-locks-{}", std::process::id()));
        let a = open(&dir).unwrap();
        let b = open(&dir).unwrap();
        b.busy_timeout(Duration::from_millis(50)).unwrap();
        // The old way: a deferred transaction that reads first, then another connection writes:
        // its own write fails at once ("database is locked"), the busy timeout is no help.
        {
            let tx = a.unchecked_transaction().unwrap();
            let _: i64 = tx.query_row("SELECT COUNT(*) FROM meta", [], |r| r.get(0)).unwrap();
            b.execute("INSERT INTO meta (key, value) VALUES ('x', '1')", []).unwrap();
            let e = tx.execute("INSERT INTO meta (key, value) VALUES ('y', '1')", []).unwrap_err();
            assert!(e.to_string().contains("locked"), "{e}");
        }
        // write_tx holds the write lock from the start: the other one waits (here: gives up), ours goes through.
        {
            let tx = write_tx(&a).unwrap();
            let _: i64 = tx.query_row("SELECT COUNT(*) FROM meta", [], |r| r.get(0)).unwrap();
            assert!(b.execute("INSERT INTO meta (key, value) VALUES ('z', '1')", []).is_err());
            tx.execute("INSERT INTO meta (key, value) VALUES ('y', '1')", []).unwrap();
            tx.commit().unwrap();
        }
        assert!(meta_get(&b, "y").unwrap().is_some());
        drop((a, b));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_guide_is_written_a_few_channels_at_a_time() {
        let counts = HashMap::from([(0, 12_000), (1, 9_000), (2, 30_000), (4, 5)]);
        assert_eq!(batch_ranges(&counts, 5, 20_000), vec![(0, 1), (2, 2), (3, 4)], "every channel, in order, none left out");
        assert_eq!(batch_ranges(&HashMap::new(), 0, 20_000), vec![(0, i64::MAX)]);
        assert_eq!(batch_ranges(&HashMap::new(), 3, 20_000), vec![(0, 2)], "channels with nothing new are cleared too");
    }

    #[test]
    fn saving_a_guide_in_parts_gives_the_same_result() {
        let conn = open_memory();
        conn.execute("INSERT INTO guides (id, name, slug, source_url) VALUES (1, 'G', 'g', 'x')", []).unwrap();
        let dir = std::env::temp_dir().join(format!("epgarr-spool3-{}", std::process::id()));
        let fill = |list: &[(usize, &'static str)]| {
            let mut sp = Spool::create(&dir).unwrap();
            for (ch, t) in list {
                sp.add(&GuideProgramme { channel: *ch, start: 100, stop: 200, title: t, ..GuideProgramme::default() }).unwrap();
            }
            sp.finish(1800, 0).unwrap();
            sp
        };
        let ab = [GuideChannel { id: "A", name: "A", logo: None, group: None }, GuideChannel { id: "B", name: "B", logo: None, group: None }];
        let titles = |conn: &Connection| -> Vec<(i64, String)> {
            conn.prepare("SELECT channel_pos, title FROM guide_programmes WHERE guide_id = 1 ORDER BY channel_pos, title")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(replace_guide(&conn, 1, &ab, &fill(&[(0, "One"), (1, "Two")])).unwrap(), 2);
        // Same channels: in parts; B has nothing new, so its old programmes go.
        assert_eq!(replace_guide(&conn, 1, &ab, &fill(&[(0, "Three")])).unwrap(), 1);
        assert_eq!(titles(&conn), vec![(0, "Three".to_string())]);
        // Other channels: in one go, the old ones all gone.
        let ba = [ab[1].clone(), ab[0].clone()];
        replace_guide(&conn, 1, &ba, &fill(&[(1, "Four")])).unwrap();
        assert_eq!(titles(&conn), vec![(1, "Four".to_string())]);
        let ids: String = conn.query_row("SELECT group_concat(channel_id, '') FROM (SELECT channel_id FROM guide_channels WHERE guide_id = 1 ORDER BY pos)", [], |r| r.get(0)).unwrap();
        assert_eq!(ids, "BA");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_busy_database_is_waited_for_not_an_error() {
        let busy = || -> Result<()> {
            Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None).into())
        };
        let mut tries = 0;
        let waits = [Duration::from_millis(1); 3];
        let r = retry_busy_with("test", &waits, &mut || {
            tries += 1;
            if tries < 3 { busy() } else { Ok(()) }
        })
        .await;
        assert!(r.is_ok());
        assert_eq!(tries, 3);
        // Other errors at once.
        let mut tries = 0;
        let r = retry_busy_with("test", &waits, &mut || -> Result<()> {
            tries += 1;
            anyhow::bail!("disk full")
        })
        .await;
        assert!(r.is_err());
        assert_eq!(tries, 1);
        // Busy every time: gives up after the waits, with the error.
        let mut tries = 0;
        let r = retry_busy_with("test", &waits, &mut || {
            tries += 1;
            busy()
        })
        .await;
        assert!(r.as_ref().is_err_and(is_busy));
        assert_eq!(tries, 4);
        // Saves during a run: busy is not an error; the next one that works says so.
        let mut note = BusyNote::default();
        assert!(!note.check("x", &busy()));
        assert!(!note.check("x", &busy()));
        assert!(!note.check("x", &Ok(())));
        assert!(note.check("x", &Err(anyhow::anyhow!("disk full"))));
    }
}
