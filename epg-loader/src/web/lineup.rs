//! The Local Lineup page (under Guides): the channels at a zip code, how each is found
//! in your guides, and an M3U and XMLTV for them. See crate::lineup for the sources.
//!
//! Only the choices are saved (zip code, distance, provider, the channels left out).
//! Lineups are fetched when the page is shown and kept in memory for an hour.

use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use super::common::settings;
use super::html::{csrf_field, esc, page};
use super::{auth, html_page, read_post, redirect, with_cookie, Ctx, Shared};
use crate::lineup::{self, Chan, Kind, Match, SdLineup, Status};
use crate::timeutil;

const KEEP_SECS: i64 = 3600;

/// Lineups shown lately (in memory only): key → (when, channels, notes).
type Cached = (i64, Vec<Chan>, Vec<String>);
static CACHE: Mutex<Option<HashMap<String, Cached>>> = Mutex::new(None);
/// Schedules Direct lineups by zip code and account (in memory only): key → (when, account lineups, lineups at the zip code).
static SD_LISTS: Mutex<Option<HashMap<String, (i64, Vec<SdLineup>, Vec<SdLineup>)>>> = Mutex::new(None);

fn forget() {
    *CACHE.lock().unwrap() = None;
    *SD_LISTS.lock().unwrap() = None;
}

/// Lineups at a time, one per tab: as many as the Schedules Direct account may hold (4 unless it says).
static MAX_LINEUPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(4);

fn max_tabs() -> usize {
    MAX_LINEUPS.load(std::sync::atomic::Ordering::Relaxed).clamp(1, 10)
}

/// The tab from a query or form value: 1 to `max_tabs()`.
fn tab_of(v: &str) -> usize {
    v.trim().parse::<usize>().ok().filter(|t| (1..=max_tabs()).contains(t)).unwrap_or(1)
}

/// The settings of one lineup tab: tab 1 uses lineup_zip and so on, tab 2 lineup_zip_2.
const TAB_KEYS: [&str; 7] = ["lineup_zip", "lineup_radius", "lineup_provider", "lineup_national", "lineup_skip", "lineup_matches", "lineup_numbers"];

fn tab_key(tab: usize, key: &str) -> String {
    if tab <= 1 {
        key.to_string()
    } else {
        format!("{key}_{tab}")
    }
}

/// All settings, with the lineup keys of `tab` in the place of tab 1's.
fn tab_settings(app: &Shared, tab: usize) -> HashMap<String, String> {
    let mut s = settings(app);
    if tab > 1 {
        for k in TAB_KEYS {
            match s.get(&tab_key(tab, k)).cloned() {
                Some(v) => s.insert(k.to_string(), v),
                None => s.remove(k),
            };
        }
    }
    s
}

/// What is saved: zip, km, provider, national networks, channels left out.
struct Choice {
    zip: String,
    km: u32,
    provider: String,
    national: bool,
    skip: HashSet<String>,
}

fn choice(s: &HashMap<String, String>) -> Choice {
    Choice {
        zip: s.get("lineup_zip").cloned().unwrap_or_default(),
        km: s.get("lineup_radius").and_then(|v| v.parse().ok()).unwrap_or(lineup::DEFAULT_RADIUS_KM),
        provider: s.get("lineup_provider").cloned().filter(|p| !p.is_empty()).unwrap_or_else(|| "ota".into()),
        national: s.get("lineup_national").is_none_or(|v| v == "1"),
        skip: s.get("lineup_skip").and_then(|v| serde_json::from_str::<Vec<String>>(v).ok()).unwrap_or_default().into_iter().collect(),
    }
}

fn sd_account(s: &HashMap<String, String>) -> Option<(String, String)> {
    let u = s.get("sd_username").cloned().unwrap_or_default();
    let p = s.get("sd_password").cloned().unwrap_or_default();
    (!u.is_empty() && !p.is_empty()).then_some((u, p))
}

/// The Schedules Direct lineups: those in the account, and those at the zip code.
async fn sd_lists(s: &HashMap<String, String>, zip: &str) -> Result<(Vec<SdLineup>, Vec<SdLineup>), String> {
    let Some((u, p)) = sd_account(s) else { return Ok((Vec::new(), Vec::new())) };
    let key = format!("{u}:{zip}");
    let now = timeutil::now_unix();
    if let Some((at, a, z)) = SD_LISTS.lock().unwrap().as_ref().and_then(|m| m.get(&key).cloned()) {
        if now - at < KEEP_SECS {
            return Ok((a, z));
        }
    }
    let client = lineup::http_client().map_err(|e| e.to_string())?;
    let sd = lineup::Sd::login(&client, &u, &p).await.map_err(|e| format!("{e:#}"))?;
    let account = sd.account_lineups().await.map_err(|e| format!("{e:#}"))?;
    if let Some(n) = sd.max_lineups().await {
        MAX_LINEUPS.store(n.clamp(1, 10), std::sync::atomic::Ordering::Relaxed);
    }
    let at_zip = if zip.is_empty() { Vec::new() } else { sd.headends(zip).await.map_err(|e| format!("{e:#}"))? };
    SD_LISTS.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, (now, account.clone(), at_zip.clone()));
    Ok((account, at_zip))
}

/// The lineups in your Schedules Direct account, for the Add a guide dialog.
pub async fn sd_account_list(app: &Shared) -> Result<Vec<SdLineup>, String> {
    let s = settings(app);
    if sd_account(&s).is_none() {
        return Err("Add your Schedules Direct account in Settings › Schedules Direct & lineups first (a paid subscription at schedulesdirect.org). Then the lineups in it are listed here; add lineups to it on TV Guide › Local Lineup.".into());
    }
    let (account, _) = sd_lists(&s, "").await?;
    if account.is_empty() {
        return Err("Your Schedules Direct account has no lineups yet: add one on TV Guide › Local Lineup (find your zip code, choose a provider, Add to my account).".into());
    }
    Ok(account)
}

/// The channels for the saved choice, and notes about what could not be had.
async fn channels(app: &Shared, s: &HashMap<String, String>, c: &Choice) -> (Vec<Chan>, Vec<String>) {
    let key = format!("{}|{}|{}|{}", c.zip, c.km, c.provider, c.national);
    let now = timeutil::now_unix();
    if let Some((at, ch, notes)) = CACHE.lock().unwrap().as_ref().and_then(|m| m.get(&key).cloned()) {
        if now - at < KEEP_SECS {
            return (ch, notes);
        }
    }
    let mut out: Vec<Chan> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let client = match lineup::http_client() {
        Ok(c) => c,
        Err(e) => return (out, vec![e.to_string()]),
    };
    if c.provider == "ota" {
        if c.zip.is_empty() {
            return (out, notes);
        }
        match lineup::zip_location(&client, &app.data_dir, &c.zip).await {
            Ok((lat, lon)) => match lineup::ota(&client, &app.data_dir, lat, lon, c.km).await {
                Ok(v) => out.extend(v),
                Err(e) => notes.push(format!("Over the air: {e:#}")),
            },
            Err(e) => notes.push(format!("{e:#}")),
        }
    } else if let Some(id) = c.provider.strip_prefix("sd:") {
        match sd_account(s) {
            None => notes.push("Schedules Direct is not set up: add the account in Settings › Schedules Direct & lineups.".into()),
            Some((u, p)) => match lineup::Sd::login(&client, &u, &p).await {
                Err(e) => notes.push(format!("{e:#}")),
                Ok(sd) => {
                    let in_account = sd_lists(s, &c.zip).await.map(|(a, _)| a.iter().any(|l| l.id == id)).unwrap_or(false);
                    let r = if in_account { sd.lineup(id).await } else { sd.preview(id).await };
                    match r {
                        Ok(v) => out.extend(v),
                        Err(e) => notes.push(format!("{e:#}")),
                    }
                }
            },
        }
    } else if let Some(name) = c.provider.strip_prefix("gn:") {
        match lineup::id_file_path(&app.data_dir, name).and_then(|p| std::fs::read_to_string(p).ok()) {
            Some(t) => {
                let v = lineup::parse_id_file(&t);
                if v.is_empty() {
                    notes.push(format!("No channels were found in {name}. It should be an M3U with tvc-guide-stationid, or a CSV with a header row."));
                }
                out.extend(v);
            }
            None => notes.push(format!("{name} is no longer in /data/sources.")),
        }
    }
    if c.national {
        let have: HashSet<String> = out.iter().map(|c| c.tvg_id.clone()).collect();
        out.extend(lineup::national().into_iter().filter(|n| !have.contains(&n.tvg_id)));
    }
    // A tvg-id once per lineup: a second channel with the same call sign gets its number added.
    let mut seen: HashSet<String> = HashSet::new();
    for ch in &mut out {
        if ch.tvg_id.is_empty() {
            ch.tvg_id = lineup::tvg_id(&ch.name);
        }
        if !seen.insert(ch.tvg_id.clone()) && !ch.number.is_empty() {
            ch.tvg_id = format!("{}{}.us", ch.tvg_id.trim_end_matches(".us"), ch.number.replace('.', "-"));
            seen.insert(ch.tvg_id.clone());
        }
    }
    if notes.is_empty() {
        CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, (now, out.clone(), notes.clone()));
    }
    (out, notes)
}

fn guide_channels(app: &Shared) -> Vec<lineup::GuideChan> {
    let Ok(conn) = app.db() else { return Vec::new() };
    let Ok(mut st) = conn.prepare(
        "SELECT gc.guide_id, g.name, gc.pos, gc.channel_id, gc.name FROM guide_channels gc JOIN guides g ON g.id = gc.guide_id ORDER BY g.sort_order, g.id, gc.pos",
    ) else {
        return Vec::new();
    };
    st.query_map([], |r| Ok(lineup::GuideChan { guide_id: r.get(0)?, guide: r.get(1)?, pos: r.get(2)?, id: r.get(3)?, name: r.get(4)? }))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

/// Your own matches: lineup tvg-id → "guide id<TAB>channel id", or "none".
fn manual_matches(s: &HashMap<String, String>) -> HashMap<String, String> {
    s.get("lineup_matches").and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default()
}

/// A channel's match: yours if you chose one, else the one worked out.
fn find_match(ch: &Chan, index: &lineup::GuideIndex, guides: &[lineup::GuideChan], man: &HashMap<String, String>) -> Option<Match> {
    match man.get(&ch.tvg_id).map(String::as_str) {
        Some("none") => None,
        Some(v) => {
            let (gid, cid) = v.split_once('\t').unwrap_or(("", ""));
            guides
                .iter()
                .find(|g| g.guide_id.to_string() == gid && g.id == cid)
                .map(|g| Match { status: Status::Found, guide_id: g.guide_id, guide: g.guide.clone(), pos: g.pos, channel_id: g.id.clone(), channel_name: g.name.clone(), by_you: true })
                .or_else(|| index.find(ch))
        }
        None => index.find(ch),
    }
}

/// Channel numbers you typed: lineup tvg-id → number.
fn numbers(s: &HashMap<String, String>) -> HashMap<String, String> {
    s.get("lineup_numbers").and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default()
}

/// The lineup with your numbers, and each channel's match.
async fn matched(app: &Shared, s: &HashMap<String, String>, c: &Choice) -> (Vec<Chan>, Vec<Option<Match>>, Vec<String>) {
    let (mut chans, notes) = channels(app, s, c).await;
    let nums = numbers(s);
    for ch in &mut chans {
        if let Some(n) = nums.get(&ch.tvg_id) {
            ch.number = n.clone();
        }
    }
    let guides = guide_channels(app);
    let index = lineup::GuideIndex::new(&guides);
    let man = manual_matches(s);
    let matches = chans.iter().map(|ch| find_match(ch, &index, &guides, &man)).collect();
    (chans, matches, notes)
}

/// Found (yours too), fuzzy and not found.
fn counts(matches: &[Option<Match>]) -> (usize, usize, usize) {
    let count = |st: Status| matches.iter().filter(|m| m.as_ref().map(|m| m.status) == Some(st)).count();
    let (found, fuzzy) = (count(Status::Found), count(Status::Fuzzy));
    (found, fuzzy, matches.len() - found - fuzzy)
}

/// One row of the channel table.
fn row_html(ch: &Chan, m: Option<&Match>, skip: &HashSet<String>, man: &HashMap<String, String>, nums: &HashMap<String, String>) -> String {
    let id = esc(&ch.tvg_id);
    let pair = |target: &str| esc(&format!("{}\n{target}", ch.tvg_id));
    let change = |label: &str| format!(r#"<button type="button" class="ghost" data-match="{id}" data-name="{}">{label}</button>"#, esc(&ch.name));
    let undo = format!(r#"<button class="ghost" form="ln-match" name="pair" value="{}" title="Go back to the automatic match">Undo</button>"#, pair("auto"));
    let said_none = man.get(&ch.tvg_id).is_some_and(|v| v == "none");
    let (pill, what, acts) = match m {
        Some(m) if m.by_you => (r#"<span class="pill pill-ok">Matched by you</span>"#.to_string(), format!("{} · {}", m.guide, m.channel_name), format!("{}{undo}", change("Change"))),
        Some(m) if m.status == Status::Found => (r#"<span class="pill pill-ok">Found</span>"#.to_string(), format!("{} · {}", m.guide, m.channel_name), change("Change")),
        Some(m) => (
            r#"<span class="pill pill-warn" title="A guess from the names: check it">Fuzzy match</span>"#.to_string(),
            format!("{} · {}", m.guide, m.channel_name),
            format!(r#"<button class="secondary" form="ln-match" name="pair" value="{}" title="This is the right channel">Confirm</button>{}"#, pair(&format!("{}\t{}", m.guide_id, m.channel_id)), change("Change")),
        ),
        None if said_none => (r#"<span class="pill pill-off">Not found</span>"#.to_string(), "You said none of your guides has it".to_string(), format!("{}{undo}", change("Match…"))),
        None => (r#"<span class="pill pill-off">Not found</span>"#.to_string(), String::new(), change("Match…")),
    };
    let status = format!(r#"<div class="ln-st"><div class="ln-st-what">{pill}<span class="muted">{}</span></div><div class="row-actions">{acts}</div></div>"#, esc(&what));
    let detail = [ch.network.as_str(), ch.city.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
    let yours = nums.contains_key(&ch.tvg_id);
    format!(
        r#"<tr data-st="{st}" data-q="{q}" data-tvg="{id}"><td><input type="checkbox" name="keep" value="{id}" aria-label="Include {name}"{chk}></td><td class="num"><input type="text" class="ln-num{yc}" value="{num}" maxlength="10" inputmode="decimal" placeholder="–" aria-label="Channel number of {name}" title="{tip}"></td><td><strong>{name}</strong>{call}</td><td><code>{id}</code></td><td class="muted">{detail}</td><td>{kind}</td><td>{status}</td></tr>"#,
        chk = if skip.contains(&ch.tvg_id) { "" } else { " checked" },
        num = esc(&ch.number),
        yc = if yours { " yours" } else { "" },
        tip = if yours { "Your number: empty it to go back to the lineup's" } else { "Type a number of your own" },
        name = esc(&ch.name),
        call = if !ch.callsign.is_empty() && ch.callsign != ch.name { format!(r#" <span class="muted">{}</span>"#, esc(&ch.callsign)) } else { String::new() },
        detail = esc(&detail),
        kind = esc(ch.kind.map_or("", Kind::label)),
        st = match m { Some(m) if m.status == Status::Found => "found", Some(_) => "fuzzy", None => "none" },
        q = esc(&format!("{} {} {} {} {}", ch.number, ch.name, ch.callsign, ch.tvg_id, ch.network).to_lowercase()),
    )
}

/// Your guides' channels for the Match dialog, by name or id (JSON).
pub async fn search_channels(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let ctx = app.ctx(&headers);
    if !ctx.admin {
        return with_cookie(&ctx, axum::http::StatusCode::FORBIDDEN.into_response());
    }
    let words: Vec<String> = q.get("q").map(|s| s.to_lowercase()).unwrap_or_default().split_whitespace().take(5).map(String::from).collect();
    let mut out = Vec::new();
    for g in guide_channels(&app) {
        let hay = format!("{} {} {}", g.name, g.id, g.guide).to_lowercase();
        if words.iter().all(|w| hay.contains(w.as_str())) {
            out.push(serde_json::json!({"v": format!("{}\t{}", g.guide_id, g.id), "name": g.name, "guide": g.guide, "id": g.id}));
            if out.len() >= 80 {
                break;
            }
        }
    }
    with_cookie(&ctx, axum::Json(out).into_response())
}

fn provider_options(c: &Choice, files: &[String], account: &[SdLineup], at_zip: &[SdLineup]) -> String {
    let row = |v: &str, name: &str, kind: &str, detail: &str, badge: &str| {
        format!(
            r#"<label class="ln-prov" data-q="{q}"><input type="radio" name="provider" value="{v}"{chk}><span class="ln-prov-main"><strong>{name}</strong><span class="muted">{detail}</span></span><span class="ln-prov-kind">{badge}{kind}</span></label>"#,
            q = esc(&format!("{name} {kind} {detail}").to_lowercase()),
            v = esc(v),
            chk = if c.provider == v { " checked" } else { "" },
            name = esc(name),
            detail = esc(detail),
            kind = esc(kind),
        )
    };
    let mut o = row("ota", "Over the air", "Antenna", "FCC stations near the zip code", "");
    let mut seen = HashSet::new();
    for l in account.iter().chain(at_zip) {
        if seen.insert(l.id.clone()) {
            let badge = if account.iter().any(|a| a.id == l.id) { r#"<span class="pill pill-ok">In your account</span> "# } else { "" };
            let detail = if l.location.is_empty() { l.id.clone() } else { format!("{} · {}", l.location, l.id) };
            o.push_str(&row(&format!("sd:{}", l.id), &l.name, &l.transport, &detail, badge));
        }
    }
    if let Some(id) = c.provider.strip_prefix("sd:").filter(|id| !seen.contains(*id)) {
        o.push_str(&row(&c.provider, id, "Schedules Direct", id, ""));
    }
    for n in files {
        o.push_str(&row(&format!("gn:{n}"), n, "Gracenote-ID file", "In /data/sources", ""));
    }
    o
}

/// How a provider is called on the page.
fn provider_label(p: &str, account: &[SdLineup], at_zip: &[SdLineup]) -> String {
    if p == "ota" {
        "Over the air".into()
    } else if let Some(id) = p.strip_prefix("sd:") {
        account.iter().chain(at_zip).find(|l| l.id == id).map_or_else(|| id.to_string(), |l| l.name.clone())
    } else if let Some(n) = p.strip_prefix("gn:") {
        n.to_string()
    } else {
        p.to_string()
    }
}

pub async fn page_get(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let ctx = app.ctx(&headers);
    if ctx.user.is_none() {
        return auth::login_page(&app, &ctx, "lineup");
    }
    if !ctx.admin {
        return super::viewer_home(&ctx);
    }
    let s = tab_settings(&app, 1);
    let first = sd_lists(&s, "").await.ok();
    let tab = tab_of(q.get("tab").map_or("1", String::as_str));
    let s = tab_settings(&app, tab);
    let c = choice(&s);
    let csrf = format!(r#"{}<input type="hidden" name="tab" value="{tab}">"#, csrf_field(&ctx));
    let files = lineup::id_files(&app.data_dir);
    let (account, at_zip, sd_err) = match sd_lists(&s, &c.zip).await {
        Ok((a, z)) => (a, z, None),
        Err(e) => (Vec::new(), Vec::new(), Some(e)),
    };
    let (chans, matches, mut notes) = matched(&app, &s, &c).await;
    if let Some(e) = sd_err.filter(|e| !notes.contains(e)) {
        notes.push(e);
    }
    let man = manual_matches(&s);
    let nums = numbers(&s);
    let (found, fuzzy, missing) = counts(&matches);

    let rows: String = chans.iter().zip(&matches).map(|(ch, m)| row_html(ch, m.as_ref(), &c.skip, &man, &nums)).collect();

    let note_html: String = notes.iter().map(|n| format!(r#"<div class="flash warn" role="status">{}</div>"#, esc(n))).collect();
    let sd_id = c.provider.strip_prefix("sd:");
    let in_account = sd_id.is_some_and(|id| account.iter().any(|l| l.id == id));
    let extra = if let Some(id) = sd_id.filter(|_| !in_account && sd_account(&s).is_some()) {
        format!(
            r#"<div class="flash warn" role="status">This is a preview of the lineup: to build a guide from it, add it to your Schedules Direct account (an account holds up to {max} lineups).<form method="post" class="inline">{csrf}<input type="hidden" name="action" value="sd_add"><input type="hidden" name="lineup" value="{}"><button class="secondary">Add to my account</button></form></div>"#,
            esc(id),
            max = max_tabs()
        )
    } else {
        String::new()
    };
    let can_build = in_account || c.provider.starts_with("gn:");
    let build_btn = if can_build {
        format!(r#"<button form="ln-guide" class="secondary" title="Download its guide from Schedules Direct when it is built">Make a guide</button>"#)
    } else {
        String::new()
    };
    let results = if c.zip.is_empty() {
        String::new()
    } else if chans.is_empty() {
        r#"<div class="card"><h2>Channels</h2><p class="muted">No channels for this provider.</p></div>"#.to_string()
    } else {
        format!(
            r#"<div class="card"><div class="hero-head"><h2>Channels</h2><div class="head-actions"><a class="button secondary" href="lineup/export.m3u?tab={tab}" download>Export M3U</a><a class="button secondary" href="lineup/export.xml?tab={tab}" download>Export XMLTV</a>{build_btn}</div></div>
<div class="stat-bar ln-stats"><span><b>{n}</b> channels</span><span><b class="ok-text">{found}</b> found in your guides</span><span><b class="warn-text">{fuzzy}</b> fuzzy match</span><span><b>{missing}</b> not found</span></div>
<div class="ln-tools"><input type="search" id="ln-q" placeholder="Search channels…" aria-label="Search channels"><div class="seg" role="group" aria-label="Show"><button type="button" class="ln-f active" data-f="">All</button><button type="button" class="ln-f" data-f="found">Found</button><button type="button" class="ln-f" data-f="fuzzy">Fuzzy</button><button type="button" class="ln-f" data-f="none">Not found</button></div></div>
<form method="post" id="ln-form" data-tab="{tab}">{csrf}<input type="hidden" name="action" value="keep"><div class="table-scroll"><table class="compact ln-table"><thead><tr><th><input type="checkbox" id="ln-all" aria-label="All channels" title="All"></th><th class="num">No.</th><th>Channel</th><th>tvg-id</th><th>Network</th><th>Type</th><th>In your guides</th></tr></thead><tbody>{rows}</tbody></table></div>
<p class="hint">Changes are saved as you make them. Untick channels to leave them out of the exports; type in the No. column to give a channel your own number. The XMLTV has the programmes of the channels found in your guides (fuzzy ones too). Channels without a number (some low-power stations, the national networks) are left out of the M3U when the stream address needs {{number}}.</p>
<noscript><div class="form-actions"><button>Save choices</button></div></noscript></form>
<form method="post" id="ln-guide">{csrf}<input type="hidden" name="action" value="make_guide"></form></div>
<form method="post" id="ln-match">{csrf}<input type="hidden" name="action" value="match"><input type="hidden" name="tvg" id="ln-match-tvg"></form>
<dialog class="g-dialog" id="ln-dlg" aria-labelledby="ln-dlg-title"><div class="guide-form"><div class="hero-head"><h2 id="ln-dlg-title">Match <span id="ln-dlg-name"></span></h2><button type="button" class="ghost" data-close aria-label="Close">&times;</button></div>
<p class="hint mt0">Choose the channel of your guides that is this channel. Its programmes then go in the XMLTV export.</p>
<input type="search" id="ln-dlg-q" placeholder="Search your guides' channels…" aria-label="Search your guides' channels">
<div class="ln-gc" id="ln-gc"></div><p class="muted" id="ln-gc-none" hidden>No channel matches.</p>
<div class="form-actions"><button class="ghost" form="ln-match" name="target" value="none">None of my guides has it</button><button type="button" class="ghost" data-close>Cancel</button></div></div></dialog>"#,
            n = chans.len(),

        )
    };
    let has_sd = sd_account(&s).is_some();
    let prov_card = if c.zip.is_empty() {
        r#"<div class="ln-step ln-wait"><h3>Provider</h3><p class="muted">Enter a zip code first: then the providers there are listed here.</p></div>"#.to_string()
    } else {
        format!(
            r#"<form method="post" class="ln-step" id="ln-pick">{csrf}<input type="hidden" name="action" value="provider"><h3>Provider</h3>
<input type="search" id="ln-prov-q" placeholder="Search providers (e.g. Comcast, DirecTV, antenna)…" aria-label="Search providers">
<div class="ln-provs" id="ln-provs">{providers}</div><p class="muted ln-none" id="ln-prov-none" hidden>No provider matches.</p>
{sd_hint}
<div class="form-actions"><button>Show channels</button></div></form>"#,
            providers = provider_options(&c, &files, &account, &at_zip),
            sd_hint = if has_sd { String::new() } else { r#"<div class="ln-sd-note"><p><strong>Cable and satellite need a Schedules Direct account.</strong> Their lineups (Xfinity, Spectrum, DIRECTV, DISH…) are owned by Gracenote, and there is no free source EPGarr may use for them. Schedules Direct sells that data for personal use with a yearly subscription. Over the air and the national networks stay free.</p><div class="ln-sd-acts"><a class="button secondary" href="https://www.schedulesdirect.org/" target="_blank" rel="noopener">Sign up at Schedules Direct ↗</a><a class="button ghost" href="settings#lineups">Add your account</a></div></div>"#.to_string() },
        )
    };
    // The tabs: one lineup each, named after its provider and zip code.
    let (acc, zipl) = first.unwrap_or_default();
    let (acc, zipl) = if acc.is_empty() { (account.clone(), at_zip.clone()) } else { (acc, zipl) };
    let tab_links: String = (1..=max_tabs())
        .map(|t| {
            let ts = if t == tab { s.clone() } else { tab_settings(&app, t) };
            let tc = choice(&ts);
            let (name, sub) = if tc.zip.is_empty() {
                (format!("Lineup {t}"), "Empty".to_string())
            } else {
                (provider_label(&tc.provider, &acc, &zipl), tc.zip.clone())
            };
            format!(
                r#"<a href="lineup?tab={t}"{cur}><span class="ln-tab-no">{t}</span><span class="ln-tab-txt"><strong>{}</strong><span class="muted">{}</span></span></a>"#,
                esc(&name),
                esc(&sub),
                cur = if t == tab { r#" class="active" aria-current="page""# } else { "" },
            )
        })
        .collect();
    let miles = [(40, "25 miles"), (80, "50 miles"), (120, "75 miles"), (160, "100 miles")];
    let summary = if c.zip.is_empty() {
        "Not set up yet: enter a zip code".to_string()
    } else {
        let mut parts = vec![c.zip.clone(), provider_label(&c.provider, &account, &at_zip)];
        if c.provider == "ota" {
            parts.push(miles.iter().find(|(k, _)| *k == c.km).map_or_else(|| format!("{} km", c.km), |(_, l)| l.to_string()));
        }
        if c.national {
            parts.push("national networks".into());
        }
        parts.join(" · ")
    };
    let open = c.zip.is_empty() || chans.is_empty();
    let clear = if c.zip.is_empty() {
        String::new()
    } else {
        format!(r#"<form method="post" class="inline ln-clear" data-confirm="Clear lineup {tab}? Its zip code, provider, ticks, numbers and matches are removed.">{csrf}<input type="hidden" name="action" value="clear"><button class="ghost danger-text">Clear this lineup</button></form>"#)
    };
    let body = format!(
        r#"{tabs}<div class="set-panel-head"><h2>Local Lineup</h2><form method="post" class="inline">{csrf}<input type="hidden" name="action" value="refresh"><button class="secondary" title="Fetch the providers and channels again">Refresh</button></form></div>
<p class="hint ln-intro">Up to {max} lineups, one per tab (as many as a Schedules Direct account holds). Each has its own zip code, provider, channels, numbers and exports.</p>
<nav class="page-tabs set-tabs ln-tabs" aria-label="Lineups">{tab_links}</nav>
<details class="card ln-setup"{open}><summary><span class="ln-sum"><span class="ln-sum-title">Area and provider</span><span class="ln-sum-now">{summary}</span></span><span class="button secondary ln-sum-btn">Change</span></summary>
<div class="ln-setup-body"><form method="post" id="ln-find" class="ln-step">{csrf}<input type="hidden" name="action" value="find"><h3>Area</h3>
<div class="ln-area"><div><label for="ln-zip">Zip code</label><input type="text" id="ln-zip" name="zip" value="{zip}" inputmode="numeric" pattern="[0-9]{{5}}" maxlength="5" required></div>
<div><label for="ln-km">Distance for antenna stations</label><select id="ln-km" name="km">{kms}</select></div>
<label class="check"><input type="checkbox" name="national" value="1"{nat}> Add national networks (CNN, ESPN, HGTV…)</label>
<button>Find providers</button></div></form>
{prov_card}{clear}</div></details>
{note_html}{extra}{results}<script src="assets/page-lineup.js?v={v}"></script>"#,
        tabs = super::guides::guides_tabs("lineup"),
        max = max_tabs(),
        open = if open { " open" } else { "" },
        summary = esc(&summary),
        zip = esc(&c.zip),
        kms = miles
            .iter()
            .map(|(k, l)| format!(r#"<option value="{k}"{}>{l}</option>"#, if c.km == *k { " selected" } else { "" }))
            .collect::<String>(),
        nat = if c.national { " checked" } else { "" },
        v = env!("CARGO_PKG_VERSION"),
    );
    html_page(&ctx, page(&ctx, "lineup", "Local Lineup", "", &body))
}

fn save(app: &Shared, tab: usize, kv: &[(&str, String)]) -> anyhow::Result<()> {
    let conn = app.db()?;
    for (k, v) in kv {
        let k = if TAB_KEYS.contains(k) { tab_key(tab, k) } else { k.to_string() };
        conn.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![k, v])?;
    }
    Ok(())
}

pub async fn page_post(State(app): State<Shared>, headers: HeaderMap, req: Request) -> Response {
    let ctx = app.ctx(&headers);
    if ctx.user.is_none() {
        return auth::login_page(&app, &ctx, "lineup");
    }
    if !ctx.admin {
        return super::viewer_home(&ctx);
    }
    let (f, _) = read_post(req, 0).await;
    let tab = tab_of(&f.get("tab"));
    let back = format!("lineup?tab={tab}");
    if f.get("csrf") != ctx.csrf {
        app.flash(&ctx, "error", "The form expired. Please try again.");
        return redirect(&ctx, &back);
    }
    let s = tab_settings(&app, tab);
    match f.get("action").as_str() {
        "find" => {
            let zip = f.get("zip").trim().to_string();
            if zip.len() != 5 || !zip.bytes().all(|b| b.is_ascii_digit()) {
                app.flash(&ctx, "error", "Enter a 5-digit US zip code.");
                return redirect(&ctx, &back);
            }
            let km = f.get("km").parse::<u32>().ok().filter(|k| (10..=200).contains(k)).unwrap_or(lineup::DEFAULT_RADIUS_KM);
            let p = if f.has("provider") { f.get("provider") } else { s.get("lineup_provider").cloned().unwrap_or_else(|| "ota".into()) };
            let p = if p == "ota" || p.starts_with("sd:") && p.len() < 70 || p.starts_with("gn:") && lineup::id_file_path(&app.data_dir, &p[3..]).is_some() { p } else { "ota".into() };
            let kv = [("lineup_zip", zip), ("lineup_radius", km.to_string()), ("lineup_provider", p), ("lineup_national", if f.has("national") { "1" } else { "0" }.into())];
            if let Err(e) = save(&app, tab, &kv) {
                app.flash(&ctx, "error", format!("Could not save: {e}"));
            }
        }
        "provider" => {
            let p = f.get("provider");
            let ok = p == "ota" || p.starts_with("sd:") && p.len() < 70 || p.starts_with("gn:") && lineup::id_file_path(&app.data_dir, &p[3..]).is_some();
            if !ok {
                app.flash(&ctx, "error", "Choose a provider.");
            } else if let Err(e) = save(&app, tab, &[("lineup_provider", p)]) {
                app.flash(&ctx, "error", format!("Could not save: {e}"));
            }
        }
        "match" | "keep" | "number" => {
            let r = quick_action(&app, tab, &s, &f).await;
            if headers.get("x-epgarr-ajax").is_some() {
                // The page changes the row in place: send it back, with the totals.
                let s2 = tab_settings(&app, tab);
                let c = choice(&s2);
                let (chans, matches, _) = matched(&app, &s2, &c).await;
                let (found, fuzzy, missing) = counts(&matches);
                let tvg = r.as_ref().ok().map(|(t, _)| t.clone()).unwrap_or_default();
                let row = chans.iter().zip(&matches).find(|(ch, _)| ch.tvg_id == tvg).map(|(ch, m)| row_html(ch, m.as_ref(), &c.skip, &manual_matches(&s2), &numbers(&s2))).unwrap_or_default();
                let body = match r {
                    Ok((_, msg)) => serde_json::json!({"ok": true, "msg": msg, "row": row, "found": found, "fuzzy": fuzzy, "missing": missing}),
                    Err(e) => serde_json::json!({"ok": false, "msg": e}),
                };
                return with_cookie(&ctx, axum::Json(body).into_response());
            }
            match r {
                Ok((_, msg)) => app.flash(&ctx, "ok", msg),
                Err(e) => app.flash(&ctx, "error", e),
            }
        }
        "refresh" => forget(),
        "clear" => {
            let r = (|| -> anyhow::Result<()> {
                let conn = app.db()?;
                for k in TAB_KEYS {
                    conn.execute("DELETE FROM settings WHERE key = ?1", params![tab_key(tab, k)])?;
                }
                Ok(())
            })();
            match r {
                Ok(()) => app.flash(&ctx, "ok", format!("Lineup {tab} is cleared.")),
                Err(e) => app.flash(&ctx, "error", format!("Could not clear: {e}")),
            }
        }
        "sd_add" => {
            let id = f.get("lineup");
            match sd_account(&s) {
                None => app.flash(&ctx, "error", "Add your Schedules Direct account in Settings › Schedules Direct & lineups first."),
                Some((u, p)) => {
                    let r = async {
                        let client = lineup::http_client()?;
                        lineup::Sd::login(&client, &u, &p).await?.add_lineup(&id).await
                    }
                    .await;
                    match r {
                        Ok(left) => app.flash(&ctx, "ok", format!("{id} added to your Schedules Direct account ({left}).")),
                        Err(e) => app.flash(&ctx, "error", format!("{e:#}")),
                    }
                    forget();
                }
            }
        }
        "make_guide" => {
            let c = choice(&s);
            let (name, src) = if let Some(id) = c.provider.strip_prefix("sd:") {
                let label = sd_lists(&s, &c.zip).await.ok().and_then(|(a, _)| a.into_iter().find(|l| l.id == id).map(|l| l.name)).unwrap_or_else(|| id.to_string());
                (label, c.provider.clone())
            } else if let Some(n) = c.provider.strip_prefix("gn:") {
                (n.rsplit_once('.').map_or(n, |(a, _)| a).to_string(), c.provider.clone())
            } else {
                app.flash(&ctx, "error", "Guides are made from a Schedules Direct lineup or a Gracenote-ID file.");
                return redirect(&ctx, &back);
            };
            let r = (|| -> anyhow::Result<String> {
                let conn = app.db()?;
                let guides = crate::db::guides(&conn)?;
                if let Some(g) = guides.iter().find(|g| g.source_url == src) {
                    anyhow::bail!("The guide \"{}\" already uses this lineup.", g.name);
                }
                let mut name: String = name.chars().filter(|c| !c.is_control()).take(50).collect();
                if guides.iter().any(|g| g.name.eq_ignore_ascii_case(&name)) {
                    name = format!("{name} ({})", src.len() % 97);
                }
                let slug = super::guides::unique_slug(&guides, &name, 0);
                let order: i64 = conn.query_row("SELECT COALESCE(MAX(sort_order), 0) + 1 FROM guides", [], |r| r.get(0)).unwrap_or(1);
                conn.execute(
                    "INSERT INTO guides (name, slug, source_url, days, refresh_hours, logo_country, enabled, created_at, sort_order) VALUES (?1, ?2, ?3, NULL, NULL, 'us', 1, ?4, ?5)",
                    params![name, slug, src, timeutil::now_unix(), order],
                )?;
                Ok(name)
            })();
            match r {
                Ok(n) => {
                    app.flash(&ctx, "ok", format!("Guide \"{n}\" added. Press Build now on XML Lineup to download it."));
                    return redirect(&ctx, "guides");
                }
                Err(e) => app.flash(&ctx, "error", format!("{e:#}")),
            }
        }
        _ => {}
    }
    redirect(&ctx, &back)
}

/// Matching by hand, ticking channels and your own numbers: (tvg-id of the row, message).
async fn quick_action(app: &Shared, tab: usize, s: &HashMap<String, String>, f: &super::guides::Posted) -> Result<(String, String), String> {
    match f.get("action").as_str() {
        "match" => {
            // From a row: "tvg-id\ntarget"; from the dialog: tvg and target.
            let pair = f.get("pair");
            let (tvg, target) = match pair.split_once('\n') {
                Some((a, b)) => (a.trim_end_matches('\r').to_string(), b.trim().to_string()),
                None => (f.get("tvg"), f.get("target")),
            };
            let guides = guide_channels(app);
            let chosen_one = target.split_once('\t').and_then(|(g, c)| guides.iter().find(|x| x.guide_id.to_string() == g && x.id == c));
            if tvg.is_empty() || tvg.len() > 100 || !(target == "none" || target == "auto" || chosen_one.is_some()) {
                return Err("That channel is no longer in your guides.".into());
            }
            let mut man = manual_matches(s);
            let msg = match target.as_str() {
                "auto" => {
                    man.remove(&tvg);
                    format!("{tvg}: back to the automatic match.")
                }
                "none" => {
                    man.insert(tvg.clone(), target.clone());
                    format!("{tvg}: marked as not in your guides.")
                }
                _ => {
                    let name = chosen_one.map(|x| format!("{} · {}", x.guide, x.name)).unwrap_or_default();
                    man.insert(tvg.clone(), target.clone());
                    format!("{tvg} is matched to {name}.")
                }
            };
            if man.len() > 2000 {
                return Err("Too many matches saved.".into());
            }
            save(app, tab, &[("lineup_matches", serde_json::to_string(&man).unwrap_or_default())]).map_err(|e| format!("Could not save: {e}"))?;
            Ok((tvg, msg))
        }
        "number" => {
            let tvg = f.get("tvg");
            let n = f.get("number").trim().to_string();
            if tvg.is_empty() || tvg.len() > 100 || n.len() > 10 || !n.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-') {
                return Err("A channel number has up to 10 digits, dots or dashes, e.g. 9.1 or 202.".into());
            }
            let mut nums = numbers(s);
            let msg = if n.is_empty() {
                nums.remove(&tvg);
                format!("{tvg}: back to the lineup's number.")
            } else {
                nums.insert(tvg.clone(), n.clone());
                format!("{tvg} is number {n}.")
            };
            if nums.len() > 2000 {
                return Err("Too many numbers saved.".into());
            }
            save(app, tab, &[("lineup_numbers", serde_json::to_string(&nums).unwrap_or_default())]).map_err(|e| format!("Could not save: {e}"))?;
            Ok((tvg, msg))
        }
        _ => {
            let c = choice(s);
            let (chans, _) = channels(app, s, &c).await;
            let keep: HashSet<String> = f.all("keep").into_iter().collect();
            // Channels of other lineups keep their choice.
            let mut skip: Vec<String> = c.skip.into_iter().filter(|id| !chans.iter().any(|ch| &ch.tvg_id == id)).collect();
            skip.extend(chans.iter().filter(|ch| !keep.contains(&ch.tvg_id)).map(|ch| ch.tvg_id.clone()));
            skip.sort();
            skip.truncate(1000);
            save(app, tab, &[("lineup_skip", serde_json::to_string(&skip).unwrap_or_default())]).map_err(|e| format!("Could not save: {e}"))?;
            Ok((String::new(), format!("Saved: {} of {} channels are in the exports.", keep.len(), chans.len())))
        }
    }
}

/// The ticked channels, with what each is in the guides.
async fn chosen(app: &Shared, tab: usize) -> Vec<(Chan, Option<Match>)> {
    let s = tab_settings(app, tab);
    let c = choice(&s);
    let (chans, matches, _) = matched(app, &s, &c).await;
    chans.into_iter().zip(matches).filter(|(ch, _)| !c.skip.contains(&ch.tvg_id)).collect()
}

fn attachment(ctx: &Ctx, body: String, kind: &'static str, name: &str) -> Response {
    let mut r = body.into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    with_cookie(ctx, r)
}

pub async fn export_m3u(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let ctx = app.ctx(&headers);
    if !ctx.admin {
        return auth::login_page(&app, &ctx, "lineup");
    }
    let s = settings(&app);
    let template = s.get("lineup_stream").cloned().filter(|t| !t.is_empty()).unwrap_or_else(|| lineup::DEFAULT_STREAM.into());
    let base = super::public_url(&headers);
    let tab = tab_of(q.get("tab").map_or("1", String::as_str));
    let chans: Vec<Chan> = chosen(&app, tab)
        .await
        .into_iter()
        .map(|(mut ch, m)| {
            if ch.logo.is_empty() {
                ch.logo = m.and_then(|m| logo_of(&app, m.guide_id, m.pos, &base)).unwrap_or_default();
            }
            ch
        })
        .collect();
    attachment(&ctx, lineup::m3u(&chans, &template, ""), "audio/x-mpegurl; charset=utf-8", &if tab > 1 { format!("lineup-{tab}.m3u") } else { "lineup.m3u".into() })
}

fn logo_of(app: &Shared, guide_id: i64, pos: i64, base: &str) -> Option<String> {
    let conn = app.db().ok()?;
    let l: String = conn.query_row("SELECT logo FROM guide_channels WHERE guide_id = ?1 AND pos = ?2", params![guide_id, pos], |r| r.get::<_, Option<String>>(0)).ok().flatten()?;
    if l.is_empty() {
        None
    } else if crate::source::is_web_link(&l) {
        Some(l)
    } else {
        Some(format!("{base}/{}", l.trim_start_matches('/')))
    }
}

/// XMLTV tags from the TV Guide's tag list ("Live,New,…").
fn tag_elements(tags: &str) -> String {
    let has = |t: &str| tags.split(',').any(|x| x.trim() == t);
    let mut x = String::new();
    if has("4K") {
        x.push_str("<video><quality>UHDTV</quality></video>");
    } else if has("HD") {
        x.push_str("<video><quality>HDTV</quality></video>");
    }
    if has("Repeat") {
        x.push_str("<previously-shown/>");
    }
    if has("Premiere") {
        x.push_str("<premiere/>");
    }
    if has("Last chance") {
        x.push_str("<last-chance/>");
    }
    if has("New") {
        x.push_str("<new/>");
    }
    if has("Live") {
        x.push_str("<live/>");
    }
    if has("CC") {
        x.push_str(r#"<subtitles type="teletext"/>"#);
    }
    x
}

pub async fn export_xml(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let ctx = app.ctx(&headers);
    if !ctx.admin {
        return auth::login_page(&app, &ctx, "lineup");
    }
    let base = super::public_url(&headers);
    let tab = tab_of(q.get("tab").map_or("1", String::as_str));
    let list = chosen(&app, tab).await;
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<tv generator-info-name=\"EPGarr\">\n");
    for (ch, m) in &list {
        let mut ch = ch.clone();
        if ch.logo.is_empty() {
            if let Some(m) = m {
                ch.logo = logo_of(&app, m.guide_id, m.pos, &base).unwrap_or_default();
            }
        }
        x.push_str(&lineup::xmltv_channel(&ch));
    }
    if let Ok(conn) = app.db() {
        if let Ok(mut st) = conn.prepare(
            "SELECT start, stop, title, sub_title, episode, descr, icon, rating, categories, star, tags FROM guide_programmes WHERE guide_id = ?1 AND channel_pos = ?2 ORDER BY start",
        ) {
            for (ch, m) in &list {
                let Some(m) = m else { continue };
                let rows = st.query_map(params![m.guide_id, m.pos], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, Option<String>>(9)?,
                        r.get::<_, Option<String>>(10)?,
                    ))
                });
                for (start, stop, title, sub, ep, desc, img, rating, cats, star, tags) in rows.into_iter().flatten().flatten() {
                    let e = esc;
                    x.push_str(&format!(r#"<programme start="{}" stop="{}" channel="{}"><title>{}</title>"#, lineup::xmltv_time(start), lineup::xmltv_time(stop), e(&ch.tvg_id), e(&title)));
                    if let Some(s) = sub.filter(|s| !s.is_empty()) {
                        x.push_str(&format!("<sub-title>{}</sub-title>", e(&s)));
                    }
                    if let Some(d) = desc.filter(|s| !s.is_empty()) {
                        x.push_str(&format!("<desc>{}</desc>", e(&d)));
                    }
                    for c in cats.and_then(|c| serde_json::from_str::<Vec<String>>(&c).ok()).unwrap_or_default() {
                        x.push_str(&format!("<category>{}</category>", e(&c)));
                    }
                    if let Some(i) = img.filter(|i| crate::source::is_web_link(i)) {
                        x.push_str(&format!(r#"<icon src="{}"/>"#, e(&i)));
                    }
                    if let Some(ep) = ep.filter(|s| !s.is_empty()) {
                        x.push_str(&format!(r#"<episode-num system="onscreen">{}</episode-num>"#, e(&ep)));
                    }
                    x.push_str(&tag_elements(tags.as_deref().unwrap_or("")));
                    if let Some(r) = rating.filter(|s| !s.is_empty()) {
                        x.push_str(&format!("<rating><value>{}</value></rating>", e(&r)));
                    }
                    if let Some(v) = star.as_deref().and_then(|s| s.split_whitespace().find(|w| w.contains('/'))) {
                        x.push_str(&format!("<star-rating><value>{}</value></star-rating>", e(v)));
                    }
                    x.push_str("</programme>\n");
                }
            }
        }
    }
    x.push_str("</tv>\n");
    attachment(&ctx, x, "application/xml; charset=utf-8", &if tab > 1 { format!("lineup-{tab}.xml") } else { "lineup.xml".into() })
}
