//! Users and logging in. Users live in <data dir>/users.json (bcrypt hashes).

use axum::extract::{ConnectInfo, Form, State};
use axum::http::HeaderMap;
use axum::response::Response;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;

use super::html::{csrf_field, esc, head, icon, APP_NAME};
use super::{html_page, redirect, Ctx, Shared};
use crate::timeutil;

/// At most this many failed logins per 15 minutes from one address, and for one
/// username from everywhere (higher, so a stranger cannot easily lock someone out).
const MAX_FAILS_IP: usize = 8;
const MAX_FAILS_USER: usize = 40;
/// Addresses and names remembered at most.
const MAX_REMEMBERED: usize = 5_000;
const FAIL_WINDOW: i64 = 900;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct User {
    pub username: String,
    pub hash: String,
    #[serde(default = "admin_role")]
    pub role: String,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub last_login: i64,
    /// Two-factor sign-in (see mfa.rs): the authenticator app's secret (base32), the last
    /// step a code was used for (each code works once), backup codes (hashed), and keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub totp_step: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backup_codes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passkeys: Vec<super::mfa::Passkey>,
    /// The user's WebAuthn id (random, base64url), made with the first key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_handle: String,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// A hash nobody knows the password of.
fn nobody() -> String {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| hash_password(&super::random_token()[..40]).unwrap_or_default()).clone()
}

fn admin_role() -> String {
    "admin".into()
}

pub fn users(data_dir: &Path) -> Vec<User> {
    std::fs::read(data_dir.join("users.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<User>>(&b).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|u| !u.username.is_empty() && !u.hash.is_empty())
        .collect()
}

pub fn save_users(data_dir: &Path, users: &[User]) -> anyhow::Result<()> {
    let path = data_dir.join("users.json");
    crate::output::write_atomic(&path, &serde_json::to_vec_pretty(users)?)?;
    Ok(())
}

pub fn find_user(data_dir: &Path, name: &str) -> Option<User> {
    users(data_dir).into_iter().find(|u| u.username.eq_ignore_ascii_case(name))
}

/// A short fingerprint of a password hash, kept in the session.
pub fn fingerprint(hash: &str) -> String {
    // FNV-1a: enough to notice a changed hash; the hash itself never leaves the server.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in hash.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

pub fn check_username(name: &str) -> Option<&'static str> {
    let ok = (2..=32).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    (!ok).then_some("Usernames are 2 to 32 letters, digits, dots, dashes or underscores.")
}

pub fn check_password(pw: &str, repeat: &str) -> Option<&'static str> {
    if pw.len() < 8 {
        return Some("Use at least 8 characters for the password.");
    }
    if pw.len() > 72 {
        // bcrypt ignores everything after 72 bytes.
        return Some("Use at most 72 characters for the password.");
    }
    if pw != repeat {
        return Some("The two passwords do not match.");
    }
    None
}

pub fn hash_password(pw: &str) -> anyhow::Result<String> {
    Ok(bcrypt::hash(pw, 10)?)
}

pub fn verify(pw: &str, hash: &str) -> bool {
    bcrypt::verify(pw, hash).unwrap_or(false)
}

// ---------------------------------------------------------------- failed logins

fn attempts_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("login-attempts.json")
}

fn attempts(data_dir: &Path) -> HashMap<String, Vec<i64>> {
    let mut a: HashMap<String, Vec<i64>> = std::fs::read(attempts_path(data_dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let cut = timeutil::now_unix() - FAIL_WINDOW;
    for v in a.values_mut() {
        v.retain(|t| *t > cut);
    }
    a.retain(|_, v| !v.is_empty());
    a
}

fn keys(ip: &str, user: &str) -> [String; 2] {
    [format!("ip:{ip}"), format!("user:{}", user.to_lowercase().chars().take(32).collect::<String>())]
}

fn blocked(data_dir: &Path, ip: &str, user: &str) -> bool {
    let a = attempts(data_dir);
    let [i, u] = keys(ip, user);
    a.get(&i).map_or(0, Vec::len) >= MAX_FAILS_IP || a.get(&u).map_or(0, Vec::len) >= MAX_FAILS_USER
}

pub fn note_failure(data_dir: &Path, ip: &str, user: &str) {
    let mut a = attempts(data_dir);
    for k in keys(ip, user) {
        if a.len() < MAX_REMEMBERED || a.contains_key(&k) {
            a.entry(k).or_default().push(timeutil::now_unix());
        }
    }
    let _ = std::fs::write(attempts_path(data_dir), serde_json::to_vec(&a).unwrap_or_default());
}

pub fn note_success(data_dir: &Path, user: &str) {
    let mut a = attempts(data_dir);
    a.remove(&format!("user:{}", user.to_lowercase()));
    let _ = std::fs::write(attempts_path(data_dir), serde_json::to_vec(&a).unwrap_or_default());
    let mut list = users(data_dir);
    for u in list.iter_mut().filter(|u| u.username.eq_ignore_ascii_case(user)) {
        u.last_login = timeutil::now_unix();
    }
    let _ = save_users(data_dir, &list);
}

/// The client's address. A reverse proxy (an address in the local network) adds the
/// visitor's as the last X-Forwarded-For entry; earlier entries can be made up.
pub fn client_ip(headers: &HeaderMap, peer: IpAddr) -> String {
    let local = match peer {
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(v4) => v4.is_private() || v4.is_loopback(),
            None => a.is_loopback() || (a.segments()[0] & 0xfe00) == 0xfc00 || (a.segments()[0] & 0xffc0) == 0xfe80,
        },
    };
    let told = headers
        .get("x-forwarded-for")
        .filter(|_| local)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .and_then(|s| s.trim().parse::<IpAddr>().ok());
    told.unwrap_or(peer).to_string()
}

// ---------------------------------------------------------------- pages

/// The pages a login may return to.
const PAGES: [&str; 7] = ["./", "guides", "lineup", "tv", "activity", "settings", "account"];

/// A local page to return to after login ("tv", "./#history"), or "".
pub fn safe_next(next: &str) -> String {
    let ok = !next.is_empty()
        && next.len() < 200
        && next.chars().all(|c| c.is_ascii_alphanumeric() || "._-?=&#/".contains(c))
        && next.split(['?', '#']).next().is_some_and(|p| PAGES.contains(&p));
    if ok { next.to_string() } else { String::new() }
}

/// The full-page login (or "create your account" when there are no users yet).
pub fn login_page(app: &Shared, ctx: &Ctx, next: &str) -> Response {
    let first = users(&app.data_dir).is_empty();
    let next = safe_next(next);
    let hidden = format!(
        r#"{csrf}<input type="hidden" name="next" value="{n}">"#,
        csrf = csrf_field(ctx),
        n = esc(&next)
    );
    let form = if first {
        format!(
            r#"<div class="card"><h2>Create your account</h2><p>This account protects every page. The first person to open this page creates it; more users can be added in Settings.</p><form method="post" action="login">{hidden}<input type="hidden" name="action" value="first_user"><label for="un">Username</label><input type="text" id="un" name="username" autocomplete="username" required autofocus maxlength="32"><label for="np">Password (at least 8 characters)</label><input type="password" id="np" name="new_password" minlength="8" autocomplete="new-password" required><label for="cp">Repeat it</label><input type="password" id="cp" name="confirm_password" autocomplete="new-password" required><button>Create account</button></form></div>"#
        )
    } else {
        format!(
            r#"<div class="card"><h2>Log in</h2><form method="post" action="login">{hidden}<input type="hidden" name="action" value="login"><label for="un">Username</label><input type="text" id="un" name="username" autocomplete="username" required autofocus maxlength="32"><label for="pw">Password</label><input type="password" id="pw" name="password" autocomplete="current-password" required><button>Log in</button></form></div>"#
        )
    };
    let flashes: String = ctx
        .flashes
        .iter()
        .map(|(t, m)| format!(r#"<div class="flash {}" role="alert">{}</div>"#, esc(t), esc(m)))
        .collect();
    let body = format!(
        r#"{head}<body class="auth-page"><main class="auth-wrap"><div class="auth-brand"><span class="brand-mark">{logo}</span><span>{APP_NAME}</span></div>{flashes}{form}</main></body></html>"#,
        head = head(if first { "Create your account" } else { "Log in" }),
        logo = icon("logo"),
    );
    html_page(ctx, body)
}

#[derive(Deserialize)]
pub struct LoginForm {
    #[serde(default)]
    csrf: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    next: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    new_password: String,
    #[serde(default)]
    confirm_password: String,
}

pub async fn login_post(State(app): State<Shared>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, Form(f): Form<LoginForm>) -> Response {
    let ctx = app.ctx(&headers);
    let next = safe_next(&f.next);
    let back = if next.is_empty() { "./".to_string() } else { next.clone() };
    if f.csrf != ctx.csrf {
        app.flash(&ctx, "error", "The form expired. Please try again.");
        return redirect(&ctx, &back);
    }
    let name = f.username.trim();
    if f.action == "first_user" {
        if !users(&app.data_dir).is_empty() {
            return redirect(&ctx, &back);
        }
        if let Some(e) = check_username(name).or_else(|| check_password(&f.new_password, &f.confirm_password)) {
            app.flash(&ctx, "error", e);
            return redirect(&ctx, &back);
        }
        let now = timeutil::now_unix();
        let u = match hash_password(&f.new_password) {
            Ok(hash) => User { username: name.to_string(), hash, role: "admin".into(), created: now, last_login: now, ..Default::default() },
            Err(e) => {
                app.flash(&ctx, "error", format!("Could not create the account: {e}"));
                return redirect(&ctx, &back);
            }
        };
        if let Err(e) = save_users(&app.data_dir, std::slice::from_ref(&u)) {
            app.flash(&ctx, "error", format!("Could not save the account (is /data writable?): {e:#}"));
            return redirect(&ctx, &back);
        }
        let ctx = app.login(&ctx, &u);
        app.flash(&ctx, "ok", format!("Welcome, {}. Your account is ready.", u.username));
        return redirect(&ctx, &back);
    }
    let ip = client_ip(&headers, peer.ip());
    if blocked(&app.data_dir, &ip, name) {
        app.flash(&ctx, "error", "Too many failed attempts. Wait 15 minutes and try again.");
        return redirect(&ctx, &back);
    }
    // An unknown name takes as long as a wrong password, so names cannot be found out that way.
    let user = find_user(&app.data_dir, name);
    let (pw, hash) = (f.password.clone(), user.as_ref().map_or_else(nobody, |u| u.hash.clone()));
    let right = tokio::task::spawn_blocking(move || verify(&pw, &hash)).await.unwrap_or(false);
    match user {
        Some(u) if !u.disabled && right => {
            // With two-factor sign-in, the password only opens the second step.
            if super::mfa::enabled(&u) {
                app.begin_pending(&ctx, &u);
                return redirect(&ctx, &format!("login-2fa{}", if next.is_empty() { String::new() } else { format!("?next={}", super::tv::url_encode(&next)) }));
            }
            let ctx = app.finish_login(&ctx, &u);
            return redirect(&ctx, &back);
        }
        _ => {
            note_failure(&app.data_dir, &ip, name);
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            app.flash(&ctx, "error", "Invalid username or password.");
        }
    }
    redirect(&ctx, &back)
}

#[derive(Deserialize)]
pub struct CsrfOnly {
    #[serde(default)]
    csrf: String,
}

pub async fn logout_post(State(app): State<Shared>, headers: HeaderMap, Form(f): Form<CsrfOnly>) -> Response {
    let ctx = app.ctx(&headers);
    if f.csrf == ctx.csrf {
        app.logout(&ctx);
    }
    redirect(&ctx, "./")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_must_be_a_local_page() {
        assert_eq!(safe_next("tv?guide=a"), "tv?guide=a");
        assert_eq!(safe_next("./#history"), "./#history");
        assert_eq!(safe_next("https://evil/x"), "");
        assert_eq!(safe_next("../x"), "");
        assert_eq!(safe_next("/etc/passwd"), "");
        assert_eq!(safe_next("../guides"), "");
    }

    #[test]
    fn the_visitors_address() {
        let h = |v: &str| {
            let mut m = HeaderMap::new();
            m.insert("x-forwarded-for", v.parse().unwrap());
            m
        };
        let (proxy, stranger): (IpAddr, IpAddr) = ("172.17.0.1".parse().unwrap(), "203.0.113.9".parse().unwrap());
        assert_eq!(client_ip(&HeaderMap::new(), stranger), "203.0.113.9");
        assert_eq!(client_ip(&h("1.2.3.4, 198.51.100.7"), proxy), "198.51.100.7", "the proxy's own entry");
        assert_eq!(client_ip(&h("1.2.3.4"), stranger), "203.0.113.9", "a stranger cannot make up an address");
        assert_eq!(client_ip(&h("nonsense"), proxy), "172.17.0.1");
    }

    #[test]
    fn one_visitor_cannot_lock_out_the_others() {
        let dir = std::env::temp_dir().join(format!("epgarr-auth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for _ in 0..MAX_FAILS_IP {
            note_failure(&dir, "203.0.113.9", "rob");
        }
        assert!(blocked(&dir, "203.0.113.9", "rob") && blocked(&dir, "203.0.113.9", "other"));
        assert!(!blocked(&dir, "192.168.1.5", "rob"), "rob at home still gets in");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn usernames_and_passwords() {
        assert!(check_username("rob").is_none());
        assert!(check_username("a").is_some());
        assert!(check_username("bad name").is_some());
        assert!(check_password("short", "short").is_some());
        assert!(check_password("longenough", "different").is_some());
        assert!(check_password("longenough", "longenough").is_none());
    }
}
