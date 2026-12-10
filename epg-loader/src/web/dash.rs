//! The Dashboard (/): overall tiles, one row per guide, recent builds.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;

use super::common::{ago, default_hours, guide_status, guide_urls, live_sig, num, st_i64, when};
use super::html::{csrf_field, esc, icon, page};
use super::{auth, html_page, Shared};
use crate::db;
use crate::timeutil;

struct Coverage {
    progs: i64,
    posters: i64,
    chans: i64,
    logos: i64,
}

/// Counting posters reads every programme, so the result is cached until the next build.
fn coverage(app: &Shared, conn: &Connection) -> Coverage {
    let stamp: String = conn
        .query_row("SELECT COALESCE(MAX(finished_at), 0) || '-' || COUNT(*) FROM runs", [], |r| r.get(0))
        .unwrap_or_default();
    let cache_file = app.data_dir.join("dashboard-cache.json");
    if let Some(v) = std::fs::read(&cache_file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
        if v.get("stamp").and_then(|s| s.as_str()) == Some(stamp.as_str()) {
            let c = &v["cov"];
            return Coverage { progs: st_i64(c, "progs"), posters: st_i64(c, "posters"), chans: st_i64(c, "chans"), logos: st_i64(c, "logos") };
        }
    }
    let (progs, posters): (i64, i64) = conn
        .query_row("SELECT COUNT(*), COUNT(NULLIF(icon, '')) FROM guide_programmes", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap_or((0, 0));
    let (chans, logos): (i64, i64) = conn
        .query_row("SELECT COUNT(*), COUNT(NULLIF(logo, '')) FROM guide_channels", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap_or((0, 0));
    let _ = std::fs::write(
        &cache_file,
        serde_json::json!({ "stamp": stamp, "cov": { "progs": progs, "posters": posters, "chans": chans, "logos": logos } }).to_string(),
    );
    Coverage { progs, posters, chans, logos }
}

fn pct(a: i64, b: i64) -> String {
    if b > 0 { format!("{}%", (a as f64 * 100.0 / b as f64).round() as i64) } else { "—".into() }
}

/// Setup on the Dashboard: what to do, in order. It stays until there is a guide
/// and the key step is done (a TMDB key saved, or skipped).
fn get_started(app: &Shared, ctx: &super::Ctx, guides: &[db::Guide]) -> String {
    let st = super::common::settings(app);
    let has = |k: &str| st.get(k).is_some_and(|v| !v.trim().is_empty());
    let key_step = if has("tmdb_api_key") {
        r#"<li class="done"><strong>Keys for artwork and info</strong><p class="muted">Your TMDB key is saved, so posters, ratings and descriptions will be added. Keys can be changed in <a href="settings#artwork">Settings › Artwork &amp; info</a>.</p></li>"#.to_string()
    } else {
        format!(
            r#"<li><strong>Keys for artwork and info (optional)</strong><p class="muted">With a free TMDB key, posters, age ratings and descriptions are added. Without one the guide still works, with channel logos, IMDb ratings, TVmaze and TheSportsDB. Guides from Schedules Direct already have descriptions, cast and artwork; a key only fills their gaps.</p><form method="post" action="settings" class="start-keys key-form" autocomplete="off">{csrf}<input type="hidden" name="action" value="save_keys"><input type="hidden" name="back" value="index"><label for="sk-tmdb">TMDB API key or read access token</label><div class="url-box"><input type="password" id="sk-tmdb" name="tmdb_api_key" autocomplete="new-password" placeholder="Paste your TMDB key"><a class="button secondary key-link" href="{TMDB_KEY_URL}" target="_blank" rel="noopener">Get a free key ↗</a></div><p class="hint">Sign in or sign up at themoviedb.org; the link opens the page with your key (API Key or API Read Access Token).</p><label for="sk-sports">TheSportsDB API key <span class="muted">(optional)</span></label><div class="url-box"><input type="text" id="sk-sports" name="sportsdb_key" placeholder="123 (free test key)"><a class="button secondary key-link" href="{SPORTSDB_KEY_URL}" target="_blank" rel="noopener">Get your own key ↗</a></div><p class="hint">Leave empty to use the free key; your own key (paid, at thesportsdb.com) has higher limits.</p><div class="form-actions"><button>Save keys</button><button class="ghost" form="skip-setup">Skip, I don't need a key</button></div></form><form method="post" action="settings" id="skip-setup">{csrf}<input type="hidden" name="action" value="skip_setup"></form></li>"#,
            csrf = csrf_field(ctx),
        )
    };
    let guide_step = if guides.is_empty() {
        r#"<li><strong>Add your first guide</strong><p class="muted">Two ways: <strong>an XMLTV source</strong>: give it a name and the address from your IPTV provider or an EPG site, or pick a public guide, and use <em>Test source</em> to check it. Or <strong>your local channels</strong>: on Local Lineup, enter your zip code and choose your antenna, cable or satellite provider (cable and satellite need a Schedules Direct account), then <em>Make a guide</em>.</p><div class="start-acts"><a class="button" href="guides?add=1">Add a guide</a><a class="button secondary" href="lineup">Local Lineup</a></div></li>"#.to_string()
    } else {
        format!(
            r#"<li class="done"><strong>Add your first guide</strong><p class="muted">{} added. Add more any time in <a href="guides">TV Guide › XML Lineup</a>.</p></li>"#,
            esc(&guides.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(", "))
        )
    };
    format!(
        r#"<div class="card start-card"><h2>{icon}Get started</h2><p class="muted">EPGarr turns your XMLTV source, or your local channels, into a guide your media server can use. Three steps:</p><ol class="start-steps">{guide_step}{key_step}<li><strong>Build it and add it to your media server</strong><p class="muted">Press <em>Build now</em> in <a href="guides">TV Guide › XML Lineup</a>; the first build takes a few minutes. Then copy the guide's address from the Dashboard into Emby, Plex or Jellyfin as an XMLTV guide source. If they reach EPGarr at another address than you do, set it in <a href="settings#advanced">Settings › Advanced › Address</a>. It is rebuilt every {h} hours after that.</p></li></ol></div>"#,
        icon = icon("check"),
        h = super::common::hours_text(default_hours(app)),
    )
}

/// Where you get a TMDB key (the page shows it once you are signed in).
pub const TMDB_KEY_URL: &str = "https://www.themoviedb.org/settings/api?language=en-US";

/// Where you get your own TheSportsDB key.
pub const SPORTSDB_KEY_URL: &str = "https://www.thesportsdb.com/pricing";

pub async fn page_get(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let ctx = app.ctx(&headers);
    if ctx.user.is_none() {
        return auth::login_page(&app, &ctx, "./");
    }
    if !ctx.admin {
        return super::viewer_home(&ctx);
    }
    let conn = match app.db() {
        Ok(c) => c,
        Err(e) => {
            let body = format!(r#"<div class="card"><h2>Not ready yet</h2><p class="bad-text">{}</p></div>"#, esc(&format!("{e:#}")));
            return html_page(&ctx, page(&ctx, "dashboard", "Dashboard", "", &body));
        }
    };
    let guides = db::guides(&conn).unwrap_or_default();
    if guides.is_empty() {
        return html_page(&ctx, page(&ctx, "dashboard", "Dashboard", "", &format!("{}{}", get_started(&app, &ctx, &guides), live_sig("setup"))));
    }
    // A guide was added but the key step is still open: keep the steps above the Dashboard.
    let setup = {
        let st = super::common::settings(&app);
        let set = |k: &str| st.get(k).is_some_and(|v| !v.trim().is_empty());
        if set("tmdb_api_key") || set("setup_done") { String::new() } else { get_started(&app, &ctx, &guides) }
    };
    let cov = coverage(&app, &conn);
    let now_building = super::common::building_now(&app);
    let hours = default_hours(&app);

    // Logo sources for the Logos tile's tooltip.
    let mut src: HashMap<String, i64> = HashMap::new();
    if let Ok(mut st) = conn.prepare("SELECT source, COUNT(*) FROM channel_logo_sources GROUP BY source") {
        if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
            for (k, n) in rows.flatten() {
                src.insert(k, n);
            }
        }
    }
    let tip: Vec<String> = [("feed", "from the source"), ("custom", "set by you"), ("override", "overrides"), ("tv-logos", "tv-logos"), ("iptv-org", "iptv-org")]
        .iter()
        .filter_map(|(k, l)| src.get(*k).filter(|n| **n > 0).map(|n| format!("{} {l}", num(*n))))
        .collect();
    let logo_tip = if tip.is_empty() { format!("{} of {} channels", num(cov.logos), num(cov.chans)) } else { tip.join(" · ") };

    let on = guides.iter().filter(|g| g.enabled).count() as i64;
    let tiles = format!(
        r#"<section class="stat-bar" data-live="tiles"><span><b>{g}</b> guides{on}</span><span title="Across all guides"><b>{c}</b> channels</span><span title="Across all guides"><b>{p}</b> programmes</span><span title="{at}"><b>{ap}</b> with a poster</span><span title="{lt}"><b>{lp}</b> with a logo</span></section>"#,
        g = num(guides.len() as i64),
        on = if on == guides.len() as i64 { String::new() } else { format!(" ({} on)", num(on)) },
        c = num(cov.chans),
        p = num(cov.progs),
        at = esc(&format!("{} of {} programmes have a poster", num(cov.posters), num(cov.progs))),
        ap = pct(cov.posters, cov.progs),
        lt = esc(&logo_tip),
        lp = pct(cov.logos, cov.chans),
    );

    let mut rows = String::new();
    for g in &guides {
        let (url, gz) = guide_urls(&headers, g);
        let st = guide_status(&app, g);
        let built = st_i64(&st, "built_at_unix");
        let (pill, label) = super::common::guide_state(g, &st, &now_building);
        let h = g.refresh_hours.filter(|h| *h > 0.0).unwrap_or(hours);
        let next = if built > 0 && g.enabled { (timeutil::now_unix().max(built + (h * 3600.0).round() as i64) + 899) / 900 * 900 } else { 0 };
        let uid = format!("url-{}", g.slug);
        rows.push_str(&format!(
            r#"<div class="guide-row{off}" data-id="{id}"><div class="gr-name"><strong>{name}</strong><span class="pill pill-{pill}" data-live="gp-{id}">{label}</span></div><div class="gr-facts muted" data-live="gf-{id}"><span>Updated {upd}</span><span>Next {nxt}</span><span>{ch} channels</span></div><div class="url-box gr-url"><span class="url-fmt" role="group" aria-label="File format"><button type="button" class="on" data-for="{uid}" data-url="{url}">XML</button><button type="button" data-for="{uid}" data-url="{gz}">GZ</button></span><input type="text" id="{uid}" value="{url}" readonly aria-label="{name} guide address"><button type="button" class="copy" data-for="{uid}">{copy}<span>Copy</span></button></div></div>"#,
            off = if g.enabled { "" } else { " is-off" },
            name = esc(&g.name),
            upd = esc(&ago(built)),
            nxt = if next > 0 { esc(&ago(next)) } else if g.enabled { "after the first build".into() } else { "off".into() },
            ch = num(st_i64(&st, "channels")),
            uid = esc(&uid),
            url = esc(&url),
            gz = esc(&gz),
            copy = icon("copy"),
            id = g.id,
        ));
    }

    let history = history_card(&conn, &guides);
    // Until this admin has a second step at login, a small reminder.
    let mfa_note = match ctx.user.as_deref().and_then(|u| super::auth::find_user(&app.data_dir, u)) {
        Some(u) if !super::mfa::enabled(&u) => format!(
            r#"<div class="mfa-note">{lock}<p><strong>Turn on two-factor sign-in.</strong> Your admin account logs in with only a password. Add an authenticator app or a security key in <a href="account">Your account</a>.</p><a class="button secondary" href="account">Set it up</a></div>"#,
            lock = icon("lock"),
        ),
        _ => String::new(),
    };
    let body = format!(
        r#"{mfa_note}{tiles}{setup}<div class="card"><div class="hero-head"><h2>{list}Your guides</h2><a href="guides">Manage guides</a></div><p class="hint mb08">Add a guide's address as an XMLTV guide source in your media server (Emby, Plex, Jellyfin or any XMLTV client).</p><div class="guide-rows" data-live-order>{rows}</div></div>{history}{sig}<script src="assets/page-dashboard.js?v={v}"></script>"#,
        list = icon("list"),
        sig = live_sig((guides.iter().map(|g| (g.id, &g.name, &g.slug, g.enabled)).collect::<std::collections::BTreeSet<_>>(), !setup.is_empty())),
        v = env!("CARGO_PKG_VERSION"),
    );
    html_page(&ctx, page(&ctx, "dashboard", "Dashboard", "", &body))
}

/// The change since the guide's previous successful build: "+12", "−3" or nothing.
fn delta(now: Option<i64>, before: Option<i64>) -> String {
    match (now, before) {
        (Some(n), Some(b)) if n > b => format!(r#"<span class="delta ok-text">+{}</span> "#, num(n - b)),
        (Some(n), Some(b)) if n < b => format!(r#"<span class="delta warn-text">−{}</span> "#, num(b - n)),
        _ => String::new(),
    }
}

/// The last build of each guide, one line per guide. The numbers are those of its
/// last successful build: the guide that is in use.
fn history_card(conn: &Connection, guides: &[db::Guide]) -> String {
    let several = guides.len() > 1;
    let mut rows = String::new();
    let mut count = 0;
    let st = conn.prepare(
        "SELECT r.id, r.started_at, r.finished_at, r.ok, r.duration_secs, r.error,
                o.id, o.started_at, o.channels, o.programmes, o.posters_added, o.ratings_added, o.errors_total, o.summary,
                p.channels, p.programmes, p.posters_added, p.summary
         FROM runs r
         LEFT JOIN runs o ON o.id = (SELECT MAX(x.id) FROM runs x WHERE x.guide_id = r.guide_id AND x.ok = 1)
         LEFT JOIN runs p ON p.id = (SELECT MAX(x.id) FROM runs x WHERE x.guide_id = r.guide_id AND x.ok = 1 AND x.id < o.id)
         WHERE r.id = (SELECT MAX(id) FROM runs WHERE guide_id = ?1)",
    );
    if let Ok(mut st) = st {
        for g in guides {
            let row = st.query_row([g.id], |r| {
                Ok((
                    (r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, Option<bool>>(3)?, r.get::<_, Option<f64>>(4)?, r.get::<_, Option<String>>(5)?),
                    (r.get::<_, Option<i64>>(6)?, r.get::<_, Option<i64>>(7)?, r.get::<_, Option<i64>>(8)?, r.get::<_, Option<i64>>(9)?, r.get::<_, Option<i64>>(10)?),
                    (r.get::<_, Option<i64>>(11)?, r.get::<_, Option<i64>>(12)?, r.get::<_, Option<String>>(13)?),
                    (r.get::<_, Option<i64>>(14)?, r.get::<_, Option<i64>>(15)?, r.get::<_, Option<i64>>(16)?, r.get::<_, Option<String>>(17)?),
                ))
            });
            let Ok(((run, started, finished, ok, dur, error), (last_ok, ok_started, ch, pr, posters), (ratings, errs, summary), (p_ch, p_pr, p_posters, p_summary))) = row
            else {
                continue;
            };
            {
                count += 1;
                let id = g.id;
                // Is the last build the one the numbers are from?
                let current = last_ok == Some(run);
                let res = if finished.is_none() {
                    "In progress"
                } else if ok == Some(true) {
                    "OK"
                } else if error.as_deref() == Some("cancelled") {
                    "Cancelled"
                } else if error.as_deref() == Some("interrupted") {
                    "Interrupted"
                } else {
                    "Failed"
                };
                let cls = match res {
                    "OK" => "ok",
                    "Failed" => "failed",
                    "In progress" => "building",
                    _ => "off",
                };
                let rs: Value = summary.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
                let v = |k: &str| match rs.get(k).and_then(|x| x.as_i64()) {
                    Some(n) => num(n),
                    None => r#"<span class="muted">n/a</span>"#.to_string(),
                };
                let opt = |n: Option<i64>| n.map(num).unwrap_or_default();
                let ps: Value = p_summary.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
                // Only a finished build can be compared.
                let d = |n: Option<i64>, b: Option<i64>| if current { delta(n, b) } else { String::new() };
                let dv = |k: &str| d(rs.get(k).and_then(|x| x.as_i64()), ps.get(k).and_then(|x| x.as_i64()));
                let bytes = |k: &str| match rs.get(k).and_then(|x| x.as_i64()) {
                    Some(b) if b >= 1_048_576 => format!("{:.1} MB", b as f64 / 1_048_576.0),
                    Some(b) => format!("{} KB", (b as f64 / 1024.0).round() as i64),
                    None => r#"<span class="muted">n/a</span>"#.to_string(),
                };
                // Warnings belong to the build they were made in.
                let warns = if current { rs.get("warnings").and_then(|w| w.as_array()).cloned().unwrap_or_default() } else { Vec::new() };
                let errors = if current { rs.get("errors").and_then(|w| w.as_array()).cloned().unwrap_or_default() } else { Vec::new() };
                let notes = if current { errs.unwrap_or(0) + warns.len() as i64 } else { 0 };
                let groups: String = rs
                    .get("categories_by_group")
                    .and_then(|g| g.as_object())
                    .map(|m| m.iter().map(|(k, n)| format!(r#"<dt class="sub">{}</dt><dd>{}</dd>"#, esc(k), num(n.as_i64().unwrap_or(0)))).collect())
                    .unwrap_or_default();
                let notes_html: String = warns
                    .iter()
                    .filter_map(|w| w.as_str())
                    .map(|w| format!(r#"<p class="warn-text run-note">{}</p>"#, esc(w)))
                    .chain(errors.iter().take(12).filter_map(|e| e.as_str()).map(|e| format!(r#"<p class="bad-text run-note">{}</p>"#, esc(e))))
                    .collect();
                let err_line = error.as_deref().filter(|e| !e.is_empty()).map(|e| if e == "interrupted" { "Cut short by a restart or update; the previous guide was kept." } else { e }).map(|e| format!(r#"<p class="bad-text mb06">{}</p>"#, esc(e))).unwrap_or_default();
                let gcell = if several { format!("<td>{}</td>", esc(&g.name)) } else { String::new() };
                let from = match ok_started.filter(|_| !current) {
                    Some(t) => format!(r#"<p class="muted mb06">The numbers are from the last successful build, {}.</p>"#, esc(&when(t))),
                    None => String::new(),
                };
                rows.push_str(&format!(
                    r#"<tr class="run-row" tabindex="0" aria-expanded="false" aria-controls="run-g{id}"><td class="chev-col"><span class="chev" aria-hidden="true">&#8250;</span></td>{gcell}<td><span class="pill pill-{cls}">{res}</span>{nt}</td><td>{when}</td><td class="num">{dur}</td><td class="num">{d_ch}{ch}</td><td class="num">{d_pr}{pr}</td><td class="num">{d_logos}{logos}</td><td class="num">{d_posters}{posters}</td><td class="num">{d_groups}{groupsadded}</td></tr><tr class="run-detail" id="run-g{id}" hidden><td colspan="{cols}">{err_line}{from}<div class="run-grid"><section><h4>Logos</h4><dl><dt>Kept from the source</dt><dd>{l1}</dd><dt>From overrides</dt><dd>{l2}</dd><dt>From tv-logos</dt><dd>{l3}</dd><dt>From iptv-org</dt><dd>{l4}</dd><dt>Still missing</dt><dd>{l5}</dd></dl></section><section><h4>Added to programmes (in total)</h4><dl><dt>Posters</dt><dd>{posters}</dd><dt>Ratings</dt><dd>{ratings}</dd><dt>IMDb ratings</dt><dd>{imdb}</dd><dt class="sub">Posters from TVmaze</dt><dd>{tvm}</dd><dt class="sub">Posters from TheSportsDB</dt><dd>{sdb}</dd><dt>Descriptions</dt><dd>{descs}</dd><dt>Groups</dt><dd>{groupsadded}</dd>{groups}</dl></section><section><h4>TMDB titles</h4><dl><dt>Titles in the guide</dt><dd>{t1}</dd><dt>From the cache</dt><dd>{t2}</dd><dt>Looked up</dt><dd>{t3}</dd><dt>Not on TMDB</dt><dd>{t4}</dd><dt>Left for later</dt><dd>{t5}</dd><dt>Skipped (news, sports, filler)</dt><dd>{t6}</dd><dt>TVmaze looked up</dt><dd>{t7}</dd><dt>TheSportsDB left for later</dt><dd>{t8}</dd></dl></section><section><h4>Output</h4><dl><dt>.xml</dt><dd>{xb}</dd><dt>.xml.gz</dt><dd>{gb}</dd><dt>Dropped (days limit)</dt><dd>{dropped}</dd></dl></section></div>{notes_html}</td></tr>"#,
                    nt = if notes > 0 { format!(r#" <span class="muted">· {notes} note{}</span>"#, if notes > 1 { "s" } else { "" }) } else { String::new() },
                    when = esc(&when(started)),
                    dur = dur.map(|d| format!("{} s", d.round() as i64)).unwrap_or_default(),
                    ch = opt(ch),
                    pr = opt(pr),
                    logos = v("logos_inserted"),
                    d_ch = d(ch, p_ch),
                    d_pr = d(pr, p_pr),
                    d_logos = dv("logos_inserted"),
                    d_posters = d(posters, p_posters),
                    d_groups = dv("categories_added"),
                    posters = posters.map(num).unwrap_or_else(|| v("posters_added")),
                    ratings = ratings.map(num).unwrap_or_else(|| v("ratings_added")),
                    groupsadded = v("categories_added"),
                    cols = if several { 10 } else { 9 },
                    l1 = v("logos_detected"),
                    l2 = v("logos_from_overrides"),
                    l3 = v("logos_from_tvlogos"),
                    l4 = v("logos_from_iptv"),
                    l5 = v("logos_missing"),
                    imdb = v("imdb_ratings_added"),
                    tvm = v("posters_from_tvmaze"),
                    sdb = v("posters_from_sportsdb"),
                    descs = v("descs_added"),
                    t1 = v("tmdb_titles"),
                    t2 = v("tmdb_cache_hits"),
                    t3 = v("tmdb_lookups"),
                    t4 = v("tmdb_not_found"),
                    t5 = v("tmdb_deferred"),
                    t6 = v("tmdb_skipped"),
                    t7 = v("tvmaze_lookups"),
                    t8 = v("sportsdb_pending"),
                    xb = bytes("xml_bytes"),
                    gb = bytes("gz_bytes"),
                    dropped = v("programmes_dropped"),
                ));
            }
        }
    }
    let table = if count == 0 {
        r#"<p class="muted">No builds yet.</p>"#.to_string()
    } else {
        format!(
            r#"<div class="table-scroll"><table class="compact runs"><thead><tr><th class="chev-col"></th>{gh}<th>Result</th><th>Last build</th><th class="num">Duration</th><th class="num" title="All channels in this guide">Channels</th><th class="num" title="All programmes in this guide">Programmes</th><th class="num" title="Channel logos in this guide that came from EPGarr (the source had none)">Logos</th><th class="num" title="Programmes in this guide with a poster from EPGarr (the source had none)">Posters</th><th class="num" title="Programmes in this guide with a category from EPGarr, e.g. Movie, News, Sports">Groups</th></tr></thead><tbody>{rows}</tbody></table></div>"#,
            gh = if several { "<th>Guide</th>" } else { "" },
        )
    };
    format!(
        r#"<div class="card" id="history" data-live="history"><div class="hero-head"><h2>{ic}Last builds</h2></div>{note}{table}</div>"#,
        note = if count == 0 { "" } else { r#"<p class="hint mb08">One line per guide, updated with each build. The numbers are totals for the whole guide; + and − show the change since the build before. Click a line for more.</p>"# },
        ic = icon("history"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn history_shows_totals_and_changes() {
        let conn = db::open_memory();
        conn.execute("INSERT INTO guides (name, slug, sort_order) VALUES ('A', 'a', 0), ('B', 'b', 1)", []).unwrap();
        let add = |guide: i64, ok: i64, posters: Option<i64>, groups: i64, error: Option<&str>| {
            conn.execute(
                "INSERT INTO runs (started_at, finished_at, ok, channels, programmes, posters_added, errors_total, error, summary, guide_id)
                 VALUES (1, 2, ?1, 5, 100, ?2, 0, ?3, ?4, ?5)",
                params![ok, posters, error, format!(r#"{{"categories_added":{groups},"logos_inserted":3}}"#), guide],
            )
            .unwrap();
        };
        add(1, 1, Some(35), 900, None);
        add(2, 1, Some(7), 1, None);
        add(1, 0, None, 0, Some("interrupted"));
        add(1, 1, Some(38_512), 850, None);
        add(1, 1, Some(38_512), 850, None);
        let guides = db::guides(&conn).unwrap();
        let rows = |conn: &Connection| -> Vec<String> {
            history_card(conn, &guides).split(r#"<tr class="run-row""#).skip(1).map(String::from).collect()
        };
        let r = rows(&conn);
        assert_eq!(r.len(), 2, "one line per guide");
        assert!(r[0].contains(">A<") && r[0].contains("38,512") && !r[0].contains("delta"), "nothing changed: {}", r[0]);
        assert!(r[1].contains(">B<") && !r[1].contains("delta"), "no earlier build");
        add(1, 1, Some(38_500), 900, None);
        let r = rows(&conn);
        assert!(r[0].contains("−12</span> 38,500") && r[0].contains("+50</span> 900"), "{}", r[0]);
        // A build that did not finish: its result, with the numbers of the guide in use.
        add(1, 0, None, 0, Some("interrupted"));
        let r = rows(&conn);
        assert!(r[0].contains("Interrupted") && r[0].contains("38,500") && !r[0].contains("delta") && r[0].contains("last successful build"), "{}", r[0]);
    }
}
