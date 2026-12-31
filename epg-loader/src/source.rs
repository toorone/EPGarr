//! Fetching the XMLTV source and undoing gzip.

use anyhow::{anyhow, bail, Context, Result};
use flate2::bufread::MultiGzDecoder;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A source may be huge, but not endless.
/// The largest source, in GB, by default and at most (the setting max_source_gb). Unpacked, a
/// gzipped source may be twice that.
pub const MAX_SOURCE_GB_DEFAULT: u32 = 4;
pub const MAX_SOURCE_GB_MAX: u32 = 64;

/// Bytes a source may have downloaded and unpacked.
fn limits(max_gb: u32) -> (u64, u64) {
    let gb = u64::from(max_gb.clamp(1, MAX_SOURCE_GB_MAX));
    (gb << 30, (gb * 2) << 30)
}

/// Seconds a download may take: 10 minutes for 4 GB, longer for larger limits.
pub fn download_secs(max_gb: u32) -> u64 {
    600.max(u64::from(max_gb) * 150)
}

/// What a refused private address says.
pub const LAN: &str =
    "That address is on a private network (your LAN or this server). Turn on \"Allow LAN sources\" in Settings › Advanced to use it.";

/// The only folder guide files may be read from.
pub fn files_dir(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("sources")
}

/// May this file be read as a guide source? Only .xml and .gz files in
/// <data dir>/sources. Returns what is wrong.
pub fn check_path(path: &str, data_dir: &Path) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    let dir = format!("{}/", files_dir(data_dir).to_string_lossy().replace('\\', "/"));
    if !path.starts_with(&dir) || path.split('/').any(|p| p == ".." || p == ".") {
        return Some("A file on the server must be in /data/sources.");
    }
    (!(lower.ends_with(".xml") || lower.ends_with(".gz"))).then_some("A file on the server must be an .xml or .gz file.")
}

/// "sd:<lineup id>" (a Schedules Direct lineup) or "gn:<file in /data/sources>" (Gracenote ids).
pub fn is_sd_source(src: &str) -> bool {
    src.starts_with("sd:") || src.starts_with("gn:")
}

/// Not on the internet: this machine, the local network and other special addresses.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || a.is_multicast()
                || a.is_documentation()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xfe) == 18)
                || o[0] >= 240
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            if let Some(v4) = a.to_ipv4_mapped() {
                return is_private(IpAddr::V4(v4));
            }
            // Addresses that carry an IPv4 one inside: 64:ff9b::/96 (NAT64), 2002::/16 (6to4).
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return is_private(IpAddr::V4(std::net::Ipv4Addr::from(((s[6] as u32) << 16) | s[7] as u32)));
            }
            if s[0] == 0x2002 {
                return is_private(IpAddr::V4(std::net::Ipv4Addr::from(((s[1] as u32) << 16) | s[2] as u32)));
            }
            a.is_loopback()
                || a.is_unspecified()
                || a.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xffc0) == 0xfec0
                || s[..6] == [0; 6]
                || (s[0] == 0x2001 && s[1] == 0xdb8)
        }
    }
}

/// Does this address name a private host by itself (an IP address, localhost)?
/// Names are looked up when connecting (PublicOnly).
pub fn names_private(u: &reqwest::Url) -> bool {
    let h = u.host_str().unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
    match h.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
        Ok(ip) => is_private(ip),
        Err(_) => h == "localhost" || h.ends_with(".localhost") || h == "host.docker.internal",
    }
}

/// Looks names up and leaves out private addresses, so the address that was
/// checked is the one connected to.
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            let public: Vec<SocketAddr> = found.into_iter().filter(|a| !is_private(a.ip())).collect();
            if public.is_empty() {
                return Err(LAN.into());
            }
            Ok(Box::new(public.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The client for downloading sources. Unless `allow_lan`, it connects to
/// public addresses only, also after redirects.
pub fn client(allow_lan: bool, connect: Duration, total: Duration) -> Result<reqwest::Client> {
    let b = reqwest::Client::builder()
        .user_agent(concat!("epg-loader/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(connect)
        .timeout(total);
    let b = if allow_lan {
        b
    } else {
        // Through a proxy the proxy would choose the address, so none is used.
        b.no_proxy().dns_resolver(std::sync::Arc::new(PublicOnly)).redirect(reqwest::redirect::Policy::custom(|a| {
            if names_private(a.url()) {
                a.error(LAN)
            } else if a.previous().len() >= 10 {
                a.error("too many redirects")
            } else {
                a.follow()
            }
        }))
    };
    b.build().context("building HTTP client")
}

/// Is every address of this host private? (For saying so when a guide is saved.)
pub async fn resolves_private(src: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(src) else { return false };
    if names_private(&u) {
        return true;
    }
    let host = u.host_str().unwrap_or("").to_string();
    match tokio::time::timeout(Duration::from_secs(4), tokio::net::lookup_host((host, 0))).await {
        Ok(Ok(found)) => {
            let all: Vec<SocketAddr> = found.collect();
            !all.is_empty() && all.iter().all(|a| is_private(a.ip()))
        }
        _ => false,
    }
}

/// What went wrong, without the address (it may hold a password).
fn why(e: reqwest::Error) -> anyhow::Error {
    let mut c: Option<&(dyn std::error::Error + 'static)> = Some(&e);
    while let Some(x) = c {
        if x.to_string().contains(LAN) {
            return anyhow!(LAN);
        }
        c = x.source();
    }
    anyhow!("downloading source_url: {}", e.without_url())
}

/// A logo or poster link from a feed that may be used: http or https, nothing else.
pub fn is_web_link(s: &str) -> bool {
    let s = s.trim();
    let rest = match s.get(..8) {
        Some(p) if p.eq_ignore_ascii_case("https://") => &s[8..],
        _ => match s.get(..7) {
            Some(p) if p.eq_ignore_ascii_case("http://") => &s[7..],
            _ => return false,
        },
    };
    s.len() <= 2048 && !s.chars().any(char::is_control) && rest.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '[')
}

/// True when the bytes start with the gzip magic number.
pub fn is_gzip(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b
}

/// A source, kept in a temporary file (removed when this is dropped) and read as a
/// stream, as often as needed: however large it is, it is never held in memory.
pub struct Feed {
    path: PathBuf,
    pub gzip: bool,
    /// Bytes downloaded.
    pub size: u64,
    /// Bytes read by the last complete reading (after gunzip).
    unpacked: Arc<AtomicU64>,
    /// Reading stops past this many bytes after gunzip.
    max_unpacked: u64,
}

impl Drop for Feed {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Counts what is read and stops at `max` (a small file can unpack to far more).
struct Limited<R> {
    inner: R,
    read: u64,
    max: u64,
    total: Arc<AtomicU64>,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        if self.read > self.max {
            return Err(std::io::Error::other(format!(
                "the source unpacks to more than {} GB (raise \"Largest guide source\" in Settings › Advanced)",
                self.max >> 30
            )));
        }
        if n == 0 {
            self.total.store(self.read, Ordering::Relaxed);
        }
        Ok(n)
    }
}

const READ_BUF: usize = 256 << 10;

impl Feed {
    /// Read it from the start, gunzipped and without a byte order mark.
    pub fn open(&self) -> Result<Box<dyn BufRead + Send>> {
        let f = File::open(&self.path).context("reading the downloaded source")?;
        let f = BufReader::with_capacity(READ_BUF, f);
        let raw: Box<dyn Read + Send> = if self.gzip { Box::new(MultiGzDecoder::new(f)) } else { Box::new(f) };
        let mut r = BufReader::with_capacity(READ_BUF, Limited { inner: raw, read: 0, max: self.max_unpacked, total: self.unpacked.clone() });
        let head = r.fill_buf().context("decompressing gzipped source")?;
        if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
            r.consume(3);
        }
        Ok(Box::new(r))
    }

    /// How large it is after gunzip (known once it was read to the end).
    pub fn unpacked(&self) -> u64 {
        self.unpacked.load(Ordering::Relaxed)
    }

    fn new(path: PathBuf, max_gb: u32) -> Feed {
        Feed { path, gzip: false, size: 0, unpacked: Arc::default(), max_unpacked: limits(max_gb).1 }
    }

    /// The file is complete: look at its first bytes.
    fn ready(mut self) -> Result<Feed> {
        let mut head = [0u8; 2];
        let mut f = File::open(&self.path).context("reading the downloaded source")?;
        self.size = f.metadata()?.len();
        let n = f.read(&mut head)?;
        self.gzip = is_gzip(&head[..n]);
        Ok(self)
    }
}

const TMP_PREFIX: &str = "source-";

/// A new name in the cache folder. Files left behind by a build that was killed go first.
fn tmp_file(data_dir: &Path) -> Result<PathBuf> {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = data_dir.join("cache");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    remove_old_tmp(&dir, Duration::from_secs(86_400));
    Ok(dir.join(format!("{TMP_PREFIX}{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed))))
}

/// Remove temporary files older than `age` from the cache folder.
pub fn remove_old_tmp(dir: &Path, age: Duration) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a >= age);
        if old && name.ends_with(".tmp") && (name.starts_with(TMP_PREFIX) || name.starts_with(crate::db::SPOOL_PREFIX)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// No data for this long (no answer, or the download stops): the provider is not
/// sending the guide, and the build gives up instead of waiting.
pub const STALL_SECS: u64 = 60;
/// How every error starts when a provider's answer is not a guide (shown on its card).
pub const NO_GUIDE: &str = "The provider sent no guide";
/// How much of the start is looked at to tell a guide from an error page.
const HEAD: usize = 64 << 10;

/// What a source that is not XMLTV sent instead, from its first bytes (gunzipped);
/// None when it looks like a guide.
fn not_a_guide(head: &[u8]) -> Option<&'static str> {
    let h = head.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(head);
    let h = &h[h.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(h.len())..];
    if h.is_empty() {
        return Some("the answer was empty");
    }
    let low = String::from_utf8_lossy(&h[..h.len().min(HEAD)]).to_ascii_lowercase();
    let tv = low.match_indices("<tv").any(|(i, _)| low[i + 3..].starts_with(|c: char| c == '>' || c == '/' || c.is_ascii_whitespace()));
    if h[0] == b'<' && tv {
        None
    } else if h[0] == b'<' && (low.contains("<html") || low.contains("<!doctype html")) {
        Some("it sent a web page instead (often a wrong address, user name or password)")
    } else if h[0] == b'{' || h[0] == b'[' {
        Some("it sent JSON instead of XMLTV")
    } else if h[0] == b'<' {
        Some("it sent XML that is not XMLTV")
    } else {
        Some("it sent text that is not XMLTV")
    }
}

impl Feed {
    /// Does it look like XMLTV (plain or gzipped)? `what` starts the error.
    fn check(&self, what: &str) -> Result<()> {
        let f = BufReader::new(File::open(&self.path).context("reading the downloaded source")?);
        let mut r: Box<dyn Read> = if self.gzip { Box::new(MultiGzDecoder::new(f)) } else { Box::new(f) };
        let mut head = vec![0u8; HEAD];
        let mut n = 0;
        while n < HEAD {
            match r.read(&mut head[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(_) if self.gzip => bail!("{what}: it sent a broken gzip file"),
                Err(e) => return Err(e).context("reading the downloaded source"),
            }
        }
        match not_a_guide(&head[..n]) {
            None => Ok(()),
            Some(why) => bail!("{what}: {why}"),
        }
    }
}

/// Download an http(s) URL or copy a local file. Error messages never include
/// the URL, because IPTV source URLs often carry a username and password.
pub async fn fetch(client: &reqwest::Client, src: &str, data_dir: &Path, allow_lan: bool, max_gb: u32) -> Result<Feed> {
    fetch_with(client, src, data_dir, allow_lan, max_gb, Duration::from_secs(STALL_SECS)).await
}

async fn fetch_with(client: &reqwest::Client, src: &str, data_dir: &Path, allow_lan: bool, max_gb: u32, stall: Duration) -> Result<Feed> {
    let (max_download, _) = limits(max_gb);
    let too_large = || anyhow!("the source is larger than {} GB (raise \"Largest guide source\" in Settings › Advanced)", max_download >> 30);
    let lower = src.to_ascii_lowercase();
    // Schedules Direct lineups and Gracenote-ID files: written as XMLTV now, kept only for this build.
    if is_sd_source(src) {
        let feed = Feed::new(tmp_file(data_dir)?, max_gb);
        crate::lineup::build_sd_guide(src, data_dir, &feed.path).await?;
        return feed.ready();
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        if !allow_lan && reqwest::Url::parse(src).is_ok_and(|u| names_private(&u)) {
            bail!(LAN);
        }
        let stalled = || anyhow!("{NO_GUIDE}: nothing arrived for {} seconds", stall.as_secs());
        let mut resp = tokio::time::timeout(stall, client.get(src).send()).await.map_err(|_| stalled())?.map_err(why)?;
        let status = resp.status();
        if !status.is_success() {
            bail!("{NO_GUIDE} (HTTP {status})");
        }
        let feed = Feed::new(tmp_file(data_dir)?, max_gb);
        let mut out = std::io::BufWriter::with_capacity(READ_BUF, File::create(&feed.path).context("saving the source in the data folder")?);
        let mut size = 0u64;
        while let Some(chunk) = tokio::time::timeout(stall, resp.chunk()).await.map_err(|_| stalled())?.map_err(why)? {
            size += chunk.len() as u64;
            if size > max_download {
                return Err(too_large());
            }
            out.write_all(&chunk).context("saving the source in the data folder")?;
        }
        out.into_inner().map_err(|e| anyhow!("saving the source in the data folder: {}", e.error()))?;
        let feed = feed.ready()?;
        feed.check(NO_GUIDE)?;
        Ok(feed)
    } else {
        if let Some(e) = check_path(src, data_dir) {
            bail!("{e}");
        }
        // Where a link really leads counts.
        let real = tokio::fs::canonicalize(src).await.with_context(|| format!("reading source file {src}"))?;
        let dir = tokio::fs::canonicalize(files_dir(data_dir)).await.context("reading the sources folder")?;
        if !real.starts_with(&dir) || !real.is_file() {
            bail!("A file on the server must be in /data/sources.");
        }
        if real.metadata().map(|m| m.len()).unwrap_or(0) > max_download {
            return Err(too_large());
        }
        // A copy, so that it cannot change while it is read several times.
        let feed = Feed::new(tmp_file(data_dir)?, max_gb);
        tokio::fs::copy(&real, &feed.path).await.with_context(|| format!("reading source file {}", real.display()))?;
        let feed = feed.ready()?;
        feed.check("The file is not a guide")?;
        Ok(feed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    const SAMPLE: &[u8] = include_bytes!("../tests/sample.xml");

    #[cfg(unix)]
    #[tokio::test]
    async fn files_only_from_the_sources_folder() {
        let dir = std::env::temp_dir().join(format!("epgarr-src-{}", std::process::id()));
        let sources = files_dir(&dir);
        std::fs::create_dir_all(&sources).unwrap();
        std::fs::write(sources.join("ok.xml"), SAMPLE).unwrap();
        std::fs::write(dir.join("users.xml"), SAMPLE).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", sources.join("link.xml")).unwrap();
        let c = client(false, Duration::from_secs(2), Duration::from_secs(5)).unwrap();
        for (p, ok) in [
            (sources.join("ok.xml").display().to_string(), true),
            (dir.join("users.xml").display().to_string(), false),
            (sources.join("link.xml").display().to_string(), false),
            (format!("{}/../users.xml", sources.display()), false),
            ("/etc/passwd".into(), false),
        ] {
            assert_eq!(fetch(&c, &p, &dir, true, 4).await.is_ok(), ok, "{p}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn private_addresses() {
        for ip in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "198.18.0.1", "255.255.255.255",
                   "224.0.0.1", "::1", "::", "fe80::1", "fd00::1", "::ffff:192.168.1.1", "64:ff9b::a00:1", "2002:c0a8:101::1", "ff02::1", "::7f00:1"] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "93.184.216.34", "172.32.0.1", "100.128.0.1", "2606:4700::1111", "64:ff9b::101:101"] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
        // Other ways to write the same addresses.
        for u in ["http://127.1/", "http://2130706433/", "http://0x7f.0.0.1/", "http://[::1]:8080/", "http://LOCALHOST./", "http://a.localhost/", "http://0300.0250.1.1/"] {
            assert!(names_private(&reqwest::Url::parse(u).unwrap()), "{u}");
        }
        assert!(!names_private(&reqwest::Url::parse("https://example.com/x").unwrap()));
    }

    /// A tiny web server: answers the first request with `reply`.
    async fn serve(reply: String) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut b = [0; 2048];
                let _ = s.read(&mut b).await;
                let _ = s.write_all(reply.as_bytes()).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn lan_sources_need_the_setting_also_after_a_redirect() {
        let t = Duration::from_secs(5);
        let end = serve("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n<tv/>".into()).await;
        let url = format!("http://127.0.0.1:{end}/g.xml");
        let d = std::env::temp_dir();
        let (open, shut) = (client(true, t, t).unwrap(), client(false, t, t).unwrap());
        let d = d.join(format!("epgarr-lan-{}", std::process::id()));
        let feed = fetch(&open, &url, &d, true, 4).await.unwrap();
        assert_eq!((text(&feed), feed.size, feed.unpacked()), ("<tv/>".to_string(), 5, 5));
        let path = feed.path.clone();
        assert!(path.exists());
        drop(feed);
        assert!(!path.exists(), "the temporary file is removed");
        assert_eq!(fetch(&shut, &url, &d, false, 4).await.err().unwrap().to_string(), LAN);
        // A name that leads to this machine.
        let err = shut.get(format!("http://localhost:{end}/")).send().await.unwrap_err();
        assert_eq!(why(err).to_string(), LAN);
        // A public-looking host (pinned to this machine for the test) that redirects to a private one.
        let hop = serve(format!("HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")).await;
        let via = reqwest::Client::builder()
            .no_proxy()
            .resolve("public.example", SocketAddr::from(([127, 0, 0, 1], hop)))
            .redirect(reqwest::redirect::Policy::custom(|a| if names_private(a.url()) { a.error(LAN) } else { a.follow() }))
            .build()
            .unwrap();
        let err = via.get(format!("http://public.example:{hop}/")).send().await.unwrap_err();
        assert_eq!(why(err).to_string(), LAN);
        assert!(resolves_private("http://localhost/x").await && resolves_private("http://192.168.1.9/x").await);
    }

    /// A web server that answers with `reply` and then keeps the connection open, sending nothing more.
    async fn serve_and_hang(reply: &'static [u8]) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                tokio::spawn(async move {
                    let mut b = [0; 2048];
                    let _ = s.read(&mut b).await;
                    let _ = s.write_all(reply).await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn a_provider_that_sends_no_guide_fails_fast() {
        let t = Duration::from_secs(20);
        let c = client(true, t, t).unwrap();
        let d = std::env::temp_dir().join(format!("epgarr-noguide-{}", std::process::id()));
        let stall = Duration::from_secs(1);
        let get = |port: u16| {
            let (c, d) = (c.clone(), d.clone());
            async move { fetch_with(&c, &format!("http://127.0.0.1:{port}/g.xml"), &d, true, 4, stall).await.map(|_| ()).unwrap_err().to_string() }
        };
        // No answer at all, and an answer that stops half-way: given up after the stall time, not the 20 s limit.
        let begun = std::time::Instant::now();
        assert_eq!(get(serve_and_hang(b"").await).await, "The provider sent no guide: nothing arrived for 1 seconds");
        let half = serve_and_hang(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n<tv>").await;
        assert_eq!(get(half).await, "The provider sent no guide: nothing arrived for 1 seconds");
        assert!(begun.elapsed() < Duration::from_secs(10));
        // Not found, an error page, an empty answer.
        let nf = serve("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()).await;
        assert_eq!(get(nf).await, "The provider sent no guide (HTTP 404 Not Found)");
        let page = serve("HTTP/1.1 200 OK\r\nContent-Length: 27\r\nConnection: close\r\n\r\n<html><b>Login</b></html>\r\n".into()).await;
        assert!(get(page).await.starts_with("The provider sent no guide: it sent a web page instead"));
        let empty = serve("HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()).await;
        assert_eq!(get(empty).await, "The provider sent no guide: the answer was empty");
        let json = serve("HTTP/1.1 200 OK\r\nContent-Length: 17\r\nConnection: close\r\n\r\n{\"user_info\":{}}\n".into()).await;
        assert_eq!(get(json).await, "The provider sent no guide: it sent JSON instead of XMLTV");
    }

    #[test]
    fn tells_a_guide_from_what_else_is_sent() {
        assert_eq!(not_a_guide(SAMPLE), None);
        for ok in [&b"<tv/>"[..], b"\xEF\xBB\xBF\n <?xml version=\"1.0\"?>\n<!DOCTYPE tv SYSTEM \"xmltv.dtd\">\n<tv generator-info-name=\"x\">", b"<!-- made by x -->\r\n<tv>"] {
            assert_eq!(not_a_guide(ok), None, "{}", String::from_utf8_lossy(ok));
        }
        assert_eq!(not_a_guide(b"  \n"), Some("the answer was empty"));
        assert_eq!(not_a_guide(b"<tvshow>x</tvshow>"), Some("it sent XML that is not XMLTV"));
        assert_eq!(not_a_guide(b"<?xml version=\"1.0\"?><error>bad login</error>"), Some("it sent XML that is not XMLTV"));
        assert!(not_a_guide(b"<!DOCTYPE html><html>").unwrap().contains("web page"));
        assert_eq!(not_a_guide(b"Access denied"), Some("it sent text that is not XMLTV"));
        // Gzipped: the unpacked start counts.
        let gz = |b: &[u8]| {
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(b).unwrap();
            enc.finish().unwrap()
        };
        assert!(feed("gzok", &gz(SAMPLE)).check(NO_GUIDE).is_ok());
        assert_eq!(feed("gzhtml", &gz(b"<html></html>")).check(NO_GUIDE).unwrap_err().to_string(), format!("{NO_GUIDE}: it sent a web page instead (often a wrong address, user name or password)"));
        let mut broken = gz(SAMPLE);
        broken.truncate(12);
        broken.extend_from_slice(b"\xff\xff\xff\xff\xff\xff\xff\xff");
        assert_eq!(feed("gzbad", &broken).check(NO_GUIDE).unwrap_err().to_string(), format!("{NO_GUIDE}: it sent a broken gzip file"));
    }

    #[test]
    fn only_web_links() {
        for ok in ["http://x/a.png", "HTTPS://x.com/a b.png?q=1", "https://[2001:db8::1]/a"] {
            assert!(is_web_link(ok), "{ok}");
        }
        for bad in ["", "javascript:alert(1)", "data:image/png;base64,AA", "//x/a.png", "file:///etc/passwd", "ftp://x/a", "http://", "http:///a", "logo.png", "http://x/\na", "vbscript:x"] {
            assert!(!is_web_link(bad), "{bad}");
        }
    }

    fn text(f: &Feed) -> String {
        let mut t = String::new();
        f.open().unwrap().read_to_string(&mut t).unwrap();
        t
    }

    fn feed(name: &str, bytes: &[u8]) -> Feed {
        let p = std::env::temp_dir().join(format!("epgarr-feed-{name}-{}", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        Feed::new(p, 4).ready().unwrap()
    }

    #[test]
    fn reads_plain_gzipped_and_bom_feeds_again_and_again() {
        let sample = std::str::from_utf8(SAMPLE).unwrap();
        let plain = feed("plain", SAMPLE);
        assert!(!plain.gzip && !is_gzip(b"") && !is_gzip(&[0x1f]));
        assert_eq!(text(&plain), sample);
        let mut gz = Vec::new();
        // Two gzip members, one after the other.
        for part in [&SAMPLE[..40], &SAMPLE[40..]] {
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(part).unwrap();
            gz.extend(enc.finish().unwrap());
        }
        let g = feed("gz", &gz);
        assert!(g.gzip);
        assert_eq!(text(&g), sample);
        assert_eq!(text(&g), sample);
        assert_eq!(g.unpacked(), SAMPLE.len() as u64);
        assert_eq!(text(&feed("bom", b"\xEF\xBB\xBF<tv/>")), "<tv/>");
        assert_eq!(text(&feed("empty", b"")), "");
        // Cut off in the middle.
        let cut = feed("cut", &gz[..gz.len() / 3]);
        let mut t = Vec::new();
        assert!(cut.open().and_then(|mut r| Ok(r.read_to_end(&mut t)?)).is_err());
    }

    #[test]
    fn the_size_limit_follows_the_setting() {
        assert_eq!(limits(4), (4 << 30, 8 << 30), "the default: 4 GB, 8 unpacked");
        assert_eq!(limits(10), (10 << 30, 20 << 30));
        assert_eq!(limits(0), (1 << 30, 2 << 30), "at least 1");
        assert_eq!(limits(1000).0, 64 << 30, "at most 64");
        assert_eq!((download_secs(4), download_secs(16)), (600, 2400));
        // Reading stops past the unpacked limit, with a hint where to change it.
        let mut r = Limited { inner: &[0u8; 100][..], read: 0, max: 50, total: Arc::default() };
        let mut buf = Vec::new();
        let e = r.read_to_end(&mut buf).unwrap_err().to_string();
        assert!(e.contains("Largest guide source"), "{e}");
    }
}
