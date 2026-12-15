//! `epg-loader check`: connection tests for Settings › Advanced and the Guides page. Prints JSON.
//! Never includes the TMDB key or the source URL in its output.

use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use crate::{db, source, timeutil, tmdb, xmltv};

fn result(ok: bool, detail: impl Into<String>) -> Value {
    json!({ "ok": ok, "detail": detail.into() })
}

/// Is it XMLTV, and how much of it?
fn look_at(feed: &source::Feed) -> Value {
    let size = feed.size;
    let mut head = Vec::new();
    if let Err(e) = feed.open().and_then(|r| Ok(r.take(4096).read_to_end(&mut head)?)) {
        return result(false, format!("downloaded {size} bytes but could not gunzip them: {e:#}"));
    }
    let head = String::from_utf8_lossy(&head).to_string();
    if !head.contains("<tv") {
        let preview: String = head.chars().filter(|c| !c.is_control()).take(80).collect();
        return result(false, format!("downloaded {size} bytes, but it does not look like XMLTV (starts with: {preview})"));
    }
    let count = || -> anyhow::Result<(usize, usize)> {
        let mut s = xmltv::Scanner::new(feed.open()?);
        let (mut channels, mut programmes) = (0, 0);
        while let Some(i) = s.next()? {
            match i {
                xmltv::Item::Channel(_) => channels += 1,
                xmltv::Item::Programme(_) => programmes += 1,
            }
        }
        Ok((channels, programmes))
    };
    match count() {
        Ok((channels, programmes)) => result(
            true,
            format!(
                "XMLTV{}: {} bytes, {channels} channels, {programmes} programmes",
                if feed.gzip { " (gzipped)" } else { "" },
                feed.unpacked(),
            ),
        ),
        Err(e) => result(false, format!("XMLTV, but it does not parse: {e:#}")),
    }
}

/// `source`: the guide source to test (the first guide, or --guide); None when there is no guide yet.
pub async fn run(conn: &Connection, data_dir: &Path, _output_dir: Option<&Path>, source: Option<String>) -> Value {
    let settings = db::settings(conn).unwrap_or_default();
    let get = |k: &str| settings.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    let key = std::env::var("TMDB_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .unwrap_or_else(|| get("tmdb_api_key"));
    let src = source.map(|s| s.trim().to_string()).unwrap_or_default();

    let client = match reqwest::Client::builder()
        .user_agent(concat!("epg-loader/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            let r = result(false, format!("cannot create an HTTP client: {e}"));
            return json!({ "checked_at": timeutil::now_unix(), "internet": r.clone(), "tmdb": r.clone(), "source": r });
        }
    };

    let internet = match tmdb::check_reachable(&client).await {
        Ok(code) => result(true, format!("api.themoviedb.org answered (HTTP {code})")),
        Err(e) => result(false, format!("{e:#}")),
    };

    let tmdb_key = if key.trim().is_empty() {
        result(false, "no TMDB key saved yet")
    } else {
        match tmdb::check_key(&client, key.trim()).await {
            Ok(()) => result(true, "the TMDB key works"),
            Err(e) => result(false, format!("{e:#}")),
        }
    };

    let source = if src.is_empty() {
        result(false, "no XMLTV source URL saved yet")
    } else {
        let lan = get("allow_lan_sources") == "1";
        let max_gb = get("max_source_gb").trim().parse::<u32>().ok().filter(|n| (1..=source::MAX_SOURCE_GB_MAX).contains(n)).unwrap_or(source::MAX_SOURCE_GB_DEFAULT);
        let fetched = match source::client(lan, Duration::from_secs(15), Duration::from_secs(180)) {
            Ok(c) => source::fetch(&c, &src, data_dir, lan, max_gb).await,
            Err(e) => Err(e),
        };
        match fetched {
            Err(e) => result(false, format!("{e:#}")),
            Ok(feed) => look_at(&feed),
        }
    };

    json!({
        "checked_at": timeutil::now_unix(),
        "internet": internet,
        "tmdb": tmdb_key,
        "source": source,
    })
}
