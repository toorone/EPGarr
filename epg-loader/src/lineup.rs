//! Local lineups: the channels available at a US zip code.
//!
//! - Over the air: full-power, Class A and low-power stations near the zip code, from
//!   the FCC's public station data (TV Query, and the public inspection files for
//!   each station's network). The zip code's location comes from the Census Bureau.
//! - National networks: a short built-in list of well-known US cable networks.
//! - Exact cable, satellite and antenna lineups from a Schedules Direct account.
//! - A Gracenote-ID file the user puts in /data/sources (an M3U with
//!   tvc-guide-stationid, or a CSV).
//!
//! Nothing from Schedules Direct or a Gracenote-ID file is stored: it is fetched when
//! it is needed, and kept in memory for a while at most. Guides from those sources
//! ("sd:<lineup>" and "gn:<file>") are downloaded and written as XMLTV at build time,
//! into a temporary file that the build reads like any other source.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::timeutil;

const GAZETTEER_URL: &str = "https://www2.census.gov/geo/docs/maps-data/data/gazetteer/2024_Gazetteer/2024_Gaz_zcta_national.zip";
const TVQ_URL: &str = "https://transition.fcc.gov/fcc-bin/tvq";
const FACILITY_URL: &str = "https://publicfiles.fcc.gov/api/service/tv/facility/id/";
const SD_BASE_DEFAULT: &str = "https://json.schedulesdirect.org/20141201/";

/// The Schedules Direct address; EPGARR_SD_BASE replaces it (for testing against a stand-in).
fn sd_base() -> String {
    std::env::var("EPGARR_SD_BASE").ok().filter(|b| b.starts_with("http")).unwrap_or_else(|| SD_BASE_DEFAULT.to_string())
}
/// A station's network changes rarely.
const FACILITY_DAYS: i64 = 30;
pub const DEFAULT_RADIUS_KM: u32 = 80;
pub const DEFAULT_STREAM: &str = "http://hdhomerun.local:5004/auto/v{number}";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Ota,
    National,
    Sd,
    File,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Ota => "Local",
            Kind::National => "National",
            Kind::Sd => "Provider",
            Kind::File => "File",
        }
    }
}

/// One channel of a lineup.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Chan {
    pub kind: Option<Kind>,
    /// Channel number on the tuner or box, e.g. "9.1" or "202".
    pub number: String,
    pub name: String,
    pub callsign: String,
    /// Call-sign style id for the guide, e.g. "WGNTV.us".
    pub tvg_id: String,
    pub network: String,
    pub city: String,
    /// Gracenote station id, when the source has one.
    pub station: String,
    pub logo: String,
    /// The stream address from a Gracenote-ID file, if it has one.
    pub url: String,
    pub km: f64,
}

/// "WGN-TV" → "WGNTV.us".
pub fn tvg_id(callsign: &str) -> String {
    let c: String = callsign.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase();
    if c.is_empty() { String::new() } else { format!("{c}.us") }
}

/// Lower case, letters and digits only.
pub fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

pub fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("EPGarr/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(180))
        .build()
        .context("building HTTP client")
}

fn cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("cache")
}

// ---------------------------------------------------------------- zip code → location

/// The first file of a zip archive (stored or deflated).
pub fn unzip_first(data: &[u8]) -> Result<Vec<u8>> {
    let u16_at = |p: usize| -> Option<usize> { data.get(p..p + 2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]]))) };
    let u32_at = |p: usize| -> Option<usize> { data.get(p..p + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize) };
    let eocd = (0..data.len().saturating_sub(21)).rev().take(70_000).find(|&i| data[i..].starts_with(&[0x50, 0x4b, 0x05, 0x06])).ok_or_else(|| anyhow!("not a zip file"))?;
    let cd = u32_at(eocd + 16).ok_or_else(|| anyhow!("damaged zip file"))?;
    if !data.get(cd..).is_some_and(|d| d.starts_with(&[0x50, 0x4b, 0x01, 0x02])) {
        bail!("damaged zip file");
    }
    let method = u16_at(cd + 10).unwrap_or(99);
    let size = u32_at(cd + 20).unwrap_or(0);
    let local = u32_at(cd + 42).unwrap_or(0);
    let (n, e) = (u16_at(local + 26).unwrap_or(0), u16_at(local + 28).unwrap_or(0));
    let start = local + 30 + n + e;
    let raw = data.get(start..start + size).ok_or_else(|| anyhow!("damaged zip file"))?;
    match method {
        0 => Ok(raw.to_vec()),
        8 => {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(raw).take(64 << 20).read_to_end(&mut out)?;
            Ok(out)
        }
        _ => bail!("unsupported zip compression"),
    }
}

/// Latitude and longitude of a 5-digit zip code (its ZIP Code Tabulation Area).
pub async fn zip_location(client: &reqwest::Client, data_dir: &Path, zip: &str) -> Result<(f64, f64)> {
    if zip.len() != 5 || !zip.bytes().all(|b| b.is_ascii_digit()) {
        bail!("Enter a 5-digit US zip code.");
    }
    let file = cache_dir(data_dir).join("zip-codes.tsv");
    let fresh = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a < Duration::from_secs(365 * 86_400));
    if !fresh {
        let bytes = client.get(GAZETTEER_URL).send().await.and_then(|r| r.error_for_status()).context("downloading the zip code list (Census Bureau)")?.bytes().await?;
        let text = String::from_utf8_lossy(&unzip_first(&bytes)?).into_owned();
        let mut out = String::new();
        for line in text.lines().skip(1) {
            let f: Vec<&str> = line.split('\t').map(str::trim).collect();
            if f.len() >= 7 {
                out.push_str(&format!("{}\t{}\t{}\n", f[0], f[5], f[6]));
            }
        }
        if out.len() < 1000 {
            bail!("the zip code list is empty");
        }
        std::fs::create_dir_all(cache_dir(data_dir))?;
        std::fs::write(&file, out)?;
    }
    let text = std::fs::read_to_string(&file)?;
    text.lines()
        .find_map(|l| {
            let mut f = l.split('\t');
            (f.next() == Some(zip)).then(|| Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))).flatten()
        })
        .ok_or_else(|| anyhow!("{zip} is not a zip code with people living in it. Try one nearby."))
}

// ---------------------------------------------------------------- over the air (FCC)

fn dms(v: f64) -> (u32, u32, u32) {
    let v = v.abs();
    let d = v.floor();
    let m = ((v - d) * 60.0).floor();
    let s = ((v - d) * 3600.0 - m * 60.0).round().min(59.0);
    (d as u32, m as u32, s as u32)
}

/// Licensed TV stations from FCC TV Query rows: (callsign, service, virtual channel, city, state, facility id, km).
pub fn parse_tvq(text: &str) -> Vec<(String, String, String, String, String, String, f64)> {
    let mut best: HashMap<String, (String, String, String, String, String, String, f64)> = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('|').map(str::trim).collect();
        if f.len() < 39 {
            continue;
        }
        let (call, service, status) = (f[1], f[3], f[9]);
        if status != "LIC" || call.is_empty() || call == "NEW" || call == "-" || !["DTV", "DTS", "DCA", "LPD", "LD", "DC"].contains(&service) {
            continue;
        }
        let km = f[28].trim_end_matches("km").trim().parse::<f64>().unwrap_or(999.0);
        let virt = if f[38] == "-" || f[38] == "0" { "" } else { f[38] };
        let row = (call.to_string(), service.to_string(), virt.to_string(), f[10].to_string(), f[11].to_string(), f[18].to_string(), km);
        match best.get(call) {
            Some(b) if b.6 <= km && !(b.2.is_empty() && !virt.is_empty()) => {}
            _ => {
                best.insert(call.to_string(), row);
            }
        }
    }
    let mut v: Vec<_> = best.into_values().collect();
    v.sort_by(|a, b| a.6.total_cmp(&b.6));
    v
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Facility {
    network: String,
    virtual_ch: String,
    fetched: i64,
}

fn title_case(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The over-the-air stations within `km` of a place.
pub async fn ota(_client: &reqwest::Client, data_dir: &Path, lat: f64, lon: f64, km: u32) -> Result<Vec<Chan>> {
    // The FCC's server refuses requests that offer gzip.
    let client = &reqwest::Client::builder()
        .user_agent(concat!("EPGarr/", env!("CARGO_PKG_VERSION")))
        .no_gzip()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(120))
        .build()
        .context("building HTTP client")?;
    let (ld, lm, ls) = dms(lat);
    let (od, om, os) = dms(lon);
    let url = format!(
        "{TVQ_URL}?list=4&serv=&type=3&dlat2={ld}&mlat2={lm}&slat2={ls}&dlon2={od}&mlon2={om}&slon2={os}&dist={km}&size=9&NS={}&EW={}",
        if lat >= 0.0 { "N" } else { "S" },
        if lon < 0.0 { "W" } else { "E" }
    );
    let text = client.get(&url).send().await.and_then(|r| r.error_for_status()).context("asking the FCC for stations")?.text().await?;
    let rows = parse_tvq(&text);

    // Networks, from each station's public file (cached for a month).
    let cache_file = cache_dir(data_dir).join("fcc-stations.json");
    let mut cache: HashMap<String, Facility> = std::fs::read(&cache_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let now = timeutil::now_unix();
    let want: Vec<String> = rows.iter().map(|r| r.5.clone()).filter(|id| cache.get(id).is_none_or(|f| now - f.fetched > FACILITY_DAYS * 86_400)).collect();
    let mut set = tokio::task::JoinSet::new();
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
    for id in want {
        let (c, sem) = (client.clone(), sem.clone());
        set.spawn(async move {
            let _p = sem.acquire().await;
            let v: Option<Value> = async { c.get(format!("{FACILITY_URL}{id}")).timeout(Duration::from_secs(20)).send().await.ok()?.json().await.ok() }.await;
            (id, v)
        });
    }
    let mut changed = false;
    while let Some(Ok((id, v))) = set.join_next().await {
        if let Some(f) = v.as_ref().map(|v| &v["results"]["facility"]).filter(|f| f.is_object()) {
            let s = |k: &str| f[k].as_str().unwrap_or("").trim().to_string();
            cache.insert(id, Facility { network: s("networkAfil"), virtual_ch: s("virtualChannel"), fetched: now });
            changed = true;
        }
    }
    if changed {
        let _ = std::fs::create_dir_all(cache_dir(data_dir));
        let _ = std::fs::write(&cache_file, serde_json::to_vec(&cache).unwrap_or_default());
    }
    let mut out: Vec<Chan> = rows
        .into_iter()
        .map(|(call, _service, virt, city, state, fid, km)| {
            let fac = cache.get(&fid).cloned().unwrap_or_default();
            let major = if virt.is_empty() { fac.virtual_ch.clone() } else { virt };
            Chan {
                kind: Some(Kind::Ota),
                number: if major.is_empty() { String::new() } else if major.contains('.') { major } else { format!("{major}.1") },
                name: call.clone(),
                tvg_id: tvg_id(&call),
                callsign: call,
                network: fac.network.split_whitespace().take(6).collect::<Vec<_>>().join(" "),
                city: format!("{}, {state}", title_case(&city)),
                km,
                ..Default::default()
            }
        })
        .collect();
    out.sort_by(|a, b| number_key(&a.number).partial_cmp(&number_key(&b.number)).unwrap_or(std::cmp::Ordering::Equal).then(a.callsign.cmp(&b.callsign)));
    Ok(out)
}

/// For sorting by channel number: "9.1" before "11.1", no number last.
pub fn number_key(n: &str) -> (u32, u32) {
    let mut p = n.split(['.', '-']).map(|x| x.trim().parse::<u32>().ok());
    match p.next().flatten() {
        Some(a) => (a, p.next().flatten().unwrap_or(0)),
        None => (u32::MAX, 0),
    }
}

// ---------------------------------------------------------------- national networks

/// Well-known US national networks: (name, call-sign style id).
pub const NATIONAL: &[(&str, &str)] = &[
    ("A&E", "AE"), ("ACC Network", "ACCN"), ("AMC", "AMC"), ("Animal Planet", "APL"), ("BBC America", "BBCA"), ("BET", "BET"),
    ("Big Ten Network", "BTN"), ("Bloomberg TV", "BLOOMBERG"), ("Bravo", "BRAVO"), ("Cartoon Network", "TOON"), ("CBS Sports Network", "CBSSN"),
    ("Cinemax", "MAX"), ("CMT", "CMT"), ("CNBC", "CNBC"), ("CNN", "CNN"), ("Comedy Central", "COMEDY"), ("Cooking Channel", "COOK"),
    ("C-SPAN", "CSPAN"), ("C-SPAN2", "CSPAN2"), ("Discovery Channel", "DSC"), ("Disney Channel", "DISN"), ("Disney Junior", "DJCH"), ("Disney XD", "DXD"),
    ("E!", "E"), ("ESPN", "ESPN"), ("ESPN2", "ESPN2"), ("ESPNews", "ESPNEWS"), ("ESPNU", "ESPNU"), ("Food Network", "FOOD"), ("Fox Business", "FBN"),
    ("Fox News", "FNC"), ("FS1", "FS1"), ("FS2", "FS2"), ("Freeform", "FREEFORM"), ("FX", "FX"), ("FXX", "FXX"), ("FX Movie Channel", "FXM"),
    ("Golf Channel", "GOLF"), ("Hallmark Channel", "HALL"), ("Hallmark Movies & Mysteries", "HMM"), ("HBO", "HBO"), ("HGTV", "HGTV"), ("History", "HIST"),
    ("HLN", "HLN"), ("IFC", "IFC"), ("Investigation Discovery", "ID"), ("Lifetime", "LIFE"), ("MLB Network", "MLBN"), ("MSNBC", "MSNBC"), ("MTV", "MTV"),
    ("National Geographic", "NGC"), ("NBA TV", "NBATV"), ("NFL Network", "NFLNET"), ("NHL Network", "NHLN"), ("Nickelodeon", "NIK"), ("Nick Jr.", "NICKJR"),
    ("OWN", "OWN"), ("Oxygen", "OXYGEN"), ("Paramount Network", "PAR"), ("SEC Network", "SECN"), ("Showtime", "SHOW"), ("Smithsonian Channel", "SMITH"),
    ("Starz", "STARZ"), ("Syfy", "SYFY"), ("TBS", "TBS"), ("TCM", "TCM"), ("Tennis Channel", "TENNIS"), ("The Weather Channel", "WEATH"), ("TLC", "TLC"),
    ("TNT", "TNT"), ("Travel Channel", "TRAV"), ("truTV", "TRUTV"), ("TV Land", "TVLAND"), ("Univision", "UNIV"), ("USA Network", "USA"), ("VH1", "VH1"),
];

pub fn national() -> Vec<Chan> {
    NATIONAL
        .iter()
        .map(|(name, call)| Chan { kind: Some(Kind::National), name: name.to_string(), callsign: call.to_string(), tvg_id: tvg_id(call), ..Default::default() })
        .collect()
}

// ---------------------------------------------------------------- Gracenote-ID files

/// Files in /data/sources that can be a Gracenote-ID lineup.
pub fn id_files(data_dir: &Path) -> Vec<String> {
    let dir = crate::source::files_dir(data_dir);
    let mut v: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            [".m3u", ".m3u8", ".csv", ".tsv", ".txt"].iter().any(|x| l.ends_with(x))
        })
        .collect();
    v.sort();
    v
}

/// The path of a Gracenote-ID file by its name, only inside /data/sources.
pub fn id_file_path(data_dir: &Path, name: &str) -> Option<PathBuf> {
    let ok = !name.is_empty() && !name.contains(['/', '\\']) && !name.starts_with('.') && id_files(data_dir).iter().any(|n| n == name);
    ok.then(|| crate::source::files_dir(data_dir).join(name))
}

fn m3u_attr(line: &str, key: &str) -> String {
    let pat = format!("{key}=\"");
    line.find(&pat).map(|i| &line[i + pat.len()..]).and_then(|r| r.split('"').next()).unwrap_or("").trim().to_string()
}

/// Channels of an M3U (with tvc-guide-stationid and the like) or a CSV / TSV with a header row.
pub fn parse_id_file(text: &str) -> Vec<Chan> {
    let text = text.trim_start_matches('\u{feff}');
    let mut out = Vec::new();
    if text.trim_start().starts_with("#EXTM3U") || text.contains("#EXTINF") {
        let mut cur: Option<Chan> = None;
        for line in text.lines().map(str::trim) {
            if line.starts_with("#EXTINF") {
                let name = line.rsplit_once(',').map(|(_, n)| n.trim().to_string()).unwrap_or_default();
                let first = |keys: &[&str]| keys.iter().map(|k| m3u_attr(line, k)).find(|v| !v.is_empty()).unwrap_or_default();
                let mut station = first(&["tvc-guide-stationid", "gracenote-id", "gracenote", "tms-id", "station-id"]);
                let tvgid = m3u_attr(line, "tvg-id");
                if station.is_empty() && !tvgid.is_empty() && tvgid.bytes().all(|b| b.is_ascii_digit()) {
                    station = tvgid.clone();
                }
                let callsign = first(&["tvc-guide-callsign", "tvg-callsign", "callsign"]);
                let callsign = if callsign.is_empty() && !tvgid.is_empty() && !tvgid.bytes().all(|b| b.is_ascii_digit()) {
                    tvgid.split('.').next().unwrap_or("").to_string()
                } else {
                    callsign
                };
                let name = if name.is_empty() { first(&["tvg-name", "tvc-guide-title"]) } else { name };
                cur = Some(Chan {
                    kind: Some(Kind::File),
                    number: first(&["tvg-chno", "channel-number", "tvc-guide-number", "channel-id"]),
                    tvg_id: tvg_id(if callsign.is_empty() { &name } else { &callsign }),
                    callsign,
                    name,
                    station,
                    logo: first(&["tvg-logo", "tvc-guide-art"]),
                    ..Default::default()
                });
            } else if !line.is_empty() && !line.starts_with('#') {
                if let Some(mut c) = cur.take() {
                    c.url = line.to_string();
                    out.push(c);
                }
            }
        }
        out.extend(cur);
    } else {
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let Some(head) = lines.next() else { return out };
        let sep = if head.contains('\t') { '\t' } else { ',' };
        let split = |l: &str| -> Vec<String> { l.split(sep).map(|f| f.trim().trim_matches('"').to_string()).collect() };
        let cols: Vec<String> = split(head).iter().map(|c| norm(c)).collect();
        let col = |names: &[&str]| cols.iter().position(|c| names.contains(&c.as_str()));
        let (num, name, call, st, url, logo) = (
            col(&["number", "channel", "chno", "channelnumber", "ch"]),
            col(&["name", "channelname", "title"]),
            col(&["callsign", "call", "callsigns"]),
            col(&["stationid", "station", "gracenote", "gracenoteid", "tmsid", "tvcguidestationid"]),
            col(&["url", "stream", "streamurl"]),
            col(&["logo", "icon"]),
        );
        for l in lines {
            let f = split(l);
            let g = |i: Option<usize>| i.and_then(|i| f.get(i)).cloned().unwrap_or_default();
            let (n, c) = (g(name), g(call));
            if n.is_empty() && c.is_empty() {
                continue;
            }
            out.push(Chan {
                kind: Some(Kind::File),
                number: g(num),
                tvg_id: tvg_id(if c.is_empty() { &n } else { &c }),
                name: if n.is_empty() { c.clone() } else { n },
                callsign: c,
                station: g(st),
                url: g(url),
                logo: g(logo),
                ..Default::default()
            });
        }
    }
    out
}

// ---------------------------------------------------------------- Schedules Direct

/// A logged-in Schedules Direct session.
pub struct Sd {
    client: reqwest::Client,
    token: String,
}

/// A token is good for a day; keep it a while so as not to log in for every page.
static SD_TOKEN: Mutex<Option<(String, String, i64)>> = Mutex::new(None);

pub fn sha1_hex(s: &str) -> String {
    use sha1::Digest;
    sha1::Sha1::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn sd_error(v: &Value) -> Option<String> {
    let code = v["code"].as_i64().unwrap_or(0);
    (code != 0).then(|| format!("Schedules Direct: {} (code {code})", v["message"].as_str().or(v["response"].as_str()).unwrap_or("error")))
}

/// A lineup a zip code offers: (lineup id, name, transport, location).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdLineup {
    pub id: String,
    pub name: String,
    pub transport: String,
    pub location: String,
}

impl Sd {
    /// Log in with the username and the SHA-1 of the password.
    pub async fn login(client: &reqwest::Client, user: &str, pass_sha1: &str) -> Result<Sd> {
        if user.is_empty() || pass_sha1.is_empty() {
            bail!("No Schedules Direct account is set up (Settings › Schedules Direct & lineups).");
        }
        let now = timeutil::now_unix();
        if let Some((u, t, at)) = SD_TOKEN.lock().unwrap().clone() {
            if u == format!("{user}:{pass_sha1}") && now - at < 12 * 3600 {
                return Ok(Sd { client: client.clone(), token: t });
            }
        }
        let v: Value = client
            .post(format!("{}token", sd_base()))
            .json(&json!({ "username": user, "password": pass_sha1 }))
            .send()
            .await
            .context("reaching Schedules Direct")?
            .json()
            .await
            .context("reading Schedules Direct's answer")?;
        if let Some(e) = sd_error(&v) {
            bail!(e);
        }
        let token = v["token"].as_str().ok_or_else(|| anyhow!("Schedules Direct sent no token"))?.to_string();
        *SD_TOKEN.lock().unwrap() = Some((format!("{user}:{pass_sha1}"), token.clone(), now));
        Ok(Sd { client: client.clone(), token })
    }

    pub fn forget_token() {
        *SD_TOKEN.lock().unwrap() = None;
    }

    async fn get(&self, path: &str) -> Result<Value> {
        let v: Value = self.client.get(format!("{}{path}", sd_base())).header("token", &self.token).send().await.context("reaching Schedules Direct")?.json().await.context("reading Schedules Direct's answer")?;
        match sd_error(&v) {
            Some(e) => bail!(e),
            None => Ok(v),
        }
    }

    async fn send(&self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Result<Value> {
        let mut r = self.client.request(method, format!("{}{path}", sd_base())).header("token", &self.token);
        if let Some(b) = body {
            r = r.json(b);
        }
        let v: Value = r.send().await.context("reaching Schedules Direct")?.json().await.context("reading Schedules Direct's answer")?;
        match sd_error(&v) {
            Some(e) => bail!(e),
            None => Ok(v),
        }
    }

    /// The lineups in the account.
    /// How many lineups the account may hold (from its status).
    pub async fn max_lineups(&self) -> Option<usize> {
        let v = self.get("status").await.ok()?;
        v["account"]["maxLineups"].as_u64().map(|n| n as usize)
    }

    pub async fn account_lineups(&self) -> Result<Vec<SdLineup>> {
        let v = self.get("lineups").await.or_else(|e| if e.to_string().contains("4102") { Ok(json!({ "lineups": [] })) } else { Err(e) })?;
        Ok(v["lineups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|l| !l["isDeleted"].as_bool().unwrap_or(false))
            .map(|l| SdLineup {
                id: l["lineup"].as_str().unwrap_or("").into(),
                name: l["name"].as_str().unwrap_or("").into(),
                transport: l["transport"].as_str().unwrap_or("").into(),
                location: l["location"].as_str().unwrap_or("").into(),
            })
            .collect())
    }

    /// The lineups at a zip code.
    pub async fn headends(&self, zip: &str) -> Result<Vec<SdLineup>> {
        let v = self.get(&format!("headends?country=USA&postalcode={zip}")).await?;
        let mut out = Vec::new();
        for h in v.as_array().into_iter().flatten() {
            for l in h["lineups"].as_array().into_iter().flatten() {
                out.push(SdLineup {
                    id: l["lineup"].as_str().unwrap_or("").into(),
                    name: l["name"].as_str().unwrap_or("").into(),
                    transport: h["transport"].as_str().unwrap_or("").into(),
                    location: h["location"].as_str().unwrap_or("").into(),
                });
            }
        }
        Ok(out)
    }

    pub async fn add_lineup(&self, id: &str) -> Result<String> {
        let v = self.send(reqwest::Method::PUT, &format!("lineups/{id}"), None).await?;
        Ok(format!("{} changes left today", v["changesRemaining"].as_i64().unwrap_or(0)))
    }

    /// A lineup that is not in the account: its channels, without station ids.
    pub async fn preview(&self, id: &str) -> Result<Vec<Chan>> {
        let v = self.get(&format!("lineups/preview/{id}")).await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                let call = c["callsign"].as_str().unwrap_or("").to_string();
                Chan {
                    kind: Some(Kind::Sd),
                    number: c["channel"].as_str().unwrap_or("").trim_start_matches('0').to_string(),
                    name: c["name"].as_str().unwrap_or(&call).to_string(),
                    tvg_id: tvg_id(&call),
                    network: c["affiliate"].as_str().unwrap_or("").to_string(),
                    callsign: call,
                    ..Default::default()
                }
            })
            .collect())
    }

    /// A lineup in the account: its channels with their Gracenote station ids.
    pub async fn lineup(&self, id: &str) -> Result<Vec<Chan>> {
        let v = self.get(&format!("lineups/{id}")).await?;
        Ok(sd_lineup_channels(&v))
    }

    /// Schedules for stations and dates (YYYY-MM-DD, UTC).
    pub async fn schedules(&self, stations: &[String], dates: &[String]) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for chunk in stations.chunks(500) {
            let body: Vec<Value> = chunk.iter().map(|s| json!({ "stationID": s, "date": dates })).collect();
            let v = self.send(reqwest::Method::POST, "schedules", Some(&Value::Array(body))).await?;
            out.extend(v.as_array().cloned().unwrap_or_default());
        }
        Ok(out)
    }

    pub async fn programs(&self, ids: &[String]) -> Result<HashMap<String, Value>> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(5000) {
            let v = self.send(reqwest::Method::POST, "programs", Some(&json!(chunk))).await?;
            for p in v.as_array().into_iter().flatten() {
                if let Some(id) = p["programID"].as_str() {
                    out.insert(id.to_string(), p.clone());
                }
            }
        }
        Ok(out)
    }
}

/// The channels of a lineup as Schedules Direct sends it (map + stations).
pub fn sd_lineup_channels(v: &Value) -> Vec<Chan> {
    let stations: HashMap<&str, &Value> = v["stations"].as_array().into_iter().flatten().filter_map(|s| Some((s["stationID"].as_str()?, s))).collect();
    let mut out: Vec<Chan> = Vec::new();
    let mut seen = HashSet::new();
    for m in v["map"].as_array().into_iter().flatten() {
        let Some(id) = m["stationID"].as_str() else { continue };
        let number = match (m["atscMajor"].as_i64(), m["atscMinor"].as_i64()) {
            (Some(a), Some(b)) => format!("{a}.{b}"),
            _ => m["channel"].as_str().or(m["uhfVhf"].as_str()).unwrap_or("").trim_start_matches('0').to_string(),
        };
        if !seen.insert((id.to_string(), number.clone())) {
            continue;
        }
        let s = stations.get(id).copied().unwrap_or(&Value::Null);
        let call = s["callsign"].as_str().unwrap_or("").to_string();
        let logo = s["stationLogo"].as_array().and_then(|a| a.first()).and_then(|l| l["URL"].as_str()).or(s["logo"]["URL"].as_str()).unwrap_or("");
        out.push(Chan {
            kind: Some(Kind::Sd),
            number,
            name: s["name"].as_str().unwrap_or(&call).to_string(),
            tvg_id: tvg_id(if call.is_empty() { id } else { &call }),
            network: s["affiliate"].as_str().unwrap_or("").to_string(),
            callsign: call,
            station: id.to_string(),
            logo: logo.to_string(),
            ..Default::default()
        });
    }
    out
}

fn xesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => o.push(c),
        }
    }
    o
}

pub fn xmltv_time(ts: i64) -> String {
    let (y, m, d) = timeutil::civil_from_days(ts.div_euclid(86_400));
    let s = ts.rem_euclid(86_400);
    format!("{y:04}{m:02}{d:02}{:02}{:02}{:02} +0000", s / 3600, s % 3600 / 60, s % 60)
}

/// "2026-12-09T00:00:00Z" → Unix seconds.
fn sd_time(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let days = timeutil::days_from_civil(n(0..4)?, n(5..7)? as u32, n(8..10)? as u32);
    Some(days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

/// XMLTV <credits> from a program's cast and crew, in billing order.
fn sd_credits(prog: &Value) -> String {
    let mut people: Vec<&Value> = prog["cast"].as_array().into_iter().flatten().chain(prog["crew"].as_array().into_iter().flatten()).collect();
    people.sort_by_key(|p| p["billingOrder"].as_str().and_then(|b| b.parse::<u32>().ok()).unwrap_or(999));
    // XMLTV wants them in this order of kinds.
    let kinds = ["director", "actor", "writer", "producer", "composer", "presenter", "guest"];
    let mut by_kind: Vec<Vec<String>> = vec![Vec::new(); kinds.len()];
    let mut seen = HashSet::new();
    for p in people {
        let Some(name) = p["name"].as_str().map(str::trim).filter(|n| !n.is_empty()) else { continue };
        let role = p["role"].as_str().unwrap_or("").to_ascii_lowercase();
        let kind = if role.contains("director") && !role.contains("casting") && !role.contains("photography") && !role.contains("art") {
            "director"
        } else if role.contains("actor") || role.contains("actress") || role == "voice" || role.contains("guest star") {
            "actor"
        } else if role.contains("writer") || role.contains("screenwriter") || role.contains("creator") {
            "writer"
        } else if role.contains("producer") {
            "producer"
        } else if role.contains("composer") || role.contains("music") {
            "composer"
        } else if role.contains("host") || role.contains("anchor") || role.contains("narrator") || role.contains("presenter") {
            "presenter"
        } else if role.contains("guest") || role == "self" || role.contains("contestant") || role.contains("judge") {
            "guest"
        } else {
            continue;
        };
        let i = kinds.iter().position(|k| *k == kind).unwrap_or(0);
        let limit = if kind == "actor" { 15 } else { 5 };
        if by_kind[i].len() >= limit || !seen.insert((kind, name.to_string())) {
            continue;
        }
        let character = p["characterName"].as_str().map(str::trim).filter(|c| !c.is_empty());
        by_kind[i].push(match (kind, character) {
            ("actor", Some(c)) => format!(r#"<actor role="{}">{}</actor>"#, xesc(c), xesc(name)),
            _ => format!("<{kind}>{}</{kind}>", xesc(name)),
        });
    }
    let all: String = by_kind.concat().concat();
    if all.is_empty() {
        String::new()
    } else {
        format!("<credits>{all}</credits>")
    }
}

/// Which picture of a program's artwork to use: a landscape or poster picture of a
/// sensible size (posters for films).
fn pick_artwork(movie: bool, list: &[Value]) -> Option<String> {
    let score = |a: &Value| -> Option<i64> {
        a["uri"].as_str().filter(|u| !u.is_empty())?;
        let w = a["width"].as_str().and_then(|w| w.parse::<i64>().ok()).or(a["width"].as_i64()).unwrap_or(0);
        let aspect = a["aspect"].as_str().unwrap_or("");
        let cat = a["category"].as_str().unwrap_or("");
        let a_score = match (movie, aspect) {
            (true, "2x3") | (false, "4x3") => 40,
            (false, "16x9") | (true, "3x4") => 30,
            (_, "2x3") | (_, "4x3") | (_, "16x9") => 20,
            _ => 0,
        };
        let c_score = match cat {
            "Iconic" | "Poster Art" | "Box Art" => 30,
            "Banner-L1" | "Banner" => 20,
            "Banner-L2" | "Banner-L1T" | "Staple" => 10,
            "Logo" | "Cast in Character" | "Cast Ensemble" | "Scene Still" => -50,
            _ => 0,
        };
        let s_score = if (240..=720).contains(&w) { 20 + w / 60 } else if w > 720 { 10 } else { 0 };
        Some(a_score + c_score + s_score)
    };
    list.iter().filter_map(|a| Some((score(a)?, a))).max_by_key(|(s, _)| *s).and_then(|(_, a)| a["uri"].as_str().map(String::from))
}

/// A program's artwork id: its first 10 characters (the show or film, shared by its episodes).
fn art_root(program_id: &str) -> Option<&str> {
    program_id.get(..10).filter(|r| r.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// The most new pictures downloaded in one build; Schedules Direct limits downloads a day.
const ART_DOWNLOADS_PER_BUILD: usize = 300;

/// Pictures for the programs, saved in data/sdart and linked as `{address}/sdart/<file>`.
/// A picture is kept and used again; only new shows and films are downloaded.
async fn sd_artwork(sd: &Sd, client: &reqwest::Client, data_dir: &Path, address: &str, progs: &HashMap<String, Value>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let dir = data_dir.join("sdart");
    if std::fs::create_dir_all(&dir).is_err() {
        return out;
    }
    let mut want: Vec<(String, bool)> = Vec::new();
    let mut seen = HashSet::new();
    for p in progs.values() {
        let has = ["hasImageArtwork", "hasSeriesArtwork", "hasEpisodeArtwork", "hasMovieArtwork"].iter().any(|k| p[*k].as_bool() == Some(true));
        let Some(root) = p["programID"].as_str().and_then(art_root) else { continue };
        if !has || !seen.insert(root.to_string()) {
            continue;
        }
        if let Some(f) = ["jpg", "png"].iter().map(|e| format!("{root}.{e}")).find(|f| dir.join(f).is_file()) {
            // Used now: the cache cleanup keeps pictures used in the last 30 days.
            if let Ok(file) = std::fs::File::options().write(true).open(dir.join(&f)) {
                file.set_modified(std::time::SystemTime::now()).ok();
            }
            out.insert(root.to_string(), format!("{address}/sdart/{f}"));
        } else {
            want.push((root.to_string(), root.starts_with("MV")));
        }
    }
    want.truncate(ART_DOWNLOADS_PER_BUILD);
    if want.is_empty() {
        return out;
    }
    let movie: HashMap<String, bool> = want.iter().cloned().collect();
    let mut picks: Vec<(String, String)> = Vec::new();
    for chunk in want.chunks(500) {
        let ids: Vec<&str> = chunk.iter().map(|(r, _)| r.as_str()).collect();
        let v = match sd.send(reqwest::Method::POST, "metadata/programs", Some(&json!(ids))).await {
            Ok(v) => v,
            Err(e) => {
                println!("warning: Schedules Direct artwork: {e:#}");
                return out;
            }
        };
        for item in v.as_array().into_iter().flatten() {
            let (Some(id), Some(list)) = (item["programID"].as_str(), item["data"].as_array()) else { continue };
            let Some(root) = art_root(id) else { continue };
            if let Some(uri) = pick_artwork(movie.get(root).copied().unwrap_or(false), list) {
                picks.push((root.to_string(), uri));
            }
        }
    }
    // The image address answers with a redirect to the picture: follow it without the token.
    let Ok(no_redirect) = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(30)).build() else { return out };
    let mut got = 0usize;
    for (root, uri) in picks {
        let mut url = if uri.starts_with("https://") || uri.starts_with("http://") { uri.clone() } else { format!("{}image/{}", sd_base(), uri.trim_start_matches('/')) };
        if !uri.starts_with("http") {
            let r = match no_redirect.get(&url).header("token", &sd.token).send().await {
                Ok(r) => r,
                Err(_) => continue,
            };
            if r.status().is_redirection() {
                match r.headers().get(reqwest::header::LOCATION).and_then(|l| l.to_str().ok()) {
                    Some(l) => url = l.to_string(),
                    None => continue,
                }
            } else if r.headers().get(reqwest::header::CONTENT_TYPE).is_some_and(|c| c.to_str().unwrap_or("").starts_with("image/")) {
                if let Some(f) = save_art(&dir, &root, r).await {
                    out.insert(root.clone(), format!("{address}/sdart/{f}"));
                    got += 1;
                }
                continue;
            } else {
                // A JSON error: stop at the daily limit.
                let v: Value = r.json().await.unwrap_or(Value::Null);
                let code = v["code"].as_i64().unwrap_or(0);
                if code == 5002 || code == 5003 {
                    println!("warning: Schedules Direct artwork: the daily limit of picture downloads is reached; the rest come with a later build");
                    break;
                }
                continue;
            }
        }
        if let Ok(r) = client.get(&url).send().await {
            if r.status().is_success() {
                if let Some(f) = save_art(&dir, &root, r).await {
                    out.insert(root.clone(), format!("{address}/sdart/{f}"));
                    got += 1;
                }
            }
        }
    }
    println!("Schedules Direct: artwork for {} shows and films ({got} new)", out.len());
    out
}

/// Save a downloaded picture as data/sdart/<root>.jpg or .png; its file name, or None.
async fn save_art(dir: &Path, root: &str, r: reqwest::Response) -> Option<String> {
    let ext = match r.headers().get(reqwest::header::CONTENT_TYPE).and_then(|c| c.to_str().ok()).unwrap_or("") {
        c if c.starts_with("image/jpeg") => "jpg",
        c if c.starts_with("image/png") => "png",
        _ => return None,
    };
    let bytes = r.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > 5_000_000 {
        return None;
    }
    let name = format!("{root}.{ext}");
    std::fs::write(dir.join(&name), &bytes).ok()?;
    Some(name)
}

/// One XMLTV <programme> from a Schedules Direct schedule entry and its program.
pub fn sd_programme(channel: &str, air: &Value, prog: &Value, icon: Option<&str>) -> Option<String> {
    let start = sd_time(air["airDateTime"].as_str()?)?;
    let stop = start + air["duration"].as_i64().unwrap_or(0).max(60);
    let id = air["programID"].as_str().unwrap_or("");
    let title = prog["titles"].as_array().and_then(|t| t.first()).and_then(|t| t["title120"].as_str()).unwrap_or("");
    if title.is_empty() {
        return None;
    }
    let mut x = format!(r#"<programme start="{}" stop="{}" channel="{}"><title lang="en">{}</title>"#, xmltv_time(start), xmltv_time(stop), xesc(channel), xesc(title));
    if let Some(sub) = prog["episodeTitle150"].as_str().filter(|s| !s.is_empty()) {
        x.push_str(&format!(r#"<sub-title lang="en">{}</sub-title>"#, xesc(sub)));
    }
    let desc = ["description1000", "description100"].iter().find_map(|k| {
        let list = prog["descriptions"][k].as_array()?;
        list.iter().find(|d| d["descriptionLanguage"].as_str().is_none_or(|l| l.starts_with("en"))).or(list.first())?["description"].as_str()
    });
    if let Some(d) = desc {
        x.push_str(&format!(r#"<desc lang="en">{}</desc>"#, xesc(d)));
    }
    x.push_str(&sd_credits(prog));
    if let Some(d) = prog["movie"]["year"].as_str().or(prog["originalAirDate"].as_str()) {
        x.push_str(&format!("<date>{}</date>", xesc(&d.replace('-', ""))));
    }
    let mut cats: Vec<String> = prog["genres"].as_array().into_iter().flatten().filter_map(|g| g.as_str().map(String::from)).collect();
    let kind = match id.get(..2) {
        Some("MV") => Some("Movie"),
        Some("SP") => Some("Sports"),
        Some("EP") | Some("SH") => Some("Series"),
        _ => None,
    };
    if let Some(k) = kind {
        if !cats.iter().any(|c| c.eq_ignore_ascii_case(k)) {
            cats.push(k.into());
        }
    }
    for c in &cats {
        x.push_str(&format!(r#"<category lang="en">{}</category>"#, xesc(c)));
    }
    if let Some(src) = icon {
        x.push_str(&format!(r#"<icon src="{}"/>"#, xesc(src)));
    }
    let gn = prog["metadata"].as_array().into_iter().flatten().find_map(|m| m.get("Gracenote"));
    if let Some(g) = gn {
        let (s, e) = (g["season"].as_i64(), g["episode"].as_i64());
        if s.is_some() || e.is_some() {
            let ns = format!("{}.{}.", s.map_or(String::new(), |s| (s - 1).max(0).to_string()), e.map_or(String::new(), |e| (e - 1).max(0).to_string()));
            x.push_str(&format!(r#"<episode-num system="xmltv_ns">{ns}</episode-num>"#));
        }
    }
    if id.len() == 14 && (id.starts_with("EP") || id.starts_with("SH")) {
        x.push_str(&format!(r#"<episode-num system="dd_progid">{}.{}</episode-num>"#, &id[..10], &id[10..]));
    }
    let video: Vec<&str> = air["videoProperties"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if video.iter().any(|v| v.eq_ignore_ascii_case("uhdtv")) {
        x.push_str("<video><quality>UHDTV</quality></video>");
    } else if video.iter().any(|v| v.eq_ignore_ascii_case("hdtv")) {
        x.push_str("<video><quality>HDTV</quality></video>");
    }
    let is_new = air["new"].as_bool().unwrap_or(false);
    let live = air["liveTapeDelay"].as_str() == Some("Live");
    if !is_new && !live && id.starts_with("EP") {
        match prog["originalAirDate"].as_str() {
            Some(d) => x.push_str(&format!(r#"<previously-shown start="{}"/>"#, xesc(&d.replace('-', "")))),
            None => x.push_str("<previously-shown/>"),
        }
    }
    if air["premiere"].as_bool().unwrap_or(false) {
        x.push_str("<premiere/>");
    }
    if is_new {
        x.push_str("<new/>");
    }
    if live {
        x.push_str("<live/>");
    }
    if air["audioProperties"].as_array().into_iter().flatten().any(|a| a.as_str() == Some("cc")) {
        x.push_str(r#"<subtitles type="teletext"/>"#);
    }
    let rating = air["ratings"].as_array().into_iter().flatten().chain(prog["contentRating"].as_array().into_iter().flatten()).find_map(|r| {
        let body = r["body"].as_str().unwrap_or("");
        let sys = if body.contains("Parental") { "VCHIP" } else if body.contains("Motion Picture") { "MPAA" } else { return None };
        Some((sys, r["code"].as_str()?))
    });
    if let Some((sys, code)) = rating {
        x.push_str(&format!(r#"<rating system="{sys}"><value>{}</value></rating>"#, xesc(code)));
    }
    x.push_str("</programme>\n");
    Some(x)
}

/// An XMLTV <channel>.
pub fn xmltv_channel(c: &Chan) -> String {
    let mut x = format!(r#"<channel id="{}"><display-name>{}</display-name>"#, xesc(&c.tvg_id), xesc(if c.name.is_empty() { &c.callsign } else { &c.name }));
    if !c.callsign.is_empty() && c.callsign != c.name {
        x.push_str(&format!("<display-name>{}</display-name>", xesc(&c.callsign)));
    }
    if !c.number.is_empty() {
        x.push_str(&format!("<display-name>{}</display-name><lcn>{}</lcn>", xesc(&c.number), xesc(&c.number)));
    }
    if crate::source::is_web_link(&c.logo) {
        x.push_str(&format!(r#"<icon src="{}"/>"#, xesc(&c.logo)));
    }
    x.push_str("</channel>\n");
    x
}

/// Build the XMLTV for an "sd:<lineup>" or "gn:<file>" guide source into `out`.
pub async fn build_sd_guide(src: &str, data_dir: &Path, out: &Path) -> Result<()> {
    let s = {
        let conn = crate::db::open(data_dir)?;
        crate::db::settings(&conn)?
    };
    let client = http_client()?;
    let sd = Sd::login(&client, s.get("sd_username").map_or("", |v| v.as_str()), s.get("sd_password").map_or("", |v| v.as_str())).await?;
    let mut chans = if let Some(id) = src.strip_prefix("sd:") {
        println!("Schedules Direct: reading lineup {id}");
        sd.lineup(id).await?
    } else if let Some(name) = src.strip_prefix("gn:") {
        let path = id_file_path(data_dir, name.rsplit('/').next().unwrap_or(name)).ok_or_else(|| anyhow!("The Gracenote-ID file {name} is not in /data/sources."))?;
        let list = parse_id_file(&std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?);
        println!("Gracenote IDs: {} channels in {name}", list.len());
        list
    } else {
        bail!("not a Schedules Direct source");
    };
    chans.retain(|c| !c.station.is_empty());
    // One channel per station (a station can be on two numbers).
    let mut seen = HashSet::new();
    chans.retain(|c| seen.insert(c.station.clone()));
    if chans.is_empty() {
        bail!("No channels with a Gracenote station id.");
    }
    let days: i64 = s.get("sd_days").and_then(|d| d.parse().ok()).unwrap_or(7).clamp(1, 21);
    let today = timeutil::now_unix().div_euclid(86_400);
    let dates: Vec<String> = (0..days)
        .map(|i| {
            let (y, m, d) = timeutil::civil_from_days(today + i);
            format!("{y:04}-{m:02}-{d:02}")
        })
        .collect();
    let ids: Vec<String> = chans.iter().map(|c| c.station.clone()).collect();
    println!("Schedules Direct: downloading {days} days for {} stations", ids.len());
    let scheds = sd.schedules(&ids, &dates).await?;
    let mut want: Vec<String> = scheds
        .iter()
        .flat_map(|s| s["programs"].as_array().cloned().unwrap_or_default())
        .filter_map(|p| p["programID"].as_str().map(String::from))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    want.sort();
    println!("Schedules Direct: downloading {} programmes", want.len());
    let progs = sd.programs(&want).await?;
    let address = s.get("public_address").filter(|a| !a.is_empty()).or(s.get("own_address")).map_or("", |a| a.trim_end_matches('/'));
    let art = if address.is_empty() {
        println!("Schedules Direct: no artwork yet: set EPGarr's address in Settings › Advanced (or open its pages once as an admin), so the guide can link the pictures");
        HashMap::new()
    } else {
        sd_artwork(&sd, &client, data_dir, address, &progs).await
    };
    let by_station: HashMap<&str, &Chan> = chans.iter().map(|c| (c.station.as_str(), c)).collect();
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<tv generator-info-name=\"EPGarr\" source-info-name=\"Schedules Direct\">\n");
    for c in &chans {
        x.push_str(&xmltv_channel(c));
    }
    let mut n = 0usize;
    for s in &scheds {
        if let Some(e) = s["code"].as_i64().filter(|&c| c != 0) {
            println!("warning: Schedules Direct: station {}: {} (code {e})", s["stationID"].as_str().unwrap_or("?"), s["response"].as_str().or(s["message"].as_str()).unwrap_or("error"));
            continue;
        }
        let Some(c) = s["stationID"].as_str().and_then(|id| by_station.get(id)) else { continue };
        for air in s["programs"].as_array().into_iter().flatten() {
            let Some(p) = air["programID"].as_str().and_then(|id| progs.get(id)) else { continue };
            let icon = air["programID"].as_str().and_then(art_root).and_then(|r| art.get(r)).map(String::as_str);
            if let Some(px) = sd_programme(&c.tvg_id, air, p, icon) {
                x.push_str(&px);
                n += 1;
            }
        }
    }
    x.push_str("</tv>\n");
    if n == 0 {
        bail!("Schedules Direct sent no programmes for these stations.");
    }
    println!("Schedules Direct: {n} programmes on {} channels", chans.len());
    std::fs::write(out, x).context("saving the guide in the data folder")?;
    Ok(())
}

// ---------------------------------------------------------------- matching with the guides

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Found,
    Fuzzy,
}

#[derive(Debug, Clone, Serialize)]
pub struct Match {
    pub status: Status,
    pub guide_id: i64,
    pub guide: String,
    pub pos: i64,
    pub channel_id: String,
    pub channel_name: String,
    /// Chosen or confirmed by the user, not worked out.
    pub by_you: bool,
}

/// A channel of one of the guides.
#[derive(Debug, Clone)]
pub struct GuideChan {
    pub guide_id: i64,
    pub guide: String,
    pub pos: i64,
    pub id: String,
    pub name: String,
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// A name without what often differs: HD, East, US, "Channel", "Network".
fn core_name(s: &str) -> String {
    let skip = ["hd", "east", "west", "us", "usa", "channel", "network", "tv", "the", "pacific", "feed"];
    words(s).into_iter().filter(|w| !skip.contains(&w.as_str())).collect::<Vec<_>>().join("")
}

fn core_words(s: &str) -> Vec<String> {
    let skip = ["hd", "east", "west", "us", "usa", "channel", "network", "tv", "the", "pacific", "feed"];
    words(s).into_iter().filter(|w| !skip.contains(&w.as_str())).collect()
}

/// Whether `needle`'s words appear one after the other in `hay`.
fn contains_run(hay: &[String], needle: &[String]) -> bool {
    !needle.is_empty() && needle.len() <= hay.len() && hay.windows(needle.len()).any(|w| w == needle)
}

/// The guides' channels, worked over once so each lineup channel is matched quickly.
pub struct GuideIndex<'a> {
    g: &'a [GuideChan],
    keys: Vec<Key>,
    by: HashMap<(u8, String), Vec<usize>>,
}

struct Key {
    gid: String,
    head: String,
    gname: String,
    first: String,
    core: String,
    words: Vec<String>,
    core_words: Vec<String>,
}

// What the index is looked up by.
const BY_ID: u8 = 0;
const BY_HEAD: u8 = 1;
const BY_NAME: u8 = 2;
const BY_FIRST: u8 = 3;
const BY_PART: u8 = 4;
const BY_CORE: u8 = 5;
const BY_PREFIX: u8 = 6;
const BY_WORD: u8 = 7;

impl<'a> GuideIndex<'a> {
    pub fn new(g: &'a [GuideChan]) -> Self {
        let mut by: HashMap<(u8, String), Vec<usize>> = HashMap::new();
        let mut keys = Vec::with_capacity(g.len());
        for (i, x) in g.iter().enumerate() {
            let words: Vec<String> = words(&x.name).into_iter().chain(words(&x.id)).collect();
            let k = Key {
                gid: norm(&x.id),
                head: norm(x.id.split('.').next().unwrap_or("")),
                gname: norm(&x.name),
                first: crate::lineup::words(&x.name).first().map(|w| norm(w)).unwrap_or_default(),
                core: core_name(&x.name),
                core_words: core_words(&x.name),
                words,
            };
            let mut add = |kind: u8, key: &str| {
                if !key.is_empty() {
                    let v = by.entry((kind, key.to_string())).or_default();
                    if v.last() != Some(&i) {
                        v.push(i);
                    }
                }
            };
            add(BY_ID, &k.gid);
            add(BY_HEAD, &k.head);
            add(BY_NAME, &k.gname);
            add(BY_FIRST, &k.first);
            add(BY_CORE, &k.core);
            add(BY_PART, &x.id);
            for p in x.id.split(['.', ':', '-', '_']) {
                add(BY_PART, p);
            }
            for w in &k.words {
                add(BY_WORD, w);
                for n in 3..=w.len().min(10) {
                    if w.is_char_boundary(n) {
                        add(BY_PREFIX, &w[..n]);
                    }
                }
            }
            keys.push(k);
        }
        GuideIndex { g, keys, by }
    }

    fn get(&self, kind: u8, key: &str) -> &[usize] {
        self.by.get(&(kind, key.to_string())).map_or(&[], Vec::as_slice)
    }

    /// How a lineup channel is found in the guides: by its id, call sign or station id
    /// (found), or by a looser look at the names (fuzzy).
    pub fn find(&self, c: &Chan) -> Option<Match> {
        let tvg = norm(&c.tvg_id);
        let call = norm(&c.callsign);
        let name = norm(&c.name);
        let cname = core_name(&c.name);
        let exact = |k: &Key, g: &GuideChan| -> bool {
            (!tvg.is_empty() && k.gid == tvg)
                || (!call.is_empty() && (k.head == call || k.gname == call || (k.first == call && call.len() >= 4)))
                || (!c.station.is_empty() && (g.id == c.station || g.id.split(['.', ':', '-', '_']).any(|p| p == c.station)))
                || (name.len() >= 3 && k.gname == name)
                || (c.kind != Some(Kind::Ota) && cname.len() >= 3 && k.core == cname)
        };
        let base = c.callsign.split('-').next().unwrap_or("").to_lowercase();
        let cw = core_words(&c.name);
        let fuzzy = |k: &Key| -> bool {
            (base.len() >= 3 && base.starts_with(['w', 'k']) && k.words.iter().any(|w| *w == base || (w.starts_with(&base) && w.len() <= base.len() + 2)))
                || (c.kind != Some(Kind::Ota) && cname.len() >= 4 && !k.core_words.is_empty() && (contains_run(&k.core_words, &cw) || contains_run(&cw, &k.core_words)))
        };
        // The first channel, in the guides' order, that fits.
        let mut cand: Vec<usize> = Vec::new();
        for (kind, key) in [(BY_ID, &tvg), (BY_HEAD, &call), (BY_NAME, &call), (BY_FIRST, &call), (BY_PART, &c.station), (BY_NAME, &name), (BY_CORE, &cname)] {
            cand.extend_from_slice(self.get(kind, key));
        }
        cand.sort_unstable();
        let pick = |i: usize, status| {
            let g = &self.g[i];
            Match { status, guide_id: g.guide_id, guide: g.guide.clone(), pos: g.pos, channel_id: g.id.clone(), channel_name: g.name.clone(), by_you: false }
        };
        if let Some(&i) = cand.iter().find(|&&i| exact(&self.keys[i], &self.g[i])) {
            return Some(pick(i, Status::Found));
        }
        cand.clear();
        if base.len() >= 3 {
            cand.extend_from_slice(self.get(BY_PREFIX, &base));
        }
        for w in &cw {
            cand.extend_from_slice(self.get(BY_WORD, w));
        }
        cand.sort_unstable();
        cand.iter().find(|&&i| fuzzy(&self.keys[i])).map(|&i| pick(i, Status::Fuzzy))
    }
}

/// How a lineup channel is found in the guides (see GuideIndex::find).
#[cfg(test)]
pub fn match_channel(c: &Chan, guides: &[GuideChan]) -> Option<Match> {
    GuideIndex::new(guides).find(c)
}

/// The M3U for a lineup. `url` makes each channel's stream address from the template.
pub fn m3u(chans: &[Chan], template: &str, guide_url: &str) -> String {
    let mut out = if guide_url.is_empty() { "#EXTM3U\n".to_string() } else { format!("#EXTM3U url-tvg=\"{guide_url}\" x-tvg-url=\"{guide_url}\"\n") };
    let q = |s: &str| s.replace('"', "'").replace(['\n', '\r'], " ");
    for c in chans {
        // Without its number, a channel has no address on the tuner.
        if c.url.is_empty() && c.number.is_empty() && template.contains("{number}") {
            continue;
        }
        let url = if !c.url.is_empty() {
            c.url.clone()
        } else {
            template
                .replace("{number}", &c.number)
                .replace("{callsign}", &c.callsign)
                .replace("{id}", &c.tvg_id)
                .replace("{station}", &c.station)
                .replace("{name}", &crate::web::tv::url_encode(&c.name))
        };
        out.push_str(&format!(
            "#EXTINF:-1 tvg-id=\"{}\" tvg-chno=\"{}\" tvg-name=\"{}\"{}{} group-title=\"{}\",{}\n{}\n",
            q(&c.tvg_id),
            q(&c.number),
            q(if c.callsign.is_empty() { &c.name } else { &c.callsign }),
            if c.logo.is_empty() { String::new() } else { format!(" tvg-logo=\"{}\"", q(&c.logo)) },
            if c.station.is_empty() { String::new() } else { format!(" tvc-guide-stationid=\"{}\"", q(&c.station)) },
            c.kind.map_or("Channels", Kind::label),
            q(&c.name),
            url.trim()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn fuzzy_needs_whole_words() {
        let g = |id: &str, name: &str| GuideChan { guide_id: 1, guide: "G".into(), pos: 0, id: id.into(), name: name.into() };
        let kelo = Chan { kind: Some(Kind::Ota), name: "KELO-TV".into(), callsign: "KELO-TV".into(), tvg_id: "KELOTV.us".into(), ..Default::default() };
        assert!(match_channel(&kelo, &[g("Nickelodeon.us", "US - NICKELODEON")]).is_none());
        assert_eq!(match_channel(&kelo, &[g("x", "US - CBS KELO Sioux Falls SD")]).map(|m| m.status), Some(Status::Fuzzy));
        let food = Chan { kind: Some(Kind::National), name: "Food Network".into(), tvg_id: "FoodNetwork.us".into(), ..Default::default() };
        assert!(match_channel(&food, &[g("food.us", "US - Food Network HD")]).is_some());
        assert!(match_channel(&food, &[g("seafood.us", "Seafood TV")]).is_none());
    }

    use super::*;

    #[test]
    fn call_sign_ids() {
        assert_eq!(tvg_id("WGN-TV"), "WGNTV.us");
        assert_eq!(tvg_id("wttw"), "WTTW.us");
        assert_eq!(tvg_id(""), "");
    }

    #[test]
    fn fcc_rows_are_read() {
        let row = |call: &str, svc: &str, status: &str, km: &str, virt: &str| {
            let mut f = vec![""; 42];
            f[1] = call;
            f[3] = svc;
            f[9] = status;
            f[10] = "CHICAGO";
            f[11] = "IL";
            f[18] = "72115";
            f[28] = km;
            f[38] = virt;
            f.join("|")
        };
        let text = [
            row("WGN-TV", "DTV", "LIC", "1.38 km", "9"),
            row("NEW", "LPD", "CP", "3.0 km", "-"),
            row("WXYZ-LD", "LPD", "CP", "3.0 km", "4"),
            row("WTVK", "DTS", "LIC", "9.5 km", "46"),
            row("WTVK", "DTS", "LIC", "3.5 km", "46"),
        ]
        .join("\n");
        let v = parse_tvq(&text);
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].0.as_str(), v[0].2.as_str()), ("WGN-TV", "9"));
        assert_eq!(v[1].6, 3.5, "the nearest transmitter of a station");
    }

    #[test]
    fn gracenote_id_files() {
        let m3u = "#EXTM3U\n#EXTINF:-1 tvg-chno=\"9.1\" tvc-guide-stationid=\"19622\" tvg-logo=\"https://x/l.png\",WGN-TV\nhttp://tuner/v9.1\n#EXTINF:-1 tvg-id=\"10035\" tvg-chno=\"202\",CNN\nhttp://tuner/202\n";
        let v = parse_id_file(m3u);
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].number.as_str(), v[0].station.as_str(), v[0].url.as_str(), v[0].tvg_id.as_str()), ("9.1", "19622", "http://tuner/v9.1", "WGNTV.us"));
        assert_eq!(v[1].station, "10035");
        let csv = "Channel,Name,Call Sign,Station ID\n9.1,WGN,WGN-TV,19622\n\"202\",\"CNN\",CNNHD,58646\n";
        let v = parse_id_file(csv);
        assert_eq!(v.len(), 2);
        assert_eq!((v[1].number.as_str(), v[1].callsign.as_str(), v[1].station.as_str(), v[1].tvg_id.as_str()), ("202", "CNNHD", "58646", "CNNHD.us"));
    }

    #[test]
    fn matching_finds_exact_and_fuzzy() {
        let g = |id: &str, name: &str| GuideChan { guide_id: 1, guide: "Locals".into(), pos: 0, id: id.into(), name: name.into() };
        let guides = vec![g("WGNTV.us", "WGN"), g("I19622.json.schedulesdirect.org", "WTTW"), g("abc7", "WLS Chicago HD"), g("cnn.us", "CNN HD"), g("foodnet", "Food Network East")];
        let ch = |call: &str, kind| Chan { kind: Some(kind), tvg_id: tvg_id(call), callsign: call.into(), name: call.into(), ..Default::default() };
        assert_eq!(match_channel(&ch("WGN-TV", Kind::Ota), &guides).unwrap().status, Status::Found);
        assert_eq!(match_channel(&ch("WLS-TV", Kind::Ota), &guides).unwrap().status, Status::Fuzzy);
        let wttw = Chan { station: "19622".into(), ..ch("WTTW", Kind::Ota) };
        assert_eq!(match_channel(&wttw, &guides).unwrap().channel_id, "I19622.json.schedulesdirect.org");
        let food = Chan { name: "Food Network".into(), ..ch("FOOD", Kind::National) };
        assert_eq!(match_channel(&food, &guides).unwrap().status, Status::Found);
        assert!(match_channel(&ch("WFLD", Kind::Ota), &guides).is_none());
    }

    #[test]
    fn schedules_direct_programmes_become_xmltv() {
        let air = json!({ "programID": "EP012345670089", "airDateTime": "2026-12-09T01:00:00Z", "duration": 1800, "new": true, "videoProperties": ["hdtv"], "audioProperties": ["cc", "stereo"], "ratings": [{ "body": "USA Parental Rating", "code": "TV-PG" }] });
        let prog = json!({ "titles": [{ "title120": "News & Weather" }], "episodeTitle150": "Part 2", "descriptions": { "description1000": [{ "descriptionLanguage": "en", "description": "The day's news." }] }, "genres": ["News"], "metadata": [{ "Gracenote": { "season": 3, "episode": 7 } }], "originalAirDate": "2026-12-08",
            "cast": [{ "billingOrder": "02", "role": "Actor", "name": "B Two", "characterName": "Bee" }, { "billingOrder": "01", "role": "Host", "name": "A One" }, { "billingOrder": "03", "role": "Casting Director", "name": "Skip Me" }],
            "crew": [{ "billingOrder": "01", "role": "Director", "name": "D Rector" }] });
        let x = sd_programme("WGNTV.us", &air, &prog, Some("http://epg/sdart/EP01234567.jpg")).unwrap();
        assert!(x.contains(r#"<credits><director>D Rector</director><actor role="Bee">B Two</actor><presenter>A One</presenter></credits>"#), "{x}");
        assert!(x.contains(r#"<icon src="http://epg/sdart/EP01234567.jpg"/>"#));
        assert!(x.find("xmltv_ns").unwrap() < x.find("dd_progid").unwrap(), "season/episode comes first");
        assert!(x.starts_with(r#"<programme start="20261209010000 +0000" stop="20261209013000 +0000" channel="WGNTV.us"><title lang="en">News &amp; Weather</title>"#), "{x}");
        for part in ["<sub-title lang=\"en\">Part 2</sub-title>", "dd_progid\">EP01234567.0089<", "xmltv_ns\">2.6.<", "<new/>", "<quality>HDTV</quality>", "<subtitles type=\"teletext\"/>", "<value>TV-PG</value>", "<category lang=\"en\">Series</category>"] {
            assert!(x.contains(part), "{part} in {x}");
        }
        assert!(!x.contains("previously-shown"));
        let rerun = json!({ "programID": "EP012345670089", "airDateTime": "2026-12-09T01:00:00Z", "duration": 1800 });
        assert!(sd_programme("X.us", &rerun, &prog, None).unwrap().contains(r#"<previously-shown start="20261208"/>"#));
        // A live, new premiere keeps every tag, all the way to the TV Guide.
        let live = json!({ "programID": "EP012345670090", "airDateTime": "2026-12-09T02:00:00Z", "duration": 3600, "new": true, "premiere": true, "liveTapeDelay": "Live", "videoProperties": ["hdtv"] });
        let lx = sd_programme("WGNTV.us", &live, &prog, None).unwrap();
        let tv = format!("<tv>{lx}</tv>");
        let tags = crate::xmltv::scan(tv.as_bytes()).unwrap().programmes[0].tags;
        assert_eq!(crate::xmltv::tag_list(tags).as_deref(), Some("Live,New,Premiere,HD"), "{lx}");
        let lineup = json!({ "map": [{ "stationID": "19622", "atscMajor": 11, "atscMinor": 1 }, { "stationID": "58646", "channel": "0202" }], "stations": [{ "stationID": "19622", "callsign": "WTTW", "name": "WTTW", "affiliate": "PBS" }, { "stationID": "58646", "callsign": "CNNHD", "name": "CNN HD" }] });
        let v = sd_lineup_channels(&lineup);
        assert_eq!((v[0].number.as_str(), v[0].tvg_id.as_str(), v[0].network.as_str()), ("11.1", "WTTW.us", "PBS"));
        assert_eq!((v[1].number.as_str(), v[1].station.as_str()), ("202", "58646"));
    }

    #[test]
    fn artwork_choice() {
        let a = |uri: &str, w: &str, aspect: &str, cat: &str| json!({ "uri": uri, "width": w, "aspect": aspect, "category": cat });
        let list = vec![a("logo.png", "360", "4x3", "Logo"), a("big.jpg", "1920", "16x9", "Iconic"), a("good.jpg", "360", "4x3", "Iconic"), a("poster.jpg", "240", "2x3", "Poster Art")];
        assert_eq!(pick_artwork(false, &list).as_deref(), Some("good.jpg"));
        assert_eq!(pick_artwork(true, &list).as_deref(), Some("poster.jpg"));
        assert_eq!(art_root("EP012345670089"), Some("EP01234567"));
    }

    #[test]
    fn m3u_export() {
        let c = Chan { kind: Some(Kind::Ota), number: "9.1".into(), name: "WGN-TV".into(), callsign: "WGN-TV".into(), tvg_id: "WGNTV.us".into(), ..Default::default() };
        let m = m3u(&[c], DEFAULT_STREAM, "http://epg/lineup.xml");
        assert!(m.contains(r#"#EXTINF:-1 tvg-id="WGNTV.us" tvg-chno="9.1" tvg-name="WGN-TV" group-title="Local",WGN-TV"#), "{m}");
        assert!(m.contains("\nhttp://hdhomerun.local:5004/auto/v9.1\n"));
    }

    #[test]
    fn zip_files_are_read() {
        // A stored zip with one file, "a.txt" = "hello".
        let mut z = Vec::new();
        let data = b"hello";
        z.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&5u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(b"a.txt");
        z.extend_from_slice(data);
        let cd = z.len() as u32;
        z.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&5u16.to_le_bytes());
        z.extend_from_slice(&[0u8; 12]);
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(b"a.txt");
        let cd_len = z.len() as u32 - cd;
        z.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend_from_slice(&cd_len.to_le_bytes());
        z.extend_from_slice(&cd.to_le_bytes());
        z.extend_from_slice(&[0, 0]);
        assert_eq!(unzip_first(&z).unwrap(), b"hello");
    }
}
