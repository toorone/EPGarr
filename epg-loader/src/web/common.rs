//! Small helpers shared by the pages: numbers, times, guide files and status.

use axum::http::HeaderMap;
use std::collections::HashMap;

use super::App;
use crate::db;
use crate::timeutil;

/// "12,345"
pub fn num(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// "3 min ago", "in 2.5 h", "just now", "—"
pub fn ago(t: i64) -> String {
    if t <= 0 {
        return "—".into();
    }
    let d = timeutil::now_unix() - t;
    let a = d.abs();
    let s = if a < 90 {
        return "just now".into();
    } else if a < 3600 {
        format!("{} min", (a as f64 / 60.0).round() as i64)
    } else if a < 172_800 {
        format!("{:.1} h", a as f64 / 3600.0).replace(".0 h", " h")
    } else {
        format!("{} days", (a as f64 / 86_400.0).round() as i64)
    };
    if d < 0 { format!("in {s}") } else { format!("{s} ago") }
}

/// A local date and time, e.g. "Thu 27 Nov, 15:10" (in the container's time zone, TZ).
pub fn when(t: i64) -> String {
    if t <= 0 {
        return "—".into();
    }
    match jiff::Timestamp::from_second(t) {
        Ok(ts) => ts.to_zoned(jiff::tz::TimeZone::system()).strftime("%a %-d %b, %H:%M").to_string(),
        Err(_) => "—".into(),
    }
}

/// The same with the year, e.g. "Thu 27 Nov 2026, 15:10".
pub fn when_long(t: i64) -> String {
    if t <= 0 {
        return "—".into();
    }
    match jiff::Timestamp::from_second(t) {
        Ok(ts) => ts.to_zoned(jiff::tz::TimeZone::system()).strftime("%a %-d %b %Y, %H:%M").to_string(),
        Err(_) => "—".into(),
    }
}

/// "2.5" for 2.5, "6" for 6.0
pub fn hours_text(h: f64) -> String {
    let s = format!("{h:.1}");
    s.strip_suffix(".0").unwrap_or(&s).to_string()
}

pub fn settings(app: &App) -> HashMap<String, String> {
    app.db().ok().and_then(|c| db::settings(&c).ok()).unwrap_or_default()
}

pub fn default_hours(app: &App) -> f64 {
    settings(app).get("refresh_hours").and_then(|v| v.parse().ok()).filter(|h: &f64| *h > 0.0).unwrap_or(12.0)
}

/// Where a guide is served: (xml url, gz url).
pub fn guide_urls(headers: &HeaderMap, g: &db::Guide) -> (String, String) {
    let base = super::public_url(headers);
    (format!("{base}/guides/{}.xml", g.slug), format!("{base}/guides/{}.xml.gz", g.slug))
}

/// The guide's last status file (written by its build), or {}.
pub fn guide_status(app: &App, g: &db::Guide) -> serde_json::Value {
    std::fs::read(app.output_dir.join("guides").join(format!("status-{}.json", g.id)))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| serde_json::json!({}))
}

/// A short fingerprint of what a page is built from; when it changes the open
/// page reloads (live.js) instead of only swapping numbers.
pub fn live_sig(parts: impl std::hash::Hash) -> String {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut h);
    format!(r#"<i id="live-sig" hidden data-sig="{:016x}"></i>"#, h.finish())
}

pub fn st_i64(v: &serde_json::Value, k: &str) -> i64 {
    v.get(k).and_then(|x| x.as_i64()).unwrap_or(0)
}

/// The host of a source URL for display (never the full URL: it may hold a password).
pub fn source_label(src: &str) -> String {
    if src.trim().is_empty() {
        return "no source set".into();
    }
    if let Some(id) = src.strip_prefix("sd:") {
        return format!("lineup {id}");
    }
    if let Some(f) = src.strip_prefix("gn:") {
        return format!("{f}, via Schedules Direct");
    }
    match src.split_once("://") {
        Some((_, rest)) => {
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            let host = host.rsplit('@').next().unwrap_or(host);
            let host = host.split(':').next().unwrap_or(host);
            if host.is_empty() { "file on the server".into() } else { host.to_string() }
        }
        // A file on the server: its name.
        None => src.trim().rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).map_or_else(|| "file on the server".into(), String::from),
    }
}

/// Where a guide comes from, as a short tag on its card: (css kind, words).
pub fn source_kind(src: &str) -> (&'static str, &'static str) {
    let s = src.trim().to_ascii_lowercase();
    if s.starts_with("sd:") {
        ("sd", "Schedules Direct")
    } else if s.starts_with("gn:") {
        ("sd", "Gracenote IDs")
    } else if s.is_empty() {
        ("none", "No source")
    } else if s.starts_with("http://") || s.starts_with("https://") {
        let host = source_label(&s);
        let host = host.trim_start_matches("www.");
        if host.ends_with("epgshare01.online") {
            ("public", "epgshare01")
        } else if host.ends_with("iptv-epg.org") {
            ("public", "iptv-epg.org")
        } else if host.ends_with("epg.guru") {
            ("public", "epg.guru")
        } else {
            ("web", "Web address")
        }
    } else {
        ("file", "Your file")
    }
}

/// The guides being built now.
pub fn building_now(app: &App) -> Vec<i64> {
    if super::jobs::build_running(app) {
        app.db().map(|c| crate::db::building_guides(&c)).unwrap_or_default()
    } else {
        Vec::new()
    }
}

/// A guide's status as (pill class, words): the same on every page.
/// Never built, but a build was tried and failed (a source that is not found, say):
/// that is shown as a failure with its error, not as "Not built yet".
fn first_build_failed(st: &serde_json::Value) -> bool {
    st_i64(st, "last_attempt_unix") > 0
        && !st.get("ok").and_then(|x| x.as_bool()).unwrap_or(false)
        && st.get("last_error").and_then(|e| e.as_str()).is_some_and(|e| !e.starts_with("cancelled"))
}

pub fn guide_state(g: &crate::db::Guide, st: &serde_json::Value, building: &[i64]) -> (&'static str, &'static str) {
    if building.contains(&g.id) {
        ("building", "In progress")
    } else if !g.enabled {
        ("off", "Off")
    } else if st_i64(st, "built_at_unix") == 0 && !first_build_failed(st) {
        ("none", "Not built yet")
    } else if !st.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
        ("failed", "Last build failed")
    } else {
        ("ok", "Up to date")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_build_that_failed_shows_as_failed() {
        let g = crate::db::Guide {
            id: 1, name: "g".into(), slug: "g".into(), source_url: "https://x/g.xml".into(),
            days: None, refresh_hours: None, logo_country: None, enabled: true, output_slug: None,
        };
        assert_eq!(guide_state(&g, &serde_json::json!({}), &[]).0, "none");
        let not_found = serde_json::json!({"built_at_unix": 0, "ok": false, "last_attempt_unix": 5,
            "last_error": "The provider sent no guide (HTTP 404 Not Found)"});
        assert_eq!(guide_state(&g, &not_found, &[]), ("failed", "Last build failed"));
        // Cancelled before it was ever built: still simply not built.
        let cancelled = serde_json::json!({"built_at_unix": 0, "ok": false, "last_attempt_unix": 5,
            "last_error": "cancelled; the previous guide was kept"});
        assert_eq!(guide_state(&g, &cancelled, &[]).0, "none");
        assert_eq!(guide_state(&g, &not_found, &[1]).0, "building");
    }

    #[test]
    fn formats() {
        assert_eq!(num(1234567), "1,234,567");
        assert_eq!(num(12), "12");
        assert_eq!(hours_text(6.0), "6");
        assert_eq!(hours_text(2.5), "2.5");
        assert_eq!(source_label("http://user:pw@epg.example.com:8080/x.xml"), "epg.example.com");
        assert_eq!(source_label("/srv/guide.xml"), "guide.xml");
        assert_eq!(source_kind("sd:USA-IL00001-X"), ("sd", "Schedules Direct"));
        assert_eq!(source_kind("https://epgshare01.online/epgshare01/epg_ripper_US1.xml.gz").1, "epgshare01");
        assert_eq!(source_kind("http://me:pw@provider.tv/xmltv.php").1, "Web address");
        assert_eq!(source_kind("/data/sources/mine.xml").1, "Your file");
    }
}
