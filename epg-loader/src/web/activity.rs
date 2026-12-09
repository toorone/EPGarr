//! The Activity page (activity): background lookups and guide builds, live.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};
use std::collections::HashMap;

use super::common::{guide_status, num, settings, st_i64, when};
use super::html::{csrf_field, esc, icon, page, page_data};
use super::{auth, html_page, jobs, json, redirect, Shared};
use crate::db;

pub fn data(app: &Shared) -> Value {
    let e = crate::enrich::read_status(&app.data_dir);
    let active = jobs::enrich_running(app);
    let (mut cached, mut matched, mut tvmaze, mut sports) = (0i64, 0i64, 0i64, 0i64);
    let sdb = crate::sportsdb::read_status(&app.data_dir);
    let (mut sp_total, mut sp_done, mut sp_found) = (0usize, 0usize, 0usize);
    let sp_on = settings(app).get("sportsdb").map_or(true, |v| v != "0");
    if let Ok(conn) = app.db() {
        if let Ok((n, f)) = conn.query_row("SELECT COUNT(*), COALESCE(SUM(found), 0) FROM tmdb_cache", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))) {
            cached = n;
            matched = f;
        }
        if sp_on {
            if let (Ok(w), Ok(c)) = (db::sports_wanted(&conn), crate::sportsdb::Cache::load(&conn)) {
                (sp_total, sp_done, sp_found) = c.counts(&w, crate::timeutil::now_unix());
            }
        }
        tvmaze = conn.query_row("SELECT COUNT(*) FROM tvmaze_cache WHERE found = 1", [], |r| r.get(0)).unwrap_or(0);
        sports = conn.query_row("SELECT COUNT(*) FROM sportsdb_cache WHERE found = 1", [], |r| r.get(0)).unwrap_or(0);
    }
    let titles = e.titles as i64;
    let done = titles.min((e.cached + e.done) as i64);
    let state = if active {
        "running"
    } else if e.stopped_by_user {
        "paused"
    } else if e.state == "done" && e.pending == 0 {
        "finished"
    } else if e.state == "failed" {
        "failed"
    } else {
        "idle"
    };
    let job = app.jobs.running();
    json!({
        "state": state,
        "phase": e.state,
        "message": e.message,
        "titles": titles,
        "done": done,
        "percent": if titles > 0 { (done as f64 * 1000.0 / titles as f64).round() / 10.0 } else { 0.0 },
        "pending": e.pending,
        "failed": e.failed,
        "skipped": e.skipped,
        "rate": e.rate,
        "eta_secs": e.eta_secs,
        "updated": e.updated_unix,
        "started": e.started_unix,
        "cached": cached,
        "matched": matched,
        "not_found": cached - matched,
        "tvmaze": tvmaze,
        "sports": sports,
        "sports_on": sp_on,
        "services": super::stats::services(app),
        "sports_total": sp_total,
        "sports_done": sp_done,
        "sports_found": sp_found,
        "sports_state": if active { sdb.state.as_str() } else if sdb.state == "running" || sdb.state == "paused" { "" } else { sdb.state.as_str() },
        "sports_message": if sp_total > sp_done || active { sdb.message.as_str() } else { "" },
        "recent": serde_json::to_value(&e.recent).unwrap_or(json!([])),
        "log": jobs::tail(&super::logfile::log_path(&app.data_dir), 400),
        "build_running": jobs::build_running(app),
        "job": job.map(|j| j.label).unwrap_or_default(),
        "now": crate::timeutil::now_unix(),
    })
}

pub async fn page_get(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let ctx = app.ctx(&headers);
    if q.contains_key("json") {
        if ctx.user.is_none() {
            return json(&ctx, StatusCode::UNAUTHORIZED, json!({ "error": "Log in first." }));
        }
        if !ctx.admin {
            return json(&ctx, StatusCode::FORBIDDEN, json!({ "error": "Only admins can do that." }));
        }
        return json(&ctx, StatusCode::OK, data(&app));
    }
    if ctx.user.is_none() {
        return auth::login_page(&app, &ctx, "activity");
    }
    if !ctx.admin {
        return super::viewer_home(&ctx);
    }
    let csrf = csrf_field(&ctx);
    let bg_on = settings(&app).get("tmdb_background").map_or(true, |v| v != "0");
    let guides = app.db().ok().and_then(|c| db::guides(&c).ok()).unwrap_or_default();
    let building = super::common::building_now(&app);
    let rows: String = guides
        .iter()
        .map(|g| {
            let st = guide_status(&app, g);
            let built = st_i64(&st, "built_at_unix");
            let (pill, label) = super::common::guide_state(g, &st, &building);
            format!(
                r#"<tr><td><strong>{name}</strong></td><td><span class="pill pill-{pill}" data-live="as-{id}">{label}</span></td><td data-live="aw-{id}">{when}</td><td data-live="ac-{id}">{ch}</td><td class="row-actions"><form method="post" action="guides" class="inline act-gbuild">{csrf}<input type="hidden" name="action" value="build_guide"><input type="hidden" name="back" value="activity"><input type="hidden" name="id" value="{id}"><button class="secondary"{dis}>Build now</button></form></td></tr>"#,
                name = esc(&g.name),
                when = esc(&when(built)),
                ch = num(st_i64(&st, "channels")),
                id = g.id,
                dis = if g.enabled { "" } else { " disabled" },
            )
        })
        .collect();
    let table = if guides.is_empty() {
        String::new()
    } else {
        format!(r#"<div class="table-scroll"><table class="compact act-guides"><thead><tr><th>Guide</th><th>Status</th><th>Last update</th><th>Channels</th><th></th></tr></thead><tbody>{rows}</tbody></table></div>"#)
    };
    let body = format!(
        r##"<nav class="page-tabs set-tabs act-tabs full" aria-label="Activity sections"><a href="#lookups" data-act-tab="lookups">{grid}Lookups</a><a href="#builds" data-act-tab="builds">{tv}Builds</a><a href="#log" data-act-tab="log">{list}Log</a></nav><div class="card act-main full" id="act" data-act-panel="lookups"><div class="act-head"><div><span class="act-state" id="act-state">…</span><p class="muted act-msg" id="act-msg"></p></div><div class="head-actions"><form method="post" class="inline" id="f-start">{csrf}<input type="hidden" name="action" value="enrich_start"><button>Start</button></form><form method="post" class="inline" id="f-pause" hidden>{csrf}<input type="hidden" name="action" value="enrich_stop"><button class="secondary">Pause</button></form></div></div><div class="progress act-progress" role="progressbar" aria-label="TMDB titles looked up" aria-valuemin="0" aria-valuemax="100"><span id="act-bar"></span></div><div class="act-figures"><div><strong id="act-done">0</strong> of <span id="act-titles">0</span> titles <span class="muted">(<span id="act-pct">0</span>%)</span></div><div><strong id="act-rate">–</strong> <span class="muted">titles/s</span></div><div title="An estimate from the current speed"><strong id="act-eta">–</strong> <span class="muted">est. left</span></div><div class="muted" id="act-updated"></div></div><div id="act-sports" hidden><div class="progress act-progress" role="progressbar" aria-label="TheSportsDB matches looked up" aria-valuemin="0" aria-valuemax="100"><span id="sp-bar"></span></div><div class="act-figures"><div><strong id="sp-done">0</strong> of <span id="sp-total">0</span> matches <span class="muted">(<span id="sp-pct">0</span>%, TheSportsDB)</span></div><div><strong id="sp-found">0</strong> <span class="muted">found</span></div><div class="muted" id="sp-msg"></div></div></div>{resume}</div><section class="tiles act-counts full" data-act-panel="lookups"><div class="tile"><div class="label">Cached</div><div class="value" id="c-cached">0</div><div class="note">titles in the TMDB cache</div></div><div class="tile"><div class="label">Matched</div><div class="value" id="c-matched">0</div><div class="note">found on TMDB</div></div><div class="tile"><div class="label">Not found</div><div class="value" id="c-notfound">0</div><div class="note">no TMDB match</div></div><div class="tile"><div class="label">TVmaze</div><div class="value" id="c-tvmaze">0</div><div class="note">series found there</div></div><div class="tile"><div class="label">TheSportsDB</div><div class="value" id="c-sports">0</div><div class="note">matches found there</div></div><div class="tile"><div class="label">Pending</div><div class="value" id="c-pending">0</div><div class="note">still to look up</div></div><div class="tile"><div class="label">Skipped</div><div class="value" id="c-skipped">0</div><div class="note">news, sports, filler</div></div></section><div class="card full" id="act-services" data-act-panel="lookups"><h2>{list}Found by service</h2><p class="hint mb08" id="sv-hint"></p><div class="table-scroll"><table class="compact sv-table"><thead><tr><th>Service</th><th class="num" title="Titles in your guides this service is asked about">Titles</th><th class="num">Found</th><th class="num">Not found</th><th class="num" title="Not looked up yet">Waiting</th><th class="num" title="Programmes in your guides with a poster from here">Posters</th><th class="num" title="Programmes with an age rating from here">Age ratings</th><th class="num" title="Programmes with a star rating from here">Star ratings</th><th class="num" title="Programmes with a description from here">Descriptions</th></tr></thead><tbody id="sv-rows"></tbody></table></div><div class="sv-browse"><div class="logo-tabs" id="sv-tabs" role="tablist" aria-label="Service"></div><span class="tm-kind" id="sv-kind" role="group" aria-label="Which"><button type="button" data-f="1" class="on">Found</button><button type="button" data-f="0">Not found</button></span><input type="text" id="sv-q" placeholder="Filter by title" autocomplete="off" aria-label="Filter by title"></div><p class="hint" id="sv-msg" role="status"></p><div class="sv-list" id="sv-list"></div></div><div class="card full" data-act-panel="lookups"><h2>{grid}Recently looked up</h2><div class="act-recent" id="act-recent"><p class="muted">Nothing yet.</p></div></div><div class="card full" id="act-build" data-act-panel="builds"><div class="hero-head"><div><h2>{tv}Guide build</h2><p id="act-build-text" class="muted">No guide build is running.</p></div><div class="head-actions"><form method="post" class="inline" id="act-build-start">{csrf}<input type="hidden" name="action" value="build"><button>Build all guides now</button></form><div id="act-build-cancel" hidden><form method="post" class="inline cancel-form" data-confirm="Stop the running task?">{csrf}<input type="hidden" name="action" value="cancel"><button class="danger">Cancel</button></form></div></div></div>{table}</div><div class="card full" id="act-logcard" data-act-panel="log"><h2>{list}Log</h2><p class="hint mt0">Everything EPGarr does, newest at the bottom: guide builds (scheduled or started here), source tests, background lookups and warnings. The same lines are in the container log (docker logs epgarr) and in logs/epgarr.log in the data folder.</p><pre class="act-log act-log-all" id="act-log">…</pre></div>{sig}{d}<script src="assets/page-activity.js?v={v}"></script>"##,
        resume = if bg_on {
            String::new()
        } else {
            r#"<p class="hint mt06">Automatic lookups are off in <a href="settings">Settings</a>; use Start here.</p>"#.to_string()
        },
        sig = super::common::live_sig((guides.iter().map(|g| (g.id, &g.name, g.enabled)).collect::<std::collections::BTreeSet<_>>(), bg_on)),
        grid = icon("grid"),
        list = icon("list"),
        tv = icon("tv"),
        d = page_data(&json!({ "EPG_ACTIVITY": data(&app), "EPG_SUPPORTED": true })),
        v = env!("CARGO_PKG_VERSION"),
    );
    html_page(&ctx, page(&ctx, "activity", "Activity", "", &body))
}

/// Accepts normal forms and the page script's FormData (multipart) posts.
pub async fn page_post(State(app): State<Shared>, headers: HeaderMap, req: axum::extract::Request) -> Response {
    let ctx = app.ctx(&headers);
    if ctx.user.is_none() {
        return auth::login_page(&app, &ctx, "activity");
    }
    if !ctx.admin {
        return super::viewer_home(&ctx);
    }
    let (f, _) = super::read_post(req, 0).await;
    if f.get("csrf") != ctx.csrf {
        app.flash(&ctx, "error", "The form expired. Please try again.");
        return redirect(&ctx, "activity");
    }
    match f.get("action").as_str() {
        "enrich_start" => match jobs::start_enrich(&app) {
            e if e.is_empty() => app.flash(&ctx, "ok", "Background lookups started."),
            e => app.flash(&ctx, "error", e),
        },
        "enrich_stop" => match jobs::stop_enrich(&app).await {
            e if e.is_empty() => app.flash(&ctx, "ok", "Paused. The results so far are kept; press Start to continue."),
            e => app.flash(&ctx, "error", e),
        },
        "build" => match jobs::start_build(&app, None, "") {
            e if e.is_empty() => app.flash(&ctx, "ok", "Guide build started."),
            e => app.flash(&ctx, "error", e),
        },
        "cancel" => match jobs::cancel(&app).await {
            e if e.is_empty() => app.flash(&ctx, "ok", "Cancelled."),
            e => app.flash(&ctx, "error", e),
        },
        _ => {}
    }
    // Back to the tab the button is on.
    redirect(&ctx, if matches!(f.get("action").as_str(), "build" | "cancel") { "activity#builds" } else { "activity" })
}
