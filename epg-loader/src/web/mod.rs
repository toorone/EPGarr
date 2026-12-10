//! `epg-loader serve`: the EPGarr web pages, served by the program itself.
//! The same process also runs the scheduler (the
//! `watch` loop), so one container runs one program.
//!
//! Pages: /, /guides, /tv, /activity, /settings; data for the page scripts:
//! /api/guide, /api/logo.

pub mod activity;
pub mod auth;
pub mod choices;
pub mod common;
pub mod dash;
pub mod guides;
pub mod html;
pub mod jobs;
pub mod live;
pub mod logfile;
pub mod logo;
pub mod mfa;
pub mod lineup;
pub mod presets;
pub mod settings;
pub mod identify;
pub mod stats;
pub mod tv;

use axum::body::Body;
use axum::extract::{Path as UrlPath, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::timeutil;

const SESSION_COOKIE: &str = "epgarr_session";
/// Sessions end after this long without a request.
const SESSION_IDLE_SECS: i64 = 14 * 86_400;
/// The same for someone who has not logged in.
const ANON_IDLE_SECS: i64 = 4 * 3600;
const MAX_SESSIONS: usize = 5_000;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub user: Option<String>,
    /// Fingerprint of the user's password hash: a changed password or removed user ends the session.
    pub fp: String,
    pub csrf: String,
    #[serde(skip)]
    pub flashes: Vec<(String, String)>,
    /// Form values to show again after a failed save.
    #[serde(skip)]
    pub old: HashMap<String, String>,
    pub seen: i64,
    /// Password right, second step still to do (see mfa.rs): who, since when, wrong tries.
    #[serde(skip)]
    pub pending: Option<(String, String, i64, u32)>,
    /// A WebAuthn challenge: (what for, bytes, when).
    #[serde(skip)]
    pub challenge: Option<(String, Vec<u8>, i64)>,
    /// An authenticator app being set up (its secret), and backup codes to show once.
    #[serde(skip)]
    pub totp_setup: Option<String>,
    #[serde(skip)]
    pub shown_codes: Vec<String>,
}

impl Session {
    fn anonymous(csrf: String, now: i64) -> Session {
        Session { user: None, fp: String::new(), csrf, flashes: Vec::new(), old: HashMap::new(), seen: now, pending: None, challenge: None, totp_setup: None, shown_codes: Vec::new() }
    }
}

const SESSIONS_FILE: &str = "sessions.json";

/// Logged-in sessions saved by an earlier run, so a restart or update does not log everyone out.
pub fn load_sessions(data_dir: &Path) -> HashMap<String, Session> {
    let now = timeutil::now_unix();
    std::fs::read(data_dir.join(SESSIONS_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<HashMap<String, Session>>(&b).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, s)| s.user.is_some() && now - s.seen < SESSION_IDLE_SECS)
        .collect()
}

pub struct App {
    pub data_dir: PathBuf,
    /// Where the program writes guides (guides/<slug>.xml) and custom logos (logos/custom).
    pub output_dir: PathBuf,
    /// Static files (app.css, guide.js, favicon.svg).
    pub assets: PathBuf,
    pub sessions: Mutex<HashMap<String, Session>>,
    pub jobs: jobs::Jobs,
    pub live: live::Live,
}

pub type Shared = Arc<App>;

/// What every page needs about the visitor.
pub struct Ctx {
    /// Admins can change everything; other users (viewers) only see the TV Guide.
    pub admin: bool,
    pub sid: String,
    pub new_session: bool,
    /// Reached over https (through a proxy): the cookie is only sent over https then.
    pub secure: bool,
    pub user: Option<String>,
    pub csrf: String,
    /// Flash messages to show on this page (taken from the session).
    pub flashes: Vec<(String, String)>,
    /// The user has a second step at login (authenticator app or a key): the padlock in the menu.
    pub mfa: bool,
}

impl App {
    pub fn db(&self) -> anyhow::Result<Connection> {
        crate::db::open(&self.data_dir)
    }

    /// The visitor's session (created when missing). Takes the pending flash messages.
    pub fn ctx(&self, headers: &HeaderMap) -> Ctx {
        let now = timeutil::now_unix();
        let cookie = cookie_value(headers, SESSION_COOKIE);
        let mut sessions = self.sessions.lock().unwrap();
        // Visitors who never log in are forgotten soon, so they cannot fill the memory.
        sessions.retain(|_, s| now - s.seen < if s.user.is_some() { SESSION_IDLE_SECS } else { ANON_IDLE_SECS });
        if sessions.len() > MAX_SESSIONS {
            sessions.retain(|_, s| s.user.is_some());
        }
        let (sid, new_session) = match cookie {
            Some(c) if sessions.contains_key(&c) => (c, false),
            _ => {
                let id = random_token();
                sessions.insert(id.clone(), Session::anonymous(random_token(), now));
                (id, true)
            }
        };
        let s = sessions.get_mut(&sid).unwrap();
        // A page refreshing itself (live.js) is not the visitor doing something.
        let quiet = headers.contains_key("x-epg-live");
        if !quiet {
            s.seen = now;
        }
        // The user must still exist, be enabled and have the same password as at login.
        let found = s.user.as_deref().and_then(|u| auth::find_user(&self.data_dir, u)).filter(|x| !x.disabled && auth::fingerprint(&x.hash) == s.fp);
        let admin = found.as_ref().is_some_and(|x| x.role == "admin");
        let mfa = found.as_ref().is_some_and(mfa::enabled);
        let user = found.map(|x| x.username);
        if user.is_none() {
            s.user = None;
        }
        let secure = headers.get("x-forwarded-proto").and_then(|h| h.to_str().ok()).is_some_and(|p| p.eq_ignore_ascii_case("https"));
        load_fixed_address(&self.data_dir);
        if admin && !quiet {
            remember_address(&self.data_dir, headers);
        }
        Ctx { admin, mfa, secure, sid, new_session, user, csrf: s.csrf.clone(), flashes: if quiet { Vec::new() } else { std::mem::take(&mut s.flashes) } }
    }

    /// Who is this, without touching the session? Some(is admin) when logged in.
    pub fn peek(&self, headers: &HeaderMap) -> Option<bool> {
        let cookie = cookie_value(headers, SESSION_COOKIE)?;
        let (user, fp) = {
            let sessions = self.sessions.lock().unwrap();
            let s = sessions.get(&cookie).filter(|s| timeutil::now_unix() - s.seen < SESSION_IDLE_SECS)?;
            (s.user.clone()?, s.fp.clone())
        };
        auth::find_user(&self.data_dir, &user).filter(|x| !x.disabled && auth::fingerprint(&x.hash) == fp).map(|x| x.role == "admin")
    }

    pub fn flash(&self, ctx: &Ctx, kind: &str, msg: impl Into<String>) {
        if let Some(s) = self.sessions.lock().unwrap().get_mut(&ctx.sid) {
            s.flashes.push((kind.to_string(), msg.into()));
        }
    }

    /// Log the visitor in under a new session id (one an attacker may have planted
    /// before the login is worth nothing). Answer with the returned context.
    pub fn login(&self, ctx: &Ctx, user: &auth::User) -> Ctx {
        let (sid, csrf) = (random_token(), random_token());
        {
            let mut sessions = self.sessions.lock().unwrap();
            let flashes = sessions.remove(&ctx.sid).map(|s| s.flashes).unwrap_or_default();
            sessions.insert(
                sid.clone(),
                Session { user: Some(user.username.clone()), fp: auth::fingerprint(&user.hash), flashes, ..Session::anonymous(csrf.clone(), timeutil::now_unix()) },
            );
        }
        self.save_sessions();
        Ctx {
            admin: user.role == "admin",
            sid,
            new_session: true,
            secure: ctx.secure,
            user: Some(user.username.clone()),
            csrf,
            flashes: Vec::new(),
            mfa: mfa::enabled(user),
        }
    }

    /// A full login: the session, the last-login time, and a look for a new version.
    pub fn finish_login(self: &Arc<Self>, ctx: &Ctx, user: &auth::User) -> Ctx {
        let ctx = self.login(ctx, user);
        auth::note_success(&self.data_dir, &user.username);
        let a = self.clone();
        tokio::spawn(async move { check_latest(&a, 60).await });
        ctx
    }

    fn with_session<T>(&self, ctx: &Ctx, f: impl FnOnce(&mut Session) -> T) -> Option<T> {
        self.sessions.lock().unwrap().get_mut(&ctx.sid).map(f)
    }

    /// The password was right; the second step comes next.
    pub fn begin_pending(&self, ctx: &Ctx, user: &auth::User) {
        self.with_session(ctx, |s| s.pending = Some((user.username.clone(), auth::fingerprint(&user.hash), timeutil::now_unix(), 0)));
    }

    /// The user waiting for the second step, while it is not too late and nothing changed.
    pub fn pending_user(&self, ctx: &Ctx) -> Option<auth::User> {
        let (name, fp, since, _) = self.with_session(ctx, |s| s.pending.clone()).flatten()?;
        if timeutil::now_unix() - since > mfa::PENDING_SECS {
            self.end_pending(ctx);
            return None;
        }
        auth::find_user(&self.data_dir, &name).filter(|u| !u.disabled && auth::fingerprint(&u.hash) == fp && mfa::enabled(u))
    }

    /// Count a wrong second step; returns the wrong tries so far.
    pub fn pending_failed(&self, ctx: &Ctx) -> u32 {
        self.with_session(ctx, |s| s.pending.as_mut().map_or(0, |p| {
            p.3 += 1;
            p.3
        }))
        .unwrap_or(0)
    }

    pub fn end_pending(&self, ctx: &Ctx) {
        self.with_session(ctx, |s| {
            s.pending = None;
            s.challenge = None;
        });
    }

    pub fn set_challenge(&self, ctx: &Ctx, kind: &str, bytes: Vec<u8>) {
        self.with_session(ctx, |s| s.challenge = Some((kind.to_string(), bytes, timeutil::now_unix())));
    }

    /// The challenge for `kind`, once, while it is fresh.
    pub fn take_challenge(&self, ctx: &Ctx, kind: &str, now: i64) -> Option<Vec<u8>> {
        let (k, b, at) = self.with_session(ctx, |s| s.challenge.take()).flatten()?;
        (k == kind && now - at <= 300).then_some(b)
    }

    pub fn set_totp_setup(&self, ctx: &Ctx, secret: Option<String>) {
        self.with_session(ctx, |s| s.totp_setup = secret);
    }

    pub fn totp_setup(&self, ctx: &Ctx) -> Option<String> {
        self.with_session(ctx, |s| s.totp_setup.clone()).flatten()
    }

    pub fn set_shown_codes(&self, ctx: &Ctx, codes: Vec<String>) {
        self.with_session(ctx, |s| s.shown_codes = codes);
    }

    pub fn take_shown_codes(&self, ctx: &Ctx) -> Vec<String> {
        self.with_session(ctx, |s| std::mem::take(&mut s.shown_codes)).unwrap_or_default()
    }

    pub fn set_old(&self, ctx: &Ctx, old: HashMap<String, String>) {
        if let Some(s) = self.sessions.lock().unwrap().get_mut(&ctx.sid) {
            s.old = old;
        }
    }

    pub fn take_old(&self, ctx: &Ctx) -> HashMap<String, String> {
        self.sessions.lock().unwrap().get_mut(&ctx.sid).map(|s| std::mem::take(&mut s.old)).unwrap_or_default()
    }

    pub fn logout(&self, ctx: &Ctx) {
        self.sessions.lock().unwrap().remove(&ctx.sid);
        self.save_sessions();
    }

    /// Save the logged-in sessions (not the anonymous ones) to the data folder.
    pub fn save_sessions(&self) {
        let json = {
            let sessions = self.sessions.lock().unwrap();
            let logged_in: HashMap<&String, &Session> = sessions.iter().filter(|(_, s)| s.user.is_some()).collect();
            serde_json::to_vec(&logged_in).unwrap_or_default()
        };
        let path = self.data_dir.join(SESSIONS_FILE);
        if crate::output::write_atomic(&path, &json).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
}

/// 32 random bytes as hex, from the kernel.
pub fn random_token() -> String {
    let mut b = [0u8; 32];
    getrandom::getrandom(&mut b).expect("the operating system has no random numbers");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// Scripts, styles, data and forms only from EPGarr's own files, nothing inline;
/// pictures (logos, posters) from anywhere on the web.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data: blob: http: https:; connect-src 'self'; \
                   form-action 'self'; base-uri 'none'; frame-ancestors 'none'";
/// For files (guides are XML from elsewhere: opened in a browser, nothing in them may run).
const FILE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; sandbox";

/// Add the session cookie when the session is new.
pub fn with_cookie(ctx: &Ctx, mut r: Response) -> Response {
    if ctx.new_session {
        let c = format!("{SESSION_COOKIE}={}; Path=/; HttpOnly; SameSite=Lax{}", ctx.sid, if ctx.secure { "; Secure" } else { "" });
        if let Ok(v) = HeaderValue::from_str(&c) {
            r.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    r
}

/// On every answer, errors included (files have their own policy already).
async fn secure(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.entry("Content-Security-Policy").or_insert(HeaderValue::from_static(CSP));
    h.insert("X-Content-Type-Options", HeaderValue::from_static("nosniff"));
    h.insert("X-Frame-Options", HeaderValue::from_static("DENY"));
    h.insert("Referrer-Policy", HeaderValue::from_static("same-origin"));
    r
}

pub fn html_page(ctx: &Ctx, body: String) -> Response {
    let mut r = (StatusCode::OK, body).into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    with_cookie(ctx, r)
}

pub fn redirect(ctx: &Ctx, to: &str) -> Response {
    let mut r = StatusCode::SEE_OTHER.into_response();
    if let Ok(v) = HeaderValue::from_str(to) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    with_cookie(ctx, r)
}

pub fn json(ctx: &Ctx, status: StatusCode, v: serde_json::Value) -> Response {
    let mut r = (status, v.to_string()).into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    with_cookie(ctx, r)
}

/// The site address as the visitor sees it ("http://host:8080"), for guide URLs.
/// The address set in Settings › Advanced for media servers (`public_address`), if any.
/// None until it is read from the settings.
static FIXED_ADDRESS: Mutex<Option<String>> = Mutex::new(None);

fn load_fixed_address(data_dir: &Path) {
    if FIXED_ADDRESS.lock().unwrap().is_some() {
        return;
    }
    let v = crate::db::open(data_dir).ok().and_then(|c| crate::db::settings(&c).ok()).and_then(|s| s.get("public_address").cloned()).unwrap_or_default();
    *FIXED_ADDRESS.lock().unwrap() = Some(v);
}

/// After a restore: read it again from the settings.
pub fn forget_fixed_address() {
    *FIXED_ADDRESS.lock().unwrap() = None;
}

/// After Settings › Advanced is saved.
pub fn set_fixed_address(v: &str) {
    *FIXED_ADDRESS.lock().unwrap() = Some(v.trim_end_matches('/').to_string());
}

/// Where media servers reach EPGarr: the address set in Settings › Advanced, else
/// the one this page was opened at. Used for guide, logo and artwork addresses.
pub fn public_url(headers: &HeaderMap) -> String {
    match FIXED_ADDRESS.lock().unwrap().as_deref() {
        Some(a) if !a.is_empty() => a.to_string(),
        _ => base_url(headers),
    }
}

/// The address an admin last opened EPGarr at, kept in the settings as
/// `own_address`: guide files built later (Schedules Direct artwork) link to it.
fn remember_address(data_dir: &Path, headers: &HeaderMap) {
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    let addr = base_url(headers);
    let mut last = LAST.lock().unwrap();
    if last.as_deref() == Some(addr.as_str()) {
        return;
    }
    if let Ok(conn) = crate::db::open(data_dir) {
        if conn
            .execute("INSERT INTO settings (key, value) VALUES ('own_address', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [&addr])
            .is_ok()
        {
            *last = Some(addr);
        }
    }
}

pub fn base_url(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|h| h.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c)))
        .unwrap_or("localhost");
    let https = headers
        .get("x-forwarded-proto")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|p| p.eq_ignore_ascii_case("https"));
    format!("{}://{host}", if https { "https" } else { "http" })
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "xml" => "application/xml",
        "gz" => "application/gzip",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

/// Serve one file from `dir` (no "..", no hidden files). Large guide files are streamed.
async fn send_file(dir: &Path, rel: &str, cache: &'static str) -> Response {
    if rel.is_empty() || rel.split('/').any(|p| p.is_empty() || p.starts_with('.')) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = dir.join(rel);
    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let mut r = Response::new(Body::from_stream(tokio_util::io::ReaderStream::new(file)));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type(&path)));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    r.headers_mut().insert("Content-Security-Policy", HeaderValue::from_static(FILE_CSP));
    if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
        r.headers_mut().insert(header::CONTENT_LENGTH, v);
    }
    r
}

async fn assets(State(app): State<Shared>, UrlPath(rel): UrlPath<String>) -> Response {
    send_file(&app.assets, &rel, "public, max-age=3600").await
}

/// Guide files: media servers fetch these directly, no login.
async fn guide_files(State(app): State<Shared>, UrlPath(rel): UrlPath<String>) -> Response {
    send_file(&app.output_dir.join("guides"), &rel, "no-cache").await
}

/// Schedules Direct artwork, downloaded at build time (data/sdart).
async fn sd_art_files(State(app): State<Shared>, UrlPath(rel): UrlPath<String>) -> Response {
    send_file(&app.data_dir.join("sdart"), &rel, "public, max-age=86400").await
}

async fn logo_files(State(app): State<Shared>, UrlPath(rel): UrlPath<String>) -> Response {
    send_file(&app.output_dir.join("logos"), &rel, "public, max-age=3600").await
}

/// Is the scheduler (the watch loop started by `serve`) running?
pub static SCHEDULER_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The newest release on GitHub, checked every hour and at logins when the update check is on.
pub static LATEST_VERSION: Mutex<Option<String>> = Mutex::new(None);

/// Answers with a redirect to the newest release.
const LATEST_URL: &str = "https://github.com/toorone/EPGarr/releases/latest";

/// "0.3.10" -> [0, 3, 10]
fn version_parts(v: &str) -> Vec<u64> {
    v.trim().trim_start_matches('v').split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// The version on GitHub when it is newer than this program, else None.
pub fn newer_version() -> Option<String> {
    let latest = LATEST_VERSION.lock().unwrap().clone()?;
    (version_parts(&latest) > version_parts(env!("CARGO_PKG_VERSION"))).then_some(latest)
}

/// When GitHub was last asked (unix time).
static LAST_ASKED: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// "https://github.com/toorone/EPGarr/releases/tag/v0.10.0" -> "0.10.0"
fn release_version(location: &str) -> Option<String> {
    let v = location.rsplit_once("/releases/tag/v")?.1;
    let ok = v.split('.').count() == 3 && v.split('.').all(|p| !p.is_empty() && p.len() < 6 && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| v.to_string())
}

/// Ask GitHub for the newest release (made after its image is published).
/// At most once per `min_secs`.
pub async fn check_latest(app: &Shared, min_secs: i64) {
    use std::sync::atomic::Ordering;
    let on = common::settings(app).get("update_check").map_or(true, |v| v != "0");
    if !on {
        *LATEST_VERSION.lock().unwrap() = None;
        return;
    }
    let now = timeutil::now_unix();
    let last = LAST_ASKED.load(Ordering::Relaxed);
    if now - last < min_secs || LAST_ASKED.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    if let Ok(v) = newest_release().await {
        *LATEST_VERSION.lock().unwrap() = Some(v);
    }
}

/// The newest published release on GitHub, asked now.
async fn newest_release() -> Result<String, String> {
    let failed = || "Could not reach GitHub.".to_string();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("EPGarr/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| failed())?;
    let r = client.get(LATEST_URL).send().await.map_err(|_| failed())?;
    r.headers()
        .get(header::LOCATION)
        .and_then(|l| l.to_str().ok())
        .and_then(release_version)
        .ok_or_else(|| format!("GitHub did not name a release (HTTP {}). Try again later.", r.status().as_u16()))
}

/// The "Check now" button: ask GitHub and say what it answered.
pub async fn check_now(app: &Shared) -> serde_json::Value {
    let mine = env!("CARGO_PKG_VERSION");
    match newest_release().await {
        Ok(v) => {
            let newer = version_parts(&v) > version_parts(mine);
            // The light in the menu stays off when the automatic check is.
            if common::settings(app).get("update_check").map_or(true, |x| x != "0") {
                *LATEST_VERSION.lock().unwrap() = Some(v.clone());
            }
            serde_json::json!({ "newer": newer, "message": if newer {
                format!("Version {v} is available (you have {mine}). Update with: docker compose pull, then docker compose up -d")
            } else {
                format!("You have the newest version ({mine}).")
            } })
        }
        Err(e) => serde_json::json!({ "error": e }),
    }
}

/// Wait for SIGTERM (docker stop) or Ctrl+C, then give running work a few seconds
/// to save what it has. Interrupted work is picked up again at the next start.
async fn shutdown(app: Shared) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => return std::future::pending().await,
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    jobs::SHUTTING_DOWN.store(true, std::sync::atomic::Ordering::Relaxed);
    println!("Stopping: saving the work in progress; it carries on at the next start");
    app.save_sessions();
    for _ in 0..16 {
        let busy = app.jobs.running().is_some() || SCHEDULER_RUNNING.load(std::sync::atomic::Ordering::Relaxed);
        if !busy {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// An uploaded file: (file name, bytes).
pub type Upload = (String, Vec<u8>);

/// Read a posted form, urlencoded or multipart. Files in a multipart form are
/// returned by field name (at most `max_file` bytes each; larger ones are dropped
/// and reported as an empty upload with the name "too-large").
pub async fn read_post(req: axum::extract::Request, max_file: usize) -> (guides::Posted, HashMap<String, Upload>) {
    use axum::extract::FromRequest;
    let multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"));
    let mut fields = Vec::new();
    let mut files = HashMap::new();
    if multipart {
        if let Ok(mut mp) = axum::extract::Multipart::from_request(req, &()).await {
            while let Ok(Some(mut field)) = mp.next_field().await {
                let name = field.name().unwrap_or("").to_string();
                match field.file_name().map(String::from) {
                    Some(fname) => {
                        let mut buf = Vec::new();
                        let mut big = false;
                        while let Ok(Some(chunk)) = field.chunk().await {
                            if buf.len() + chunk.len() > max_file {
                                big = true;
                                break;
                            }
                            buf.extend_from_slice(&chunk);
                        }
                        if big {
                            files.insert(name, ("too-large".to_string(), Vec::new()));
                        } else if !buf.is_empty() || !fname.is_empty() {
                            files.insert(name, (fname, buf));
                        }
                    }
                    None => {
                        if let Ok(t) = field.text().await {
                            fields.push((name, t));
                        }
                    }
                }
            }
        }
    } else if let Ok(axum::extract::Form(f)) = axum::extract::Form::<Vec<(String, String)>>::from_request(req, &()).await {
        fields = f;
    }
    (guides::Posted(fields), files)
}

/// A viewer (not an admin) asked for an admin page: the TV Guide is theirs.
pub fn viewer_home(ctx: &Ctx) -> Response {
    redirect(ctx, "tv")
}

pub fn router(app: Shared) -> Router {
    Router::new()
        .route("/", get(dash::page_get))
        .route("/login", post(auth::login_post))
        .route("/logout", post(auth::logout_post))
        .route("/login-2fa", get(mfa::second_step_get).post(mfa::second_step_post))
        .route("/account", get(mfa::account_get).post(mfa::account_post))
        .route("/lineup", get(lineup::page_get).post(lineup::page_post))
        .route("/lineup/export.m3u", get(lineup::export_m3u))
        .route("/lineup/export.xml", get(lineup::export_xml))
        .route("/lineup/channels", get(lineup::search_channels))
        .route("/api/passkey", post(mfa::passkey_api))
        .route("/guides", get(guides::page_get).post(guides::page_post))
        .route("/activity", get(activity::page_get).post(activity::page_post))
        .route("/settings", get(settings::page_get).post(settings::page_post).layer(axum::extract::DefaultBodyLimit::max(64 << 20)))
        .route("/api/logo", get(logo::info).post(logo::post).layer(axum::extract::DefaultBodyLimit::max(4 << 20)))
        .route("/tv", get(tv::guide_page))
        .route("/api/guide", get(tv::guide_api))
        .route("/api/live", get(live::socket))
        .route("/api/state", get(live::state))
        .route("/api/presets", get(presets::get))
        .route("/api/identify", get(identify::get_api).post(identify::post_api))
        .route("/api/found", get(stats::found))
        .route("/assets/{*rel}", get(assets))
        .route("/guides/{*rel}", get(guide_files))
        .route("/logos/{*rel}", get(logo_files))
        .route("/sdart/{*rel}", get(sd_art_files))
        .layer(axum::middleware::map_response(secure))
        .with_state(app)
}

/// Run the web server on `addr` until the process ends.
pub async fn serve(app: Shared, addr: &str) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    // What a build that was killed left behind (nothing runs yet).
    crate::source::remove_old_tmp(&app.data_dir.join("cache"), std::time::Duration::ZERO);
    // A task from the pages that was cut short by a shutdown starts again.
    jobs::resume(&app);
    // A cancel left over from before the shutdown must not stop anything now.
    let _ = std::fs::remove_file(app.data_dir.join(crate::CANCEL_FILE));
    // Announce changes to the open pages.
    live::start(app.clone());
    // Look for a new version on GitHub now and every hour.
    let a = app.clone();
    tokio::spawn(async move {
        loop {
            check_latest(&a, 60).await;
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
    });
    // A backup every day (and one at start-up when the last is a day old).
    let a = app.clone();
    tokio::spawn(async move {
        loop {
            settings::backup_daily(&a);
            a.save_sessions();
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
    });
    println!("EPGarr pages on http://{addr}");
    let a = app.clone();
    axum::serve(listener, router(app).into_make_service_with_connect_info::<std::net::SocketAddr>()).with_graceful_shutdown(shutdown(a)).await?;
    Ok(())
}

#[cfg(test)]
mod version_tests {
    use super::*;

    #[test]
    fn newest_release() {
        let r = |v: &str| release_version(&format!("https://github.com/toorone/EPGarr/releases/tag/{v}"));
        assert_eq!(r("v0.10.0").as_deref(), Some("0.10.0"));
        assert_eq!(release_version("https://github.com/toorone/EPGarr/releases"), None);
        for bad in ["", "v", "v1.2", "v1.2.x", "v1..2", "v1.2.3<script>"] {
            assert_eq!(r(bad), None, "{bad}");
        }
        assert!(version_parts("0.10.0") > version_parts("0.9.0"));
    }


    #[test]
    fn compares_versions() {
        assert!(version_parts("0.3.10") > version_parts("0.3.9"));
        assert!(version_parts("1.0.0") > version_parts("0.9.9"));
        assert!(version_parts("0.3.0") <= version_parts("0.3.0"));
    }
}
