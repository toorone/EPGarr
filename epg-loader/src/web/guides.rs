//! The Guides page (guides): each guide's card, add/edit dialog, order,
//! build, source test, turn off, delete.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use rusqlite::params;
use serde_json::json;
use std::collections::HashMap;

use super::common::{ago, default_hours, guide_status, guide_urls, hours_text, num, source_label, st_i64};
use super::html::{csrf_field, esc, icon, page, page_data};
use super::{auth, html_page, jobs, json, redirect, Ctx, Shared};
use crate::db;
use crate::timeutil;

/// A posted form: the first value of each field, plus repeated fields (ids[]).
pub struct Posted(pub Vec<(String, String)>);

impl Posted {
    pub fn get(&self, k: &str) -> String {
        self.0.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default()
    }
    pub fn all(&self, k: &str) -> Vec<String> {
        self.0.iter().filter(|(n, _)| n == k).map(|(_, v)| v.clone()).collect()
    }
    pub fn has(&self, k: &str) -> bool {
        self.0.iter().any(|(n, v)| n == k && !v.is_empty())
    }
}

fn form_data(headers: &HeaderMap, g: &db::Guide) -> serde_json::Value {
    let (url, _) = guide_urls(headers, g);
    json!({
        "id": g.id, "name": g.name, "slug": g.slug, "source_url": g.source_url,
        "days": g.days.map(|d| d.to_string()).unwrap_or_default(),
        "refresh_hours": g.refresh_hours.map(hours_text).unwrap_or_default(),
        "logo_country": g.logo_country.clone().unwrap_or_default(),
        "enabled": g.enabled, "url": url,
    })
}

/// "HTTPS://Host/path/guide.xml.gz" and "http://host/path/guide.xml" are the same source.
fn source_key(s: &str) -> String {
    let s = s.trim().to_lowercase();
    let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(&s).to_string();
    let s = s.trim_end_matches('/');
    s.strip_suffix(".gz").unwrap_or(s).to_string()
}

pub fn same_source(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && source_key(a) == source_key(b)
}

pub fn unique_slug(guides: &[db::Guide], name: &str, except: i64) -> String {
    let base = db::slugify(name);
    let taken: Vec<&str> = guides.iter().filter(|g| g.id != except).map(|g| g.slug.as_str()).collect();
    let mut slug = base.clone();
    let mut i = 2;
    while taken.contains(&slug.as_str()) {
        slug = format!("{base}-{i}");
        i += 1;
    }
    slug
}

pub async fn page_get(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let ctx = app.ctx(&headers);
    if ctx.user.is_none() {
        return auth::login_page(&app, &ctx, "guides");
    }
    if !ctx.admin {
        return super::viewer_home(&ctx);
    }
    // The source test in the add/edit dialog polls this.
    if q.contains_key("check") {
        let running = app.jobs.running().is_some_and(|j| j.name == "check-guide");
        let result = if running { None } else { jobs::guide_check(&app, "@form") };
        return json(
            &ctx,
            StatusCode::OK,
            json!({ "running": running, "result": result.map(|(ok, detail, at)| json!({ "ok": ok, "detail": detail, "at": at })) }),
        );
    }
    let guides = app.db().ok().and_then(|c| db::guides(&c).ok()).unwrap_or_default();
    let open = if q.contains_key("add") {
        Some(json!({}))
    } else {
        q.get("edit").and_then(|id| id.parse::<i64>().ok()).and_then(|id| guides.iter().find(|g| g.id == id)).map(|g| form_data(&headers, g))
    };
    let body = format!(
        r#"{nav}<div class="set-panel-head"><h2>XML Lineup</h2><button type="button" class="button" data-add>+ Add guide</button></div>{}"#,
        render(&app, &ctx, &headers, &guides, open),
        nav = guides_tabs("guides"),
    );
    html_page(&ctx, page(&ctx, "guides", "XML Lineup", "", &body))
}

/// The three pages under TV Guide in the menu, as tabs at the top (for touch screens, where there is no hover).
pub fn guides_tabs(on: &str) -> String {
    let t = |key: &str, label: &str| format!(r#"<a href="{key}"{cur}>{label}</a>"#, cur = if key == on { r#" class="active" aria-current="page""# } else { "" });
    format!(r#"<nav class="page-tabs phone-only" aria-label="TV Guide">{}{}{}</nav>"#, t("tv", "TV Guide"), t("guides", "XML Lineup"), t("lineup", "Local Lineup"))
}

fn render(app: &Shared, ctx: &Ctx, headers: &HeaderMap, guides: &[db::Guide], open: Option<serde_json::Value>) -> String {
    let csrf = csrf_field(ctx);
    let hours = default_hours(app);
    let building = jobs::build_running(app);
    let now_building = super::common::building_now(app);
    let mut cards = String::new();
    for g in guides {
        let (url, gz_url) = guide_urls(headers, g);
        let st = guide_status(app, g);
        let built = st_i64(&st, "built_at_unix");
        let (pill, label) = super::common::guide_state(g, &st, &now_building);
        let h = g.refresh_hours.filter(|h| *h > 0.0).unwrap_or(hours);
        let next = if built > 0 && g.enabled {
            let due = (timeutil::now_unix()).max(built + (h * 3600.0).round() as i64);
            (due + 899) / 900 * 900
        } else {
            0
        };
        let check = jobs::guide_check(app, &g.slug)
            .map(|(ok, detail, at)| {
                format!(r#"<p class="guide-test {}">Source test {}: {}</p>"#, if ok { "ok-text" } else { "bad-text" }, esc(&ago(at)), esc(&detail))
            })
            .unwrap_or_default();
        let err = if pill == "failed" {
            st.get("last_error")
                .and_then(|x| x.as_str())
                .map(|e| format!(r#"<p class="bad-text guide-err">{}</p>"#, esc(e)))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let days = g.days.filter(|d| *d > 0).map(|d| format!(" · keeps {d} days")).unwrap_or_default();
        let handle = if guides.len() > 1 {
            format!(r#"<button type="button" class="drag-handle" title="Drag to reorder (or use the arrow keys)" aria-label="Move {n}"><span aria-hidden="true">&#8942;&#8942;</span></button>"#, n = esc(&g.name))
        } else {
            String::new()
        };
        let delete = if guides.len() > 1 {
            let msg = format!("Delete the guide \"{}\"? Its guide files are removed too.", g.name);
            format!(r#"<form method="post" data-confirm="{m}">{csrf}<input type="hidden" name="action" value="delete_guide"><input type="hidden" name="id" value="{id}"><button class="danger-text">Delete</button></form>"#, m = esc(&msg), id = g.id)
        } else {
            String::new()
        };
        let has_file = app.output_dir.join("guides").join(format!("{}.xml", g.slug)).is_file();
        cards.push_str(&format!(
            r#"<article class="card guide-card{off}" data-id="{id}"><div class="hero-head">{handle}<h2 title="{name}">{tv}<span>{name}</span></h2><div class="head-actions"><a class="ga-icon" href="tv?guide={slug}" title="View in TV Guide" aria-label="View {name} in TV Guide">{eye}</a><button type="button" class="ga-icon" title="Edit" aria-label="Edit {name}" data-edit="{data}">{edit}</button><details class="ga-more"><summary aria-label="More actions" title="More actions"><span aria-hidden="true">&#8943;</span></summary><div class="ga-menu"><form method="post">{csrf}<input type="hidden" name="action" value="test_guide"><input type="hidden" name="id" value="{id}"><button>Test source</button></form><form method="post">{csrf}<input type="hidden" name="action" value="toggle_guide"><input type="hidden" name="id" value="{id}"><button>{toggle}</button></form>{delete}</div></details></div></div><div class="guide-state"><span class="pill pill-{pill}" data-live="gp-{id}">{label}</span><span class="src-tag src-{kind}" title="Where this guide comes from">{kind_label}</span><form method="post" class="inline">{csrf}<input type="hidden" name="action" value="build_guide"><input type="hidden" name="id" value="{id}"><button class="secondary" data-live="gb-{id}"{dis}>{play}Build now</button></form></div><p class="guide-src muted" data-live="gs-{id}">{src}{days} · every {every} h</p><div data-live="gc-{id}">{check}{err}</div><dl class="guide-facts" data-live="gf-{id}"><dt>Channels</dt><dd>{ch}</dd><dt>Programmes</dt><dd>{pr}</dd><dt>Last update</dt><dd>{last}</dd><dt>Next update</dt><dd>{nxt}</dd></dl><div class="url-box"><span class="url-fmt" role="group" aria-label="File format"><button type="button" class="on" data-for="url-{slug}" data-url="{url}">XML</button><button type="button" data-for="url-{slug}" data-url="{gz}">GZ</button></span><input type="text" id="url-{slug}" value="{url}" readonly aria-label="{name} guide address"><button type="button" class="copy" data-for="url-{slug}"{nf}>{copy}<span>Copy</span></button></div></article>"#,
            off = if g.enabled { "" } else { " is-off" },
            id = g.id,
            tv = icon("tv"),
            name = esc(&g.name),
            src = esc(&source_label(&g.source_url)),
            kind = super::common::source_kind(&g.source_url).0,
            kind_label = super::common::source_kind(&g.source_url).1,
            every = hours_text(h),
            ch = num(st_i64(&st, "channels")),
            pr = num(st_i64(&st, "programmes")),
            last = esc(&ago(built)),
            nxt = if !g.enabled { "off".to_string() } else if next > 0 { esc(&ago(next)) } else { "—".to_string() },
            slug = esc(&g.slug),
            url = esc(&url),
            gz = esc(&gz_url),
            nf = if has_file { "" } else { r#" title="Not built yet""# },
            copy = icon("copy"),
            dis = if building || !g.enabled { " disabled" } else { "" },
            play = icon("play"),
            eye = icon("eye"),
            edit = icon("edit"),
            data = esc(&form_data(headers, g).to_string()),
            toggle = if g.enabled { "Turn off" } else { "Turn on" },
        ));
    }
    let base = format!("{}/guides/", super::public_url(headers));
    let globals = page_data(&json!({ "EPG_GUIDE_BASE": base, "EPG_OPEN_GUIDE": open.unwrap_or(serde_json::Value::Null) }));
    format!(
        r#"<dialog class="g-dialog" id="g-dialog" aria-labelledby="g-title"><form method="post" class="guide-form" id="g-form" autocomplete="off"><div class="hero-head"><h2 id="g-title">Add a guide</h2><button type="button" class="ghost" data-close aria-label="Close">&times;</button></div>{csrf}<input type="hidden" name="action" value="save_guide"><input type="hidden" name="id" id="g-id" value="0"><label for="g-name">Name</label><input type="text" id="g-name" name="name" maxlength="60" required><p class="hint" id="g-addr">Its address is made from the name, e.g. guides/us-locals.xml.</p><span class="field-label">XMLTV source</span><div class="logo-tabs src-tabs" role="tablist" aria-label="Where the guide comes from"><button type="button" role="tab" class="on" aria-selected="true" data-src-tab="own">Source address</button><button type="button" role="tab" aria-selected="false" data-src-tab="public">Public guides</button></div><div class="src-pane" data-src-pane="own"><label for="g-src" class="sr-only">XMLTV source URL</label><div class="url-box"><input type="text" id="g-src" name="source_url" placeholder="https://example.com/guide.xml.gz" required><button type="button" class="secondary" id="g-test">Test source</button></div><p class="hint" id="g-test-out">Plain or gzipped XMLTV, or a file in /data/sources.</p></div><div class="src-pane g-presets-box" data-src-pane="public" hidden><p class="hint mt0">Free guides from public sites, or the lineups in your Schedules Direct account. Choose a site, find your country, region or lineup, and click it: its address is filled in for you.</p><div class="tm-kind" id="g-prov" role="group" aria-label="Guide site"></div><input type="text" id="g-pfilter" placeholder="Filter, e.g. United States" autocomplete="off"><div class="g-plist" id="g-plist" role="listbox" aria-label="Public guides"></div><p class="hint" id="g-pmsg"></p></div><div class="row"><div><label for="g-days">Days to keep</label><input type="number" id="g-days" name="days" min="0" max="60" placeholder="all"><p class="hint">Empty or 0 keeps everything.</p></div><div><label for="g-hours">Rebuild every (hours)</label><input type="number" id="g-hours" name="refresh_hours" min="0.5" max="168" step="0.5" placeholder="{dh} (default)"><p class="hint">Empty uses the default.</p></div><div><label for="g-lc">Logo country</label><select id="g-lc" name="logo_country">{lc}</select><p class="hint">For channels without a country.</p></div></div><label class="check"><input type="checkbox" name="enabled" id="g-enabled" value="1" checked> Build this guide on the schedule</label><div class="form-actions"><button>Save guide</button><button type="button" class="ghost" data-close>Cancel</button></div></form></dialog><div class="guide-list" data-live-order>{cards}</div>{sig}{globals}<script src="assets/page-guides.js?v={v}"></script>"#,
        dh = hours_text(hours),
        lc = super::choices::logo_country_options("", Some("Default")),
        sig = super::common::live_sig(guides.iter().map(|g| (g.id, form_data(headers, g).to_string())).collect::<std::collections::BTreeSet<_>>()),
        v = env!("CARGO_PKG_VERSION"),
    )
}

/// Check the guide form. Returns the fields or the problems.
struct GuideInput {
    name: String,
    source_url: String,
    days: Option<i64>,
    hours: Option<f64>,
    lc: Option<String>,
    enabled: bool,
}

pub fn check_name(name: &str) -> Option<&'static str> {
    let ok = !name.trim().is_empty() && name.chars().count() <= 60 && !name.chars().any(char::is_control);
    (!ok).then_some("Give the guide a name (up to 60 characters).")
}

/// A source address: http(s), or an XMLTV file in /data/sources.
pub fn check_source(src: &str, data_dir: &std::path::Path, allow_lan: bool) -> Option<&'static str> {
    if src.is_empty() {
        return Some("The XMLTV source URL is required.");
    }
    if src.len() > 2000 || src.chars().any(char::is_control) {
        return Some("The XMLTV source URL is not valid.");
    }
    if src.starts_with('/') {
        return crate::source::check_path(src, data_dir);
    }
    if let Some(id) = src.strip_prefix("sd:") {
        let ok = !id.is_empty() && id.len() <= 60 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        return (!ok).then_some("A Schedules Direct source is sd: and a lineup id, e.g. sd:USA-IL57303-X.");
    }
    if let Some(name) = src.strip_prefix("gn:") {
        return crate::lineup::id_file_path(data_dir, name).is_none().then_some("A Gracenote-ID source is gn: and the name of an .m3u or .csv file in /data/sources.");
    }
    match reqwest::Url::parse(src) {
        Ok(u) if ["http", "https"].contains(&u.scheme()) && u.host_str().is_some_and(|h| !h.is_empty()) => {
            (!allow_lan && crate::source::names_private(&u)).then_some(crate::source::LAN)
        }
        _ => Some("The source must be an http(s) URL, or a file in /data/sources."),
    }
}

fn guide_input(f: &Posted, data_dir: &std::path::Path, allow_lan: bool) -> Result<GuideInput, Vec<String>> {
    let mut e = Vec::new();
    let name = f.get("name").trim().to_string();
    e.extend(check_name(&name).map(String::from));
    let src = f.get("source_url").trim().to_string();
    e.extend(check_source(&src, data_dir, allow_lan).map(String::from));
    let days_s = f.get("days");
    let days = match days_s.trim() {
        "" => None,
        d => match d.parse::<i64>() {
            Ok(n) if (0..=60).contains(&n) => Some(n),
            _ => {
                e.push("Days must be empty (keep everything) or a whole number up to 60.".into());
                None
            }
        },
    };
    let hours_s = f.get("refresh_hours");
    let hours = match hours_s.trim() {
        "" => None,
        h => match h.parse::<f64>() {
            Ok(n) if (0.5..=168.0).contains(&n) => Some(n),
            _ => {
                e.push("Rebuild interval must be empty (use the default) or between 0.5 and 168 hours.".into());
                None
            }
        },
    };
    let lc_s = f.get("logo_country").trim().to_lowercase();
    let lc = if lc_s.is_empty() {
        None
    } else if super::choices::is_logo_country(&lc_s) {
        Some(lc_s)
    } else {
        e.push("Pick a logo country from the list.".into());
        None
    };
    if e.is_empty() {
        Ok(GuideInput { name, source_url: src, days, hours, lc, enabled: f.has("enabled") })
    } else {
        Err(e)
    }
}

/// Accepts normal forms and the page script's FormData (multipart) posts.
pub async fn page_post(State(app): State<Shared>, headers: HeaderMap, req: axum::extract::Request) -> Response {
    let ctx = app.ctx(&headers);
    let (f, _) = super::read_post(req, 0).await;
    let action = f.get("action");
    // These come from the page script, which needs a JSON answer, never a page.
    let script = action == "reorder" || action == "test_source";
    if ctx.user.is_none() {
        if script {
            return json(&ctx, StatusCode::OK, json!({ "error": "You were logged out (EPGarr was restarted or updated). Reload the page and log in again." }));
        }
        return auth::login_page(&app, &ctx, "guides");
    }
    if !ctx.admin {
        return super::viewer_home(&ctx);
    }
    if f.get("csrf") != ctx.csrf {
        if script {
            return json(&ctx, StatusCode::OK, json!({ "error": "The page expired. Reload it and try again." }));
        }
        app.flash(&ctx, "error", "The form expired. Please try again.");
        return redirect(&ctx, "guides");
    }
    let allow_lan = super::common::settings(&app).get("allow_lan_sources").is_some_and(|v| v == "1");
    // A name that leads to a private address is refused here already (and again when it is downloaded).
    if action == "save_guide" && !allow_lan {
        let src = f.get("source_url").trim().to_string();
        if check_source(&src, &app.data_dir, false).is_none() && !src.starts_with('/') && crate::source::resolves_private(&src).await {
            app.flash(&ctx, "error", crate::source::LAN);
            let id = f.get("id").parse::<i64>().unwrap_or(0);
            return redirect(&ctx, &if id == 0 { "guides?add=1".to_string() } else { format!("guides?edit={id}") });
        }
    }
    let conn = match app.db() {
        Ok(c) => c,
        Err(e) => {
            app.flash(&ctx, "error", format!("{e:#}"));
            return redirect(&ctx, "guides");
        }
    };
    let guides = db::guides(&conn).unwrap_or_default();
    let id: i64 = f.get("id").parse().unwrap_or(0);
    let g = guides.iter().find(|g| g.id == id).cloned();
    let back = match f.get("back").as_str() {
        "activity" => "activity#builds",
        _ => "guides",
    };
    match action.as_str() {
        "reorder" => {
            let mut ids: Vec<i64> = f.all("ids[]").iter().filter_map(|s| s.parse().ok()).collect();
            let mut known: Vec<i64> = guides.iter().map(|g| g.id).collect();
            let order = ids.clone();
            ids.sort_unstable();
            known.sort_unstable();
            if ids != known {
                return json(&ctx, StatusCode::OK, json!({ "error": "The list changed; reload the page." }));
            }
            for (i, id) in order.iter().enumerate() {
                let _ = conn.execute("UPDATE guides SET sort_order = ?1 WHERE id = ?2", params![i as i64, id]);
            }
            return json(&ctx, StatusCode::OK, json!({ "ok": true }));
        }
        "test_source" => {
            let src = f.get("source_url").trim().to_string();
            let res = if let Some(e) = check_source(&src, &app.data_dir, allow_lan) {
                json!({ "error": e })
            } else if std::fs::write(app.data_dir.join("check-source.txt"), &src).is_err() {
                json!({ "error": "The data folder is not writable." })
            } else {
                match jobs::start_guide_check(&app, "@form") {
                    e if e.is_empty() => json!({ "ok": true }),
                    e => json!({ "error": e }),
                }
            };
            return json(&ctx, StatusCode::OK, res);
        }
        "save_guide" => {
            let input = guide_input(&f, &app.data_dir, allow_lan);
            let is_new = id == 0;
            match (input, &g) {
                (Err(errs), _) => {
                    for e in errs {
                        app.flash(&ctx, "error", e);
                    }
                    return redirect(&ctx, &if is_new { "guides?add=1".to_string() } else { format!("guides?edit={id}") });
                }
                (Ok(_), None) if !is_new => app.flash(&ctx, "error", "That guide no longer exists."),
                (Ok(i), cur) => {
                    // The same source twice makes two copies of one guide: not allowed, whatever the name.
                    if let Some(o) = guides.iter().find(|o| same_source(&o.source_url, &i.source_url) && (is_new || o.id != id)) {
                        app.flash(&ctx, "error", format!("That source is already used by the guide \"{}\".", o.name));
                        return redirect(&ctx, &if is_new { "guides?add=1".to_string() } else { format!("guides?edit={id}") });
                    }
                    if guides.iter().any(|o| o.name.eq_ignore_ascii_case(&i.name) && (is_new || o.id != id)) {
                        app.flash(&ctx, "error", format!("There is already a guide called \"{}\". Pick another name.", i.name));
                        return redirect(&ctx, &if is_new { "guides?add=1".to_string() } else { format!("guides?edit={id}") });
                    }
                    if is_new {
                        let slug = unique_slug(&guides, &i.name, 0);
                        let order: i64 = conn.query_row("SELECT COALESCE(MAX(sort_order), 0) + 1 FROM guides", [], |r| r.get(0)).unwrap_or(1);
                        let r = conn.execute(
                            "INSERT INTO guides (name, slug, source_url, days, refresh_hours, logo_country, enabled, created_at, sort_order)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                            params![i.name, slug, i.source_url, i.days, i.hours, i.lc, i.enabled, timeutil::now_unix(), order],
                        );
                        // The first guide, added from Get started: back to its remaining steps.
                        if r.is_ok() && guides.is_empty() {
                            app.flash(&ctx, "ok", format!("Guide \"{}\" added. Finish the steps below.", i.name));
                            return redirect(&ctx, "./");
                        }
                        match r {
                            Ok(_) => app.flash(&ctx, "ok", format!("Guide \"{}\" added. Press Build now to create it; its address is {}/guides/{slug}.xml", i.name, super::public_url(&headers))),
                            Err(e) => app.flash(&ctx, "error", format!("Could not save the guide: {e}")),
                        }
                    } else if let Some(cur) = cur {
                        let slug = if db::slugify(&i.name) == db::slugify(&cur.name) { cur.slug.clone() } else { unique_slug(&guides, &i.name, cur.id) };
                        let r = conn.execute(
                            "UPDATE guides SET name = ?1, slug = ?2, source_url = ?3, days = ?4, refresh_hours = ?5, logo_country = ?6, enabled = ?7 WHERE id = ?8",
                            params![i.name, slug, i.source_url, i.days, i.hours, i.lc, i.enabled, cur.id],
                        );
                        match r {
                            Ok(_) => {
                                if slug != cur.slug {
                                    app.flash(&ctx, "warn", format!("The address of \"{}\" changes to {}/guides/{slug}.xml with its next build. Update it in your media server; the old file is removed after that build.", i.name, super::public_url(&headers)));
                                }
                                app.flash(&ctx, "ok", format!("Guide \"{}\" saved. It applies from the next build.", i.name));
                            }
                            Err(e) => app.flash(&ctx, "error", format!("Could not save the guide: {e}")),
                        }
                    }
                }
            }
        }
        "toggle_guide" => {
            if let Some(g) = &g {
                let _ = conn.execute("UPDATE guides SET enabled = ?1 WHERE id = ?2", params![!g.enabled, g.id]);
                app.flash(&ctx, "ok", format!("Guide \"{}\" {}", g.name, if g.enabled { "turned off. Its file stays as it is." } else { "turned on." }));
            }
        }
        "delete_guide" => {
            if let Some(g) = &g {
                if guides.len() <= 1 {
                    app.flash(&ctx, "error", "This is the only guide, so it cannot be deleted. Turn it off instead.");
                } else {
                    for t in ["guide_programmes", "guide_channels", "runs", "tmdb_wanted", "sports_wanted", "missing_logos", "channel_logo_sources"] {
                        let _ = conn.execute(&format!("DELETE FROM {t} WHERE guide_id = ?1"), params![g.id]);
                    }
                    let _ = conn.execute("DELETE FROM guides WHERE id = ?1", params![g.id]);
                    let dir = app.output_dir.join("guides");
                    for f in [format!("{}.xml", g.slug), format!("{}.xml.gz", g.slug), format!("status-{}.json", g.id)] {
                        let _ = std::fs::remove_file(dir.join(f));
                    }
                    app.flash(&ctx, "ok", format!("Guide \"{}\" deleted, with its guide files.", g.name));
                }
            }
        }
        "build_guide" => {
            if let Some(g) = &g {
                match jobs::start_build(&app, Some(&g.slug), &g.name) {
                    e if e.is_empty() => app.flash(&ctx, "ok", format!("Building \"{}\". Follow it on the Activity page.", g.name)),
                    e => app.flash(&ctx, "error", e),
                }
            }
        }
        "test_guide" => {
            if let Some(g) = &g {
                match jobs::start_guide_check(&app, &g.slug) {
                    e if e.is_empty() => app.flash(&ctx, "ok", format!("Testing the source of \"{}\". The result shows on its card in a few seconds.", g.name)),
                    e => app.flash(&ctx, "error", e),
                }
            }
        }
        _ => {}
    }
    redirect(&ctx, back)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_checked() {
        let d = std::path::Path::new("/data");
        for ok in ["https://x.com/a.xml.gz", "http://user:pw@8.8.8.8:8080/xmltv.php?u=1", "/data/sources/guide.xml", "/data/sources/us/guide.xml.gz"] {
            assert_eq!(check_source(ok, d, false), None, "{ok}");
        }
        for bad in ["", "x", "ftp://x/a.xml", "javascript:alert(1)", "http://", "file:///etc/passwd", "/etc/passwd", "/data/users.json", "/data/guides/a.xml",
                    "/data/sources/../users.xml", "/data/sources/a.json", "/data/sourcesx/a.xml", "/media/guide.xml", "https://x/a\nb"] {
            assert!(check_source(bad, d, true).is_some(), "{bad}");
        }
        for lan in ["http://192.168.1.5/x.xml", "http://localhost:8080/x", "http://[::1]/x", "http://169.254.169.254/latest", "http://2130706433/"] {
            assert_eq!(check_source(lan, d, false), Some(crate::source::LAN), "{lan}");
            assert_eq!(check_source(lan, d, true), None, "{lan}");
        }
        assert!(check_name("a\u{0}b").is_some() && check_name(" ").is_some() && check_name("US Locals").is_none());
    }

    #[test]
    fn the_same_source_in_another_spelling_is_the_same() {
        assert!(same_source("https://epgshare01.online/epgshare01/epg_ripper_US2.xml.gz", "http://EPGSHARE01.online/epgshare01/epg_ripper_US2.xml"));
        assert!(same_source(" https://x/guide.xml/ ", "https://x/guide.xml"));
        assert!(!same_source("https://x/a.xml", "https://x/b.xml"));
        assert!(!same_source("", ""));
    }
}
