//! The Settings page (settings): artwork and info sources, channel logos,
//! schedule, users, backups and the system checks.

use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;

use super::choices;
use super::common::{settings, when_long};
use super::guides::Posted;
use super::html::{csrf_field, esc, icon, page};
use super::{auth, html_page, jobs, read_post, redirect, with_cookie, App, Ctx, Shared};
use crate::timeutil;

/// Daily backups kept: the setting backup_keep, from 1 to this.
pub const BACKUP_MAX: usize = 30;
const BACKUP_DEFAULT: usize = 5;
/// Backups you made yourself and those made before a restore: this many in all.
const OTHERS_KEEP: usize = 30;
/// Unpacked size.
const MAX_BACKUP: u64 = 256 << 20;
const BACKUP_TABLES: [&str; 4] = ["settings", "guides", "channel_overrides", "tmdb_manual"];

fn key_hint(key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    let tail: String = key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("••••{tail}")
}

fn checked(on: bool) -> &'static str {
    if on { " checked" } else { "" }
}

// ---------------------------------------------------------------- backups
//
// A backup is one gzipped JSON file in <data dir>/backups/: the settings, the
// guides, channel overrides, TMDB matches made by hand, users and the custom
// channel logos. The newest
// "backup_keep" daily ones are kept. Restoring makes a backup of the current state first.

pub struct Backup {
    pub name: String,
    pub time: i64,
    pub size: u64,
    pub reason: String,
}

fn backups_dir(app: &App) -> PathBuf {
    app.data_dir.join("backups")
}

fn custom_logos_dir(app: &App) -> PathBuf {
    app.output_dir.join("logos").join("custom")
}

/// "epgarr-20261127-151000.json.gz" or "epgarr-20261127-151000-daily.json.gz": the reason, or None.
fn backup_reason(name: &str) -> Option<String> {
    let rest = name.strip_prefix("epgarr-")?.strip_suffix(".json.gz")?;
    let b = rest.as_bytes();
    if b.len() < 15 || !b[..8].iter().all(u8::is_ascii_digit) || b[8] != b'-' || !b[9..15].iter().all(u8::is_ascii_digit) {
        return None;
    }
    match &rest[15..] {
        "" => Some("manual".into()),
        r => {
            let r = r.strip_prefix('-')?;
            (!r.is_empty() && r.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')).then(|| r.to_string())
        }
    }
}

/// Backups, newest first.
pub fn backups(app: &App) -> Vec<Backup> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(backups_dir(app)) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some(reason) = backup_reason(&name) else { continue };
            let Ok(m) = e.metadata() else { continue };
            let time = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
            out.push(Backup { name, time, size: m.len(), reason });
        }
    }
    out.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| b.name.cmp(&a.name)));
    out
}

/// A backup file from the list (never a path from the browser).
fn backup_path(app: &App, name: &str) -> Option<PathBuf> {
    backup_reason(name)?;
    let p = backups_dir(app).join(name);
    p.is_file().then_some(p)
}

fn sql_to_json(v: rusqlite::types::ValueRef) -> Value {
    use rusqlite::types::ValueRef::*;
    match v {
        Null => Value::Null,
        Integer(i) => json!(i),
        Real(f) => json!(f),
        Text(t) => json!(String::from_utf8_lossy(t)),
        Blob(b) => json!(String::from_utf8_lossy(b)),
    }
}

fn json_to_sql(v: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as V;
    match v {
        Value::Null => V::Null,
        Value::Bool(b) => V::Integer(*b as i64),
        Value::Number(n) => n.as_i64().map(V::Integer).unwrap_or_else(|| V::Real(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => V::Text(s.clone()),
        other => V::Text(other.to_string()),
    }
}

fn has_table(conn: &rusqlite::Connection, t: &str) -> bool {
    conn.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [t], |_| Ok(())).is_ok()
}

fn is_logo_name(name: &str) -> bool {
    match name.split_once('.') {
        Some((base, ext)) => {
            base.len() == 20
                && base.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                && ["png", "jpg", "gif", "webp"].contains(&ext)
        }
        None => false,
    }
}

/// Make a backup now. Returns the file name or an error.
pub fn backup_create(app: &App, reason: &str) -> Result<String, String> {
    let dir = backups_dir(app);
    std::fs::create_dir_all(&dir).map_err(|_| "The backups folder could not be created in the data folder.".to_string())?;
    let conn = app.db().map_err(|e| format!("The backup failed: {e}"))?;
    let mut tables = serde_json::Map::new();
    for t in BACKUP_TABLES {
        if !has_table(&conn, t) {
            continue;
        }
        let mut st = conn.prepare(&format!("SELECT * FROM {t}")).map_err(|e| format!("The backup failed: {e}"))?;
        let cols: Vec<String> = st.column_names().iter().map(|c| c.to_string()).collect();
        let rows: Vec<Value> = st
            .query_map([], |r| {
                let mut m = serde_json::Map::new();
                for (i, c) in cols.iter().enumerate() {
                    m.insert(c.clone(), sql_to_json(r.get_ref(i)?));
                }
                Ok(Value::Object(m))
            })
            .map_err(|e| format!("The backup failed: {e}"))?
            .filter_map(|r| r.ok())
            .collect();
        tables.insert(t.to_string(), Value::Array(rows));
    }
    let mut logos = serde_json::Map::new();
    if let Ok(rd) = std::fs::read_dir(custom_logos_dir(app)) {
        use base64::Engine;
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if is_logo_name(&n) {
                if let Ok(b) = std::fs::read(e.path()) {
                    logos.insert(n, json!(base64::engine::general_purpose::STANDARD.encode(b)));
                }
            }
        }
    }
    let data = json!({
        "app": super::html::APP_NAME, "format": 1, "created": timeutil::now_unix(), "reason": reason,
        "tables": tables, "users": auth::users(&app.data_dir), "logos": logos,
    });
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
    gz.write_all(data.to_string().as_bytes()).map_err(|_| "The backup could not be written.".to_string())?;
    let bytes = gz.finish().map_err(|_| "The backup could not be written.".to_string())?;
    let safe: String = reason.chars().filter(|c| c.is_ascii_lowercase() || *c == '-').collect();
    // Names are to the second: never overwrite one made in the same second.
    let mut name = String::new();
    for _ in 0..3 {
        let stamp = jiff::Timestamp::now().to_zoned(jiff::tz::TimeZone::system()).strftime("%Y%m%d-%H%M%S").to_string();
        name = if reason == "manual" || safe.is_empty() { format!("epgarr-{stamp}.json.gz") } else { format!("epgarr-{stamp}-{safe}.json.gz") };
        if !dir.join(&name).exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1000));
    }
    crate::output::write_atomic(&dir.join(&name), &bytes).map_err(|_| "The backup could not be written.".to_string())?;
    prune_backups(app);
    Ok(name)
}

/// The local calendar day of a unix time.
fn day_of(t: i64) -> Option<jiff::civil::Date> {
    jiff::Timestamp::from_second(t).ok().map(|t| t.to_zoned(jiff::tz::TimeZone::system()).date())
}

fn backup_keep(app: &App) -> usize {
    settings(app).get("backup_keep").and_then(|v| v.parse().ok()).filter(|n| (1..=BACKUP_MAX).contains(n)).unwrap_or(BACKUP_DEFAULT)
}

/// Which backups (newest first) are too many: daily ones past `keep`, others past OTHERS_KEEP.
fn too_many(list: Vec<Backup>, keep: usize) -> Vec<Backup> {
    let (daily, others): (Vec<_>, Vec<_>) = list.into_iter().partition(|b| b.reason == "daily");
    daily.into_iter().skip(keep).chain(others.into_iter().skip(OTHERS_KEEP)).collect()
}

fn prune_backups(app: &App) {
    for old in too_many(backups(app), backup_keep(app)) {
        let _ = std::fs::remove_file(backups_dir(app).join(&old.name));
    }
}

/// A backup a day, always.
pub fn backup_daily(app: &App) {
    if !app.data_dir.is_dir() || !app.data_dir.join("epg.db").exists() {
        return;
    }
    // One every calendar day (checked every hour, so shortly after midnight), whatever else was backed up.
    if backups(app).iter().find(|b| b.reason == "daily").map_or(true, |b| day_of(b.time) != day_of(timeutil::now_unix())) {
        if let Err(e) = backup_create(app, "daily") {
            eprintln!("warning: daily backup: {e}");
        }
    }
}

fn read_backup(bytes: &[u8]) -> Option<Value> {
    let mut s = String::new();
    // A small file can unpack to gigabytes: stop at a size no backup has.
    flate2::read::GzDecoder::new(bytes).take(MAX_BACKUP + 1).read_to_string(&mut s).ok()?;
    if s.len() as u64 > MAX_BACKUP {
        return None;
    }
    serde_json::from_str(&s).ok()
}

/// What a backup holds: "12 settings · 3 guides · 2 users · 4 logos".
fn backup_summary(app: &App, b: &Backup) -> String {
    /// (name, size, time) and the text, of the backups looked at so far.
    static SEEN: std::sync::Mutex<Vec<((String, u64, i64), String)>> = std::sync::Mutex::new(Vec::new());
    let id = (b.name.clone(), b.size, b.time);
    if let Some((_, t)) = SEEN.lock().unwrap().iter().find(|(i, _)| *i == id) {
        return t.clone();
    }
    let t = read_summary(app, &b.name);
    let mut seen = SEEN.lock().unwrap();
    if seen.len() >= 100 {
        seen.remove(0);
    }
    seen.push((id, t.clone()));
    t
}

fn read_summary(app: &App, name: &str) -> String {
    let Some(d) = backup_path(app, name).and_then(|p| std::fs::read(p).ok()).and_then(|b| read_backup(&b)) else {
        return "unreadable".into();
    };
    let n = |t: &str| d["tables"][t].as_array().map_or(0, |a| a.len());
    let users = d["users"].as_array().map_or(0, |a| a.len());
    let logos = d["logos"].as_object().map_or(0, |a| a.len());
    format!("{} settings · {} guides · {users} users · {logos} logos", n("settings"), n("guides"))
}

/// A backup file can come from anyone: keep only what the pages themselves would
/// have accepted. Returns how many entries were left out.
fn clean_backup(d: &mut Value, data_dir: &std::path::Path) -> usize {
    let mut dropped = 0;
    let mut keep = |list: &mut Value, ok: &dyn Fn(&Value) -> bool| {
        if let Some(a) = list.as_array_mut() {
            let n = a.len();
            a.retain(|x| ok(x));
            dropped += n - a.len();
        } else {
            *list = json!([]);
        }
    };
    let text = |v: &Value| -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        }
    };
    keep(&mut d["tables"]["settings"], &|r| setting_ok(&text(&r["key"]), &text(&r["value"])));
    keep(&mut d["tables"]["guides"], &|r| {
        // Private addresses are refused when the guide is built, unless allowed here.
        super::guides::check_source(&text(&r["source_url"]), data_dir, true).is_none()
            && super::guides::check_name(&text(&r["name"])).is_none()
            && !text(&r["slug"]).is_empty()
            && r["id"].as_i64().is_some_and(|i| i > 0)
            && (r["logo_country"].is_null() || choices::is_logo_country(&text(&r["logo_country"])))
            && (r["days"].is_null() || r["days"].as_i64().is_some_and(|n| (0..=60).contains(&n)))
            && (r["refresh_hours"].is_null() || r["refresh_hours"].as_f64().is_some_and(|h| (0.5..=168.0).contains(&h)))
    });
    keep(&mut d["tables"]["channel_overrides"], &|r| {
        let u = text(&r["logo_url"]);
        super::logo::valid_channel(&text(&r["channel_id"])) && (u.is_empty() || super::logo::valid_url(&u)) && text(&r["group_name"]).len() <= 100
    });
    keep(&mut d["tables"]["tmdb_manual"], &|r| {
        let p = text(&r["poster_path"]);
        let service = text(&r["service"]);
        ["movie", "tv", "sports", "team"].contains(&text(&r["media_type"]).as_str())
            && (r["service"].is_null() || super::identify::SERVICES.iter().any(|(i, _)| *i == service))
            && (r["imdb_id"].is_null() || text(&r["imdb_id"]).bytes().all(|c| c.is_ascii_alphanumeric()))
            && r["tmdb_id"].as_i64().is_some_and(|i| i > 0)
            && (p.is_empty() || crate::source::is_web_link(&p) || (p.starts_with('/') && p.len() < 200 && p.bytes().all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))))
    });
    keep(&mut d["users"], &|u| {
        let h = text(&u["hash"]);
        auth::check_username(&text(&u["username"])).is_none()
            && ["admin", "viewer"].contains(&text(&u["role"]).as_str())
            && h.len() == 60
            && h.starts_with("$2")
    });
    dropped
}

/// EPGarr's address for media servers: empty, or http(s)://host[:port][/path].
fn address_ok(v: &str) -> bool {
    v.is_empty()
        || (v.len() <= 200
            && (v.starts_with("http://") || v.starts_with("https://"))
            && !v.ends_with('/')
            && !v.chars().any(|c| c.is_whitespace() || c.is_control() || "\"'<>\\{}|^`".contains(c))
            && reqwest::Url::parse(v).is_ok_and(|u| u.host_str().is_some_and(|h| !h.is_empty()) && u.query().is_none() && u.fragment().is_none()))
}

/// May this setting have this value?
fn setting_ok(key: &str, value: &str) -> bool {
    // The other Local Lineup tabs: lineup_zip_2 and so on, checked like lineup_zip.
    if let Some((base, n)) = key.rsplit_once('_') {
        if base.starts_with("lineup_") && base != "lineup_stream" && n.parse::<u32>().is_ok_and(|n| (2..=10).contains(&n)) {
            return setting_ok(base, value);
        }
    }
    match key {
        "tmdb_api_key" => value.is_empty() || valid_key(value),
        "language" => choices::is_language(value),
        "rating_country" => choices::is_rating_country(value),
        "logo_country" => choices::is_logo_country(value),
        "backup_keep" => value.parse::<usize>().is_ok_and(|n| (1..=BACKUP_MAX).contains(&n)),
        "refresh_hours" => value.parse::<f64>().is_ok_and(|h| (0.5..=168.0).contains(&h)),
        "max_source_gb" => value.parse::<u32>().is_ok_and(|n| (1..=crate::source::MAX_SOURCE_GB_MAX).contains(&n)),
        "logo_source" => ["iptv-org", "off"].contains(&value),
        "tmdb_background" | "imdb_ratings" | "replace_source" | "tvmaze" | "genres" | "sportsdb" | "update_check" | "setup_done" => ["0", "1"].contains(&value),
        k if crate::config::DETAIL_KEYS.iter().any(|(d, _)| *d == k) => ["0", "1"].contains(&value),
        "sd_username" => value.len() <= 80 && !value.chars().any(char::is_control),
        "sd_password" => value.is_empty() || (value.len() == 40 && value.bytes().all(|c| c.is_ascii_hexdigit())),
        "sd_days" => value.parse::<u32>().is_ok_and(|n| (1..=21).contains(&n)),
        "lineup_stream" => value.len() <= 300 && !value.chars().any(char::is_control),
        "public_address" => address_ok(value),
        "lineup_zip" => value.is_empty() || (value.len() == 5 && value.bytes().all(|c| c.is_ascii_digit())),
        "lineup_radius" => value.parse::<u32>().is_ok_and(|n| (10..=200).contains(&n)),
        "lineup_national" => ["0", "1"].contains(&value),
        "lineup_provider" | "lineup_skip" => value.len() <= 20_000 && !value.chars().any(char::is_control),
        "lineup_matches" | "lineup_numbers" => value.len() <= 300_000 && serde_json::from_str::<HashMap<String, String>>(value).is_ok(),
        "sportsdb_key" => value.len() <= 64 && value.bytes().all(|c| c.is_ascii_alphanumeric()),
        "settings_saved_at" => value.len() <= 20 && value.bytes().all(|c| c.is_ascii_digit()),
        // Nothing else is set on the pages (e.g. addresses the program fetches lists from).
        _ => false,
    }
}

/// Restore a backup (from the list or an uploaded file). Returns "" or an error.
fn backup_restore(app: &App, gz: &[u8]) -> String {
    let Some(d) = read_backup(gz).filter(|d| d["format"].as_i64() == Some(1) && d["tables"].is_object()) else {
        return "That is not an EPGarr backup.".into();
    };
    let mut d = d;
    let dropped = clean_backup(&mut d, &app.data_dir);
    // A backup cannot turn this on: it stays as it is here.
    let lan = settings(app).get("allow_lan_sources").cloned().unwrap_or_default();
    if let Err(e) = backup_create(app, "before-restore") {
        return format!("Not restored: the current state could not be backed up first ({e})");
    }
    let r = (|| -> anyhow::Result<()> {
        let mut conn = app.db()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for t in BACKUP_TABLES {
            let Some(rows) = d["tables"][t].as_array() else { continue };
            if !has_table(&tx, t) {
                continue;
            }
            let cols: Vec<String> = {
                let mut st = tx.prepare(&format!("PRAGMA table_info({t})"))?;
                let v = st.query_map([], |r| r.get::<_, String>(1))?.filter_map(|r| r.ok()).collect();
                v
            };
            tx.execute(&format!("DELETE FROM {t}"), [])?;
            for row in rows {
                let Some(obj) = row.as_object() else { continue };
                let pairs: Vec<(&String, &Value)> = obj.iter().filter(|(k, _)| cols.contains(k)).collect();
                if pairs.is_empty() {
                    continue;
                }
                let names: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
                let marks = vec!["?"; names.len()].join(", ");
                let vals: Vec<rusqlite::types::Value> = pairs.iter().map(|(_, v)| json_to_sql(v)).collect();
                tx.execute(&format!("INSERT INTO {t} ({}) VALUES ({marks})", names.join(", ")), rusqlite::params_from_iter(vals))?;
            }
        }
        // File names always come from the guide's name, never from the backup.
        tx.execute("INSERT OR REPLACE INTO settings (key, value) VALUES ('allow_lan_sources', ?1)", [if lan == "1" { "1" } else { "0" }])?;
        tx.execute("UPDATE guides SET output_slug = NULL", [])?;
        crate::db::sync_slugs(&tx)?;
        tx.commit()?;
        Ok(())
    })();
    if let Err(e) = r {
        return format!("Restoring failed, nothing was changed: {e}");
    }
    if dropped > 0 {
        println!("Restoring a backup: {dropped} entries were not valid and were left out");
    }
    // Only when someone can still log in as an admin with them.
    if let Ok(users) = serde_json::from_value::<Vec<auth::User>>(d["users"].clone()) {
        if users.iter().any(|u| u.role == "admin" && !u.disabled) {
            let _ = auth::save_users(&app.data_dir, &users);
        }
    }
    if let Some(logos) = d["logos"].as_object() {
        use base64::Engine;
        let dir = custom_logos_dir(app);
        if std::fs::create_dir_all(&dir).is_ok() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    if is_logo_name(&e.file_name().to_string_lossy()) {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
            for (name, b64) in logos {
                if is_logo_name(name) {
                    if let Ok(b) = base64::engine::general_purpose::STANDARD.decode(b64.as_str().unwrap_or("")) {
                        let _ = std::fs::write(dir.join(name), b);
                    }
                }
            }
        }
    }
    super::forget_fixed_address();
    String::new()
}

// ---------------------------------------------------------------- system checks

fn writable(dir: &std::path::Path) -> bool {
    let t = dir.join(format!(".write-test-{}", std::process::id()));
    let ok = std::fs::write(&t, b"x").is_ok();
    let _ = std::fs::remove_file(&t);
    ok
}

/// What Settings › Advanced shows: (title, ok|warn|fail, detail).
fn system_checks(app: &App) -> Vec<(String, &'static str, String)> {
    let mut c = Vec::new();
    let schema = app.db().ok().and_then(|conn| crate::db::schema_version(&conn).ok()).unwrap_or(0);
    c.push(("Program".into(), "ok", format!("epg-loader {} · database schema {schema}", env!("CARGO_PKG_VERSION"))));
    let sched = super::SCHEDULER_RUNNING.load(std::sync::atomic::Ordering::Relaxed);
    c.push((
        "Scheduler".into(),
        if sched { "ok" } else { "fail" },
        if sched { "running: guides are rebuilt on their schedule".into() } else { "not running: restart the container".into() },
    ));
    let d = app.data_dir.display().to_string();
    let w = writable(&app.data_dir);
    c.push(("Data volume".into(), if w { "ok" } else { "fail" }, if w { d } else { format!("{d} is not writable") }));
    if let Some(j) = std::fs::read(app.data_dir.join("check.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
        for (k, label) in [("internet", "Internet"), ("tmdb", "TMDB key"), ("source", "First guide source")] {
            if let Some(x) = j.get(k).filter(|x| x.is_object()) {
                let ok = x["ok"].as_bool().unwrap_or(false);
                c.push((label.into(), if ok { "ok" } else { "fail" }, x["detail"].as_str().unwrap_or("").to_string()));
            }
        }
    }
    c
}

// ---------------------------------------------------------------- page

pub async fn page_get(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let ctx = app.ctx(&headers);
    if ctx.user.is_none() {
        return auth::login_page(&app, &ctx, "settings");
    }
    if !ctx.admin {
        return super::viewer_home(&ctx);
    }
    if let Some(name) = q.get("backup") {
        return download(&ctx, &app, name);
    }
    backup_daily(&app);
    let old = app.take_old(&ctx);
    let s = settings(&app);
    let v = |k: &str, d: &str| -> String { old.get(k).or_else(|| s.get(k)).cloned().unwrap_or_else(|| d.to_string()) };
    let on = |k: &str, d: &str, off: &str| v(k, d) != off;
    let csrf = csrf_field(&ctx);
    let saved_key = s.get("tmdb_api_key").cloned().unwrap_or_default();
    let me = ctx.user.clone().unwrap_or_default();

    let key_part = if saved_key.is_empty() {
        r#"<p class="hint">Free at themoviedb.org. Without it, no posters or ratings are added from TMDB.</p>"#.to_string()
    } else {
        r#"<label class="check"><input type="checkbox" name="clear_key" value="1"> Remove the saved key (turns TMDB lookups off)</label>"#.to_string()
    };
    let key_ph = if saved_key.is_empty() {
        "Paste a v3 API key or v4 read access token".to_string()
    } else {
        format!("Saved key {} · leave blank to keep it", key_hint(&saved_key))
    };

    let my_user = auth::users(&app.data_dir).into_iter().find(|u| u.username.eq_ignore_ascii_case(&me));
    let my_2fa_on = my_user.as_ref().is_some_and(super::mfa::enabled);
    let my_2fa_text = match my_user.as_ref() {
        Some(u) if super::mfa::enabled(u) => {
            let what = match (u.totp.is_some(), !u.passkeys.is_empty()) {
                (true, true) => format!("On: authenticator app and {} security key{}.", u.passkeys.len(), if u.passkeys.len() == 1 { "" } else { "s" }),
                (true, false) => "On: authenticator app.".to_string(),
                _ => format!("On: {} security key{} or passkey{}.", u.passkeys.len(), if u.passkeys.len() == 1 { "" } else { "s" }, if u.passkeys.len() == 1 { "" } else { "s" }),
            };
            format!(r#"<span class="pill pill-ok">On</span> <span class="muted">{}</span>"#, esc(&what))
        }
        _ => r#"<span class="pill pill-off">Off</span> <span class="muted">Protect your login with an authenticator app or a security key or passkey.</span>"#.to_string(),
    };
    let user_rows: String = auth::users(&app.data_dir)
        .iter()
        .map(|u| {
            let is_me = u.username.eq_ignore_ascii_case(&me);
            let name = esc(&u.username);
            let actions = if is_me {
                String::new()
            } else {
                let confirm = esc(&format!("Delete the user {}?", u.username));
                format!(
                    r#"<button class="ghost" form="user-role" name="username" value="{name}" title="{rt}">{rl}</button><button class="ghost" form="user-toggle" name="username" value="{name}">{t}</button><button class="ghost danger-text" form="user-delete" name="username" value="{name}" data-confirm="{confirm}">Delete</button>"#,
                    t = if u.disabled { "Enable" } else { "Disable" },
                    rl = if u.role == "admin" { "Make viewer" } else { "Make admin" },
                    rt = if u.role == "admin" { "Viewers only see the TV Guide and cannot change anything" } else { "Admins can change everything" },
                )
            };
            let mfa = if super::mfa::enabled(u) {
                format!(
                    r#"<button class="ghost" form="user-2fa" name="username" value="{name}" data-confirm="{c}" title="Turn off two-factor sign-in, e.g. when the phone or key is lost">Reset 2FA</button>"#,
                    c = esc(&format!("Turn off two-factor sign-in for {}? They can then log in with the password only.", u.username))
                )
            } else {
                String::new()
            };
            format!(
                r#"<tr><td><strong>{name}</strong>{you}</td><td>{role}</td><td>{last}</td><td>{fa}</td><td>{status}</td><td class="row-actions"><button type="button" class="ghost" data-pw="{name}">Change password</button>{mfa}{actions}</td></tr>"#,
                fa = if super::mfa::enabled(u) { format!(r#"<span class="pill pill-ok">{}</span>"#, super::mfa::summary(u)) } else if is_me { r#"<a href="account">Set up</a>"#.into() } else { r#"<span class="muted">Off</span>"#.into() },
                you = if is_me { r#" <span class="muted">(you)</span>"# } else { "" },
                role = if u.role == "admin" { "Admin" } else { "Viewer" },
                last = if u.last_login > 0 { esc(&when_long(u.last_login)) } else { r#"<span class="muted">never</span>"#.into() },
                status = if u.disabled { r#"<span class="pill pill-off">Disabled</span>"# } else { r#"<span class="pill pill-ok">Active</span>"# },
            )
        })
        .collect();

    let bks = backups(&app);
    let bk_table = if bks.is_empty() {
        r#"<p class="muted">No backups yet.</p>"#.to_string()
    } else {
        let rows: String = bks
            .iter()
            .map(|b| {
                let n = esc(&b.name);
                format!(
                    r#"<tr><td>{when}</td><td>{made}</td><td class="muted">{sum}</td><td class="num">{kb} KB</td><td class="row-actions"><a class="button ghost" href="settings?backup={url}">Download</a><button class="ghost" form="bk-restore" name="name" value="{n}">Restore</button><button class="ghost danger-text" form="bk-delete" name="name" value="{n}">Delete</button></td></tr>"#,
                    when = esc(&when_long(b.time)),
                    made = esc(if b.reason == "before-restore" { "before a restore" } else { &b.reason }),
                    sum = esc(&backup_summary(&app, b)),
                    kb = super::common::num(((b.size as f64) / 1024.0).round() as i64),
                    url = super::tv::url_encode(&b.name),
                )
            })
            .collect();
        format!(r#"<div class="table-scroll"><table class="compact bk-table"><thead><tr><th>When</th><th>Made</th><th>Contains</th><th class="num">Size</th><th></th></tr></thead><tbody>{rows}</tbody></table></div>"#)
    };

    let checks = system_checks(&app);
    let bad = checks.iter().filter(|c| c.1 == "fail").count();
    let check_items: String = checks
        .iter()
        .map(|(t, st, d)| format!(r#"<li><span class="dot {st}"></span><strong>{}</strong> <span class="muted">{}</span></li>"#, esc(t), esc(d)))
        .collect();
    let schema = app.db().ok().and_then(|c| crate::db::schema_version(&c).ok()).unwrap_or(0);
    let program = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "missing".into());

    let body = format!(
        r##"<form method="post" id="user-add" autocomplete="off">{csrf}<input type="hidden" name="action" value="add_user"></form>
<form method="post" id="user-setpw" autocomplete="off">{csrf}<input type="hidden" name="action" value="set_password"></form>
<form method="post" id="user-role">{csrf}<input type="hidden" name="action" value="set_role"></form>
<form method="post" id="user-toggle">{csrf}<input type="hidden" name="action" value="toggle_user"></form>
<form method="post" id="user-delete">{csrf}<input type="hidden" name="action" value="delete_user"></form>
<form method="post" id="user-2fa">{csrf}<input type="hidden" name="action" value="reset_2fa"></form>
<form method="post" id="bk-create">{csrf}<input type="hidden" name="action" value="backup_create"></form>
<form method="post" id="bk-restore" data-confirm="Restore this backup? Your current settings, guides, users and custom logos are backed up first, then replaced.">{csrf}<input type="hidden" name="action" value="backup_restore"></form>
<form method="post" id="bk-delete" data-confirm="Delete this backup?">{csrf}<input type="hidden" name="action" value="backup_delete"></form>
<form method="post" id="bk-upload" enctype="multipart/form-data" data-confirm="Restore from this file? Your current state is backed up first.">{csrf}<input type="hidden" name="action" value="backup_upload"></form>
<form method="post" autocomplete="off" id="settings-form" class="set-top">{csrf}<input type="hidden" name="action" value="save_settings">
{tabs_nav}
<div class="set-panels">
<section class="card set-panel" id="artwork"><h2>Artwork &amp; info</h2>
<label for="tmdb_api_key">TMDB API key or read access token</label>
<div class="url-box"><input type="password" id="tmdb_api_key" name="tmdb_api_key" value="" autocomplete="new-password" placeholder="{key_ph}"><a class="button secondary key-link" href="{tmdb_url}" target="_blank" rel="noopener">Get a free key ↗</a></div>
{key_part}
<label for="sportsdb_key">TheSportsDB API key</label>
<div class="url-box"><input type="text" id="sportsdb_key" name="sportsdb_key" value="{sportsdb_key}" placeholder="123 (free test key)" autocomplete="off"><a class="button secondary key-link" href="{sports_url}" target="_blank" rel="noopener">Get your own key ↗</a></div>
<p class="hint">Leave empty to use the free key; your own key (paid, at thesportsdb.com) has higher limits.</p>
<div class="row"><div><label for="language">Language</label><select id="language" name="language">{language}</select><p class="hint">For titles and descriptions.</p></div>
<div><label for="rating_country">Rating country</label><select id="rating_country" name="rating_country">{rating_country}</select><p class="hint">Whose age ratings to use.</p></div></div>
<label class="check"><input type="checkbox" name="tmdb_background" value="1"{c_bg}> Keep looking up titles and sports matches in the background until all are done</label>
<p class="hint">Watch progress, Start or Pause on the <a href="activity">Activity</a> page.</p>
<label class="check"><input type="checkbox" name="imdb_ratings" value="1"{c_imdb}> Add IMDb star ratings (e.g. 7.8/10) to matched programmes</label>
<p class="hint">IMDb data is for personal, non-commercial use.</p>
<label class="check"><input type="checkbox" name="replace_source" value="1"{c_replace}> Look up every programme and use what the services find, even when the source has its own poster or rating</label>
<p class="hint">Off: only what the source is missing is filled in. The source's own descriptions and categories are always kept.</p>
<label class="check"><input type="checkbox" name="tvmaze" value="1"{c_tvmaze}> Use TVmaze for series TMDB has no match or poster for, and episode dates (NEW, REPEAT, PREMIERE)</label>
<p class="hint">Free, no key needed.</p>
<label class="check"><input type="checkbox" name="genres" value="1"{c_genres}> Add genres from the lookups (Thriller, Crime, …) as extra categories</label>
<p class="hint">From TMDB, and TVmaze for series, in the language above. The main group stays as it is; genres the source already has are not added again.</p>
<fieldset class="details-box"><legend>Programme details to fill in where the guide has none</legend>
{details}</fieldset>
<p class="hint">From TMDB, and TVmaze for series. The episode's details need TVmaze, and are added when the episode is known (by its number, its title or its description).</p>
<label class="check"><input type="checkbox" name="sportsdb" value="1"{c_sports}> Use TheSportsDB for sports matches: posters, and LIVE at kick-off</label>
<p class="hint">Uses the TheSportsDB key above.</p>
</section>
<section class="card set-panel" id="logos"><h2>Channel logos</h2>
<p class="hint mt0">Logos already in your source are always kept.</p>
<label class="check"><input type="checkbox" name="logo_source" value="1"{c_logo}> Fill in missing logos from tv-logos, then iptv-org</label>
<label for="logo_country">Default logo country</label>
<select id="logo_country" name="logo_country">{logo_country}</select>
<p class="hint">Used when a channel id has no country.</p>
</section>
<section class="card set-panel" id="lineups"><h2>Schedules Direct &amp; lineups</h2>
<p class="hint mt0">For <a href="lineup">Local Lineup</a>. Over-the-air stations come from the FCC and need nothing here.</p>
<h3 class="adv-h">Schedules Direct</h3>
<p class="hint mt0">Optional: a paid account at <a href="https://www.schedulesdirect.org/" target="_blank" rel="noopener">schedulesdirect.org</a> gives the exact cable, satellite and antenna lineups of your zip code, and guides from them (and from a Gracenote-ID file). Nothing from it is stored: it is downloaded when a lineup is shown or a guide is built.</p>
<div class="row"><div><label for="sd_username">Username</label><input type="text" id="sd_username" name="sd_username" value="{sd_user}" maxlength="80" autocomplete="off"></div>
<div><label for="sd_password_new">Password</label><input type="password" id="sd_password_new" name="sd_password_new" autocomplete="new-password" placeholder="{sd_ph}"><p class="hint">Only a hash of it is saved, as Schedules Direct asks.</p></div>
<div><label for="sd_days">Days to download</label><input type="number" id="sd_days" name="sd_days" min="1" max="21" value="{sd_days}" class="short"><p class="hint">For guides from Schedules Direct, 1 to 21.</p></div></div>
{sd_clear}
<h3 class="adv-h">Export</h3>
<label for="lineup_stream">Stream address for the M3U</label>
<input type="text" id="lineup_stream" name="lineup_stream" value="{lineup_stream}" maxlength="300">
<p class="hint">Made for each channel. {{number}} is the channel number, also {{callsign}}, {{id}} (e.g. WGNTV.us), {{station}} (Gracenote id) and {{name}}. The default fits an HDHomeRun. Channels from a Gracenote-ID file with their own address keep it.</p>
</section>
<section class="card set-panel" id="users"><h2>Users</h2>
<div class="my-2fa"><div><h3 class="adv-h">Your two-factor sign-in</h3><p class="mt0">{my_2fa}</p></div><a class="button{my_2fa_cls}" href="account">{my_2fa_btn}</a></div>
<h3 class="adv-h">All users</h3>
<div class="table-scroll"><table class="compact users-table"><thead><tr><th>Username</th><th>Role</th><th>Last login</th><th title="Two-factor sign-in">2FA</th><th>Status</th><th></th></tr></thead><tbody data-live="users">{user_rows}</tbody></table></div>
<div class="user-pw" id="user-pw" hidden><h3 class="adv-h">Change password for <span id="user-pw-name"></span></h3>
<input form="user-setpw" type="hidden" name="username" id="user-pw-user">
<div class="row"><div><label for="upw1">New password</label><input form="user-setpw" type="password" id="upw1" name="new_password" autocomplete="new-password" minlength="8"><p class="hint">At least 8 characters.</p></div>
<div><label for="upw2">Repeat it</label><input form="user-setpw" type="password" id="upw2" name="confirm_password" autocomplete="new-password"></div></div>
<div class="form-actions"><button form="user-setpw">Save password</button><button type="button" class="ghost" id="user-pw-cancel">Cancel</button></div></div>
<h3 class="adv-h">Add a user</h3>
<div class="row"><div><label for="nu-name">Username</label><input form="user-add" type="text" id="nu-name" name="username" maxlength="32" autocomplete="off"><p class="hint">Letters, digits, dots, dashes or underscores.</p></div>
<div><label for="nu-pw1">Password</label><input form="user-add" type="password" id="nu-pw1" name="new_password" autocomplete="new-password" minlength="8"><p class="hint">At least 8 characters.</p></div>
<div><label for="nu-pw2">Repeat it</label><input form="user-add" type="password" id="nu-pw2" name="confirm_password" autocomplete="new-password"></div><div><label for="nu-role">Role</label><select form="user-add" id="nu-role" name="role"><option value="viewer">Viewer: TV Guide only</option><option value="admin">Admin: can change everything</option></select></div></div>
<div class="form-actions"><button form="user-add">Add user</button></div>
</section>
<section class="card set-panel" id="backups"><div class="hero-head"><h2>Backups</h2><div class="head-actions"><button form="bk-create">Back up now</button><label class="button secondary bk-upload">Restore from a file…<input form="bk-upload" type="file" name="file" accept=".gz,application/gzip" data-autosubmit></label></div></div>
<p class="hint mt0">Settings, guides, channel overrides, your TMDB matches, users and custom logos. One is made every day automatically, and before every restore. Yours and those made before a restore are kept too, the newest {others}.</p>
<label for="backup_keep">Daily backups to keep</label>
<input type="number" id="backup_keep" name="backup_keep" min="1" max="{bmax}" step="1" value="{keep}" required class="short">
<p class="hint">1 to {bmax}. When there are more, the oldest daily backups are deleted.</p>
<div data-live="backups">{bk_table}</div>
</section>
<section class="card set-panel" id="display"><h2>Display</h2>
<div class="text-size"><label for="text-size-range">Text and button size <output for="text-size-range">100%</output></label><div class="text-size-row"><span class="text-size-a" aria-hidden="true">A</span><input type="range" id="text-size-range" form="text-size-none" min="80" max="140" step="5" value="100"><span class="text-size-a big" aria-hidden="true">A</span><button type="button" class="ghost text-size-reset">Reset to 100%</button></div><p class="hint">Makes text and buttons on every page smaller or larger, at once. Kept in this browser: each browser and device has its own, and it needs no Save.</p></div>
</section>
<section class="card set-panel" id="advanced"><h2>Advanced</h2>
<div class="hero-head"><h3 class="adv-h">Program</h3><div class="head-actions"><span class="muted" id="upd-result" role="status"></span><button type="button" class="secondary" id="upd-now">Check now</button></div></div>
<dl><dt>Version</dt><dd>EPGarr {version} (Docker image)</dd><dt>Database schema</dt><dd>{schema}</dd></dl>
<p class="hint">To update: docker compose pull, then docker compose up -d. Your data in /data stays.</p>
<label class="check"><input type="checkbox" name="update_check" value="1"{c_update}> Check GitHub for new versions</label>
<p class="hint">Every hour and when someone logs in. When a newer version is out, the version at the bottom of the menu lights up. Only the version number is fetched; nothing is sent.</p>
<details class="adv-checks" id="adv-checks"{open}><summary>System checks · <span class="{bad_cls}" data-live="chk-n">{bad_text}</span></summary><ul class="adv-check-list" data-live="chk">{check_items}</ul></details>
<h3 class="adv-h">Address</h3>
<label for="public_address">EPGarr's address for media servers</label>
<input type="text" id="public_address" name="public_address" value="{public_address}" placeholder="{address_ph}" autocomplete="off" spellcheck="false">
<p class="hint">The address your media server (Emby, Plex, Jellyfin) reaches EPGarr at, e.g. http://192.168.1.20:8080. Guide addresses, logos you set and Schedules Direct artwork are linked with it. Empty: the address this page is open at is used{detected}.</p>
<h3 class="adv-h">Schedule</h3>
<label for="refresh_hours">Rebuild guides every (hours)</label>
<input type="number" id="refresh_hours" name="refresh_hours" min="0.5" max="168" step="0.5" value="{refresh_hours}" required class="short">
<p class="hint">Default for every guide; a guide can set its own time on <a href="guides">Settings › Guides</a>.</p>
<h3 class="adv-h">Sources</h3>
<label for="max_source_gb">Largest guide source (GB)</label>
<input type="number" id="max_source_gb" name="max_source_gb" min="1" max="{gb_max}" step="1" value="{max_gb}" required class="short">
<p class="hint">A guide whose download is larger stops with an error; unpacked (gzip) it may be twice this. Default {gb_default} GB, up to {gb_max}. Larger guides need more free space in /data while they are built (the download, plus the guide file it writes), and more time: a download may take 10 minutes, or {gb_secs_per} seconds per GB above 4 GB.</p>
<label class="check"><input type="checkbox" name="allow_lan_sources" value="1"{c_lan}> Allow LAN sources</label>
<p class="hint">Off: guides are only downloaded from the internet, and addresses in your network or on this server are refused, also after a redirect. Turn it on if a source is a device at home. Guide files on the server go in /data/sources.</p>
<h3 class="adv-h">Folders in the container</h3>
<dl><dt>Data volume</dt><dd><code>{data_dir}</code></dd><dt>Guide files</dt><dd><code>{guide_dir}</code></dd><dt>Program</dt><dd><code>{program}</code></dd></dl>
</section>
</div>
<div class="save-bar" id="save-bar" hidden><span>You have unsaved changes.</span><button type="button" class="ghost" id="discard">Discard</button><button type="submit">Save settings</button></div>
</form>
{sig}<script src="assets/page-settings.js?v={version}"></script>"##,
        tabs_nav = tabs_nav(""),
        my_2fa = my_2fa_text,
        my_2fa_cls = if my_2fa_on { " secondary" } else { "" },
        my_2fa_btn = if my_2fa_on { "Manage two-factor sign-in" } else { "Set up two-factor sign-in" },
        sd_user = esc(&v("sd_username", "")),
        sd_ph = if s.get("sd_password").is_some_and(|p| !p.is_empty()) { "Saved · leave blank to keep it" } else { "" },
        sd_clear = if s.get("sd_password").is_some_and(|p| !p.is_empty()) { r#"<label class="check"><input type="checkbox" name="clear_sd" value="1"> Remove the saved account</label>"# } else { "" },
        sd_days = esc(&v("sd_days", "7")),
        lineup_stream = esc(&v("lineup_stream", crate::lineup::DEFAULT_STREAM)),
        public_address = esc(&v("public_address", "")),
        address_ph = esc(&super::base_url(&headers)),
        detected = s.get("own_address").filter(|a| !a.is_empty()).map(|a| format!(" (last opened at {})", esc(a))).unwrap_or_default(),
        // Other settings were saved elsewhere: show those.
        sig = super::common::live_sig(s.iter().filter(|(k, _)| k.as_str() != "settings_saved_at").collect::<std::collections::BTreeMap<_, _>>()),
        key_ph = esc(&key_ph),
        language = choices::language_options(&v("language", "en-US")),
        rating_country = choices::rating_country_options(&v("rating_country", "US")),
        c_bg = checked(on("tmdb_background", "1", "0")),
        c_imdb = checked(on("imdb_ratings", "1", "0")),
        c_tvmaze = checked(on("tvmaze", "1", "0")),
        c_genres = checked(on("genres", "1", "0")),
        details = crate::config::DETAIL_KEYS
            .iter()
            .map(|(k, label)| format!(r#"<label class="check"><input type="checkbox" name="{k}" value="1"{}> {}</label>"#, checked(on(k, "1", "0")), esc(label)))
            .collect::<Vec<_>>()
            .join("\n"),
        c_replace = checked(on("replace_source", "1", "0")),
        c_sports = checked(on("sportsdb", "1", "0")),
        tmdb_url = super::dash::TMDB_KEY_URL,
        sports_url = super::dash::SPORTSDB_KEY_URL,
        sportsdb_key = esc(&v("sportsdb_key", "")),
        c_logo = checked(on("logo_source", "iptv-org", "off")),
        c_lan = checked(v("allow_lan_sources", "0") == "1"),
        c_update = checked(on("update_check", "1", "0")),
        logo_country = choices::logo_country_options(&v("logo_country", "us"), None),
        refresh_hours = esc(&v("refresh_hours", "12")),
        max_gb = esc(&v("max_source_gb", &crate::source::MAX_SOURCE_GB_DEFAULT.to_string())),
        gb_max = crate::source::MAX_SOURCE_GB_MAX,
        gb_default = crate::source::MAX_SOURCE_GB_DEFAULT,
        gb_secs_per = 150,
        keep = esc(&v("backup_keep", &BACKUP_DEFAULT.to_string())),
        others = OTHERS_KEEP,
        bmax = BACKUP_MAX,
        version = env!("CARGO_PKG_VERSION"),
        open = if bad > 0 { " open" } else { "" },
        bad_cls = if bad > 0 { "bad-text" } else { "ok-text" },
        bad_text = if bad > 0 { format!("{bad} problem{}", if bad > 1 { "s" } else { "" }) } else { "All good".into() },
        data_dir = esc(&app.data_dir.display().to_string()),
        guide_dir = esc(&format!("{}/", app.output_dir.join("guides").display())),
        program = esc(&program),
    );
    html_page(&ctx, page(&ctx, "settings", "Settings", "", &body))
}

/// The Settings sections, as tabs across the top; they switch in place.
/// The Settings tabs. Guides is its own page (guides) with the same tabs on top; `on` is
/// "guides" there, so its tab is lit. The others switch panels on the Settings page.
pub fn tabs_nav(on: &str) -> String {
    let guides = format!(
        r#"<a href="guides"{cur}>{}Guides</a>"#,
        icon("list"),
        cur = if on == "guides" { r#" class="active" aria-current="page""# } else { "" },
    );
    let sections = [
        ("artwork", "grid", "Artwork &amp; info"),
        ("logos", "tv", "Channel logos"),
        ("lineups", "pin", "Schedules Direct &amp; lineups"),
        ("users", "user", "Users"),
        ("backups", "history", "Backups"),
        ("display", "eye", "Display"),
        ("advanced", "settings", "Advanced"),
    ];
    let tabs: String = guides + &sections.iter().map(|(id, ic, label)| format!(r##"<a href="settings#{id}" data-tab="{id}">{}{label}</a>"##, icon(ic))).collect::<String>();
    format!(r#"<nav class="page-tabs set-tabs" aria-label="Settings sections">{tabs}</nav>"#)
}

fn download(ctx: &Ctx, app: &App, name: &str) -> Response {
    let Some(bytes) = backup_path(app, name).and_then(|p| std::fs::read(p).ok()) else {
        return with_cookie(ctx, (StatusCode::NOT_FOUND, "Backup not found.").into_response());
    };
    let mut r = bytes.into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/gzip"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    with_cookie(ctx, r)
}

fn valid_key(k: &str) -> bool {
    (16..=2048).contains(&k.len()) && k.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn save_settings(app: &Shared, ctx: &Ctx, f: &Posted) -> Response {
    let mut errors: Vec<&str> = Vec::new();
    let mut kv: Vec<(&str, String)> = Vec::new();
    let key = f.get("tmdb_api_key").trim().to_string();
    if !key.is_empty() {
        if !valid_key(&key) {
            errors.push("That does not look like a TMDB API key or read access token.");
        }
        kv.push(("tmdb_api_key", key));
    } else if f.has("clear_key") {
        kv.push(("tmdb_api_key", String::new()));
    }
    let lang = f.get("language").trim().to_string();
    if !choices::is_language(&lang) {
        errors.push("Pick a language from the list.");
    }
    kv.push(("language", lang));
    let country = f.get("rating_country").trim().to_ascii_uppercase();
    if !choices::is_rating_country(&country) {
        errors.push("Pick a rating country from the list.");
    }
    kv.push(("rating_country", country));
    let hours = f.get("refresh_hours").trim().parse::<f64>().ok();
    if !hours.is_some_and(|h| (0.5..=168.0).contains(&h)) {
        errors.push("Refresh interval must be between 0.5 and 168 hours.");
    }
    kv.push(("refresh_hours", hours.map_or("12".into(), |h| h.to_string())));
    let max_gb = f.get("max_source_gb").trim().parse::<u32>().ok();
    if !max_gb.is_some_and(|n| (1..=crate::source::MAX_SOURCE_GB_MAX).contains(&n)) {
        errors.push("Largest guide source must be a whole number of GB from 1 to 64.");
    }
    kv.push(("max_source_gb", max_gb.unwrap_or(crate::source::MAX_SOURCE_GB_DEFAULT).to_string()));
    let keep = f.get("backup_keep").trim().parse::<usize>().ok();
    if !keep.is_some_and(|n| (1..=BACKUP_MAX).contains(&n)) {
        errors.push("Daily backups to keep must be between 1 and 30.");
    }
    kv.push(("backup_keep", keep.unwrap_or(BACKUP_DEFAULT).to_string()));
    kv.push(("logo_source", if f.has("logo_source") { "iptv-org" } else { "off" }.into()));
    for k in ["tmdb_background", "imdb_ratings", "replace_source", "tvmaze", "genres", "sportsdb", "update_check", "allow_lan_sources"]
        .into_iter()
        .chain(crate::config::DETAIL_KEYS.iter().map(|(k, _)| *k))
    {
        kv.push((k, if f.has(k) { "1" } else { "0" }.into()));
    }
    let sk = f.get("sportsdb_key").trim().to_string();
    if !sk.is_empty() && !(sk.len() <= 64 && sk.bytes().all(|c| c.is_ascii_alphanumeric())) {
        errors.push("The TheSportsDB key should be letters and digits only.");
    }
    kv.push(("sportsdb_key", sk));
    let lc = f.get("logo_country").trim().to_ascii_lowercase();
    if !choices::is_logo_country(&lc) {
        errors.push("Pick a logo country from the list.");
    }
    kv.push(("logo_country", lc));
    let sd_user = f.get("sd_username").trim().to_string();
    if sd_user.len() > 80 || sd_user.chars().any(char::is_control) {
        errors.push("The Schedules Direct username is not valid.");
    }
    let sd_pw = f.get("sd_password_new");
    if f.has("clear_sd") {
        kv.push(("sd_username", String::new()));
        kv.push(("sd_password", String::new()));
        crate::lineup::Sd::forget_token();
    } else {
        kv.push(("sd_username", sd_user));
        if !sd_pw.is_empty() {
            kv.push(("sd_password", crate::lineup::sha1_hex(&sd_pw)));
            crate::lineup::Sd::forget_token();
        }
    }
    let sd_days = f.get("sd_days").trim().parse::<u32>().ok();
    if !sd_days.is_some_and(|n| (1..=21).contains(&n)) {
        errors.push("Days to download from Schedules Direct must be between 1 and 21.");
    }
    kv.push(("sd_days", sd_days.unwrap_or(7).to_string()));
    let stream = f.get("lineup_stream").trim().to_string();
    if stream.len() > 300 || stream.chars().any(char::is_control) {
        errors.push("The stream address for the M3U is too long.");
    }
    kv.push(("lineup_stream", if stream.is_empty() { crate::lineup::DEFAULT_STREAM.to_string() } else { stream }));
    let addr = f.get("public_address").trim().trim_end_matches('/').to_string();
    if !address_ok(&addr) {
        errors.push("EPGarr's address should look like http://192.168.1.20:8080 (http or https, a name or IP address, and a port if needed).");
    }
    kv.push(("public_address", addr));

    if !errors.is_empty() {
        for e in errors {
            app.flash(ctx, "error", e);
        }
        app.set_old(ctx, kv.into_iter().filter(|(k, _)| *k != "tmdb_api_key" && *k != "sd_password").map(|(k, v)| (k.to_string(), v)).collect());
        return redirect(ctx, "settings");
    }
    kv.push(("settings_saved_at", timeutil::now_unix().to_string()));
    let r = (|| -> anyhow::Result<()> {
        let mut conn = app.db()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (k, v) in &kv {
            tx.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [k, v.as_str()])?;
        }
        tx.commit()?;
        Ok(())
    })();
    match r {
        Ok(()) => {
            if let Some((_, a)) = kv.iter().find(|(k, _)| *k == "public_address") {
                super::set_fixed_address(a);
            }
            prune_backups(app);
            // Old test results no longer apply: test the new settings.
            jobs::queue_check(app);
            app.flash(ctx, "ok", "Settings saved. They apply from the next build. The TMDB key and source are being tested; see Advanced › System checks for the result.");
        }
        Err(e) => app.flash(ctx, "error", format!("Error: {e}")),
    }
    redirect(ctx, "settings")
}

/// Just the API keys (from Get started on the Dashboard). Empty fields keep what is saved.
fn save_keys(app: &Shared, ctx: &Ctx, f: &Posted) -> Response {
    let back = if f.get("back") == "index" { "./" } else { "settings#artwork" };
    let key = f.get("tmdb_api_key").trim().to_string();
    let sk = f.get("sportsdb_key").trim().to_string();
    if !key.is_empty() && !valid_key(&key) {
        app.flash(ctx, "error", "That does not look like a TMDB API key or read access token.");
        return redirect(ctx, back);
    }
    if !sk.is_empty() && !(sk.len() <= 64 && sk.bytes().all(|c| c.is_ascii_alphanumeric())) {
        app.flash(ctx, "error", "The TheSportsDB key should be letters and digits only.");
        return redirect(ctx, back);
    }
    let mut kv: Vec<(&str, String)> = Vec::new();
    if !key.is_empty() {
        kv.push(("tmdb_api_key", key));
    }
    if !sk.is_empty() {
        kv.push(("sportsdb_key", sk));
    }
    if kv.is_empty() {
        app.flash(ctx, "error", "Paste a key first.");
        return redirect(ctx, back);
    }
    let r = (|| -> anyhow::Result<()> {
        let conn = app.db()?;
        for (k, v) in &kv {
            conn.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [k, v.as_str()])?;
        }
        Ok(())
    })();
    match r {
        Ok(()) => {
            jobs::queue_check(app);
            app.flash(ctx, "ok", "Keys saved. The TMDB key is being tested; the result is in Settings › Advanced › System checks.");
        }
        Err(e) => app.flash(ctx, "error", format!("Error: {e}")),
    }
    redirect(ctx, back)
}

fn users_action(app: &Shared, ctx: &Ctx, action: &str, f: &Posted) -> Response {
    let me = ctx.user.clone().unwrap_or_default();
    let mut users = auth::users(&app.data_dir);
    let name = f.get("username").trim().to_string();
    let idx = users.iter().position(|u| u.username.eq_ignore_ascii_case(&name));
    let active_admins = users.iter().filter(|u| !u.disabled && u.role == "admin").count();
    let (pw, repeat) = (f.get("new_password"), f.get("confirm_password"));
    let mut msg = String::new();
    let mut err: String = String::new();
    if action == "add_user" {
        if let Some(e) = auth::check_username(&name) {
            err = e.into();
        } else if let Some(i) = idx {
            err = format!("There is already a user called {}.", users[i].username);
        } else if let Some(e) = auth::check_password(&pw, &repeat) {
            err = e.into();
        } else {
            match auth::hash_password(&pw) {
                Ok(hash) => {
                    users.push(auth::User { username: name.clone(), hash, role: if f.get("role") == "viewer" { "viewer".into() } else { "admin".into() }, created: timeutil::now_unix(), ..Default::default() });
                    msg = format!("{} {name} added.", if f.get("role") == "viewer" { "Viewer" } else { "Admin" });
                }
                Err(e) => err = format!("Could not set the password: {e}"),
            }
        }
    } else if let Some(i) = idx {
        if action == "reset_2fa" {
            if super::mfa::enabled(&users[i]) {
                super::mfa::reset(&mut users[i]);
                msg = format!("Two-factor sign-in is off for {}; they log in with the password only and can set it up again under their account.", users[i].username);
            } else {
                err = format!("{} has no two-factor sign-in.", users[i].username);
            }
        } else if action == "set_password" {
            if let Some(e) = auth::check_password(&pw, &repeat) {
                err = e.into();
            } else {
                match auth::hash_password(&pw) {
                    Ok(hash) => {
                        users[i].hash = hash;
                        msg = format!("Password changed for {}.", users[i].username);
                    }
                    Err(e) => err = format!("Could not set the password: {e}"),
                }
            }
        } else if users[i].username.eq_ignore_ascii_case(&me) {
            err = format!(
                "You cannot {} yourself.",
                match action { "delete_user" => "delete", "set_role" => "change the role of", _ => "disable" }
            );
        } else if users[i].role == "admin" && !users[i].disabled && active_admins <= 1 {
            err = "This is the last active admin.".into();
        } else if action == "set_role" {
            users[i].role = if users[i].role == "admin" { "viewer".into() } else { "admin".into() };
            msg = if users[i].role == "admin" {
                format!("{} is now an admin and can change everything.", users[i].username)
            } else {
                format!("{} is now a viewer: only the TV Guide, no changes.", users[i].username)
            };
        } else if action == "toggle_user" {
            users[i].disabled = !users[i].disabled;
            msg = format!(
                "{}{}",
                users[i].username,
                if users[i].disabled { " is disabled and cannot log in." } else { " is enabled again." }
            );
        } else {
            msg = format!("User {} deleted.", users[i].username);
            users.remove(i);
        }
    } else {
        err = "That user no longer exists.".into();
    }
    if err.is_empty() && auth::save_users(&app.data_dir, &users).is_err() {
        err = "Could not save the users: the data folder is not writable.".into();
    }
    if !err.is_empty() {
        app.flash(ctx, "error", err);
    } else {
        // Changing your own password keeps you logged in; other sessions of that user end.
        if action == "set_password" && name.eq_ignore_ascii_case(&me) {
            if let Some(u) = auth::find_user(&app.data_dir, &me) {
                let ctx = app.login(ctx, &u);
                app.flash(&ctx, "ok", msg);
                return redirect(&ctx, "settings#users");
            }
        }
        app.flash(ctx, "ok", msg);
    }
    redirect(ctx, "settings#users")
}

pub async fn page_post(State(app): State<Shared>, headers: HeaderMap, req: Request) -> Response {
    let ctx = app.ctx(&headers);
    if ctx.user.is_none() {
        return auth::login_page(&app, &ctx, "settings");
    }
    if !ctx.admin {
        return super::viewer_home(&ctx);
    }
    let (f, files) = read_post(req, 60 << 20).await;
    if f.get("csrf") != ctx.csrf {
        if f.get("action") == "check_update" {
            return super::json(&ctx, axum::http::StatusCode::OK, json!({ "error": "The page expired. Reload it and try again." }));
        }
        app.flash(&ctx, "error", "The form expired. Please try again.");
        return redirect(&ctx, "settings");
    }
    let action = f.get("action");
    match action.as_str() {
        "save_settings" => save_settings(&app, &ctx, &f),
        "save_keys" => save_keys(&app, &ctx, &f),
        // "Check now": the page script needs a JSON answer.
        "check_update" => super::json(&ctx, axum::http::StatusCode::OK, super::check_now(&app).await),
        // Get started: no TMDB key wanted (it can still be added in Artwork & info).
        "skip_setup" => {
            let r = app.db().and_then(|c| {
                c.execute("INSERT INTO settings (key, value) VALUES ('setup_done', '1') ON CONFLICT(key) DO UPDATE SET value = '1'", [])?;
                Ok(())
            });
            match r {
                Ok(()) => app.flash(&ctx, "ok", "Skipped. You can add a TMDB key any time in Settings › Artwork & info."),
                Err(e) => app.flash(&ctx, "error", format!("Error: {e}")),
            }
            redirect(&ctx, "./")
        }
        "add_user" | "set_password" | "toggle_user" | "delete_user" | "set_role" | "reset_2fa" => users_action(&app, &ctx, &action, &f),
        "backup_create" => {
            match backup_create(&app, "manual") {
                Ok(n) => app.flash(&ctx, "ok", format!("Backup made: {n}")),
                Err(e) => app.flash(&ctx, "error", e),
            }
            redirect(&ctx, "settings#backups")
        }
        "backup_delete" => {
            match backup_path(&app, &f.get("name")).map(std::fs::remove_file) {
                Some(Ok(())) => app.flash(&ctx, "ok", "Backup deleted."),
                _ => app.flash(&ctx, "error", "That backup could not be deleted."),
            }
            redirect(&ctx, "settings#backups")
        }
        "backup_restore" | "backup_upload" => {
            let gz = if action == "backup_restore" {
                backup_path(&app, &f.get("name")).and_then(|p| std::fs::read(p).ok()).unwrap_or_default()
            } else {
                files.get("file").map(|(_, b)| b.clone()).unwrap_or_default()
            };
            let err = if gz.is_empty() { "Choose a backup to restore.".to_string() } else { backup_restore(&app, &gz) };
            if err.is_empty() {
                app.flash(&ctx, "ok", "Backup restored. The state before it was saved as a backup too. Rebuild the guides to use it.");
            } else {
                app.flash(&ctx, "error", err);
            }
            redirect(&ctx, "settings#backups")
        }
        _ => {
            app.flash(&ctx, "error", "Unknown action.");
            redirect(&ctx, "settings")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_for_media_servers() {
        for ok in ["", "http://192.168.1.20:8080", "https://epg.example.com", "http://nas.local:8080/epgarr"] {
            assert!(address_ok(ok), "{ok}");
        }
        for bad in ["192.168.1.20:8080", "ftp://x", "http://x/", "http://a b", "http://x?y=1", "http://\"x\"", "javascript:alert(1)"] {
            assert!(!address_ok(bad), "{bad}");
        }
        assert!(setting_ok("lineup_zip_3", "60614") && !setting_ok("lineup_zip_3", "abc") && !setting_ok("lineup_stream_2", "x"));
    }

    #[test]
    fn old_daily_backups_go_the_others_stay() {
        let b = |n: i64, reason: &str| Backup { name: format!("{reason}{n}"), time: n, size: 1, reason: reason.into() };
        let mut list: Vec<Backup> = (1..=8).rev().map(|n| b(n, "daily")).collect();
        list.extend((1..=3).rev().map(|n| b(n, "manual")));
        list.sort_by(|a, b| b.time.cmp(&a.time));
        let gone: Vec<String> = too_many(list, 5).into_iter().map(|b| b.name).collect();
        assert_eq!(gone, ["daily3", "daily2", "daily1"]);
        assert!(setting_ok("max_source_gb", "4") && setting_ok("max_source_gb", "64") && !setting_ok("max_source_gb", "0") && !setting_ok("max_source_gb", "65"));
        assert!(setting_ok("backup_keep", "30") && !setting_ok("backup_keep", "31") && !setting_ok("backup_keep", "0") && !setting_ok("backup_keep", "x"));
        assert_eq!(day_of(1_000_000), day_of(1_000_001));
        assert_ne!(day_of(1_000_000), day_of(1_000_000 + 86_400));
    }


    #[test]
    fn a_tampered_backup_is_cleaned() {
        let hash = format!("$2b$10${}", "a".repeat(53));
        let mut d = json!({"format": 1, "tables": {
            "settings": [{"key": "language", "value": "fr-FR"}, {"key": "language", "value": "<b>"}, {"key": "tv_logos_raw_url", "value": "http://evil"}, {"key": "allow_lan_sources", "value": "1"},
                         {"key": "refresh_hours", "value": "0.0001"}],
            "guides": [{"id": 1, "name": "Ok", "slug": "../../etc/x", "source_url": "https://x/a.xml", "days": null},
                       {"id": 2, "name": "Bad", "slug": "b", "source_url": "/data/users.json"},
                       {"id": 3, "name": "Bad", "slug": "b", "source_url": "javascript:alert(1)"}],
            "channel_overrides": [{"channel_id": "A.us", "logo_url": "https://x/l.png", "group_name": ""}, {"channel_id": "B.us", "logo_url": "javascript:x", "group_name": ""}],
            "tmdb_manual": [{"media_type": "movie", "tmdb_id": 5, "poster_path": "/a.jpg"}, {"media_type": "x", "tmdb_id": 5},
                {"media_type": "tv", "tmdb_id": 5, "service": "tvmaze", "poster_path": "https://s/a.jpg", "imdb_id": "tt0411008"},
                {"media_type": "tv", "tmdb_id": 5, "service": "evil"}, {"media_type": "tv", "tmdb_id": 5, "poster_path": "javascript:x"}]},
            "users": [{"username": "rob", "role": "admin", "hash": hash}, {"username": "x", "role": "root", "hash": "plain"}]});
        assert_eq!(clean_backup(&mut d, std::path::Path::new("/data")), 11);
        assert_eq!(d["tables"]["settings"].as_array().unwrap().len(), 1);
        assert_eq!(d["tables"]["guides"][0]["name"], "Ok");
        assert_eq!(d["users"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_backup_that_unpacks_too_big_is_refused() {
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let block = vec![b' '; 1 << 20];
        for _ in 0..300 {
            z.write_all(&block).unwrap();
        }
        let gz = z.finish().unwrap();
        assert!(gz.len() < 4 << 20 && read_backup(&gz).is_none());
    }

    #[test]
    fn backup_names() {
        assert_eq!(backup_reason("epgarr-20261127-151000.json.gz").as_deref(), Some("manual"));
        assert_eq!(backup_reason("epgarr-20261127-151000-before-restore.json.gz").as_deref(), Some("before-restore"));
        assert_eq!(backup_reason("epgarr-2026-151000.json.gz"), None);
        assert_eq!(backup_reason("../epgarr-20261127-151000.json.gz"), None);
        assert_eq!(backup_reason("epgarr-20261127-151000-x/y.json.gz"), None);
        assert!(is_logo_name("0123456789abcdef0123.png"));
        assert!(!is_logo_name("0123456789abcdef0123.svg"));
        assert_eq!(key_hint("abcdefgh1234"), "••••1234");
    }
}
