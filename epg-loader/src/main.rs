//! EPGarr (epg-loader): enrich XMLTV guides for media servers (Emby, Plex, Jellyfin or any XMLTV client).
//!
//!   epg-loader migrate - create or upgrade epg.db
//!   epg-loader build   - build once (the default when no command is given)
//!   epg-loader watch   - rebuild every refresh_hours; settings are reread every minute
//!   epg-loader enrich  - look up every pending TMDB title (no time budget), then rebuild
//!   epg-loader check   - test internet, the TMDB key and the source URL; prints JSON
//!   epg-loader info    - print version and expected schema version as JSON
//!
//! No paths are compiled in. The data dir comes from --data-dir or
//! EPG_LOADER_DIR, the output dir from --output-dir / EPG_OUTPUT_DIR or the
//! output_dir setting. Everything private lives in the data dir, outside the
//! web root: epg.db (settings incl. the TMDB key, channel overrides, TMDB
//! cache, run history), rules.toml, build.lock and cache/. Only the guides
//! (guides/<slug>.xml, .xml.gz and status-<id>.json) are written to the output dir.

/// Like the usual ones, but a line names its guide while several are built at the same time.
macro_rules! println {
    ($($t:tt)*) => { crate::say(false, format_args!($($t)*)) };
}
macro_rules! eprintln {
    ($($t:tt)*) => { crate::say(true, format_args!($($t)*)) };
}

mod checks;
mod cleanup;
mod config;
mod db;
mod enrich;
mod episodes;
mod genres;
mod groups;
mod imdb;
mod lineup;
mod logos;
mod output;
mod source;
mod schedule;
mod sportsdb;
mod timeutil;
mod tmdb;
mod tvlogos;
mod tvmaze;
mod web;
mod xmltv;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::{ChannelsFile, Config, LogoSource};
use crate::groups::{GroupInput, Rules};
use crate::tmdb::{LookupKey, Tmdb, TmdbCache, TmdbInfo};
use crate::xmltv::ProgPlan;

thread_local! {
    /// "[name] " in front of the lines of a guide built next to others.
    static LINE_PREFIX: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn say(err: bool, text: std::fmt::Arguments) {
    LINE_PREFIX.with_borrow(|p| if err { std::eprintln!("{p}{text}") } else { std::println!("{p}{text}") });
}

/// Set when the build should stop: the cancel file appeared or SIGTERM arrived.
static CANCEL: AtomicBool = AtomicBool::new(false);
/// Set when SIGTERM arrived (watch mode then exits instead of waiting for the next build).
static TERMINATED: AtomicBool = AtomicBool::new(false);
/// The web pages create this file in the data dir to ask a running build to stop.
const CANCEL_FILE: &str = "cancel";

/// The build was cancelled. The guide files were not touched; cached TMDB results were saved.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

fn is_cancelled() -> bool {
    CANCEL.load(Ordering::Relaxed)
}

fn check_cancel() -> Result<()> {
    if is_cancelled() {
        return Err(Cancelled.into());
    }
    Ok(())
}

/// Resolves once a cancel has been requested.
async fn cancel_requested() {
    while !is_cancelled() {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(unix)]
async fn sigterm() {
    use tokio::signal::unix::{signal, SignalKind};
    match signal(SignalKind::terminate()) {
        Ok(mut s) => {
            s.recv().await;
        }
        Err(_) => std::future::pending::<()>().await,
    }
}

#[cfg(not(unix))]
async fn sigterm() {
    std::future::pending::<()>().await
}

/// Runs during a build: sets CANCEL when the cancel file appears or on SIGTERM.
async fn watch_cancel(flag: PathBuf) {
    let file = async {
        while !flag.exists() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let why = tokio::select! {
        _ = file => "cancel requested from the web page",
        _ = sigterm() => {
            TERMINATED.store(true, Ordering::Relaxed);
            "SIGTERM received"
        }
    };
    CANCEL.store(true, Ordering::Relaxed);
    println!("Cancelling ({why}): stopping, saving the TMDB results so far, keeping the previous guide files");
}

const MAX_LISTED_ERRORS: usize = 50;
const MAX_TMDB_ERRORS: usize = 20;
const DESC_MAX_CHARS: usize = 300;
/// Save new TMDB results to epg.db in batches of this many.
const TMDB_SAVE_BATCH: usize = 50;
/// Placeholder titles that are never on TMDB (compared after normalize_words).
const FILLER_TITLES: &[&str] = &[
    "paid programming",
    "paid program",
    "paid programme",
    "to be announced",
    "tba",
    "tbd",
    "programming to be announced",
    "off air",
    "station off air",
    "sign off",
    "close",
    "closedown",
    "infomercial",
    "infomercials",
    "teleshopping",
    "shopping",
    "local programming",
    "network programming",
    "no information",
    "no information available",
    "no programme information",
    "programme information not available",
    "to be confirmed",
    "tbc",
];

/// A match airing this long after its first airing in the guide is still that one (other channels).
const MATCH_LIVE_WINDOW: i64 = 3600;
/// A news title on a channel this many times a day is rolling news: LIVE each time.
const ROLLING_NEWS: u32 = 6;
/// A film is a PREMIERE for this many days from its release.
const FILM_PREMIERE_DAYS: i64 = 30;

/// Key for the first airing of a title on a channel on a (US) day.
fn channel_day_key(channel: &str, norm: &str, start: i64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (channel, norm, schedule::day_of(start)).hash(&mut h);
    h.finish()
}

fn is_filler(title: &str) -> bool {
    let n = groups::normalize_words(title);
    FILLER_TITLES.contains(&n.as_str()) || n.starts_with("paid programming") || n.starts_with("infomercial")
}

#[derive(Parser, Debug)]
#[command(name = "epg-loader", version, about = "EPGarr: enrich XMLTV guides with logos, posters, ratings and categories for your media server")]
struct Cli {
    /// Data dir holding epg.db, rules.toml, build.lock and cache/ (keep it outside the web root)
    #[arg(long, global = true, env = "EPG_LOADER_DIR")]
    data_dir: Option<PathBuf>,
    /// Folder for guides/ and logos/ (overrides the output_dir setting)
    #[arg(long, global = true, env = "EPG_OUTPUT_DIR")]
    output_dir: Option<PathBuf>,
    /// Run everything but write no guide files, and record no run
    #[arg(long, global = true)]
    dry_run: bool,
    /// Make no TMDB requests (results already in the cache are still used)
    #[arg(long, global = true)]
    no_tmdb: bool,
    /// build / check: only this guide (its slug, e.g. main); default: every enabled guide
    #[arg(long, global = true)]
    guide: Option<String>,
    /// build: only the guides that are due (what the scheduler runs)
    #[arg(long, global = true, hide = true)]
    scheduled: bool,
    /// serve: address to listen on
    #[arg(long, global = true, env = "EPGARR_LISTEN", default_value = "0.0.0.0:80")]
    listen: String,
    /// serve: folder with the static files (app.css, guide.js, ...)
    #[arg(long, global = true, env = "EPGARR_ASSETS", default_value = "/app/assets")]
    assets: PathBuf,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand, Debug, Clone, Copy)]
enum Cmd {
    /// Create or upgrade epg.db and write the default rules.toml, then exit
    Migrate,
    /// Build the guides once (default): every enabled guide, or only --guide
    Build,
    /// Keep running and rebuild every refresh_hours
    Watch,
    /// Look up every pending TMDB title of all guides with no time budget, then rebuild them
    Enrich,
    /// Test internet access, the TMDB key and the source URL; prints JSON
    Check,
    /// Print the version and the database schema version this binary expects, as JSON
    Info,
    /// Run the EPGarr web pages and the scheduler (watch) in one process
    Serve,
}

#[derive(Debug, Clone, Copy)]
struct Opts {
    dry_run: bool,
    no_tmdb: bool,
}

/// Written to guides/status-<id>.json for the pages, and stored as the
/// run summary in epg.db. Never contains the TMDB key or the source URL.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Status {
    /// The guide this status is for (its slug).
    guide: String,
    ok: bool,
    running: bool,
    started_at: String,
    built_at: String,
    built_at_unix: i64,
    last_attempt: String,
    last_attempt_unix: i64,
    duration_secs: f64,
    channels: usize,
    programmes: usize,
    programmes_dropped: usize,
    logos_detected: usize,
    logos_inserted: usize,
    logos_missing: usize,
    /// Where the inserted logos came from (logos_detected were already in the feed).
    logos_from_overrides: usize,
    logos_from_tvlogos: usize,
    logos_from_iptv: usize,
    posters_added: usize,
    ratings_added: usize,
    descs_added: usize,
    categories_added: usize,
    tmdb_titles: usize,
    tmdb_cache_hits: usize,
    tmdb_lookups: usize,
    tmdb_requests: usize,
    /// Titles left for the next run because the TMDB time budget ran out.
    tmdb_deferred: usize,
    /// Unique titles TMDB has no match for (from the cache, after this run's lookups).
    tmdb_not_found: usize,
    /// Unique titles TMDB is not asked about (news, sports, filler).
    tmdb_skipped: usize,
    /// Categories added, per group (Movie, Series, News, Sports, Kids, Music, Documentary).
    categories_by_group: BTreeMap<String, usize>,
    /// Groups that came from TVmaze's type and genres (included in categories_added).
    groups_from_tvmaze: usize,
    /// Genres (Thriller, Crime, …) added as extra categories (not in categories_added).
    genres_added: usize,
    /// Programme details added, by kind (credits, year, length, episode_num, sub_title,
    /// episode_desc, first_aired, backdrop, country, language).
    #[serde(default)]
    details_added: BTreeMap<String, usize>,
    /// IMDb star ratings added.
    imdb_ratings_added: usize,
    /// Posters that came from TVmaze (included in posters_added).
    posters_from_tvmaze: usize,
    /// Tags added from the lookups: NEW, REPEAT and PREMIERE from episode dates, LIVE for matches.
    tags_new: usize,
    tags_repeat: usize,
    tags_premiere: usize,
    tags_live: usize,
    /// Of those, programmes tagged from TVmaze's daily schedule.
    #[serde(default)]
    tags_schedule: usize,
    /// HD or 4K from the channel's name.
    #[serde(default)]
    tags_hd: usize,
    /// Programmes in the guide, and how many have LIVE, NEW, REPEAT or PREMIERE (theirs or added).
    #[serde(default)]
    programmes_planned: usize,
    #[serde(default)]
    programmes_tagged: usize,
    tvmaze_lookups: usize,
    /// Series left for the background lookups because the TVmaze time budget ran out.
    tvmaze_deferred: usize,
    /// Posters from TheSportsDB (included in posters_added), and matches still to look up there.
    posters_from_sportsdb: usize,
    sportsdb_pending: usize,
    descs_from_tvmaze: usize,
    /// Of those added, from matches made by hand.
    posters_by_hand: usize,
    ratings_by_hand: usize,
    descs_by_hand: usize,
    /// What the source itself had.
    posters_in_source: usize,
    ratings_in_source: usize,
    descs_in_source: usize,
    stars_in_source: usize,
    /// Size of the written guide files.
    xml_bytes: usize,
    gz_bytes: usize,
    errors_total: usize,
    errors: Vec<String>,
    warnings: Vec<String>,
    last_error: Option<String>,
}

#[derive(Default)]
struct Errors {
    list: Vec<String>,
    total: usize,
}

impl Errors {
    fn push(&mut self, msg: impl Into<String>) {
        let m = msg.into();
        eprintln!("error: {m}");
        self.total += 1;
        if self.list.len() < MAX_LISTED_ERRORS {
            self.list.push(m);
        }
    }
}

enum Outcome {
    Built,
    Busy,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let opts = Opts { dry_run: cli.dry_run, no_tmdb: cli.no_tmdb };
    let command = cli.command.unwrap_or(Cmd::Build);
    if let Cmd::Info = command {
        let info = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "schema_version": db::expected_schema_version(),
        });
        println!("{info}");
        return ExitCode::SUCCESS;
    }
    let Some(data_dir) = cli.data_dir.clone() else {
        eprintln!("error: no data dir given: pass --data-dir DIR or set EPG_LOADER_DIR");
        return ExitCode::from(2);
    };
    let output_dir = cli.output_dir.clone();
    let conn = match open_data_dir(&data_dir, false) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    match command {
        Cmd::Info => ExitCode::SUCCESS,
        Cmd::Check => {
            // The source to test: --guide, else the first guide.
            let guides = db::guides(&conn).unwrap_or_default();
            let src = match cli.guide.as_deref() {
                // "Test source" in the guide form: the URL typed there, handed over in a private file.
                Some("@form") => {
                    let f = data_dir.join("check-source.txt");
                    let s = std::fs::read_to_string(&f).ok();
                    std::fs::remove_file(&f).ok();
                    s
                }
                Some(slug) => guides.into_iter().find(|g| g.slug == slug).map(|g| g.source_url),
                None => guides.into_iter().next().map(|g| g.source_url),
            };
            let report = checks::run(&conn, &data_dir, output_dir.as_deref(), src).await;
            println!("{report}");
            ExitCode::SUCCESS
        }
        Cmd::Migrate => {
            match db::schema_version(&conn) {
                Ok(v) => println!("{} is at schema version {v}", data_dir.join(db::DB_FILE).display()),
                Err(e) => {
                    eprintln!("error: {e:#}");
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        Cmd::Build => {
            let cfg = match db::load_config(&conn, &data_dir, output_dir.as_deref()) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("error: {e:#}");
                    return ExitCode::FAILURE;
                }
            };
            match build_guides(&conn, &cfg, cli.guide.as_deref(), cli.scheduled, opts).await {
                Ok(Outcome::Built) => ExitCode::SUCCESS,
                Err(e) if e.downcast_ref::<Cancelled>().is_some() => {
                    println!("Build cancelled; the previous guide was kept");
                    ExitCode::from(130)
                }
                Ok(Outcome::Busy) => {
                    eprintln!("another build is already running; not starting a second one");
                    ExitCode::from(3)
                }
                Err(e) => {
                    eprintln!("error: {e:#}");
                    ExitCode::FAILURE
                }
            }
        }
        Cmd::Enrich => {
            let cfg = match db::load_config(&conn, &data_dir, output_dir.as_deref()) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("error: {e:#}");
                    return ExitCode::FAILURE;
                }
            };
            match enrich::run(&conn, &cfg, opts).await {
                Ok(Outcome::Built) => ExitCode::SUCCESS,
                Ok(Outcome::Busy) => {
                    eprintln!("background lookups are already running; not starting a second one");
                    ExitCode::from(3)
                }
                Err(e) if e.downcast_ref::<Cancelled>().is_some() => {
                    println!("Background lookups stopped; the results so far are saved");
                    ExitCode::from(130)
                }
                Err(e) => {
                    eprintln!("error: {e:#}");
                    ExitCode::FAILURE
                }
            }
        }
        Cmd::Watch => watch(&conn, &data_dir, output_dir.as_deref(), opts).await,
        Cmd::Serve => {
            // Everything from here on (and from every task started) goes to one log.
            web::logfile::capture(&data_dir);
            // Guides and custom logos go to the output dir (default: the data dir).
            let out = output_dir.clone().unwrap_or_else(|| data_dir.clone());
            // The scheduler runs on its own thread with its own database connection.
            let (d, o) = (data_dir.clone(), out.clone());
            std::thread::spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(rt) => rt,
                    Err(e) => {
                        eprintln!("error: could not start the scheduler: {e}");
                        return;
                    }
                };
                rt.block_on(async move {
                    // Give a task resumed by the pages (see web::serve) the first go.
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    match open_data_dir(&d, true) {
                        Ok(conn) => {
                            web::SCHEDULER_RUNNING.store(true, std::sync::atomic::Ordering::Relaxed);
                            let _ = watch(&conn, &d, Some(o.as_path()), opts).await;
                            web::SCHEDULER_RUNNING.store(false, std::sync::atomic::Ordering::Relaxed);
                        }
                        Err(e) => eprintln!("error: scheduler: {e:#}"),
                    }
                });
            });
            let app = std::sync::Arc::new(web::App {
                data_dir: data_dir.clone(),
                output_dir: out,
                assets: cli.assets.clone(),
                sessions: std::sync::Mutex::new(web::load_sessions(&data_dir)),
                jobs: web::jobs::Jobs::default(),
                live: Default::default(),
            });
            match web::serve(app, &cli.listen).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {e:#}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

/// True when refresh_hours (the guide's own, else the default) have passed since its last run
/// started, or when that run was cut short by a shutdown: it is then built again straight away.
/// Cut short twice in a row (the machine cannot manage it, it seems): half an hour between tries.
fn is_due(conn: &Connection, guide_id: i64, cfg: &Config) -> bool {
    let last = db::last_run_started(conn, guide_id).ok().flatten().unwrap_or(0);
    let since = timeutil::now_unix() - last;
    match db::runs_cut_short(conn, guide_id) {
        0 => since >= (cfg.refresh_hours * 3600.0) as i64,
        1 => true,
        _ => since >= 1_800,
    }
}

/// Open (and migrate) epg.db and make sure an
/// editable rules.toml exists (`tell`: say so when an edited one lacks new rules;
/// once, from the scheduler, not from every build and lookup).
fn open_data_dir(data_dir: &Path, tell: bool) -> Result<Connection> {
    let conn = db::open(data_dir)?;
    db::sync_slugs(&conn)?;
    let rules = data_dir.join("rules.toml");
    if !rules.exists() {
        if let Err(e) = std::fs::write(&rules, groups::DEFAULT_RULES) {
            eprintln!("warning: could not write {}: {e}", rules.display());
        }
    } else {
        match groups::upgrade_rules(&rules) {
            Ok(groups::RulesUpgrade::Replaced) => println!("rules.toml: updated to the new built-in rules (with Weather)"),
            Ok(groups::RulesUpgrade::Edited) if tell => {
                println!("rules.toml: edited by hand, so it was left as it is; add the Weather rules yourself (see the documentation)")
            }
            Ok(_) => {}
            Err(e) => eprintln!("warning: {e:#}"),
        }
    }
    Ok(conn)
}

async fn watch(conn: &Connection, data_dir: &Path, output_dir: Option<&Path>, opts: Opts) -> ExitCode {
    println!("epg-loader {} watching {}", env!("CARGO_PKG_VERSION"), data_dir.display());
    let mut waiting_reported = false;
    loop {
        match db::load_config(conn, data_dir, output_dir) {
            Err(e) => {
                if !waiting_reported {
                    eprintln!("waiting for settings: {e:#}");
                    waiting_reported = true;
                }
            }
            Ok(cfg) => {
                waiting_reported = false;
                enrich::maybe_spawn(conn, &cfg, data_dir, output_dir);
                if any_due(conn, &cfg) {
                    if let Err(e) = scheduled_build(conn, data_dir, output_dir, opts).await {
                        eprintln!("error: build failed: {e:#}");
                    }
                }
            }
        }
        if TERMINATED.load(Ordering::Relaxed) {
            return ExitCode::SUCCESS;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            _ = sigterm() => return ExitCode::SUCCESS,
        }
    }
}

/// One guide to build: its id and where its files go. Every guide writes
/// guides/<slug>.xml and .xml.gz, named after the guide, and
/// guides/status-<id>.json (keyed by id, so a rename keeps it).
struct Target {
    id: i64,
    slug: String,
    xml: PathBuf,
    gz: PathBuf,
    status: PathBuf,
    /// Files from before a rename, removed after the next successful build.
    old_slug: Option<String>,
    old_files: Vec<PathBuf>,
}

impl Target {
    fn new(g: &db::Guide, output_dir: &Path) -> Target {
        let dir = output_dir.join("guides");
        let old_slug = g.output_slug.clone().filter(|o| !o.is_empty() && *o != g.slug);
        let old_files = match old_slug.as_deref() {
            None => Vec::new(),
            Some(o) => vec![dir.join(format!("{o}.xml")), dir.join(format!("{o}.xml.gz"))],
        };
        Target {
            id: g.id,
            slug: g.slug.clone(),
            xml: dir.join(format!("{}.xml", g.slug)),
            gz: dir.join(format!("{}.xml.gz", g.slug)),
            status: dir.join(format!("status-{}.json", g.id)),
            old_slug,
            old_files,
        }
    }

    /// After a successful build: remove this guide's files from before a rename,
    /// unless another guide writes files with that name now, and remember the new name.
    fn retire_old_files(&self, conn: &Connection) {
        if let Some(old) = self.old_slug.as_deref() {
            let shared = db::slug_in_use(conn, old, self.id).unwrap_or(true);
            if !shared {
                for f in &self.old_files {
                    match std::fs::remove_file(f) {
                        Ok(()) => println!("Removed the old guide file {}", f.display()),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => eprintln!("warning: could not remove {}: {e}", f.display()),
                    }
                }
            }
        }
        if let Err(e) = db::set_output_slug(conn, self.id, &self.slug) {
            eprintln!("warning: could not record the guide's file name: {e:#}");
        }
    }
}

/// The shared settings with this guide's own source, days, refresh interval and logo country.
fn guide_config(cfg: &Config, g: &db::Guide) -> Config {
    let mut c = cfg.clone();
    c.source_url = g.source_url.trim().to_string();
    // Schedules Direct sends its own artwork, ratings and descriptions: the services only fill the gaps.
    if source::is_sd_source(&c.source_url) {
        c.replace_source = false;
    }
    c.days = g.days.filter(|&d| d > 0);
    if let Some(h) = g.refresh_hours.filter(|h| h.is_finite() && *h > 0.0) {
        c.refresh_hours = h;
    }
    if let Some(lc) = g.logo_country.as_deref().map(str::trim).filter(|s| s.len() == 2) {
        c.logo_country = lc.to_ascii_lowercase();
    }
    c
}

/// Guides built at the same time, at most.
const MAX_PARALLEL: usize = 4;

/// Lists that every guide needs (logos, IMDb) are downloaded by one; the others then use its copy.
static SHARED_LISTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// TVmaze's pace is for the whole program: one guide at a time.
static TVMAZE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// The guide tables are replaced by one guide at a time (the database has one writer).
static STORE: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// So a guide may have to wait for the others' turn.
const STORE_WAIT: Duration = Duration::from_secs(600);

/// Build one guide (--guide), or every enabled guide, several at the same time (with
/// `scheduled` (the built-in scheduler), only those whose refresh interval has passed). A guide that
/// fails does not stop the others; a cancel stops them all.
async fn build_guides(conn: &Connection, cfg: &Config, only: Option<&str>, scheduled: bool, opts: Opts) -> Result<Outcome> {
    let all = db::guides(conn)?;
    let list: Vec<&db::Guide> = match only {
        Some(slug) => match all.iter().find(|g| g.slug == slug) {
            Some(g) => vec![g],
            None => bail!("there is no guide called {slug:?}"),
        },
        None => all.iter().filter(|g| g.enabled).collect(),
    };
    let mut failed: Vec<String> = Vec::new();
    let mut todo: Vec<(&db::Guide, Config)> = Vec::new();
    for g in list {
        let gcfg = guide_config(cfg, g);
        if scheduled && !is_due(conn, g.id, &gcfg) {
            continue;
        }
        if scheduled && db::last_run_interrupted(conn, g.id) {
            println!("Guide \"{}\": its last build was cut short; building it again now", g.name);
        }
        if gcfg.source_url.is_empty() {
            eprintln!("error: guide \"{}\" has no XMLTV source URL yet (set it in Settings › Guides); skipped", g.name);
            failed.push(g.name.clone());
            continue;
        }
        todo.push((g, gcfg));
    }
    if !todo.is_empty() {
        let Some(_lock) = acquire_lock(&cfg.base_dir)? else {
            return Ok(Outcome::Busy);
        };
        // A cancel file left from an earlier run must not stop this one.
        let flag = cfg.base_dir.join(CANCEL_FILE);
        std::fs::remove_file(&flag).ok();
        CANCEL.store(false, Ordering::Relaxed);
        if !opts.dry_run {
            // We hold the build lock, so any unfinished run was interrupted.
            db::close_open_runs(conn, timeutil::now_unix())?;
        }
        let watcher = tokio::spawn(watch_cancel(flag.clone()));
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        let at_once = cores.clamp(2, MAX_PARALLEL).min(todo.len());
        if at_once > 1 {
            println!("Building {} guides, {at_once} at the same time", todo.len());
        }
        let several = todo.len() > 1;
        let next = std::sync::atomic::AtomicUsize::new(0);
        // Each guide on a thread of its own: reading and writing it keeps a processor busy.
        let results: Vec<(String, Result<()>)> = tokio::task::block_in_place(|| {
            std::thread::scope(|sc| {
                let workers: Vec<_> = (0..at_once)
                    .map(|_| {
                        sc.spawn(|| {
                            let mut done = Vec::new();
                            while let Some((g, gcfg)) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                                if is_cancelled() {
                                    done.push((g.name.clone(), Err(Cancelled.into())));
                                    continue;
                                }
                                if several {
                                    LINE_PREFIX.set(format!("[{}] ", g.name));
                                }
                                println!("=== {} - Guide \"{}\" ({}) ===", timeutil::format_utc(timeutil::now_unix()), g.name, g.slug);
                                let r = build_alone(gcfg, &Target::new(g, &cfg.output_dir), opts);
                                if let Err(e) = &r {
                                    if e.downcast_ref::<Cancelled>().is_none() {
                                        eprintln!("error: guide \"{}\" failed: {e:#}", g.name);
                                    }
                                }
                                done.push((g.name.clone(), r));
                            }
                            done
                        })
                    })
                    .collect();
                workers.into_iter().flat_map(|w| w.join().unwrap_or_else(|_| vec![("?".into(), Err(anyhow::anyhow!("the build crashed")))])).collect()
            })
        });
        watcher.abort();
        std::fs::remove_file(&flag).ok();
        let mut cancelled = None;
        for (name, r) in results {
            match r {
                Ok(()) => {}
                Err(e) if e.downcast_ref::<Cancelled>().is_some() => cancelled = Some(e),
                Err(_) => failed.push(name),
            }
        }
        if let Some(e) = cancelled {
            return Err(e);
        }
    }
    if !failed.is_empty() {
        bail!("{} guide(s) failed: {}", failed.len(), failed.join(", "));
    }
    Ok(Outcome::Built)
}

/// One guide on this thread, with its own database connection.
fn build_alone(cfg: &Config, target: &Target, opts: Opts) -> Result<()> {
    let conn = db::open(&cfg.base_dir)?;
    conn.busy_timeout(STORE_WAIT)?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().context("starting the build")?;
    rt.block_on(build_once(&conn, cfg, target, opts))
}

/// The most memory this process has used so far, in MB (Linux).
fn peak_memory_mb() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb: u64 = s.lines().find_map(|l| l.strip_prefix("VmHWM:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kb / 1024)
}

/// Is any enabled guide due?
fn any_due(conn: &Connection, cfg: &Config) -> bool {
    db::guides(conn).unwrap_or_default().iter().any(|g| g.enabled && is_due(conn, g.id, &guide_config(cfg, g)))
}

/// A scheduled build in a process of its own, so that all its memory goes back to the
/// system after it, and so that a build the system ends (out of memory) does not take the pages with it.
async fn scheduled_build(conn: &Connection, data_dir: &Path, output_dir: Option<&Path>, opts: Opts) -> Result<()> {
    let mut cmd = tokio::process::Command::new(std::env::current_exe().context("finding this program")?);
    cmd.arg("--data-dir").arg(data_dir);
    if let Some(o) = output_dir {
        cmd.arg("--output-dir").arg(o);
    }
    if opts.no_tmdb {
        cmd.arg("--no-tmdb");
    }
    cmd.arg("--scheduled").arg("build").stdin(std::process::Stdio::null());
    let status = cmd.spawn().context("starting the scheduled build")?.wait().await.context("waiting for the scheduled build")?;
    // 0 done, 1 failed, 3 another build runs, 130 cancelled: it has said so itself.
    if !matches!(status.code(), Some(0 | 1 | 3 | 130)) && !TERMINATED.load(Ordering::Relaxed) {
        eprintln!("error: the build was ended by the system ({status}); was there enough memory?");
        if let Some(_lock) = acquire_lock(data_dir)? {
            db::close_open_runs(conn, timeutil::now_unix())?;
        }
    }
    Ok(())
}

/// Record the run, build one guide, and record the result. The build lock is held.
async fn build_once(conn: &Connection, cfg: &Config, target: &Target, opts: Opts) -> Result<()> {
    let started = Instant::now();
    let now = timeutil::now_unix();
    let run_id = if opts.dry_run {
        None
    } else {
        update_status(&target.status, |s| {
            s.running = true;
            s.started_at = timeutil::format_utc(now);
        })
        .ok();
        Some(db::start_run(conn, target.id, now)?)
    };
    let result = run(conn, cfg, target, opts, started).await;
    let Some(run_id) = run_id else {
        return result.map(|_| ());
    };
    let end = timeutil::now_unix();
    match result {
        Ok(status) => {
            let summary = serde_json::to_string(&status)?;
            db::finish_run(
                conn,
                run_id,
                end,
                &db::RunResult {
                    ok: true,
                    duration_secs: status.duration_secs,
                    channels: status.channels,
                    programmes: status.programmes,
                    logos_missing: status.logos_missing,
                    posters_added: status.posters_added,
                    ratings_added: status.ratings_added,
                    errors_total: status.errors_total,
                    error: None,
                    summary_json: &summary,
                },
            )?;
            Ok(())
        }
        Err(e) => {
            let cancelled = e.downcast_ref::<Cancelled>().is_some();
            // Stopped by a shutdown, not by the user: the next start builds it again.
            let msg = if cancelled && TERMINATED.load(Ordering::Relaxed) { "interrupted".to_string() } else { format!("{e:#}") };
            let res = update_status(&target.status, |s| {
                s.guide = target.slug.clone();
                // A cancelled build leaves the previous guide in place, so that is still fine.
                if !cancelled {
                    s.ok = false;
                }
                s.running = false;
                s.last_error = Some(if cancelled {
                    "cancelled; the previous guide was kept".to_string()
                } else {
                    msg.clone()
                });
                s.last_attempt = timeutil::format_utc(now);
                s.last_attempt_unix = now;
            });
            if let Err(e2) = res {
                eprintln!("error: could not write the status file: {e2:#}");
            }
            let finished = db::finish_run(
                conn,
                run_id,
                end,
                &db::RunResult {
                    ok: false,
                    duration_secs: started.elapsed().as_secs_f64(),
                    channels: 0,
                    programmes: 0,
                    logos_missing: 0,
                    posters_added: 0,
                    ratings_added: 0,
                    errors_total: 1,
                    error: Some(msg.as_str()),
                    summary_json: "{}",
                },
            );
            if let Err(e2) = finished {
                eprintln!("error: could not record the run: {e2:#}");
            }
            Err(e)
        }
    }
}

/// An exclusive advisory lock on <dir>/build.lock, released automatically
/// when the process exits. The pages check the same file.
fn acquire_lock(dir: &Path) -> Result<Option<File>> {
    acquire_named_lock(dir, "build.lock")
}

/// Is someone holding <dir>/<name>? Only looks: the file is not changed.
fn lock_is_held(dir: &Path, name: &str) -> bool {
    let Ok(f) = OpenOptions::new().read(true).write(true).open(dir.join(name)) else { return false };
    matches!(f.try_lock_shared(), Err(TryLockError::WouldBlock))
}

/// An exclusive advisory lock on <dir>/<name> holding our PID (build.lock, enrich.lock).
fn acquire_named_lock(dir: &Path, name: &str) -> Result<Option<File>> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(name);
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    // A page that looks at the lock (lock_is_held) holds it for an instant: try a few times.
    let mut tries = 0;
    loop {
        match f.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if tries < 5 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e).with_context(|| format!("locking {}", path.display())),
        }
    }
    f.set_len(0).ok();
    write!(f, "{}", std::process::id()).ok();
    Ok(Some(f))
}

fn read_status(path: &Path) -> Status {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn update_status(path: &Path, f: impl FnOnce(&mut Status)) -> Result<()> {
    let mut s = read_status(path);
    f(&mut s);
    write_status(path, &s)
}

fn write_status(path: &Path, s: &Status) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    output::write_atomic(path, &serde_json::to_vec_pretty(s)?)
}

fn override_group<'a>(o: &'a ChannelsFile, channel: &str) -> Option<&'a str> {
    o.channels
        .get(channel)
        .and_then(|c| c.group.as_deref())
        .map(str::trim)
        .filter(|g| !g.is_empty())
}

fn override_logo(o: &ChannelsFile, channel: &str) -> Option<String> {
    o.channels
        .get(channel)
        .and_then(|c| c.logo.as_deref())
        .filter(|u| source::is_web_link(u))
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
}

/// The TMDB lookup key for a programme, or None when TMDB has nothing to add.
/// Shared by the build and by `enrich`, so both agree on what is pending.
/// `replace`: the services win over the source, so programmes that have everything are looked up too.
fn tmdb_key_for(p: &xmltv::ProgInfo, overrides: &ChannelsFile, rules: &Rules, manual: &std::collections::HashSet<String>, replace: bool) -> Option<LookupKey> {
    let title = p.title.as_deref()?;
    // A title you identified by hand is always used, even when it looks like news or sports.
    if manual.contains(&groups::normalize_words(title)) {
        return tmdb::make_key(title, p.date.as_deref(), p.is_tv);
    }
    let og = override_group(overrides, &p.channel);
    // News and sports are rarely on TMDB and mostly produce false matches.
    // (Without the Series fall-back for episodes: no group here means TVmaze may give one.)
    let pre = groups::choose_group(
        &GroupInput { override_group: og, categories: &p.categories, tmdb: None, tvmaze: None, title, is_tv: false },
        rules,
    );
    // Filler such as "Paid Programming" is never on TMDB either.
    if matches!(pre.as_deref(), Some("News") | Some("Weather") | Some("Sports")) || is_filler(title) {
        return None;
    }
    // A programme that already has a poster, a rating and a group needs nothing from TMDB, unless the services win.
    if !replace && p.has_icon && p.has_rating && pre.is_some() {
        return None;
    }
    tmdb::make_key(title, p.date.as_deref(), p.is_tv).map(|k| LookupKey { group: pre.is_none(), ..k })
}

/// What a programme needs, decided from the programme alone. Both readings of the
/// source ask this, so nothing has to be remembered for each programme.
struct Chooser<'a> {
    overrides: &'a ChannelsFile,
    rules: &'a Rules,
    manual_titles: &'a HashSet<String>,
    horizon: Option<i64>,
    sportsdb: bool,
    /// Use what the services find even where the source has its own.
    replace: bool,
}

#[derive(Default)]
struct Needs {
    /// Starts after the days to keep.
    drop: bool,
    start: Option<i64>,
    key: Option<LookupKey>,
    /// TheSportsDB event query for a sports match ("Arsenal_vs_Chelsea"): for its poster,
    /// or to tell whether it is live.
    sports: Option<String>,
}

impl Chooser<'_> {
    fn needs(&self, p: &xmltv::ProgInfo) -> Needs {
        let mut n = Needs { start: timeutil::parse_xmltv_time(&p.start), ..Default::default() };
        if let (Some(h), Some(start)) = (self.horizon, n.start) {
            if start > h {
                n.drop = true;
                return n;
            }
        }
        n.key = tmdb_key_for(p, self.overrides, self.rules, self.manual_titles, self.replace);
        let says_live = p.tags & (xmltv::TAG_LIVE | xmltv::TAG_REPEAT) != 0;
        if self.sportsdb && n.key.is_none() && (self.replace || !p.has_icon || !says_live) {
            if let (Some(t), Some(q)) = (p.title.as_deref(), p.title.as_deref().and_then(sportsdb::event_query)) {
                let g = groups::choose_group(
                    &GroupInput {
                        override_group: override_group(self.overrides, &p.channel),
                        categories: &p.categories,
                        tmdb: None,
                        tvmaze: None,
                        title: t,
                        is_tv: p.is_tv,
                    },
                    self.rules,
                );
                if g.as_deref() == Some("Sports") {
                    n.sports = Some(q);
                }
            }
        }
        n
    }
}

/// What was added to the programmes.
#[derive(Default)]
struct Added {
    posters: usize,
    ratings: usize,
    descs: usize,
    cats: usize,
    cats_by_group: BTreeMap<String, usize>,
    groups_tvmaze: usize,
    genres: usize,
    /// Details added, by kind (see Status::details_added).
    details: BTreeMap<String, usize>,
    imdb: usize,
    posters_tvmaze: usize,
    posters_sportsdb: usize,
    tags_new: usize,
    tags_repeat: usize,
    tags_premiere: usize,
    tags_live: usize,
    tags_schedule: usize,
    tags_hd: usize,
    programmes: usize,
    tagged: usize,
    descs_tvmaze: usize,
    /// From matches made by hand.
    hand_posters: usize,
    hand_ratings: usize,
    hand_descs: usize,
    /// What the source itself had.
    source_posters: usize,
    source_ratings: usize,
    source_descs: usize,
    source_stars: usize,
}

/// Plans what to add to each programme, from the lookups done before.
struct Planner<'a> {
    choose: &'a Chooser<'a>,
    cache: &'a TmdbCache,
    tvm: &'a tvmaze::Cache,
    sdb: &'a sportsdb::Cache,
    eps: &'a episodes::Cache,
    /// TVmaze's daily schedules, for tags when the episode cannot be told.
    sched: &'a schedule::Schedule,
    /// HD / 4K from the channel's name ("BBC One HD"), by channel id.
    quality: &'a HashMap<String, u8>,
    /// The first airing of each title on each channel each day (`channel_day_key`).
    first_on_channel: &'a HashMap<u64, (i64, u32)>,
    /// The first airing in the guide of each title like a match ("A vs B", "Live: …").
    match_first: &'a HashMap<String, i64>,
    /// Genre names, when genres are added.
    genres: Option<&'a genres::Names>,
    /// Which details to fill in.
    details: config::Details,
    imdb: &'a HashMap<String, (f64, i64)>,
    imdb_min_votes: i64,
    added: Added,
}

impl Planner<'_> {
    /// The plan for one programme and its group (for colour coding on the TV Guide page).
    fn plan(&mut self, p: &xmltv::ProgInfo) -> (ProgPlan, Option<String>, Option<i64>) {
        let needs = self.choose.needs(p);
        let mut plan = ProgPlan { drop: needs.drop, ..Default::default() };
        if plan.drop {
            return (plan, None, needs.start);
        }
        let key = needs.key.as_ref();
        let a = &mut self.added;
        let replace = self.choose.replace;
        let info: Option<&TmdbInfo> = key.and_then(|k| self.cache.get(&k.key)).filter(|i| i.found);
        let det = self.details;
        // The episode, when it can be told (from TVmaze's episode list).
        let ep = self.eps.episode(p);
        if det.episode_desc && !p.has_desc {
            if let Some(s) = ep.as_ref().and_then(|e| e.info).map(|i| tmdb::short_desc(&i.summary, DESC_MAX_CHARS)).filter(|s| !s.is_empty()) {
                plan.desc = Some(s);
                a.descs += 1;
                *a.details.entry("episode_desc".into()).or_insert(0) += 1;
            }
        }
        if let Some(info) = info {
            if !p.has_star || replace {
                if let Some(&(r, votes)) = info.imdb_id.as_deref().and_then(|id| self.imdb.get(id)) {
                    if votes >= self.imdb_min_votes {
                        plan.star = Some(("IMDb".to_string(), imdb::star_value(r)));
                        a.imdb += 1;
                    }
                }
            }
            // The poster of a match made by hand wins, even over the source's own.
            let by_hand = key.is_some_and(|k| self.choose.manual_titles.contains(&k.norm));
            if !p.has_icon || by_hand || replace {
                if let Some(u) = info.poster_url() {
                    plan.icon = Some(u);
                    a.posters += 1;
                    a.hand_posters += by_hand as usize;
                }
            }
            if !p.has_rating || replace {
                if let Some(c) = &info.certification {
                    plan.rating = Some((info.rating_system().to_string(), c.clone()));
                    a.ratings += 1;
                    a.hand_ratings += by_hand as usize;
                }
            }
            if !p.has_desc && plan.desc.is_none() {
                if let Some(o) = info.overview.as_deref() {
                    let d = tmdb::short_desc(o, DESC_MAX_CHARS);
                    if !d.is_empty() {
                        plan.desc = Some(d);
                        a.descs += 1;
                        a.hand_descs += by_hand as usize;
                    }
                }
            }
        }
        // TVmaze fills in series TMDB had nothing (or no poster) for.
        let show = key.filter(|k| k.is_tv).and_then(|k| self.tvm.get(&k.norm)).filter(|s| s.found);
        // Any other programme without a description takes the summary of the show named like it.
        if !p.has_desc && plan.desc.is_none() && show.is_none() {
            if let Some(d) = key.and_then(|k| self.tvm.group_show(k)).and_then(|s| s.summary.as_deref()) {
                let d = tmdb::short_desc(d, DESC_MAX_CHARS);
                if !d.is_empty() {
                    plan.desc = Some(d);
                    a.descs += 1;
                    a.descs_tvmaze += 1;
                }
            }
        }
        if let Some(s) = show {
            if (!p.has_icon || replace) && plan.icon.is_none() {
                if let Some(u) = s.poster.as_ref().filter(|u| source::is_web_link(u)) {
                    plan.icon = Some(u.clone());
                    a.posters += 1;
                    a.posters_tvmaze += 1;
                }
            }
            if !p.has_desc && plan.desc.is_none() {
                if let Some(d) = s.summary.as_deref().map(|d| tmdb::short_desc(d, DESC_MAX_CHARS)).filter(|d| !d.is_empty()) {
                    plan.desc = Some(d);
                    a.descs += 1;
                    a.descs_tvmaze += 1;
                }
            }
        }
        // TheSportsDB poster for a sports match.
        if let Some(u) = needs.sports.as_deref().and_then(|q| self.sdb.poster(q)).filter(|u| source::is_web_link(u)) {
            if (!p.has_icon || replace) && plan.icon.is_none() {
                plan.icon = Some(u.to_string());
                a.posters += 1;
                a.posters_sportsdb += 1;
            }
        }
        // What replaces the source's own: everything planned where the source had it.
        plan.replace_icon = p.has_icon && plan.icon.is_some();
        plan.replace_rating = p.has_rating && plan.rating.is_some();
        plan.replace_desc = p.has_desc && plan.desc.is_some();
        plan.replace_star = p.has_star && plan.star.is_some();
        a.source_posters += (p.has_icon && !plan.replace_icon) as usize;
        a.source_ratings += (p.has_rating && !plan.replace_rating) as usize;
        a.source_descs += (p.has_desc && !plan.replace_desc) as usize;
        a.source_stars += (p.has_star && !plan.replace_star) as usize;
        let mut input = GroupInput {
            override_group: override_group(self.choose.overrides, &p.channel),
            categories: &p.categories,
            tmdb: info,
            tvmaze: None,
            title: p.title.as_deref().unwrap_or(""),
            is_tv: p.is_tv,
        };
        let mut group = groups::choose_group(&input, self.choose.rules);
        // TVmaze's type and genres, for programmes nothing else gave a group (episodes would be Series).
        if group.is_none() || (p.is_tv && group.as_deref() == Some("Series")) {
            if let Some(show) = key.and_then(|k| self.tvm.group_show(k)) {
                input.tvmaze = Some(show);
                let g = groups::choose_group(&input, self.choose.rules);
                if g != group {
                    a.groups_tvmaze += 1;
                    group = g;
                }
            }
        }
        if let Some(g) = &group {
            if groups::needs_category(g, &p.categories) {
                plan.category = Some(g.clone());
                a.cats += 1;
                *a.cats_by_group.entry(g.clone()).or_insert(0) += 1;
            }
        }
        // TVmaze's show for a series (never for a film TMDB matched).
        let film = info.is_some_and(|i| i.found && i.media_type == "movie");
        // Tags the source does not give (see `airing_tags`), and HD or 4K from the channel's name.
        let filler = p.title.as_deref().is_some_and(is_filler);
        if !filler {
            let (t, from_schedule) = self.airing_tags(p, &needs, ep.as_ref(), info, film, group.as_deref());
            let a = &mut self.added;
            plan.tags = t;
            a.tags_schedule += from_schedule as usize;
            if p.tags & (xmltv::TAG_HD | xmltv::TAG_UHD) == 0 {
                if let Some(&q) = self.quality.get(&p.channel) {
                    plan.tags |= q;
                    a.tags_hd += 1;
                }
            }
        }
        let a = &mut self.added;
        a.programmes += 1;
        a.tagged += ((p.tags | plan.tags) & episodes::AIRING_TAGS != 0) as usize;
        a.tags_new += (plan.tags & xmltv::TAG_NEW != 0) as usize;
        a.tags_repeat += (plan.tags & xmltv::TAG_REPEAT != 0) as usize;
        a.tags_premiere += (plan.tags & xmltv::TAG_PREMIERE != 0) as usize;
        a.tags_live += (plan.tags & xmltv::TAG_LIVE != 0) as usize;
        let tv_show = key.filter(|_| !film).and_then(|k| if k.is_tv { self.tvm.get(&k.norm).filter(|s| s.found) } else { self.tvm.group_show(k) });
        // Genres: TMDB's, and TVmaze's for a series.
        if let Some(names) = self.genres {
            plan.genres = names.for_programme(info, tv_show, &p.categories, group.as_deref());
            a.genres += plan.genres.len();
        }
        self.add_details(p, &mut plan, info, tv_show, ep.as_ref());
        (plan, group, needs.start)
    }

    /// LIVE, NEW, REPEAT and PREMIERE for a programme whose source has none of them, and whether
    /// TVmaze's daily schedule decided them. In this order:
    /// - the episode is known (number, episode title or description): its first airing decides;
    /// - News: at the scheduled airtime LIVE (daily and morning news; NEW for taped magazines),
    ///   later or earlier the same day REPEAT; not on the schedule: the first airing of the title
    ///   on the channel that day is LIVE, later ones REPEAT;
    /// - Sports: a match on TheSportsDB at its kick-off, or a title like a match ("A vs B",
    ///   "Live: …") at its first airing in the guide (within an hour) is LIVE, later airings REPEAT;
    ///   other sports shows NEW (and LIVE) at their scheduled airtime;
    /// - films: PREMIERE within 30 days of TMDB's release date;
    /// - other series: NEW near a scheduled airtime (PREMIERE for a season's first episode, LIVE
    ///   for live shows), else REPEAT when TMDB or TVmaze know it as a series;
    /// - "Live: …" in any other title: LIVE.
    fn airing_tags(
        &self,
        p: &xmltv::ProgInfo,
        needs: &Needs,
        ep: Option<&episodes::Episode>,
        info: Option<&TmdbInfo>,
        film: bool,
        group: Option<&str>,
    ) -> (u8, bool) {
        use xmltv::{TAG_LIVE, TAG_NEW, TAG_PREMIERE, TAG_REPEAT};
        if p.tags & episodes::AIRING_TAGS != 0 {
            return (0, false);
        }
        let (Some(start), Some(title)) = (needs.start, p.title.as_deref()) else { return (0, false) };
        if ep.is_some() {
            return (episodes::tags_of(p, ep, Some(start)), false);
        }
        let norm = groups::normalize_words(title);
        let found = self.sched.find(&norm, start);
        let near = found.filter(|f| f.after.abs() <= schedule::NEAR);
        let scheduled = |f: schedule::Found| {
            let mut t = TAG_NEW;
            if f.premiere {
                t |= TAG_PREMIERE;
            }
            if f.live && f.after.abs() <= schedule::LIVE_NEAR {
                t |= TAG_LIVE;
            }
            t
        };
        let says_live = xmltv::live_in_title(title);
        match group {
            Some("News") => {
                if let Some(f) = found {
                    return (if f.after.abs() <= schedule::NEAR { scheduled(f) } else { TAG_REPEAT }, true);
                }
                // Rolling news (the same title most of the day, as on BBC News or CNN) is live each time.
                let (first, times) = self.first_on_channel.get(&channel_day_key(&p.channel, &norm, start)).copied().unwrap_or((start, 1));
                (if start <= first || times >= ROLLING_NEWS { TAG_LIVE } else { TAG_REPEAT }, false)
            }
            Some("Sports") => {
                if needs.sports.as_deref().is_some_and(|q| self.sdb.live(q, start, timeutil::parse_xmltv_time(&p.stop))) {
                    return (TAG_LIVE, false);
                }
                if says_live || sportsdb::event_query(title).is_some() {
                    let first = self.match_first.get(&norm).copied().unwrap_or(start);
                    return (if start - first <= MATCH_LIVE_WINDOW { TAG_LIVE } else { TAG_REPEAT }, false);
                }
                near.map_or((0, false), |f| (scheduled(f), true))
            }
            Some("Weather") => (0, false),
            _ if film || group == Some("Movie") => {
                let released = info.filter(|i| i.media_type == "movie").and_then(|i| i.extra.released_at());
                (if released.is_some_and(|r| start >= r && start - r <= FILM_PREMIERE_DAYS * 86_400) { TAG_PREMIERE } else { 0 }, false)
            }
            _ => {
                if let Some(f) = near {
                    return (scheduled(f), true);
                }
                let known = self.sched.knows(&norm)
                    || self.eps.knows(&norm)
                    || info.is_some_and(|i| i.media_type == "tv")
                    || needs.key.as_ref().is_some_and(|k| self.tvm.get(&k.norm).is_some_and(|s| s.found) || self.tvm.group_show(k).is_some());
                if known {
                    (TAG_REPEAT, found.is_some())
                } else if says_live {
                    (TAG_LIVE, false)
                } else {
                    (0, false)
                }
            }
        }
    }

    /// What a TV provider shows besides the poster, each only where the source has none:
    /// cast and crew, year, running time, country, language, the wide picture, and for a known
    /// episode its number, title and first airing.
    fn add_details(&mut self, p: &xmltv::ProgInfo, plan: &mut ProgPlan, info: Option<&TmdbInfo>, show: Option<&tvmaze::Show>, ep: Option<&episodes::Episode>) {
        let det = self.details;
        let extra = info.map(|i| &i.extra);
        let mut n = |k: &str| *self.added.details.entry(k.to_string()).or_insert(0) += 1;
        if let Some(e) = ep {
            if det.episode && !p.episode.as_deref().is_some_and(xmltv::is_season_episode) {
                plan.episode = Some((e.season, e.episode));
                n("episode_num");
            }
            if det.episode && p.sub_title.is_none() {
                if let Some(t) = e.info.map(|i| i.name.trim()).filter(|t| !t.is_empty()) {
                    plan.sub_title = Some(t.to_string());
                    n("sub_title");
                }
            }
            if det.first_aired && plan.tags & xmltv::TAG_REPEAT != 0 {
                plan.aired = e.aired_day();
                if plan.aired.is_some() {
                    n("first_aired");
                }
            }
        }
        if det.year && p.date.is_none() {
            plan.year = ep.and_then(|e| e.aired_year()).or(extra.and_then(|x| x.year)).or(show.and_then(|s| s.year));
            if plan.year.is_some() {
                n("year");
            }
        }
        if det.length && !p.has_length {
            let film = info.is_some_and(|i| i.media_type == "movie");
            plan.length = ep
                .and_then(|e| e.info)
                .and_then(|i| i.runtime)
                .or(extra.filter(|_| film).and_then(|x| x.runtime))
                .or(show.and_then(|s| s.runtime))
                .or(extra.and_then(|x| x.runtime));
            if plan.length.is_some() {
                n("length");
            }
        }
        let Some(x) = extra else { return };
        if det.credits && p.credits.is_empty() {
            let c = xmltv::Credits { directors: x.directors.clone(), actors: x.cast.clone(), writers: x.creators.clone() };
            if c != xmltv::Credits::default() {
                plan.credits = Some(c);
                n("credits");
            }
        }
        if det.country {
            if !p.has_country {
                plan.country = x.country.clone();
                if plan.country.is_some() {
                    n("country");
                }
            }
            if !p.has_language {
                plan.language = x.language.clone();
                if plan.language.is_some() {
                    n("language");
                }
            }
        }
        // A second picture: only next to a poster (the source's or ours).
        if det.backdrop && (p.has_icon || plan.icon.is_some()) {
            plan.backdrop = x.backdrop_url();
            if plan.backdrop.is_some() {
                n("backdrop");
            }
        }
    }
}

/// Read the source again, plan every programme, put it in the spool file (for the TV
/// Guide page) and send the plan on to the writer.
fn plan_all(
    feed: &source::Feed,
    planner: &mut Planner,
    pos: &HashMap<&str, usize>,
    mut spool: Option<&mut db::Spool>,
    plans: std::sync::mpsc::SyncSender<ProgPlan>,
) -> Result<()> {
    let mut scan = xmltv::Scanner::new(feed.open()?);
    while let Some(item) = scan.next()? {
        let xmltv::Item::Programme(p) = item else { continue };
        let (plan, group, start) = planner.plan(&p);
        let credits = if !p.credits.is_empty() {
            Some(serde_json::to_string(&p.credits).unwrap_or_default())
        } else {
            plan.credits.as_ref().map(|c| serde_json::to_string(&c.list()).unwrap_or_default())
        };
        // First shown: <previously-shown start>, or a full <date> on an episode (a film's <date> is its year).
        let aired = p.aired.as_deref().or(p.date.as_deref().filter(|d| p.is_tv && d.len() >= 8)).or(plan.aired.as_deref());
        let episode = p.episode.clone().filter(|e| xmltv::is_season_episode(e) || plan.episode.is_none()).or(plan.episode.map(|(s, e)| xmltv::onscreen(s, e)));
        let year = plan.year.map(|y| y.to_string()).or(p.date.as_deref().and_then(|d| d.get(..4)).filter(|y| y.bytes().all(|b| b.is_ascii_digit())).map(String::from));
        let more = serde_json::json!({ "year": year, "length": plan.length, "country": plan.country, "language": plan.language, "backdrop": plan.backdrop });
        let more = (more.as_object().is_some_and(|o| o.values().any(|v| !v.is_null()))).then(|| more.to_string());
        if let (Some(spool), false, Some(&channel), Some(start)) = (spool.as_deref_mut(), plan.drop, pos.get(p.channel.as_str()), start) {
            spool.add(&db::GuideProgramme {
                channel,
                start,
                // 0 = unknown for now; filled in later from the next programme.
                stop: timeutil::parse_xmltv_time(&p.stop).filter(|&s| s > start).unwrap_or(0),
                title: p.title.as_deref().unwrap_or(""),
                sub_title: p.sub_title.as_deref().or(plan.sub_title.as_deref()),
                episode: episode.as_deref(),
                desc: plan.desc.as_deref().or(p.desc.as_deref()),
                icon: plan.icon.as_deref().or(p.icon.as_deref()),
                rating: plan.rating.as_ref().map(|(_, v)| v.as_str()).or(p.rating.as_deref()),
                categories: &p.categories,
                extra_category: plan.category.as_deref(),
                extra_genres: &plan.genres,
                group: group.as_deref(),
                star: plan.star.as_ref().map(|(_, v)| v.as_str()),
                tags: xmltv::tag_list(p.tags | plan.tags).as_deref(),
                aired,
                credits: credits.as_deref(),
                more: more.as_deref(),
            })?;
        }
        if plans.send(plan).is_err() {
            // The writer stopped (it says why).
            break;
        }
    }
    Ok(())
}

/// Write the guide into `out`, one programme at a time: one thread reads and plans, this one writes.
fn write_guide<T: std::io::Write>(
    feed: &source::Feed,
    channel_logo: &HashMap<String, String>,
    planner: &mut Planner,
    pos: &HashMap<&str, usize>,
    spool: Option<&mut db::Spool>,
    out: T,
) -> Result<T> {
    let input = feed.open()?;
    std::thread::scope(|sc| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<ProgPlan>(512);
        let reader = sc.spawn(move || plan_all(feed, planner, pos, spool, tx));
        let mut n = 0u32;
        let next = move || {
            n = n.wrapping_add(1);
            if n % 2048 == 0 {
                check_cancel()?;
            }
            Ok(Some(rx.recv().context("planning the programmes stopped")?))
        };
        let written = xmltv::rewrite_into(input, channel_logo, next, out);
        // (`next` and with it `rx` is gone now, so the reader cannot wait for us.)
        match reader.join() {
            Ok(Ok(())) => written,
            Ok(Err(e)) => Err(e),
            Err(_) => Err(anyhow::anyhow!("planning the programmes failed")),
        }
    })
}

/// Programmes that ended longer ago than this are left out of the guide tables.
const GUIDE_KEEP_PAST_SECS: i64 = 86_400;
/// Length used when a programme has no usable stop time and nothing follows it.
const GUIDE_DEFAULT_SECS: i64 = 1_800;

/// Store the enriched channels and programmes for the TV Guide page. Called only
/// after the guide files were written, so a cancelled or failed build keeps the old ones.
fn store_guide(
    conn: &Connection,
    guide_id: i64,
    channels: &[&xmltv::ChannelInfo],
    channel_logo: &HashMap<String, String>,
    overrides: &ChannelsFile,
    spool: &mut db::Spool,
    now: i64,
) -> Result<(usize, usize)> {
    spool.finish(GUIDE_DEFAULT_SECS, now - GUIDE_KEEP_PAST_SECS)?;
    // Channel group: the override, else the group most of its programmes have.
    let mut groups_of = spool.channel_groups()?;
    let chans: Vec<db::GuideChannel> = channels
        .iter()
        .enumerate()
        .map(|(i, ch)| db::GuideChannel {
            id: &ch.id,
            name: ch.names.first().map(String::as_str).unwrap_or(ch.id.as_str()),
            // channel_logo holds logos for channels without one, and custom logos that replace the feed's.
            logo: channel_logo.get(&ch.id).map(String::as_str).or(ch.icon.as_deref()),
            group: override_group(overrides, &ch.id).map(groups::canonical_group).or_else(|| groups_of.remove(&i)),
        })
        .collect();
    let n = db::replace_guide(conn, guide_id, &chans, spool)?;
    Ok((chans.len(), n))
}

async fn run(conn: &Connection, cfg: &Config, target: &Target, opts: Opts, started: Instant) -> Result<Status> {
    let mut errors = Errors::default();
    let mut warnings: Vec<String> = Vec::new();
    let client = reqwest::Client::builder()
        .user_agent(concat!("epg-loader/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .build()
        .context("building HTTP client")?;

    let source_client = source::client(cfg.allow_lan_sources, Duration::from_secs(30), Duration::from_secs(source::download_secs(cfg.max_source_gb)))?;

    // 1. Source
    println!("Fetching the guide source...");
    let feed = tokio::select! {
        r = source::fetch(&source_client, &cfg.source_url, &cfg.base_dir, cfg.allow_lan_sources, cfg.max_source_gb) => r?,
        _ = cancel_requested() => return Err(Cancelled.into()),
    };
    check_cancel()?;
    let overrides = db::channel_overrides(conn)?;
    let rules = Rules::load(&cfg.rules_file)?;

    // First reading: the channels, and which titles need a lookup. The source is read from its
    // file as a stream and nothing is kept for each programme, so a guide may have millions of them.
    let now = timeutil::now_unix();
    let manual_titles = tmdb::manual_titles(conn);
    let choose = Chooser {
        overrides: &overrides,
        rules: &rules,
        manual_titles: &manual_titles,
        horizon: cfg.days.map(|d| now + i64::from(d) * 86_400),
        sportsdb: cfg.sportsdb,
        replace: cfg.replace_source,
    };
    let mut channels: Vec<xmltv::ChannelInfo> = Vec::new();
    let (mut programmes, mut dropped) = (0usize, 0usize);
    let mut wanted: HashMap<String, LookupKey> = HashMap::new();
    let mut sports_first: HashMap<String, i64> = HashMap::new();
    // Series to fetch episode air dates for (NEW, REPEAT, PREMIERE): norm -> (title, earliest start).
    let mut eps_wanted: HashMap<String, (String, i64)> = HashMap::new();
    // Titles whose programmes have a description but no episode number or title: the same,
    // for those TMDB or TVmaze know as a TV show.
    let mut desc_series: HashMap<String, (String, i64)> = HashMap::new();
    // The days the programmes air on, for TVmaze's daily schedules.
    let mut sched_days: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    // For LIVE / REPEAT of news and matches: first airings by channel and day, and in the guide.
    let mut first_on_channel: HashMap<u64, (i64, u32)> = HashMap::new();
    let mut match_first: HashMap<String, i64> = HashMap::new();
    // Earliest start per lookup key, so the soonest-airing titles go first.
    let mut first_start: HashMap<String, i64> = HashMap::new();
    let mut skipped_titles: HashSet<String> = HashSet::new();
    let mut scan = xmltv::Scanner::new(feed.open()?);
    while let Some(item) = scan.next()? {
        let p = match item {
            xmltv::Item::Channel(c) => {
                channels.push(c);
                continue;
            }
            xmltv::Item::Programme(p) => p,
        };
        programmes += 1;
        if programmes % 4096 == 0 {
            check_cancel()?;
        }
        let n = choose.needs(&p);
        if n.drop {
            dropped += 1;
            continue;
        }
        let at = n.start.unwrap_or(i64::MAX);
        if let Some(s) = n.start {
            schedule::note_days(&mut sched_days, s);
            if let Some(t) = p.title.as_deref() {
                let norm = groups::normalize_words(t);
                first_on_channel
                    .entry(channel_day_key(&p.channel, &norm, s))
                    .and_modify(|e: &mut (i64, u32)| *e = (e.0.min(s), e.1 + 1))
                    .or_insert((s, 1));
                if xmltv::live_in_title(t) || sportsdb::event_query(t).is_some() {
                    match_first.entry(norm).and_modify(|e: &mut i64| *e = (*e).min(s)).or_insert(s);
                }
            }
        }
        match episodes::wants(&p) {
            // Known only by its description: wanted once the lookups say it is a TV show.
            Some((norm, title, episodes::Which::Desc(_))) => {
                desc_series.entry(norm).and_modify(|e| e.1 = e.1.min(at)).or_insert((title, at));
            }
            Some((norm, title, _)) => {
                eps_wanted.entry(norm).and_modify(|e| e.1 = e.1.min(at)).or_insert((title, at));
            }
            None => {}
        }
        if let Some(q) = n.sports {
            sports_first.entry(q).and_modify(|e| *e = (*e).min(at)).or_insert(at);
        }
        if let Some(k) = n.key {
            match first_start.get_mut(&k.key) {
                Some(e) => {
                    *e = (*e).min(at);
                    if k.group {
                        if let Some(w) = wanted.get_mut(&k.key) {
                            w.group = true;
                        }
                    }
                }
                None => {
                    first_start.insert(k.key.clone(), at);
                    wanted.insert(k.key.clone(), k);
                }
            }
        } else if let Some(t) = p.title.as_deref() {
            if choose.replace || !(p.has_icon && p.has_rating) {
                skipped_titles.insert(groups::normalize_words(t));
            }
        }
    }
    drop(scan);
    println!("Source: {} bytes{}", feed.unpacked(), if feed.gzip { " after gunzip" } else { "" });
    println!("Parsed {} channels and {programmes} programmes", channels.len());
    if channels.is_empty() && programmes == 0 {
        bail!("the source has no <channel> or <programme> elements; is it really XMLTV?");
    }
    check_cancel()?;

    // 2. Channel logos
    let lists = SHARED_LISTS.lock().await;
    let logo_index = if cfg.logo_source == LogoSource::IptvOrg {
        match logos::LogoIndex::load(&client, &cfg.iptv_logos_url, &cfg.iptv_channels_url, &cfg.cache_dir).await {
            Ok(i) => Some(i),
            Err(e) => {
                errors.push(format!("iptv-org logo lists unavailable: {e:#}"));
                None
            }
        }
    } else {
        None
    };
    let mut channel_logo: HashMap<String, String> = HashMap::new();
    let mut missing: Vec<(String, String)> = Vec::new();
    let tv_logos = if cfg.logo_source == LogoSource::IptvOrg {
        match tvlogos::TvLogos::load(conn, &client, &cfg.tv_logos_api_url, &cfg.tv_logos_raw_url).await {
            Ok(t) => {
                println!("tv-logos: {} logos indexed", t.len());
                Some(t)
            }
            Err(e) => {
                errors.push(format!("tv-logos list unavailable: {e:#}"));
                None
            }
        }
    } else {
        None
    };
    drop(lists);
    check_cancel()?;
    // Priority: the feed's own logo (never replaced), an override, tv-logos, then iptv-org.
    let (mut logos_detected, mut logos_inserted) = (0usize, 0usize);
    let (mut logos_from_overrides, mut logos_from_tvlogos, mut logos_from_iptv) = (0usize, 0usize, 0usize);
    let mut logo_sources: Vec<(String, &'static str)> = Vec::with_capacity(channels.len());
    for ch in &channels {
        // A logo set from the TV Guide page (stored under logos/custom/) wins even over the feed's own.
        if let Some(url) = override_logo(&overrides, &ch.id).filter(|u| u.contains("/logos/custom/")) {
            channel_logo.insert(ch.id.clone(), url);
            logo_sources.push((ch.id.clone(), "custom"));
            logos_from_overrides += 1;
            logos_inserted += 1;
            continue;
        }
        if ch.has_icon {
            logos_detected += 1;
            logo_sources.push((ch.id.clone(), "feed"));
            continue;
        }
        let found = override_logo(&overrides, &ch.id)
            .map(|u| (u, "override"))
            .or_else(|| {
                tv_logos
                    .as_ref()
                    .and_then(|t| t.lookup(&ch.id, &ch.names, &cfg.logo_country))
                    .map(|u| (u, "tv-logos"))
            })
            .or_else(|| logo_index.as_ref().and_then(|i| i.lookup(&ch.id, &ch.names)).map(|u| (u, "iptv-org")))
            .filter(|(u, _)| source::is_web_link(u));
        match found {
            Some((url, src)) => {
                match src {
                    "override" => logos_from_overrides += 1,
                    "tv-logos" => logos_from_tvlogos += 1,
                    _ => logos_from_iptv += 1,
                }
                channel_logo.insert(ch.id.clone(), url);
                logo_sources.push((ch.id.clone(), src));
                logos_inserted += 1;
            }
            None => missing.push((ch.id.clone(), ch.names.first().cloned().unwrap_or_default())),
        }
    }
    println!(
        "Logos: {logos_detected} already present, {logos_inserted} inserted ({logos_from_overrides} overrides, \
         {logos_from_tvlogos} tv-logos, {logos_from_iptv} iptv-org), {} still missing",
        missing.len()
    );

    // The logo lists are large and not needed any more.
    drop(logo_index);
    drop(tv_logos);

    // 3. Titles for the lookups
    // The background lookups work from this list instead of reading the source again.
    if !opts.dry_run {
        if let Err(e) = db::set_sports_wanted(conn, target.id, &sports_first) {
            warnings.push(format!("saving the matches for the background lookups: {e:#}"));
        }
        if let Err(e) = db::set_wanted(conn, target.id, &wanted, &first_start) {
            warnings.push(format!("saving the titles for the background lookups: {e:#}"));
        }
    }

    // 4. TMDB lookups (cached in epg.db)
    let mut cache = TmdbCache::load_for(conn, &cfg.language, &cfg.rating_country, &wanted)?;
    let online = if opts.no_tmdb {
        println!("--no-tmdb: using cached TMDB results only");
        false
    } else if cfg.tmdb_api_key.is_empty() {
        let w = "No TMDB key set: skipping TMDB lookups (cached results are still used)".to_string();
        eprintln!("warning: {w}");
        warnings.push(w);
        false
    } else {
        true
    };
    // Matches made by hand before the cast, year and the like were kept: fetch those (a few per build).
    if online {
        let old = tmdb::manual_without_extra(conn);
        if !old.is_empty() {
            let api = Tmdb::new(client.clone(), &cfg.tmdb_api_key, &cfg.language, &cfg.rating_country, 1);
            let mut done = 0usize;
            for (title, mut info) in old.into_iter().take(50) {
                match api.refresh_extra(&mut info).await {
                    Ok(()) => {
                        if tmdb::save_manual(conn, &title, &info).is_ok() {
                            done += 1;
                        }
                    }
                    Err(e) => {
                        warnings.push(format!("TMDB details of a match made by hand: {e:#}"));
                        break;
                    }
                }
            }
            if done > 0 {
                cache = TmdbCache::load_for(conn, &cfg.language, &cfg.rating_country, &wanted)?;
            }
        }
    }
    let now_u = now.max(0) as u64;
    let mut cache_hits = 0usize;
    let mut to_fetch: Vec<LookupKey> = Vec::new();
    for k in wanted.values() {
        if cache.get_fresh(&k.key, now_u).is_some() {
            cache_hits += 1;
        } else if online {
            to_fetch.push(k.clone());
        }
    }
    // Soonest-airing first, then by key so the order is stable.
    to_fetch.sort_by(|a, b| {
        let sa = first_start.get(&a.key).copied().unwrap_or(i64::MAX);
        let sb = first_start.get(&b.key).copied().unwrap_or(i64::MAX);
        sa.cmp(&sb).then_with(|| a.key.cmp(&b.key))
    });
    let tmdb_lookups = to_fetch.len();
    let mut tmdb_requests = 0usize;
    let mut tmdb_deferred = 0usize;
    if online {
        println!("TMDB: {} unique titles, {cache_hits} cached, {tmdb_lookups} to look up", wanted.len());
        if !to_fetch.is_empty() {
            let budget = cfg.tmdb_time_budget;
            println!(
                "TMDB: {} at a time, about 35 requests/s, time budget {}",
                cfg.tmdb_concurrency,
                if budget == 0 { "none".to_string() } else { format!("{budget}s") }
            );
            let deadline = (budget > 0).then(|| Instant::now() + Duration::from_secs(budget));
            let api = Arc::new(Tmdb::new(
                client.clone(),
                &cfg.tmdb_api_key,
                &cfg.language,
                &cfg.rating_country,
                cfg.tmdb_concurrency,
            ));
            let mut failed = 0usize;
            let mut save_errors = 0usize;
            let mut busy = db::BusyNote::default();
            let outcome = Arc::clone(&api)
                .lookup_stream(to_fetch, deadline, &CANCEL, |k, r| match r {
                    Ok(info) => {
                        cache.insert(k, info);
                        if cache.pending_len() >= TMDB_SAVE_BATCH {
                            // A busy database: the results stay and are saved with the next ones.
                            let r = cache.save(conn);
                            if busy.check("TMDB cache", &r) {
                                save_errors += 1;
                                if let (1, Err(e)) = (save_errors, r) {
                                    errors.push(format!("saving the TMDB cache: {e:#}"));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        failed += 1;
                        if failed <= MAX_TMDB_ERRORS {
                            errors.push(format!("TMDB lookup for \"{}\": {e:#}", k.query));
                        }
                    }
                })
                .await;
            if failed > MAX_TMDB_ERRORS {
                errors.push(format!("{} more TMDB lookups failed", failed - MAX_TMDB_ERRORS));
            }
            tmdb_requests = api.request_count();
            tmdb_deferred = outcome.deferred;
            if let Err(e) = db::retry_busy("TMDB cache", || cache.save(conn)).await {
                errors.push(format!("saving the TMDB cache: {e:#}"));
            }
            println!(
                "TMDB: done: {} looked up, {failed} failed, {tmdb_requests} requests",
                tmdb_lookups - tmdb_deferred
            );
            if tmdb_deferred > 0 {
                let why = if deadline.is_some_and(|d| Instant::now() >= d) {
                    "TMDB time budget reached"
                } else {
                    "TMDB lookups stopped early"
                };
                let w = format!(
                    "{why}: {tmdb_deferred} titles left for the next run (writing the guide with what is cached)"
                );
                println!("{w}");
                warnings.push(w);
            }
        }
    }

    let tmdb_not_found = wanted.keys().filter(|k| cache.get(k).is_some_and(|i| !i.found)).count();

    // Genre names in the configured language: TMDB's lists, asked for again once a month.
    let genre_names = if cfg.genres {
        let mut names = genres::Names::load(conn, &cfg.language)?;
        if online && names.is_stale() {
            let api = Tmdb::new(client.clone(), &cfg.tmdb_api_key, &cfg.language, &cfg.rating_country, 1);
            match api.genre_names().await {
                Ok(list) if !list.is_empty() => {
                    if let Err(e) = db::retry_busy("Genre names", || genres::save(conn, &cfg.language, &list)).await {
                        warnings.push(format!("saving the genre names: {e:#}"));
                    }
                    names = genres::Names::load(conn, &cfg.language)?;
                }
                Ok(_) => {}
                Err(e) => warnings.push(format!("TMDB genre names: {e:#} (English names are used)")),
            }
        }
        Some(names)
    } else {
        None
    };

    // IMDb star ratings for the titles TMDB matched, by their IMDb id.
    let mut imdb_map: HashMap<String, (f64, i64)> = HashMap::new();
    if cfg.imdb_ratings {
        if !opts.no_tmdb {
            let _lists = SHARED_LISTS.lock().await;
            if let Err(e) = imdb::refresh(conn, &client, &cfg.imdb_ratings_url).await {
                warnings.push(format!("IMDb ratings not updated (the stored ones are used): {e:#}"));
            }
        }
        let ids = wanted.keys().filter_map(|k| cache.get(k)).filter(|i| i.found).filter_map(|i| i.imdb_id.as_deref());
        match imdb::ratings_for(conn, ids) {
            Ok(m) => imdb_map = m,
            Err(e) => warnings.push(format!("reading the IMDb ratings: {e:#}")),
        }
    }

    // TVmaze: posters and descriptions for series TMDB has no match (or no poster) for.
    let mut tvm = tvmaze::Cache::load(conn)?;
    let (mut tvmaze_lookups, mut tvmaze_deferred) = (0usize, 0usize);
    if cfg.tvmaze && !opts.no_tmdb {
        let mut todo = tvmaze::candidates(wanted.values(), &cache, &tvm);
        todo.sort_by_key(|k| first_start.get(&k.key).copied().unwrap_or(i64::MAX));
        if !todo.is_empty() {
            let total = todo.len();
            println!("TVmaze: {total} series to look up (up to {}s now; the background lookups do the rest)", cfg.tvmaze_time_budget);
            let deadline = Instant::now() + Duration::from_secs(cfg.tvmaze_time_budget);
            // Waiting for another guide's lookups counts; what they found is used here too.
            let _turn = TVMAZE.lock().await;
            tvm = tvmaze::Cache::load(conn)?;
            let todo = tvmaze::candidates(wanted.values(), &cache, &tvm);
            let (n, f) = tvmaze::lookup_all(&client, &cfg.tvmaze_url, &mut tvm, conn, todo, Some(deadline), &CANCEL).await;
            println!("TVmaze: {n} looked up, {f} found");
            tvmaze_lookups = n;
            tvmaze_deferred = total.saturating_sub(n);
        }
    }
    check_cancel()?;

    // Episode dates (NEW, REPEAT, PREMIERE): the series with episode numbers or titles, and the
    // titles known only by their descriptions that TMDB or TVmaze say are TV shows.
    if !desc_series.is_empty() {
        let tv_norms: HashSet<&str> = wanted
            .values()
            .filter(|k| {
                cache.get(&k.key).is_some_and(|i| i.found && i.media_type == "tv")
                    || tvm.get(&k.norm).is_some_and(|s| s.found && tvmaze::same_show(&k.norm, &s.name))
            })
            .map(|k| k.norm.as_str())
            .collect();
        for (norm, v) in desc_series.drain() {
            if tv_norms.contains(norm.as_str()) {
                eps_wanted.entry(norm).and_modify(|e| e.1 = e.1.min(v.1)).or_insert(v);
            }
        }
    }
    // They come from TVmaze: none are wanted while TVmaze is off.
    if !cfg.tvmaze {
        eps_wanted.clear();
    }
    if !opts.dry_run {
        if let Err(e) = episodes::set_wanted(conn, target.id, &eps_wanted) {
            warnings.push(format!("saving the series for the episode dates: {e:#}"));
        }
    }
    let eps = episodes::Cache::load_for(conn, eps_wanted.keys())?;
    let eps_pending = {
        let now_i = timeutil::now_unix();
        episodes::todo(conn, now_i).map(|v| v.iter().filter(|(n, _)| eps_wanted.contains_key(n)).count()).unwrap_or(0)
    };
    if eps_pending > 0 {
        println!("Episode dates: {eps_pending} series left for the background lookups");
    }

    // TVmaze's daily schedules: NEW / REPEAT for programmes whose episode cannot be told.
    let sched = if cfg.tvmaze {
        let days = schedule::days_to_fetch(&sched_days, timeutil::now_unix());
        let countries = schedule::countries_of(channels.iter().map(|c| c.id.as_str()), &cfg.logo_country);
        if !opts.no_tmdb && !days.is_empty() {
            match schedule::refresh(conn, &client, schedule::base_of(&cfg.tvmaze_url), &countries, &days, timeutil::now_unix()).await {
                Ok(0) => {}
                Ok(n) => println!("TVmaze schedule: {n} daily lists fetched"),
                Err(e) => warnings.push(format!("TVmaze schedule: {e:#} (what was fetched before is used)")),
            }
        }
        schedule::Schedule::load(conn, &days, &countries)?
    } else {
        schedule::Schedule::default()
    };

    // TheSportsDB: posters for sports matches (TMDB skips sports). Looked up in the background.
    let sdb = sportsdb::Cache::load(conn)?;
    let sportsdb_pending = {
        let now_i = timeutil::now_unix();
        sports_first.keys().filter(|q| !sdb.is_fresh(q, now_i)).count()
    };
    if sportsdb_pending > 0 {
        println!("TheSportsDB: {sportsdb_pending} matches left for the background lookups");
    }
    // The TMDB results are saved above, so stopping here loses nothing.
    check_cancel()?;

    // HD / 4K by the channel's name, for the programmes whose source does not say.
    let quality: HashMap<String, u8> =
        channels.iter().filter_map(|c| xmltv::quality_of_name(c.names.first()?).map(|q| (c.id.clone(), q))).collect();

    // 5. Plan the additions and write, one programme at a time
    let mut planner = Planner {
        first_on_channel: &first_on_channel,
        match_first: &match_first,
        choose: &choose,
        cache: &cache,
        tvm: &tvm,
        sdb: &sdb,
        eps: &eps,
        sched: &sched,
        quality: &quality,
        genres: genre_names.as_ref(),
        details: cfg.details,
        imdb: &imdb_map,
        imdb_min_votes: i64::from(cfg.imdb_min_votes),
        added: Added::default(),
    };
    // The channels of the TV Guide page, by position (each id once).
    let mut pos: HashMap<&str, usize> = HashMap::new();
    let mut guide_channels: Vec<&xmltv::ChannelInfo> = Vec::new();
    for ch in &channels {
        if !ch.id.is_empty() && !pos.contains_key(ch.id.as_str()) {
            pos.insert(&ch.id, guide_channels.len());
            guide_channels.push(ch);
        }
    }
    let built = timeutil::format_utc(now);
    check_cancel()?;
    let xml_bytes: usize;
    let gz_bytes: usize;
    if opts.dry_run {
        xml_bytes = write_guide(&feed, &channel_logo, &mut planner, &pos, None, output::Counter::default())?.bytes;
        gz_bytes = 0;
    } else {
        if let Some(dir) = target.xml.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        // Straight to disk, gzipped on the way: a guide can be several GB, so it is never held in memory.
        let w = output::GuideWriter::open(&target.xml, &target.gz)?;
        let mut spool = db::Spool::create(&cfg.base_dir)?;
        let w = write_guide(&feed, &channel_logo, &mut planner, &pos, Some(&mut spool), w).and_then(|w| check_cancel().map(|()| w));
        let w = w.inspect_err(|_| output::discard(&target.xml, &target.gz))?;
        let (xb, gb) = w.finish()?;
        drop(feed);
        xml_bytes = xb;
        gz_bytes = gb;
        if let Err(e) = db::set_missing_logos(conn, target.id, &missing) {
            errors.push(format!("saving the missing logo list: {e:#}"));
        }
        if let Err(e) = db::set_logo_sources(conn, target.id, &logo_sources) {
            errors.push(format!("saving where each logo came from: {e:#}"));
        }
        let store = STORE.lock().unwrap_or_else(|e| e.into_inner());
        let stored = store_guide(conn, target.id, &guide_channels, &channel_logo, &overrides, &mut spool, now);
        drop(store);
        match stored {
            Ok((c, n)) => {
                println!("Guide page tables: {c} channels, {n} programmes");
                // What was changed in the TV Guide while this build ran is not lost from it.
                let since = timeutil::now_unix() - started.elapsed().as_secs() as i64 - 1;
                match db::reapply_by_hand(conn, target.id, since) {
                    Ok(0) => {}
                    Ok(_) => println!("Logos or posters changed during the build are in the TV Guide; the guide files get them with the next build"),
                    Err(e) => errors.push(format!("keeping logos and posters changed during the build: {e:#}")),
                }
            }
            Err(e) => errors.push(format!("saving the guide page tables (the previous ones were kept): {e:#}")),
        }
    }

    let a = planner.added;
    println!(
        "Added {} posters, {} ratings, {} IMDb ratings, {} descriptions, {} categories, {} genres; dropped {dropped} programmes",
        a.posters, a.ratings, a.imdb, a.descs, a.cats, a.genres
    );
    if !a.details.is_empty() {
        println!("Added details: {}", a.details.iter().map(|(k, v)| format!("{v} {k}")).collect::<Vec<_>>().join(", "));
    }
    if a.programmes > 0 {
        println!("Tagged: {} of {} programmes ({:.1}%) have LIVE, NEW, REPEAT or PREMIERE", a.tagged, a.programmes, a.tagged as f64 * 100.0 / a.programmes as f64);
    }
    if a.tags_new + a.tags_repeat + a.tags_live + a.tags_hd > 0 {
        println!(
            "Added tags: {} NEW, {} REPEAT, {} PREMIERE, {} LIVE, {} HD/4K ({} from TVmaze's daily schedule)",
            a.tags_new, a.tags_repeat, a.tags_premiere, a.tags_live, a.tags_hd, a.tags_schedule
        );
    }
    let status = Status {
        guide: target.slug.clone(),
        ok: true,
        running: false,
        started_at: built.clone(),
        built_at: built.clone(),
        built_at_unix: now,
        last_attempt: built,
        last_attempt_unix: now,
        duration_secs: (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        channels: channels.len(),
        programmes: programmes - dropped,
        programmes_dropped: dropped,
        logos_detected,
        logos_inserted,
        logos_missing: missing.len(),
        logos_from_overrides,
        logos_from_tvlogos,
        logos_from_iptv,
        posters_added: a.posters,
        ratings_added: a.ratings,
        descs_added: a.descs,
        categories_added: a.cats,
        tmdb_titles: wanted.len(),
        tmdb_cache_hits: cache_hits,
        tmdb_lookups,
        tmdb_requests,
        tmdb_deferred,
        tmdb_not_found,
        tmdb_skipped: skipped_titles.len(),
        categories_by_group: a.cats_by_group,
        groups_from_tvmaze: a.groups_tvmaze,
        genres_added: a.genres,
        details_added: a.details.clone(),
        imdb_ratings_added: a.imdb,
        posters_from_tvmaze: a.posters_tvmaze,
        tags_new: a.tags_new,
        tags_repeat: a.tags_repeat,
        tags_premiere: a.tags_premiere,
        tags_live: a.tags_live,
        tags_schedule: a.tags_schedule,
        tags_hd: a.tags_hd,
        programmes_planned: a.programmes,
        programmes_tagged: a.tagged,
        tvmaze_lookups,
        tvmaze_deferred,
        posters_from_sportsdb: a.posters_sportsdb,
        sportsdb_pending,
        descs_from_tvmaze: a.descs_tvmaze,
        posters_by_hand: a.hand_posters,
        ratings_by_hand: a.hand_ratings,
        descs_by_hand: a.hand_descs,
        posters_in_source: a.source_posters,
        ratings_in_source: a.source_ratings,
        descs_in_source: a.source_descs,
        stars_in_source: a.source_stars,
        xml_bytes,
        gz_bytes,
        errors_total: errors.total,
        errors: errors.list,
        warnings,
        last_error: None,
    };
    if opts.dry_run {
        println!("Dry run: {xml_bytes} bytes of XML produced, nothing written");
    } else {
        write_status(&target.status, &status)?;
        target.retire_old_files(conn);
        println!(
            "Wrote {} ({} bytes) and its .gz in {:.1}s{}",
            target.xml.display(),
            xml_bytes,
            status.duration_secs,
            peak_memory_mb().map(|m| format!(", the builds used at most {m} MB of memory")).unwrap_or_default()
        );
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_never_mentions_secrets() {
        let s = Status::default();
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("tmdb_api_key") && !json.contains("source_url"));
    }

    #[test]
    fn details_fill_only_what_the_source_lacks() {
        let conn = db::open_memory();
        // A series on TMDB with its cast, and TVmaze's episode list.
        let mut cache = TmdbCache::load(&conn, "en-US", "US").unwrap();
        let key = tmdb::make_key("The Show", None, false).unwrap();
        let extra = tmdb::Extra {
            v: tmdb::EXTRA_VERSION,
            year: Some(2008),
            runtime: Some(47),
            cast: vec!["A1".into(), "A2".into()],
            creators: vec!["V".into()],
            country: Some("United States of America".into()),
            language: Some("English".into()),
            backdrop_path: Some("/w.jpg".into()),
            ..Default::default()
        };
        let info = TmdbInfo { found: true, media_type: "tv".into(), id: 1, poster_path: Some("/p.jpg".into()), imdb_checked: true, extra, ..Default::default() };
        cache.insert(key, info);
        let v = serde_json::json!({ "name": "The Show", "_embedded": { "episodes": [
            { "season": 1, "number": 1, "name": "Pilot", "airdate": "2008-01-20", "airstamp": "2008-01-21T03:00:00+00:00", "runtime": 58, "summary": "<p>A teacher learns the news.</p>" }
        ] } });
        episodes::save(&conn, &[("the show".into(), episodes::dates_from(&v, 5))]).unwrap();
        let eps = episodes::Cache::load_for(&conn, &["the show".to_string()]).unwrap();
        let (tvm, sdb) = (tvmaze::Cache::load(&conn).unwrap(), sportsdb::Cache::load(&conn).unwrap());
        let (overrides, rules, manual) = (ChannelsFile::default(), groups::Rules::default(), HashSet::new());
        let choose = Chooser { overrides: &overrides, rules: &rules, manual_titles: &manual, horizon: None, sportsdb: false, replace: false };
        let imdb = HashMap::new();
        let sched = schedule::Schedule::default();
        let quality = HashMap::new();
        let (first_on_channel, match_first) = (HashMap::new(), HashMap::new());
        let mut planner = Planner {
            choose: &choose,
            cache: &cache,
            tvm: &tvm,
            sdb: &sdb,
            eps: &eps,
            sched: &sched,
            quality: &quality,
            first_on_channel: &first_on_channel,
            match_first: &match_first,
            genres: None,
            details: config::Details::default(),
            imdb: &imdb,
            imdb_min_votes: 0,
            added: Added::default(),
        };
        let prog = |sub: Option<&str>| xmltv::ProgInfo {
            channel: "A".into(),
            start: "20240101200000 +0000".into(),
            title: Some("The Show".into()),
            sub_title: sub.map(String::from),
            ..Default::default()
        };
        // Known by its episode title: number, its own summary, the year it aired, its minutes, first aired.
        let (p, _, _) = planner.plan(&prog(Some("Pilot")));
        assert_eq!(p.episode, Some((1, 1)));
        assert_eq!(p.sub_title, None, "the source has it");
        assert_eq!(p.desc.as_deref(), Some("A teacher learns the news."), "the episode's, not the show's");
        assert_eq!((p.year, p.length), (Some(2008), Some(58)));
        assert_eq!(p.tags, xmltv::TAG_REPEAT);
        assert_eq!(p.aired.as_deref(), Some("20080120"));
        let c = p.credits.unwrap();
        assert_eq!((c.actors.len(), c.writers.clone()), (2, vec!["V".to_string()]));
        assert_eq!((p.country.as_deref(), p.language.as_deref()), (Some("United States of America"), Some("English")));
        assert_eq!(p.backdrop.as_deref(), Some("https://image.tmdb.org/t/p/w1280/w.jpg"), "next to the poster");
        // The source has its own: nothing of those is added.
        let own = xmltv::ProgInfo {
            date: Some("2010".into()),
            has_length: true,
            has_country: true,
            has_language: true,
            has_desc: true,
            desc: Some("Mine.".into()),
            credits: vec![("actor".into(), "Me".into(), String::new())],
            episode: Some("S01E01".into()),
            ..prog(Some("Pilot"))
        };
        let (p, _, _) = planner.plan(&own);
        assert!(p.year.is_none() && p.length.is_none() && p.country.is_none() && p.language.is_none() && p.credits.is_none());
        assert!(p.desc.is_none() && p.episode.is_none());
        // The episode unknown: the series' year and minutes, no episode details.
        let (p, _, _) = planner.plan(&prog(None));
        assert_eq!((p.episode, p.sub_title.as_deref(), p.aired.as_deref()), (None, None, None));
        assert_eq!((p.year, p.length), (Some(2008), Some(47)));
        // Switched off: nothing.
        planner.details = config::Details { credits: false, year: false, length: false, episode: false, episode_desc: false, first_aired: false, backdrop: false, country: false };
        let (p, _, _) = planner.plan(&prog(Some("Pilot")));
        assert!(p.episode.is_none() && p.year.is_none() && p.credits.is_none() && p.backdrop.is_none() && p.aired.is_none());
        assert_ne!(p.desc.as_deref(), Some("A teacher learns the news."));
        assert_eq!(planner.added.details["episode_num"], 1);
    }

    #[test]
    fn tags_from_the_daily_schedule_when_the_episode_is_not_known() {
        let conn = db::open_memory();
        let cache = TmdbCache::load_for(&conn, "en-US", "US", &HashMap::new()).unwrap();
        let v = serde_json::json!({ "name": "The Show", "_embedded": { "episodes": [
            { "season": 1, "number": 1, "name": "Pilot", "airdate": "2008-01-20", "airstamp": "2008-01-21T03:00:00+00:00" }
        ] } });
        episodes::save(&conn, &[("the show".into(), episodes::dates_from(&v, 5))]).unwrap();
        let eps = episodes::Cache::load_for(&conn, &["the show".to_string(), "old series".to_string()]).unwrap();
        let (tvm, sdb) = (tvmaze::Cache::load(&conn).unwrap(), sportsdb::Cache::load(&conn).unwrap());
        let (overrides, rules, manual) = (ChannelsFile::default(), groups::Rules::default(), HashSet::new());
        let choose = Chooser { overrides: &overrides, rules: &rules, manual_titles: &manual, horizon: None, sportsdb: false, replace: false };
        let imdb = HashMap::new();
        // 2024-01-01: The Show's new episode at 20:00 UTC (15:00 in New York).
        let day = schedule::day_of(timeutil::parse_xmltv_time("20240101200000 +0000").unwrap());
        let sched = schedule::Schedule::from_lists(
            &[serde_json::json!([{ "airstamp": "2024-01-01T20:00:00+00:00", "season": 2, "number": 3, "show": { "name": "The Show" } },
                                 { "airstamp": "2024-01-01T23:00:00+00:00", "season": 1, "number": 1, "show": { "name": "Fresh Start" } }])],
            [day],
        );
        let quality = HashMap::new();
        let (first_on_channel, match_first) = (HashMap::new(), HashMap::new());
        let mut planner = Planner {
            choose: &choose,
            cache: &cache,
            tvm: &tvm,
            sdb: &sdb,
            eps: &eps,
            sched: &sched,
            quality: &quality,
            first_on_channel: &first_on_channel,
            match_first: &match_first,
            genres: None,
            details: config::Details::default(),
            imdb: &imdb,
            imdb_min_votes: 0,
            added: Added::default(),
        };
        let prog = |title: &str, start: &str, sub: Option<&str>| xmltv::ProgInfo {
            channel: "A".into(),
            start: start.into(),
            title: Some(title.into()),
            sub_title: sub.map(String::from),
            ..Default::default()
        };
        let tags = |pl: &mut Planner, p: xmltv::ProgInfo| pl.plan(&p).0.tags;
        assert_eq!(tags(&mut planner, prog("The Show", "20240101200000 +0000", None)), xmltv::TAG_NEW, "at its airtime");
        assert_eq!(tags(&mut planner, prog("The Show", "20240101230000 +0000", None)), xmltv::TAG_NEW, "the West Coast feed");
        assert_eq!(tags(&mut planner, prog("The Show", "20240101120000 +0000", None)), xmltv::TAG_REPEAT, "the morning rerun");
        assert_eq!(tags(&mut planner, prog("Fresh Start", "20240101230000 +0000", None)), xmltv::TAG_NEW | xmltv::TAG_PREMIERE);
        assert_eq!(tags(&mut planner, prog("Unknown Thing", "20240101200000 +0000", None)), 0, "not a known series");
        // The episode match wins: Pilot is from 2008, so this airing is a repeat, airtime or not.
        assert_eq!(tags(&mut planner, prog("The Show", "20240101200000 +0000", Some("Pilot"))), xmltv::TAG_REPEAT);
        // Days without their schedule: a known series is a REPEAT.
        assert_eq!(tags(&mut planner, prog("The Show", "20240105200000 +0000", None)), xmltv::TAG_REPEAT);
        // The source's own tags stay.
        let own = xmltv::ProgInfo { tags: xmltv::TAG_LIVE, ..prog("The Show", "20240101120000 +0000", None) };
        assert_eq!(tags(&mut planner, own), 0);
        assert_eq!(planner.added.tags_schedule, 4);
        assert_eq!((planner.added.tags_new, planner.added.tags_repeat), (3, 3));
        assert_eq!((planner.added.programmes, planner.added.tagged), (8, 7), "the share tagged");
    }

    #[test]
    fn news_matches_films_and_filler() {
        let conn = db::open_memory();
        let mut cache = TmdbCache::load_for(&conn, "en-US", "US", &HashMap::new()).unwrap();
        let start = timeutil::parse_xmltv_time("20240110200000 +0000").unwrap();
        let film_key = tmdb::make_key("New Film", None, false).unwrap();
        let extra = tmdb::Extra { v: tmdb::EXTRA_VERSION, released: Some("2024-01-01".into()), ..Default::default() };
        cache.insert(film_key, TmdbInfo { found: true, media_type: "movie".into(), id: 9, imdb_checked: true, extra, ..Default::default() });
        let old_key = tmdb::make_key("Old Film", None, false).unwrap();
        let extra = tmdb::Extra { v: tmdb::EXTRA_VERSION, released: Some("1999-05-01".into()), ..Default::default() };
        cache.insert(old_key, TmdbInfo { found: true, media_type: "movie".into(), id: 8, imdb_checked: true, extra, ..Default::default() });
        let tv_key = tmdb::make_key("Known Drama", None, false).unwrap();
        cache.insert(tv_key, TmdbInfo { found: true, media_type: "tv".into(), id: 7, imdb_checked: true, extra: tmdb::Extra { v: tmdb::EXTRA_VERSION, ..Default::default() }, ..Default::default() });
        let eps = episodes::Cache::load_for(&conn, &[]).unwrap();
        let (tvm, sdb) = (tvmaze::Cache::load(&conn).unwrap(), sportsdb::Cache::load(&conn).unwrap());
        let (overrides, rules, manual) = (ChannelsFile::default(), groups::Rules::default(), HashSet::new());
        let choose = Chooser { overrides: &overrides, rules: &rules, manual_titles: &manual, horizon: None, sportsdb: false, replace: false };
        let imdb = HashMap::new();
        let sched = schedule::Schedule::default();
        let quality = HashMap::from([("A".to_string(), xmltv::TAG_HD)]);
        // The guide's first airings: the news on channel A at 20:00, the match at 20:00.
        let news = groups::normalize_words("Evening Report");
        let first_on_channel = HashMap::from([(channel_day_key("A", &news, start), (start, 2)), (channel_day_key("A", "rolling", start), (start, 8))]);
        let match_first = HashMap::from([(groups::normalize_words("Leeds v Fulham"), start)]);
        let mut planner = Planner {
            first_on_channel: &first_on_channel,
            match_first: &match_first,
            choose: &choose,
            cache: &cache,
            tvm: &tvm,
            sdb: &sdb,
            eps: &eps,
            sched: &sched,
            quality: &quality,
            genres: None,
            details: config::Details::default(),
            imdb: &imdb,
            imdb_min_votes: 0,
            added: Added::default(),
        };
        let at = |h: i64| format!("2024011{}{:02}0000 +0000", if h >= 4 { 1 } else { 0 }, (20 + h) % 24);
        let prog = |title: &str, cat: &str, h: i64| xmltv::ProgInfo {
            channel: "A".into(),
            start: at(h),
            title: Some(title.into()),
            categories: if cat.is_empty() { vec![] } else { vec![cat.to_string()] },
            ..Default::default()
        };
        let tags = |pl: &mut Planner, p: xmltv::ProgInfo| pl.plan(&p).0.tags & episodes::AIRING_TAGS;
        use xmltv::{TAG_LIVE, TAG_PREMIERE, TAG_REPEAT};
        assert_eq!(tags(&mut planner, prog("Evening Report", "News", 0)), TAG_LIVE, "news at its airtime");
        assert_eq!(tags(&mut planner, prog("Evening Report", "News", 3)), TAG_REPEAT, "the replay that night");
        assert_eq!(tags(&mut planner, prog("Rolling", "News", 3)), TAG_LIVE, "rolling news is live all day");
        assert_eq!(tags(&mut planner, prog("Leeds v Fulham", "Sports", 0)), TAG_LIVE, "a match at its airtime");
        assert_eq!(tags(&mut planner, prog("Leeds v Fulham", "Sports", 5)), TAG_REPEAT, "and its replay");
        assert_eq!(tags(&mut planner, prog("New Film", "Movie", 0)), TAG_PREMIERE, "9 days after its release");
        assert_eq!(tags(&mut planner, prog("Old Film", "Movie", 0)), 0);
        assert_eq!(tags(&mut planner, prog("Known Drama", "", 0)), TAG_REPEAT, "a series TMDB knows");
        assert_eq!(tags(&mut planner, prog("Unknown Thing", "", 0)), 0);
        let filler = planner.plan(&prog("Paid Programming", "", 0)).0;
        assert_eq!(filler.tags, 0, "filler: no tags at all, not even HD");
        assert_eq!(planner.plan(&prog("Unknown Thing", "", 0)).0.tags, xmltv::TAG_HD, "HD from the channel name");
    }

    #[test]
    fn lock_is_exclusive() {
        let dir = std::env::temp_dir().join(format!("epg-loader-lock-{}", std::process::id()));
        let first = acquire_lock(&dir).unwrap();
        assert!(first.is_some());
        assert!(acquire_lock(&dir).unwrap().is_none(), "a second build must not start");
        drop(first);
        assert!(acquire_lock(&dir).unwrap().is_some());
        std::fs::remove_dir_all(&dir).ok();
    }
}
