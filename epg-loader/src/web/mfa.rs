//! Two-factor sign-in, per user: an authenticator app (TOTP, RFC 6238, with backup
//! codes) and security keys / passkeys (WebAuthn). After the password is right, a
//! user with either one set up must pass the second step before the session counts.
//!
//! Pages: /account (your password and two-factor sign-in), /login-2fa (the second
//! step); data: /api/passkey (WebAuthn ceremonies, JSON).
//!
//! WebAuthn is checked here without a library: attestation "none" is asked for, so a
//! registration is the public key in the authenticator data; a sign-in is a signature
//! (ES256 or RS256) over the authenticator data and the hash of the client data.

use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

use super::auth::{self, User};
use super::html::{csrf_field, esc, head, icon, page, APP_NAME};
use super::{html_page, json as json_resp, read_post, redirect, Ctx, Shared};
use crate::timeutil;

/// Digits, seconds per code, and how many steps either side are accepted (clocks drift).
const TOTP_DIGITS: u32 = 6;
const TOTP_STEP: i64 = 30;
const TOTP_SKEW: i64 = 1;
const BACKUP_CODES: usize = 10;
/// Seconds to finish the second step after the password, and wrong tries allowed in that time.
pub const PENDING_SECS: i64 = 300;
const PENDING_TRIES: u32 = 5;
/// A WebAuthn challenge is good for this long.
const CHALLENGE_SECS: i64 = 300;
const MAX_PASSKEYS: usize = 10;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Passkey {
    /// Credential id (base64url).
    pub id: String,
    /// The COSE public key (base64url).
    pub key: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub last_used: i64,
}

/// Has this user any second step set up?
pub fn enabled(u: &User) -> bool {
    u.totp.is_some() || !u.passkeys.is_empty()
}

/// "App", "Key", "App, key" or "Off", for the users table.
pub fn summary(u: &User) -> &'static str {
    match (u.totp.is_some(), !u.passkeys.is_empty()) {
        (true, true) => "App, key",
        (true, false) => "App",
        (false, true) => "Key",
        (false, false) => "Off",
    }
}

// ---------------------------------------------------------------- random, base32, base64url

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n];
    getrandom::getrandom(&mut out).expect("the operating system has no random numbers");
    out
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in data {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            out.push(B32[((buf >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.chars().filter(|c| !c.is_whitespace() && *c != '=' && *c != '-') {
        let v = B32.iter().position(|&x| x as char == c.to_ascii_uppercase())? as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            out.push(((buf >> (bits - 8)) & 0xff) as u8);
            bits -= 8;
        }
    }
    Some(out)
}

pub fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let s: String = s.trim().trim_end_matches('=').chars().map(|c| match c { '+' => '-', '/' => '_', c => c }).collect();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).ok()
}

// ---------------------------------------------------------------- TOTP

/// The HOTP code (RFC 4226) for one counter value.
pub fn hotp(secret: &[u8], counter: u64, digits: u32) -> String {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(secret).expect("any key length");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let off = (h[h.len() - 1] & 0x0f) as usize;
    let bin = (u32::from(h[off]) & 0x7f) << 24 | u32::from(h[off + 1]) << 16 | u32::from(h[off + 2]) << 8 | u32::from(h[off + 3]);
    format!("{:0width$}", bin % 10u32.pow(digits), width = digits as usize)
}

/// The step a code is valid for, when `code` is right for `secret` at `now` (give or take a step).
pub fn totp_check(secret_b32: &str, code: &str, now: i64) -> Option<i64> {
    let code: String = code.chars().filter(char::is_ascii_digit).collect();
    if code.len() != TOTP_DIGITS as usize {
        return None;
    }
    let secret = base32_decode(secret_b32)?;
    let step = now.div_euclid(TOTP_STEP);
    (-TOTP_SKEW..=TOTP_SKEW).map(|d| step + d).find(|&s| s >= 0 && constant_eq(hotp(&secret, s as u64, TOTP_DIGITS).as_bytes(), code.as_bytes()))
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn otpauth_uri(user: &str, secret_b32: &str) -> String {
    let enc = super::tv::url_encode;
    format!("otpauth://totp/{}:{}?secret={secret_b32}&issuer={}&algorithm=SHA1&digits={TOTP_DIGITS}&period={TOTP_STEP}", enc(APP_NAME), enc(user), enc(APP_NAME))
}

/// The address as a QR code (SVG), for the authenticator app to scan.
pub fn qr_svg(text: &str) -> String {
    match qrcode::QrCode::new(text.as_bytes()) {
        Ok(code) => code
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(200, 200)
            .quiet_zone(true)
            .dark_color(qrcode::render::svg::Color("#000000"))
            .light_color(qrcode::render::svg::Color("#ffffff"))
            .build(),
        Err(_) => String::new(),
    }
}

// ---------------------------------------------------------------- backup codes

/// New backup codes: (shown once, as stored).
pub fn new_backup_codes() -> (Vec<String>, Vec<String>) {
    let shown: Vec<String> = (0..BACKUP_CODES)
        .map(|_| {
            let s = base32_encode(&random_bytes(7)).to_ascii_lowercase();
            format!("{}-{}", &s[..5], &s[5..10])
        })
        .collect();
    let stored = shown.iter().map(|c| hash_code(c)).collect();
    (shown, stored)
}

fn hash_code(code: &str) -> String {
    let norm: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect();
    format!("{:x}", Sha256::digest(format!("epgarr-backup:{norm}").as_bytes()))
}

/// Use up a backup code: true (and the code removed) when it was one of them.
pub fn use_backup_code(u: &mut User, code: &str) -> bool {
    let h = hash_code(code);
    match u.backup_codes.iter().position(|c| constant_eq(c.as_bytes(), h.as_bytes())) {
        Some(i) => {
            u.backup_codes.remove(i);
            true
        }
        None => false,
    }
}

// ---------------------------------------------------------------- CBOR (only what WebAuthn needs)

#[derive(Debug, Clone, PartialEq)]
pub enum Cbor {
    Int(i128),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Simple(u8),
}

impl Cbor {
    pub fn get(&self, key: &Cbor) -> Option<&Cbor> {
        match self {
            Cbor::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn int_key(&self, k: i128) -> Option<&Cbor> {
        self.get(&Cbor::Int(k))
    }
    pub fn text_key(&self, k: &str) -> Option<&Cbor> {
        self.get(&Cbor::Text(k.into()))
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        if let Cbor::Bytes(b) = self { Some(b) } else { None }
    }
    pub fn int(&self) -> Option<i128> {
        if let Cbor::Int(i) = self { Some(*i) } else { None }
    }
}

/// Decode one CBOR item; returns it and the number of bytes it took.
pub fn cbor_decode(data: &[u8]) -> Option<(Cbor, usize)> {
    fn item(d: &[u8], pos: &mut usize, depth: u32) -> Option<Cbor> {
        if depth > 16 {
            return None;
        }
        let b = *d.get(*pos)?;
        *pos += 1;
        let (major, info) = (b >> 5, b & 0x1f);
        let mut arg = |info: u8| -> Option<u64> {
            Some(match info {
                0..=23 => u64::from(info),
                24 => {
                    let v = *d.get(*pos)?;
                    *pos += 1;
                    u64::from(v)
                }
                25 | 26 | 27 => {
                    let n = 1usize << (info - 24);
                    let s = d.get(*pos..*pos + n)?;
                    *pos += n;
                    s.iter().fold(0u64, |a, &x| (a << 8) | u64::from(x))
                }
                _ => return None,
            })
        };
        Some(match major {
            0 => Cbor::Int(i128::from(arg(info)?)),
            1 => Cbor::Int(-1 - i128::from(arg(info)?)),
            2 | 3 => {
                let n = usize::try_from(arg(info)?).ok()?;
                let s = d.get(*pos..pos.checked_add(n)?)?.to_vec();
                *pos += n;
                if major == 2 { Cbor::Bytes(s) } else { Cbor::Text(String::from_utf8(s).ok()?) }
            }
            4 => {
                let n = arg(info)?.min(1024);
                let mut v = Vec::new();
                for _ in 0..n {
                    v.push(item(d, pos, depth + 1)?);
                }
                Cbor::Array(v)
            }
            5 => {
                let n = arg(info)?.min(1024);
                let mut v = Vec::new();
                for _ in 0..n {
                    let k = item(d, pos, depth + 1)?;
                    v.push((k, item(d, pos, depth + 1)?));
                }
                Cbor::Map(v)
            }
            6 => {
                arg(info)?;
                item(d, pos, depth + 1)?
            }
            7 => match info {
                0..=23 => Cbor::Simple(info),
                24 => Cbor::Simple(arg(info)? as u8),
                25 | 26 | 27 => {
                    arg(info)?;
                    Cbor::Simple(0)
                }
                _ => return None,
            },
            _ => return None,
        })
    }
    let mut pos = 0;
    let v = item(data, &mut pos, 0)?;
    Some((v, pos))
}

// ---------------------------------------------------------------- WebAuthn

/// What the browser must have been talking to: the host name (the RP id) and the origin.
#[derive(Debug, Clone)]
pub struct Party {
    pub rp_id: String,
    pub origin: String,
}

pub fn party(headers: &HeaderMap) -> Party {
    let origin = super::base_url(headers);
    let host = origin.split("://").nth(1).unwrap_or("localhost");
    let rp_id = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("").to_string()
    } else {
        host.rsplit_once(':').map_or(host, |(h, p)| if p.bytes().all(|b| b.is_ascii_digit()) { h } else { host }).to_string()
    };
    Party { rp_id: rp_id.to_ascii_lowercase(), origin }
}

/// Passkeys need a name (not an IP address) and https, or localhost.
pub fn passkeys_possible(p: &Party) -> Result<(), &'static str> {
    let is_ip = p.rp_id.parse::<std::net::IpAddr>().is_ok();
    let local = p.rp_id == "localhost" || p.rp_id.ends_with(".localhost");
    if is_ip {
        return Err("Security keys and passkeys need EPGarr to be opened by a name (like epgarr.example.com), not an IP address.");
    }
    if !local && !p.origin.starts_with("https://") {
        return Err("Security keys and passkeys need https (EPGarr behind a reverse proxy with https), or localhost.");
    }
    Ok(())
}

struct AuthData<'a> {
    rp_hash: &'a [u8],
    flags: u8,
    count: u32,
    /// (credential id, COSE public key) when attested credential data is included.
    cred: Option<(Vec<u8>, Vec<u8>)>,
}

fn parse_auth_data(d: &[u8]) -> Result<AuthData<'_>, &'static str> {
    if d.len() < 37 {
        return Err("The authenticator data is too short.");
    }
    let flags = d[32];
    let count = u32::from_be_bytes([d[33], d[34], d[35], d[36]]);
    let cred = if flags & 0x40 != 0 {
        let rest = &d[37..];
        if rest.len() < 18 {
            return Err("The credential data is too short.");
        }
        let len = usize::from(u16::from_be_bytes([rest[16], rest[17]]));
        let id = rest.get(18..18 + len).ok_or("The credential id is cut off.")?.to_vec();
        let key_bytes = &rest[18 + len..];
        let (_, used) = cbor_decode(key_bytes).ok_or("The public key cannot be read.")?;
        Some((id, key_bytes[..used].to_vec()))
    } else {
        None
    };
    Ok(AuthData { rp_hash: &d[..32], flags, count, cred })
}

/// The client data must be of `kind`, for `challenge`, from our origin.
fn check_client_data(client_data: &[u8], kind: &str, challenge: &[u8], p: &Party) -> Result<(), &'static str> {
    let v: Value = serde_json::from_slice(client_data).map_err(|_| "The browser's answer cannot be read.")?;
    if v["type"].as_str() != Some(kind) {
        return Err("The browser answered something else.");
    }
    let got = v["challenge"].as_str().and_then(b64url_decode).ok_or("The answer has no challenge.")?;
    if !constant_eq(&got, challenge) {
        return Err("The answer is for another request. Try again.");
    }
    if v["origin"].as_str() != Some(p.origin.as_str()) {
        return Err("The answer comes from another address than this page.");
    }
    Ok(())
}

/// Check a registration; returns the passkey to store.
pub fn verify_registration(p: &Party, challenge: &[u8], client_data: &[u8], attestation: &[u8]) -> Result<Passkey, &'static str> {
    check_client_data(client_data, "webauthn.create", challenge, p)?;
    let (att, _) = cbor_decode(attestation).ok_or("The key's answer cannot be read.")?;
    let auth = att.text_key("authData").and_then(Cbor::bytes).ok_or("The key's answer has no authenticator data.")?;
    let a = parse_auth_data(auth)?;
    if !constant_eq(a.rp_hash, &Sha256::digest(p.rp_id.as_bytes())) {
        return Err("The key was registered for another address.");
    }
    if a.flags & 0x01 == 0 {
        return Err("The key was not touched.");
    }
    let (id, key) = a.cred.ok_or("The key sent no credential.")?;
    // Only keys we can check later.
    let (cose, _) = cbor_decode(&key).ok_or("The public key cannot be read.")?;
    public_key_ok(&cose)?;
    Ok(Passkey { id: b64url(&id), key: b64url(&key), count: a.count, created: timeutil::now_unix(), ..Default::default() })
}

fn public_key_ok(cose: &Cbor) -> Result<(), &'static str> {
    match (cose.int_key(1).and_then(Cbor::int), cose.int_key(3).and_then(Cbor::int)) {
        (Some(2), Some(-7)) => p256_key(cose).map(|_| ()),
        (Some(3), Some(-257)) => rsa_key(cose).map(|_| ()),
        _ => Err("This kind of key is not supported (ES256 and RS256 are)."),
    }
}

fn p256_key(cose: &Cbor) -> Result<p256::ecdsa::VerifyingKey, &'static str> {
    let x = cose.int_key(-2).and_then(Cbor::bytes).ok_or("The key has no x.")?;
    let y = cose.int_key(-3).and_then(Cbor::bytes).ok_or("The key has no y.")?;
    if cose.int_key(-1).and_then(Cbor::int) != Some(1) || x.len() != 32 || y.len() != 32 {
        return Err("The key is not a P-256 key.");
    }
    let mut sec1 = vec![4u8];
    sec1.extend_from_slice(x);
    sec1.extend_from_slice(y);
    p256::ecdsa::VerifyingKey::from_sec1_bytes(&sec1).map_err(|_| "The key is not a valid P-256 key.")
}

fn rsa_key(cose: &Cbor) -> Result<rsa::PublicKey, &'static str> {
    let n = cose.int_key(-1).and_then(Cbor::bytes).ok_or("The key has no modulus.")?;
    let e = cose.int_key(-2).and_then(Cbor::bytes).ok_or("The key has no exponent.")?;
    rsa::PublicKey::new(rsa::BoxedUint::from_be_slice_vartime(n), rsa::BoxedUint::from_be_slice_vartime(e)).map_err(|_| "The RSA key is not valid.")
}

/// Check a sign-in with `key`; returns the new signature counter.
pub fn verify_assertion(p: &Party, challenge: &[u8], key: &Passkey, client_data: &[u8], auth_data: &[u8], signature: &[u8]) -> Result<u32, &'static str> {
    check_client_data(client_data, "webauthn.get", challenge, p)?;
    let a = parse_auth_data(auth_data)?;
    if !constant_eq(a.rp_hash, &Sha256::digest(p.rp_id.as_bytes())) {
        return Err("The key answered for another address.");
    }
    if a.flags & 0x01 == 0 {
        return Err("The key was not touched.");
    }
    // A counter that goes back means a copied key (keys that do not count send 0).
    if a.count != 0 && a.count <= key.count {
        return Err("The key's counter went back; it may have been copied.");
    }
    let mut signed = auth_data.to_vec();
    signed.extend_from_slice(&Sha256::digest(client_data));
    let cose_bytes = b64url_decode(&key.key).ok_or("The stored key is damaged.")?;
    let (cose, _) = cbor_decode(&cose_bytes).ok_or("The stored key is damaged.")?;
    match cose.int_key(3).and_then(Cbor::int) {
        Some(-7) => {
            use p256::ecdsa::signature::Verifier;
            let vk = p256_key(&cose)?;
            let sig = p256::ecdsa::Signature::from_der(signature).map_err(|_| "The signature cannot be read.")?;
            vk.verify(&signed, &sig).map_err(|_| "The signature is not right.")?;
        }
        Some(-257) => {
            let pk = rsa_key(&cose)?;
            pk.pkcs1v15_verify::<rsa::sha2::Sha256>(&signed, signature).map_err(|_| "The signature is not right.")?;
        }
        _ => return Err("This kind of key is not supported."),
    }
    Ok(a.count)
}

/// The options for navigator.credentials.create().
fn registration_options(p: &Party, u: &User, challenge: &[u8]) -> Value {
    json!({
        "challenge": b64url(challenge),
        "rp": { "name": APP_NAME, "id": p.rp_id },
        "user": { "id": u.user_handle, "name": u.username, "displayName": u.username },
        "pubKeyCredParams": [{ "type": "public-key", "alg": -7 }, { "type": "public-key", "alg": -257 }],
        "timeout": CHALLENGE_SECS * 1000,
        "attestation": "none",
        "authenticatorSelection": { "userVerification": "preferred", "residentKey": "discouraged" },
        "excludeCredentials": u.passkeys.iter().map(|k| json!({ "type": "public-key", "id": k.id })).collect::<Vec<_>>(),
    })
}

/// The options for navigator.credentials.get().
fn assertion_options(p: &Party, u: &User, challenge: &[u8]) -> Value {
    json!({
        "challenge": b64url(challenge),
        "rpId": p.rp_id,
        "timeout": CHALLENGE_SECS * 1000,
        "userVerification": "preferred",
        "allowCredentials": u.passkeys.iter().map(|k| json!({ "type": "public-key", "id": k.id })).collect::<Vec<_>>(),
    })
}

// ---------------------------------------------------------------- users

fn update_user(app: &Shared, name: &str, f: impl FnOnce(&mut User)) -> anyhow::Result<()> {
    let mut list = auth::users(&app.data_dir);
    let u = list.iter_mut().find(|u| u.username.eq_ignore_ascii_case(name)).ok_or_else(|| anyhow::anyhow!("no such user"))?;
    f(u);
    auth::save_users(&app.data_dir, &list)
}

/// Turn off every second step of a user (an admin's reset).
pub fn reset(u: &mut User) {
    u.totp = None;
    u.totp_step = 0;
    u.backup_codes.clear();
    u.passkeys.clear();
}

// ---------------------------------------------------------------- /login-2fa

/// The second step after a right password.
pub fn second_step_page(app: &Shared, ctx: &Ctx, user: &User, next: &str) -> Response {
    let flashes: String = ctx.flashes.iter().map(|(t, m)| format!(r#"<div class="flash {}" role="alert">{}</div>"#, esc(t), esc(m))).collect();
    let _ = app;
    let code_form = if user.totp.is_some() || !user.backup_codes.is_empty() {
        format!(
            r#"<form method="post" action="login-2fa" autocomplete="off">{csrf}<input type="hidden" name="next" value="{next}"><label for="code">{label}</label><input type="text" id="code" name="code" inputmode="numeric" autocomplete="one-time-code" maxlength="16" required autofocus><button>Continue</button></form>"#,
            csrf = csrf_field(ctx),
            next = esc(next),
            label = if user.totp.is_some() { "The 6-digit code from your authenticator app, or a backup code" } else { "A backup code" },
        )
    } else {
        String::new()
    };
    let key_part = if user.passkeys.is_empty() {
        String::new()
    } else {
        format!(
            r#"<div class="mfa-key"><button type="button" class="{cls}" id="mfa-key" data-csrf="{csrf}" data-next="{next}">{ic}Use a security key or passkey</button><p class="hint" id="mfa-key-msg" role="status"></p></div>"#,
            cls = if code_form.is_empty() { "" } else { "secondary" },
            csrf = esc(&ctx.csrf),
            next = esc(next),
            ic = icon("key"),
        )
    };
    let or = if !code_form.is_empty() && !key_part.is_empty() { r#"<p class="mfa-or"><span>or</span></p>"# } else { "" };
    let body = format!(
        r#"{head}<body class="auth-page"><main class="auth-wrap"><div class="auth-brand"><span class="brand-mark">{logo}</span><span>{APP_NAME}</span></div>{flashes}<div class="card"><h2>{lock}Two-factor sign-in</h2><p class="muted">Signed in as <strong>{name}</strong>. One more step.</p>{code_form}{or}{key_part}<form method="post" action="login-2fa" class="auth-back">{csrf}<input type="hidden" name="cancel" value="1"><button type="submit" class="linklike">Cancel and log in as someone else</button></form></div></main><script src="assets/mfa.js?v={v}"></script></body></html>"#,
        head = head("Two-factor sign-in"),
        logo = icon("logo"),
        lock = icon("lock"),
        name = esc(&user.username),
        csrf = csrf_field(ctx),
        v = env!("CARGO_PKG_VERSION"),
    );
    html_page(ctx, body)
}

pub async fn second_step_get(State(app): State<Shared>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let ctx = app.ctx(&headers);
    if ctx.user.is_some() {
        return redirect(&ctx, "./");
    }
    match app.pending_user(&ctx) {
        Some(u) => second_step_page(&app, &ctx, &u, &auth::safe_next(q.get("next").map(String::as_str).unwrap_or(""))),
        None => redirect(&ctx, "./"),
    }
}

pub async fn second_step_post(State(app): State<Shared>, headers: HeaderMap, req: Request) -> Response {
    let ctx = app.ctx(&headers);
    let peer = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip());
    let (f, _) = read_post(req, 0).await;
    let next = auth::safe_next(&f.get("next"));
    let back = if next.is_empty() { "./".to_string() } else { next.clone() };
    if f.get("csrf") != ctx.csrf {
        app.flash(&ctx, "error", "The form expired. Please try again.");
        return redirect(&ctx, &back);
    }
    if f.has("cancel") {
        app.end_pending(&ctx);
        return redirect(&ctx, "./");
    }
    let Some(user) = app.pending_user(&ctx) else {
        app.flash(&ctx, "error", "That took too long. Log in again.");
        return redirect(&ctx, &back);
    };
    let ip = peer.map(|p| auth::client_ip(&headers, p)).unwrap_or_default();
    let code = f.get("code");
    let now = timeutil::now_unix();
    let mut ok = false;
    if let Some(secret) = &user.totp {
        if let Some(step) = totp_check(secret, &code, now) {
            // A code works once.
            if step > user.totp_step {
                ok = update_user(&app, &user.username, |u| u.totp_step = step).is_ok();
            }
        }
    }
    let mut used_backup = false;
    if !ok && code.chars().filter(char::is_ascii_alphanumeric).count() == 10 {
        let mut hit = false;
        let _ = update_user(&app, &user.username, |u| hit = use_backup_code(u, &code));
        ok = hit;
        used_backup = hit;
    }
    if !ok {
        auth::note_failure(&app.data_dir, &ip, &user.username);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if app.pending_failed(&ctx) >= PENDING_TRIES {
            app.end_pending(&ctx);
            app.flash(&ctx, "error", "Too many wrong codes. Log in again.");
            return redirect(&ctx, &back);
        }
        app.flash(&ctx, "error", "That code is not right. Try again.");
        return redirect(&ctx, &format!("login-2fa{}", if next.is_empty() { String::new() } else { format!("?next={}", super::tv::url_encode(&next)) }));
    }
    let user = auth::find_user(&app.data_dir, &user.username).unwrap_or(user);
    let ctx = app.finish_login(&ctx, &user);
    if used_backup {
        let left = user.backup_codes.len();
        app.flash(&ctx, if left <= 2 { "error" } else { "ok" }, format!("You used a backup code; {left} left. Make new ones under your account if you are running out."));
    }
    redirect(&ctx, &back)
}

// ---------------------------------------------------------------- /api/passkey

pub async fn passkey_api(State(app): State<Shared>, headers: HeaderMap, req: Request) -> Response {
    let ctx = app.ctx(&headers);
    let (f, _) = read_post(req, 0).await;
    let bad = |m: &str| json_resp(&ctx, StatusCode::BAD_REQUEST, json!({ "error": m }));
    if f.get("csrf") != ctx.csrf {
        return bad("The page expired. Reload it and try again.");
    }
    let p = party(&headers);
    if let Err(e) = passkeys_possible(&p) {
        return bad(e);
    }
    let now = timeutil::now_unix();
    match f.get("action").as_str() {
        "reg_begin" | "reg_finish" => {
            let Some(me) = ctx.user.clone() else { return bad("Log in first.") };
            let Some(mut u) = auth::find_user(&app.data_dir, &me) else { return bad("Log in first.") };
            if f.get("action") == "reg_begin" {
                if u.passkeys.len() >= MAX_PASSKEYS {
                    return bad("You have the most keys there can be; remove one first.");
                }
                if u.user_handle.is_empty() {
                    u.user_handle = b64url(&random_bytes(16));
                    let h = u.user_handle.clone();
                    if update_user(&app, &me, |x| x.user_handle = h).is_err() {
                        return bad("Could not save the account.");
                    }
                }
                let ch = random_bytes(32);
                app.set_challenge(&ctx, "reg", ch.clone());
                return json_resp(&ctx, StatusCode::OK, json!({ "publicKey": registration_options(&p, &u, &ch) }));
            }
            let Some(ch) = app.take_challenge(&ctx, "reg", now) else { return bad("That took too long. Try again.") };
            let (Some(cd), Some(att)) = (b64url_decode(&f.get("clientDataJSON")), b64url_decode(&f.get("attestationObject"))) else {
                return bad("The browser's answer is incomplete.");
            };
            match verify_registration(&p, &ch, &cd, &att) {
                Ok(mut k) => {
                    if u.passkeys.iter().any(|x| x.id == k.id) {
                        return bad("That key is added already.");
                    }
                    let name = f.get("name").trim().chars().filter(|c| !c.is_control()).take(40).collect::<String>();
                    k.name = if name.is_empty() { format!("Key {}", u.passkeys.len() + 1) } else { name };
                    let label = k.name.clone();
                    match update_user(&app, &me, |x| x.passkeys.push(k)) {
                        Ok(()) => {
                            app.flash(&ctx, "ok", format!("{label} added. It is asked for when you log in."));
                            json_resp(&ctx, StatusCode::OK, json!({ "ok": true }))
                        }
                        Err(_) => bad("Could not save the account."),
                    }
                }
                Err(e) => bad(e),
            }
        }
        "auth_begin" | "auth_finish" => {
            let Some(u) = app.pending_user(&ctx) else { return bad("That took too long. Log in again.") };
            if u.passkeys.is_empty() {
                return bad("No security key is set up for this account.");
            }
            if f.get("action") == "auth_begin" {
                let ch = random_bytes(32);
                app.set_challenge(&ctx, "auth", ch.clone());
                return json_resp(&ctx, StatusCode::OK, json!({ "publicKey": assertion_options(&p, &u, &ch) }));
            }
            let Some(ch) = app.take_challenge(&ctx, "auth", now) else { return bad("That took too long. Try again.") };
            let id = f.get("id");
            let Some(key) = u.passkeys.iter().find(|k| k.id == id.trim_end_matches('=')).cloned() else {
                return bad("That key is not set up for this account.");
            };
            let (Some(cd), Some(ad), Some(sig)) = (b64url_decode(&f.get("clientDataJSON")), b64url_decode(&f.get("authenticatorData")), b64url_decode(&f.get("signature"))) else {
                return bad("The browser's answer is incomplete.");
            };
            match verify_assertion(&p, &ch, &key, &cd, &ad, &sig) {
                Ok(count) => {
                    let _ = update_user(&app, &u.username, |x| {
                        if let Some(k) = x.passkeys.iter_mut().find(|k| k.id == key.id) {
                            k.count = count;
                            k.last_used = now;
                        }
                    });
                    let user = auth::find_user(&app.data_dir, &u.username).unwrap_or(u);
                    let ctx = app.finish_login(&ctx, &user);
                    let next = auth::safe_next(&f.get("next"));
                    json_resp(&ctx, StatusCode::OK, json!({ "ok": true, "next": if next.is_empty() { "./".to_string() } else { next } }))
                }
                Err(e) => {
                    if app.pending_failed(&ctx) >= PENDING_TRIES {
                        app.end_pending(&ctx);
                    }
                    bad(e)
                }
            }
        }
        _ => bad("Unknown action."),
    }
}

// ---------------------------------------------------------------- /account

pub async fn account_get(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let ctx = app.ctx(&headers);
    let Some(me) = ctx.user.clone() else { return auth::login_page(&app, &ctx, "account") };
    let Some(u) = auth::find_user(&app.data_dir, &me) else { return auth::login_page(&app, &ctx, "account") };
    let csrf = csrf_field(&ctx);
    let p = party(&headers);
    let setup = app.totp_setup(&ctx);
    let codes = app.take_shown_codes(&ctx);

    let totp_part = if !codes.is_empty() {
        let list: String = codes.iter().map(|c| format!("<li><code>{}</code></li>", esc(c))).collect();
        format!(
            r#"<div class="mfa-codes"><h3 class="adv-h">Your backup codes</h3><p class="hint mt0">Each one works once, when you cannot use your authenticator app. Keep them somewhere safe: they are shown only now.</p><ol class="code-list">{list}</ol><div class="form-actions"><button type="button" class="secondary" id="codes-copy" data-codes="{all}">{copy}Copy</button><a class="button" href="account">Done</a></div></div>"#,
            all = esc(&codes.join("\n")),
            copy = icon("copy"),
        )
    } else if let Some(secret) = setup.filter(|_| u.totp.is_none()) {
        let uri = otpauth_uri(&u.username, &secret);
        let grouped: String = secret.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(" ");
        format!(
            r#"<div class="mfa-setup"><div class="mfa-qr" aria-label="QR code for your authenticator app">{qr}</div><div><ol class="mfa-steps"><li>Open your authenticator app (Google Authenticator, Microsoft Authenticator, 1Password, Bitwarden, Aegis…) and add an account.</li><li>Scan the code, or type this key: <code class="mfa-secret">{grouped}</code></li><li>Enter the 6-digit code it shows.</li></ol>
<form method="post" autocomplete="off">{csrf}<label for="tc">Code from the app</label><input type="text" id="tc" name="code" inputmode="numeric" autocomplete="one-time-code" maxlength="8" required class="short" autofocus><div class="form-actions"><button name="action" value="totp_confirm">Turn on</button><button class="ghost" name="action" value="totp_cancel" formnovalidate>Cancel</button></div></form></div></div>"#,
            qr = qr_svg(&uri),
        )
    } else if u.totp.is_some() {
        format!(
            r#"<p><span class="pill pill-ok">On</span> Codes from your authenticator app are asked for when you log in. Backup codes left: <strong>{n}</strong>.</p>
<form method="post" autocomplete="off" class="mfa-pw">{csrf}<label for="tp">Your password, to make new backup codes or turn this off</label><input type="password" id="tp" name="password" autocomplete="current-password" required><div class="form-actions"><button name="action" value="codes_new" class="secondary">New backup codes</button><button name="action" value="totp_off" class="danger" data-confirm="Turn off the authenticator app for your account?">Turn off</button></div></form>"#,
            n = u.backup_codes.len(),
        )
    } else {
        format!(
            r#"<p class="muted">Off. Use an app on your phone that shows a new 6-digit code every 30 seconds.</p><form method="post">{csrf}<div class="form-actions"><button name="action" value="totp_begin">Set up an authenticator app</button></div></form>"#
        )
    };

    let key_rows: String = u
        .passkeys
        .iter()
        .map(|k| {
            format!(
                r#"<tr><td><strong>{name}</strong></td><td>{added}</td><td>{used}</td><td class="row-actions"><form method="post" class="inline" data-confirm="Remove {name}?">{csrf}<input type="hidden" name="action" value="key_remove"><button class="ghost danger-text" name="id" value="{id}">Remove</button></form></td></tr>"#,
                name = esc(&k.name),
                id = esc(&k.id),
                added = esc(&super::common::when(k.created)),
                used = if k.last_used > 0 { esc(&super::common::when(k.last_used)) } else { r#"<span class="muted">never</span>"#.into() },
            )
        })
        .collect();
    let keys_table = if key_rows.is_empty() {
        String::new()
    } else {
        format!(r#"<div class="table-scroll"><table class="compact"><thead><tr><th>Key</th><th>Added</th><th>Last used</th><th></th></tr></thead><tbody>{key_rows}</tbody></table></div>"#)
    };
    let key_add = match passkeys_possible(&p) {
        Ok(()) => format!(
            r#"<div class="url-box mfa-add"><input type="text" id="key-name" maxlength="40" placeholder="Name, e.g. YubiKey or My phone" aria-label="Name of the key"><button type="button" id="key-add" data-csrf="{c}">{ic}Add a security key or passkey</button></div><p class="hint" id="key-msg" role="status"></p>"#,
            c = esc(&ctx.csrf),
            ic = icon("key"),
        ),
        Err(e) => format!(r#"<p class="hint">{}</p>"#, esc(e)),
    };
    let body = format!(
        r#"<div class="acct">
<section class="card"><h2>{user_ic}Your account</h2><dl><dt>Username</dt><dd>{name}</dd><dt>Role</dt><dd>{role}</dd><dt>Two-factor sign-in</dt><dd>{state}</dd></dl>
<h3 class="adv-h">Change your password</h3>
<form method="post" autocomplete="off">{csrf}<input type="hidden" name="action" value="password"><div class="row"><div><label for="cur">Current password</label><input type="password" id="cur" name="password" autocomplete="current-password" required></div><div><label for="np1">New password</label><input type="password" id="np1" name="new_password" autocomplete="new-password" minlength="8" required><p class="hint">At least 8 characters.</p></div><div><label for="np2">Repeat it</label><input type="password" id="np2" name="confirm_password" autocomplete="new-password" required></div></div><div class="form-actions"><button>Save password</button></div></form></section>
<section class="card"><h2>{lock}Authenticator app</h2>{totp_part}</section>
<section class="card"><h2>{key}Security keys and passkeys</h2><p class="hint mt0">A USB or NFC key (like a YubiKey), or a passkey on your phone or computer (Windows Hello, Touch ID, Android, iCloud Keychain). With one set up, you log in with the password and then the key.</p><p class="hint mfa-https"><strong>They only work over https</strong> (EPGarr behind a reverse proxy with https, opened by its name) <strong>or on localhost</strong>: browsers do not allow them on a plain http address. The authenticator app works everywhere.</p>{keys_table}{key_add}</section>
</div><script src="assets/mfa.js?v={v}"></script>"#,
        user_ic = icon("user"),
        lock = icon("lock"),
        key = icon("key"),
        name = esc(&u.username),
        role = if u.role == "admin" { "Admin" } else { "Viewer: TV Guide only" },
        state = if enabled(&u) { format!(r#"<span class="pill pill-ok">On</span> {}"#, esc(summary(&u))) } else { r#"<span class="pill pill-off">Off</span>"#.into() },
        v = env!("CARGO_PKG_VERSION"),
    );
    html_page(&ctx, page(&ctx, "account", "Your account", "", &body))
}

pub async fn account_post(State(app): State<Shared>, headers: HeaderMap, req: Request) -> Response {
    let ctx = app.ctx(&headers);
    let Some(me) = ctx.user.clone() else { return auth::login_page(&app, &ctx, "account") };
    let (f, _) = read_post(req, 0).await;
    if f.get("csrf") != ctx.csrf {
        app.flash(&ctx, "error", "The form expired. Please try again.");
        return redirect(&ctx, "account");
    }
    let Some(u) = auth::find_user(&app.data_dir, &me) else { return redirect(&ctx, "./") };
    let action = f.get("action");
    let password_ok = |pw: String| {
        let hash = u.hash.clone();
        async move { tokio::task::spawn_blocking(move || auth::verify(&pw, &hash)).await.unwrap_or(false) }
    };
    match action.as_str() {
        "password" => {
            if !password_ok(f.get("password")).await {
                app.flash(&ctx, "error", "Your current password is not right.");
            } else if let Some(e) = auth::check_password(&f.get("new_password"), &f.get("confirm_password")) {
                app.flash(&ctx, "error", e);
            } else {
                match auth::hash_password(&f.get("new_password")) {
                    Ok(h) if update_user(&app, &me, |x| x.hash = h.clone()).is_ok() => {
                        // You stay logged in here; your other sessions end.
                        if let Some(u) = auth::find_user(&app.data_dir, &me) {
                            let ctx = app.login(&ctx, &u);
                            app.flash(&ctx, "ok", "Password changed. Your other sessions were logged out.");
                            return redirect(&ctx, "account");
                        }
                    }
                    _ => app.flash(&ctx, "error", "Could not save the password."),
                }
            }
        }
        "totp_begin" => app.set_totp_setup(&ctx, Some(base32_encode(&random_bytes(20)))),
        "totp_cancel" => app.set_totp_setup(&ctx, None),
        "totp_confirm" => match app.totp_setup(&ctx) {
            Some(secret) => match totp_check(&secret, &f.get("code"), timeutil::now_unix()) {
                Some(step) => {
                    let (shown, stored) = new_backup_codes();
                    let r = update_user(&app, &me, |x| {
                        x.totp = Some(secret.clone());
                        x.totp_step = step;
                        x.backup_codes = stored;
                    });
                    app.set_totp_setup(&ctx, None);
                    if r.is_ok() {
                        app.set_shown_codes(&ctx, shown);
                        app.flash(&ctx, "ok", "The authenticator app is on. Save your backup codes now.");
                    } else {
                        app.flash(&ctx, "error", "Could not save the account.");
                    }
                }
                None => app.flash(&ctx, "error", "That code is not right. Check the time on your phone, and try the newest code."),
            },
            None => app.flash(&ctx, "error", "Start again: press Set up."),
        },
        "codes_new" | "totp_off" => {
            if !password_ok(f.get("password")).await {
                app.flash(&ctx, "error", "Your password is not right.");
            } else if action == "totp_off" {
                if update_user(&app, &me, |x| {
                    x.totp = None;
                    x.totp_step = 0;
                    x.backup_codes.clear();
                })
                .is_ok()
                {
                    app.flash(&ctx, "ok", "The authenticator app is off for your account.");
                }
            } else {
                let (shown, stored) = new_backup_codes();
                if update_user(&app, &me, |x| x.backup_codes = stored).is_ok() {
                    app.set_shown_codes(&ctx, shown);
                    app.flash(&ctx, "ok", "New backup codes made; the old ones no longer work.");
                }
            }
        }
        "key_remove" => {
            let id = f.get("id");
            let mut name = String::new();
            let r = update_user(&app, &me, |x| {
                if let Some(i) = x.passkeys.iter().position(|k| k.id == id) {
                    name = x.passkeys.remove(i).name;
                }
            });
            if r.is_ok() && !name.is_empty() {
                app.flash(&ctx, "ok", format!("{name} removed."));
            }
        }
        _ => {}
    }
    redirect(&ctx, "account")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totp_matches_rfc_6238() {
        // RFC 6238 appendix B, SHA-1, the last 6 of the 8 digits.
        let secret = base32_encode(b"12345678901234567890");
        assert_eq!(secret, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        for (t, code) in [(59, "287082"), (1111111109, "081804"), (1234567890, "005924"), (2000000000, "279037")] {
            assert_eq!(totp_check(&secret, code, t), Some(t / 30), "{t}");
        }
        assert_eq!(totp_check(&secret, "287082", 59 + 30), Some(1), "a step late is still fine");
        assert_eq!(totp_check(&secret, "287082", 59 + 90), None, "three steps late is not");
        assert_eq!(totp_check(&secret, "000000", 59), None);
        assert_eq!(totp_check(&secret, "28708", 59), None);
        assert_eq!(base32_decode("gezd gnbv gy3t qojq gezd gnbv gy3t qojq").unwrap(), b"12345678901234567890");
    }

    #[test]
    fn backup_codes_work_once() {
        let (shown, stored) = new_backup_codes();
        assert_eq!(shown.len(), BACKUP_CODES);
        assert!(shown.iter().all(|c| c.len() == 11 && c.as_bytes()[5] == b'-'));
        let halves: std::collections::HashSet<&str> = shown.iter().map(|c| &c[6..]).collect();
        assert_eq!(halves.len(), BACKUP_CODES, "every code is random through and through");
        let mut u = User { backup_codes: stored, ..Default::default() };
        assert!(use_backup_code(&mut u, &shown[3].to_uppercase().replace('-', " ")));
        assert!(!use_backup_code(&mut u, &shown[3]), "used up");
        assert_eq!(u.backup_codes.len(), BACKUP_CODES - 1);
        assert!(!use_backup_code(&mut u, "aaaaa-bbbbb"));
    }

    #[test]
    fn the_party_is_the_host_name() {
        let h = |host: &str, proto: Option<&str>| {
            let mut m = HeaderMap::new();
            m.insert("host", host.parse().unwrap());
            if let Some(p) = proto {
                m.insert("x-forwarded-proto", p.parse().unwrap());
            }
            party(&m)
        };
        let p = h("EPG.example.com", Some("https"));
        assert_eq!((p.rp_id.as_str(), p.origin.as_str()), ("epg.example.com", "https://EPG.example.com"));
        assert!(passkeys_possible(&p).is_ok());
        assert_eq!(h("localhost:8080", None).rp_id, "localhost");
        assert!(passkeys_possible(&h("localhost:8080", None)).is_ok());
        assert!(passkeys_possible(&h("192.168.1.5:8080", None)).is_err(), "an IP address");
        assert!(passkeys_possible(&h("tv.home.lan:8080", None)).is_err(), "no https");
    }

    /// A software authenticator: what a security key would send.
    struct SoftKey {
        sk: p256::ecdsa::SigningKey,
        id: Vec<u8>,
    }

    fn cbor_bytes(b: &[u8]) -> Vec<u8> {
        let mut v = if b.len() < 24 { vec![0x40 | b.len() as u8] } else { vec![0x58, b.len() as u8] };
        v.extend_from_slice(b);
        v
    }

    impl SoftKey {
        fn new() -> Self {
            let sk = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
            SoftKey { sk, id: vec![1, 2, 3, 4, 5, 6, 7, 8] }
        }
        fn cose(&self) -> Vec<u8> {
            let pt = self.sk.verifying_key().to_encoded_point(false);
            // {1: 2, 3: -7, -1: 1, -2: x, -3: y}
            let mut v = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21];
            v.extend(cbor_bytes(pt.x().unwrap()));
            v.push(0x22);
            v.extend(cbor_bytes(pt.y().unwrap()));
            v
        }
        fn auth_data(&self, rp: &str, count: u32, with_cred: bool) -> Vec<u8> {
            let mut d = Sha256::digest(rp.as_bytes()).to_vec();
            d.push(if with_cred { 0x41 } else { 0x01 });
            d.extend_from_slice(&count.to_be_bytes());
            if with_cred {
                d.extend_from_slice(&[0u8; 16]);
                d.extend_from_slice(&(self.id.len() as u16).to_be_bytes());
                d.extend_from_slice(&self.id);
                d.extend(self.cose());
            }
            d
        }
        fn client_data(kind: &str, ch: &[u8], origin: &str) -> Vec<u8> {
            json!({ "type": kind, "challenge": b64url(ch), "origin": origin, "crossOrigin": false }).to_string().into_bytes()
        }
        fn attestation(&self, rp: &str) -> Vec<u8> {
            // {"fmt": "none", "attStmt": {}, "authData": ...}
            let ad = self.auth_data(rp, 0, true);
            let mut v = vec![0xa3, 0x63];
            v.extend_from_slice(b"fmt");
            v.push(0x64);
            v.extend_from_slice(b"none");
            v.push(0x67);
            v.extend_from_slice(b"attStmt");
            v.push(0xa0);
            v.push(0x68);
            v.extend_from_slice(b"authData");
            v.push(0x59);
            v.extend_from_slice(&(ad.len() as u16).to_be_bytes());
            v.extend(ad);
            v
        }
        fn sign(&self, auth: &[u8], cd: &[u8]) -> Vec<u8> {
            use p256::ecdsa::signature::Signer;
            let mut m = auth.to_vec();
            m.extend_from_slice(&Sha256::digest(cd));
            let s: p256::ecdsa::Signature = self.sk.sign(&m);
            s.to_der().as_bytes().to_vec()
        }
    }

    #[test]
    fn a_security_key_registers_and_signs_in() {
        let p = Party { rp_id: "epg.example.com".into(), origin: "https://epg.example.com".into() };
        let key = SoftKey::new();
        let ch = random_bytes(32);
        let cd = SoftKey::client_data("webauthn.create", &ch, &p.origin);
        let pk = verify_registration(&p, &ch, &cd, &key.attestation(&p.rp_id)).unwrap();
        assert_eq!(pk.id, b64url(&key.id));
        // Wrong challenge, wrong origin, wrong site.
        assert!(verify_registration(&p, &random_bytes(32), &cd, &key.attestation(&p.rp_id)).is_err());
        let other = SoftKey::client_data("webauthn.create", &ch, "https://evil.example");
        assert!(verify_registration(&p, &ch, &other, &key.attestation(&p.rp_id)).is_err());
        assert!(verify_registration(&p, &ch, &cd, &key.attestation("evil.example")).is_err());

        let ch2 = random_bytes(32);
        let cd2 = SoftKey::client_data("webauthn.get", &ch2, &p.origin);
        let ad = key.auth_data(&p.rp_id, 5, false);
        let sig = key.sign(&ad, &cd2);
        assert_eq!(verify_assertion(&p, &ch2, &pk, &cd2, &ad, &sig), Ok(5));
        // A changed message, another challenge, a counter that goes back.
        let mut bad = ad.clone();
        bad[32] |= 0x04;
        assert!(verify_assertion(&p, &ch2, &pk, &cd2, &bad, &sig).is_err());
        assert!(verify_assertion(&p, &random_bytes(32), &pk, &cd2, &ad, &sig).is_err());
        let seen = Passkey { count: 9, ..pk.clone() };
        assert!(verify_assertion(&p, &ch2, &seen, &cd2, &ad, &sig).is_err());
    }

    #[test]
    fn rs256_signatures_are_checked() {
        // A 2048-bit key and a PKCS#1 v1.5 SHA-256 signature made with openssl.
        let hex = |h: &str| (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let n = hex("be77b894785e26019481737bdaa4b3669e0ad4b00fe3f316b1c1954be6eec41c56d329f5dc6dd71e5d9ca56fe567cc1fa8d90ca349249766ab261db171af02c9544cbf93e82771b2be1d5103f6b6bfb6b5c9aad65e0165075bc96947611641cb92508ba2d4c878a869649da6abc3d383329d6d81df0c5b5b739e2b91655a94cddcd9ec45c3649564eaf2f022c182625a3f8182534a7e880442cbf2634194e845d0e122c86c028179c124cbe600296bd4ba537faafe6316b6045605f47cf06b8ecc688b6b729f4e5dacae82cb9437e157cf7f60eb8e744d87403f77caeeb10cf879c5d164b9ad9d141c21c7d6cef899e40fd085226b80ce43a9eaece21d1f2d89");
        let sig = hex("28b12b6e6fe325bc150f78a826f48aca8fbbad262db6eebbd5ba16f18464f240ae5d48d9119452780875e49b328fb335bf3af60720596e71eac1aeca24af618fb1ad420f9dac96944e0520268007a61303fa45e06ddf18af08cc6f3dbeedebdbeb668b73659fc292df475555368f1fad0179a4372972041db1e8e80be85a59e66db3650f2f926776c33920cb51e250f1396fff84b0b96f2e513edd444535f4c1d79b3e0781ec8a2522a078d1c7d2788b910791733761d79d094356bcc474a734c90d2da0bddc1952378ff7a66c7cdaa6a547e1bb7e0467d71b71aeecd4e908081e648cb9f721a5a8100def98eecfdb4987312720d6420139180183f3243dc0a9");
        let cose = Cbor::Map(vec![(Cbor::Int(1), Cbor::Int(3)), (Cbor::Int(3), Cbor::Int(-257)), (Cbor::Int(-1), Cbor::Bytes(n)), (Cbor::Int(-2), Cbor::Bytes(vec![1, 0, 1]))]);
        let pk = rsa_key(&cose).unwrap();
        assert!(pk.pkcs1v15_verify::<rsa::sha2::Sha256>(b"EPGarr RS256 test", &sig).is_ok());
        assert!(pk.pkcs1v15_verify::<rsa::sha2::Sha256>(b"EPGarr RS256 tesT", &sig).is_err());
        let mut bad = sig.clone();
        bad[10] ^= 1;
        assert!(pk.pkcs1v15_verify::<rsa::sha2::Sha256>(b"EPGarr RS256 test", &bad).is_err());
    }

    #[test]
    fn cbor_reads_what_keys_send() {
        let (v, n) = cbor_decode(&[0xa2, 0x01, 0x02, 0x20, 0x43, 1, 2, 3, 0xff]).unwrap();
        assert_eq!(n, 8);
        assert_eq!(v.int_key(1), Some(&Cbor::Int(2)));
        assert_eq!(v.int_key(-1).and_then(Cbor::bytes), Some(&[1u8, 2, 3][..]));
        assert!(cbor_decode(&[0x5a, 0xff, 0xff, 0xff, 0xff]).is_none(), "a length past the end");
    }
}
