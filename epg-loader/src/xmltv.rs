//! Streaming XMLTV handling with quick-xml.
//!
//! Two passes over the same bytes:
//!  * `scan` collects what each channel and programme already has;
//!  * `rewrite` copies every event through unchanged and appends the planned
//!    additions just before each </channel> / </programme>.
//!
//! Programmes are matched between the passes by their position, so both
//! passes must count top-level <programme> elements the same way.

use crate::source::is_web_link;
use anyhow::{anyhow, Result};
use quick_xml::events::{BytesCData, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::{Reader, Writer};
use std::collections::HashMap;
use std::io::{BufRead, Write};

#[derive(Debug, Default, Clone)]
pub struct ChannelInfo {
    pub id: String,
    pub names: Vec<String>,
    /// An <icon> with a non-empty src is present.
    pub has_icon: bool,
    /// The first such icon (for the guide page).
    pub icon: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ProgInfo {
    pub channel: String,
    pub start: String,
    pub stop: String,
    pub title: Option<String>,
    pub sub_title: Option<String>,
    /// First <episode-num>, shown as S01E05 when it is in xmltv_ns form.
    pub episode: Option<String>,
    pub desc: Option<String>,
    pub icon: Option<String>,
    /// First <rating><value>.
    pub rating: Option<String>,
    pub date: Option<String>,
    /// Has an <episode-num>, so it is treated as TV.
    pub is_tv: bool,
    pub categories: Vec<String>,
    pub has_desc: bool,
    pub has_icon: bool,
    pub has_rating: bool,
    /// Has a <star-rating> already (an IMDb one is then not added).
    pub has_star: bool,
    /// Live, New, Repeat and the like, from the source's own elements (`TAG_*` bits).
    pub tags: u8,
    /// <previously-shown start="…">: when it was first shown.
    pub aired: Option<String>,
    /// <credits>: (kind, name, role), e.g. ("actor", "Tom Selleck", "Frank Reagan").
    pub credits: Vec<(String, String, String)>,
    /// Has a <length>, <country>, <language> already.
    pub has_length: bool,
    pub has_country: bool,
    pub has_language: bool,
}

/// The most people kept from a programme's <credits> for the TV Guide.
const MAX_CREDITS: usize = 25;

pub const TAG_LIVE: u8 = 1;
pub const TAG_NEW: u8 = 2;
pub const TAG_PREMIERE: u8 = 4;
pub const TAG_REPEAT: u8 = 8;
pub const TAG_LAST: u8 = 16;
pub const TAG_HD: u8 = 32;
pub const TAG_UHD: u8 = 64;
pub const TAG_CC: u8 = 128;

/// HD or 4K from a channel's name: "BBC One HD", "Sky NewsHD", "Sports 4K", "UHD 1".
pub fn quality_of_name(name: &str) -> Option<u8> {
    let words: Vec<&str> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if words.iter().any(|w| matches!(*w, "4K" | "UHD" | "4k")) || words.last().is_some_and(|w| w.ends_with("UHD")) {
        return Some(TAG_UHD);
    }
    // "HD" as a word, or stuck to the end of the last one ("NewsHD"); not "HDNet" or "HDL".
    let hd = |w: &str| w == "HD" || w == "FHD" || (w.len() > 2 && w.ends_with("HD") && w[..w.len() - 2].chars().last().is_some_and(|c| c.is_ascii_lowercase()));
    (words.contains(&"HD") || words.last().is_some_and(|w| hd(w))).then_some(TAG_HD)
}

/// A title that says it is on live: "Live: College Basketball", "LIVE - Darts", "Darts (Live)",
/// "Golf [LIVE]". Not a show called so ("Saturday Night Live", "Live with Kelly and Mark").
pub fn live_in_title(title: &str) -> bool {
    let t = title.trim().to_ascii_lowercase();
    let after = |p: &str| t.strip_prefix(p).is_some_and(|r| r.trim_start().starts_with([':', '-', '|', '\u{2013}']));
    after("live") || t.ends_with("(live)") || t.ends_with("[live]") || t.starts_with("(live)") || t.starts_with("[live]")
}

/// The tags shown in the TV Guide, e.g. "Live,New", or None.
pub fn tag_list(tags: u8) -> Option<String> {
    const NAMES: [(u8, &str); 8] = [
        (TAG_LIVE, "Live"),
        (TAG_NEW, "New"),
        (TAG_PREMIERE, "Premiere"),
        (TAG_REPEAT, "Repeat"),
        (TAG_LAST, "Last chance"),
        (TAG_UHD, "4K"),
        (TAG_HD, "HD"),
        (TAG_CC, "CC"),
    ];
    // New and Repeat do not go together: a source that says both means a new episode.
    let tags = if tags & TAG_NEW != 0 { tags & !TAG_REPEAT } else { tags };
    let tags = if tags & TAG_UHD != 0 { tags & !TAG_HD } else { tags };
    let v: Vec<&str> = NAMES.iter().filter(|(b, _)| tags & b != 0).map(|(_, n)| *n).collect();
    (!v.is_empty()).then(|| v.join(","))
}

#[cfg(test)]
#[derive(Debug, Default)]
pub struct Scan {
    pub channels: Vec<ChannelInfo>,
    pub programmes: Vec<ProgInfo>,
}

/// What to add to one programme. Only filled for things that are missing, except a poster you picked.
#[derive(Debug, Default, Clone)]
pub struct ProgPlan {
    pub drop: bool,
    pub desc: Option<String>,
    pub category: Option<String>,
    pub icon: Option<String>,
    /// `icon` takes the place of the source's own pictures (picked by hand, or the services win).
    pub replace_icon: bool,
    /// `rating`, `desc` and `star` take the place of the source's own.
    pub replace_rating: bool,
    pub replace_desc: bool,
    pub replace_star: bool,
    /// (system, value)
    pub rating: Option<(String, String)>,
    /// (system, value) for a <star-rating>, e.g. ("IMDb", "7.8/10").
    pub star: Option<(String, String)>,
    /// Tags from the lookups (`TAG_LIVE`, `TAG_NEW`, `TAG_REPEAT`, `TAG_PREMIERE`), added as
    /// <live/>, <new/>, <previously-shown/> and <premiere/>.
    pub tags: u8,
    /// Genres from the lookups, added as more <category> elements after `category`.
    pub genres: Vec<String>,
    /// <sub-title>: the episode's title.
    pub sub_title: Option<String>,
    /// The episode: (season, episode), both from 1. Written as xmltv_ns and onscreen <episode-num>.
    pub episode: Option<(u32, u32)>,
    /// <credits>
    pub credits: Option<Credits>,
    /// <date>: the year.
    pub year: Option<i32>,
    /// <length units="minutes">
    pub length: Option<u32>,
    /// <country> and <language>
    pub country: Option<String>,
    pub language: Option<String>,
    /// The wide picture, as an <icon> after the poster.
    pub backdrop: Option<String>,
    /// With TAG_REPEAT: <previously-shown start="YYYYMMDD">.
    pub aired: Option<String>,
}

/// Cast and crew to add.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Credits {
    pub directors: Vec<String>,
    pub actors: Vec<String>,
    /// Who created the series: written as <writer>, XMLTV has no creator.
    pub writers: Vec<String>,
}

impl Credits {
    /// As the TV Guide keeps them: [kind, name, role].
    pub fn list(&self) -> Vec<(String, String, String)> {
        let each = |kind: &str, v: &[String]| v.iter().map(|n| (kind.to_string(), n.clone(), String::new())).collect::<Vec<_>>();
        [each("director", &self.directors), each("actor", &self.actors), each("writer", &self.writers)].concat()
    }
}

/// "S01E05", as the TV Guide shows it.
pub fn onscreen(season: u32, episode: u32) -> String {
    format!("S{season:02}E{episode:02}")
}

impl ProgPlan {
    fn has_additions(&self) -> bool {
        self.desc.is_some()
            || self.category.is_some()
            || !self.genres.is_empty()
            || self.icon.is_some()
            || self.rating.is_some()
            || self.star.is_some()
            || self.tags != 0
            || self.sub_title.is_some()
            || self.episode.is_some()
            || self.credits.is_some()
            || self.year.is_some()
            || self.length.is_some()
            || self.country.is_some()
            || self.language.is_some()
            || self.backdrop.is_some()
    }
}

enum Top {
    Other,
    Channel(ChannelInfo),
    Programme(ProgInfo),
}

fn xml_err(e: quick_xml::Error, pos: u64) -> anyhow::Error {
    anyhow!("XML error near byte {pos}: {e}")
}

pub fn attr(e: &BytesStart, key: &[u8]) -> Option<String> {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == key {
            return Some(match a.unescape_value() {
                Ok(v) => v.into_owned(),
                Err(_) => String::from_utf8_lossy(&a.value).into_owned(),
            });
        }
    }
    None
}

fn text_of(t: &BytesText) -> String {
    match t.unescape() {
        Ok(s) => s.into_owned(),
        Err(_) => String::from_utf8_lossy(t).into_owned(),
    }
}

fn cdata_of(c: &BytesCData) -> String {
    String::from_utf8_lossy(c).into_owned()
}

fn is_blank_icon(e: &BytesStart) -> bool {
    e.name().as_ref() == b"icon" && attr(e, b"src").map_or(true, |s| s.trim().is_empty())
}

/// Inside a <channel> we add a logo to, any existing <icon> goes (the logo we add
/// is a custom one that replaces it, or the channel had only blank ones).
/// Elsewhere only blank icons are replaced.
fn drops_icon(e: &BytesStart, channel_gets_logo: bool, replacing_icon: bool) -> bool {
    (channel_gets_logo && e.name().as_ref() == b"icon") || (replacing_icon && is_blank_icon(e))
}

/// An <icon> whose link is something else than http(s): never passed on.
fn is_bad_icon(e: &BytesStart) -> bool {
    e.name().as_ref() == b"icon" && attr(e, b"src").is_some_and(|s| !s.trim().is_empty() && !is_web_link(&s))
}

fn has_src(e: &BytesStart) -> bool {
    attr(e, b"src").is_some_and(|s| is_web_link(&s))
}

fn open_top(e: &BytesStart) -> Top {
    match e.name().as_ref() {
        b"channel" => Top::Channel(ChannelInfo {
            id: attr(e, b"id").unwrap_or_default(),
            ..Default::default()
        }),
        b"programme" => Top::Programme(ProgInfo {
            channel: attr(e, b"channel").unwrap_or_default(),
            start: attr(e, b"start").unwrap_or_default(),
            stop: attr(e, b"stop").unwrap_or_default(),
            ..Default::default()
        }),
        _ => Top::Other,
    }
}

fn note_child(top: &mut Top, e: &BytesStart) {
    let name = e.name();
    match top {
        Top::Channel(c) => {
            if name.as_ref() == b"icon" && has_src(e) {
                c.has_icon = true;
                if c.icon.is_none() {
                    c.icon = attr(e, b"src").map(|s| s.trim().to_string());
                }
            }
        }
        Top::Programme(p) => match name.as_ref() {
            b"icon" => {
                if has_src(e) {
                    p.has_icon = true;
                    if p.icon.is_none() {
                        p.icon = attr(e, b"src").map(|s| s.trim().to_string());
                    }
                }
            }
            b"rating" => p.has_rating = true,
            b"star-rating" => p.has_star = true,
            b"live" => p.tags |= TAG_LIVE,
            b"new" => p.tags |= TAG_NEW,
            b"premiere" => p.tags |= TAG_PREMIERE,
            b"previously-shown" => {
                p.tags |= TAG_REPEAT;
                if let Some(s) = attr(e, b"start").filter(|s| !s.trim().is_empty()) {
                    p.aired = Some(s.trim().to_string());
                }
            }
            b"last-chance" => p.tags |= TAG_LAST,
            b"subtitles" => {
                if attr(e, b"type").is_none_or(|t| t != "deaf-signed") {
                    p.tags |= TAG_CC;
                }
            }
            b"episode-num" => p.is_tv = true,
            b"length" => p.has_length = true,
            b"country" => p.has_country = true,
            b"language" => p.has_language = true,
            _ => {}
        },
        Top::Other => {}
    }
}

fn finish_child(top: &mut Top, name: &[u8], text: &str) {
    let t = text.trim();
    if t.is_empty() {
        return;
    }
    match top {
        Top::Channel(c) => {
            if name == b"display-name" {
                c.names.push(t.to_string());
            }
        }
        Top::Programme(p) => match name {
            b"title" => {
                if p.title.is_none() {
                    p.title = Some(t.to_string());
                }
            }
            b"date" => p.date = Some(t.to_string()),
            b"category" => p.categories.push(t.to_string()),
            b"desc" => {
                p.has_desc = true;
                if p.desc.is_none() {
                    p.desc = Some(t.to_string());
                }
            }
            b"sub-title" => {
                if p.sub_title.is_none() {
                    p.sub_title = Some(t.to_string());
                }
            }
            b"episode-num" => {
                // Season and episode (S01E05) win over other numbering, whichever comes first.
                let label = episode_label(t);
                if p.episode.is_none() || (is_season_episode(&label) && !p.episode.as_deref().is_some_and(is_season_episode)) {
                    p.episode = Some(label);
                }
            }
            b"rating" => {
                if p.rating.is_none() {
                    p.rating = Some(t.to_string());
                }
            }
            // <video><quality>HDTV</quality></video> (its other parts are in the text too).
            b"video" => {
                let q = t.to_ascii_uppercase();
                if q.contains("UHD") || q.contains("4K") || q.contains("2160") {
                    p.tags |= TAG_UHD;
                } else if q.contains("HD") || q.contains("1080") || q.contains("720") {
                    p.tags |= TAG_HD;
                }
            }
            _ => {}
        },
        Top::Other => {}
    }
}

/// "S01E05" or "E05", as `episode_label` makes them.
pub fn is_season_episode(s: &str) -> bool {
    let b = s.as_bytes();
    (b.first() == Some(&b'S') || b.first() == Some(&b'E')) && b.len() >= 3 && b[1].is_ascii_digit() && s.contains('E')
}

/// "0.4.0/1" (xmltv_ns, zero-based) becomes "S01E05"; anything else is kept as is.
pub fn episode_label(s: &str) -> String {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() == 3 {
        let num = |p: &str| p.split('/').next().unwrap_or("").trim().parse::<u32>().ok();
        match (num(parts[0]), num(parts[1])) {
            (Some(se), Some(ep)) => return format!("S{:02}E{:02}", se + 1, ep + 1),
            (None, Some(ep)) => return format!("E{:02}", ep + 1),
            _ => {}
        }
    }
    s.to_string()
}

/// Reads a guide one channel or programme at a time.
pub struct Scanner<R: BufRead> {
    reader: Reader<R>,
    buf: Vec<u8>,
    // depth = number of open elements; <tv> is depth 1 once open.
    depth: usize,
    top: Top,
    child: Option<Vec<u8>>,
    text: String,
    /// A person inside <credits>: (kind, role attribute) and the name so far.
    credit: Option<(String, String)>,
    credit_text: String,
}

pub enum Item {
    Channel(ChannelInfo),
    Programme(ProgInfo),
}

impl<R: BufRead> Scanner<R> {
    pub fn new(input: R) -> Self {
        Scanner { reader: Reader::from_reader(input), buf: Vec::new(), depth: 0, top: Top::Other, child: None, text: String::new(), credit: None, credit_text: String::new() }
    }

    /// The next channel or programme, in the order of the file.
    pub fn next(&mut self) -> Result<Option<Item>> {
        loop {
            self.buf.clear();
            let event = match self.reader.read_event_into(&mut self.buf) {
                Ok(ev) => ev,
                Err(e) => return Err(xml_err(e, self.reader.buffer_position())),
            };
            let mut done = Top::Other;
            match event {
                Event::Start(e) => {
                    if self.depth == 1 {
                        self.top = open_top(&e);
                    } else if self.depth == 2 {
                        note_child(&mut self.top, &e);
                        self.child = Some(e.name().as_ref().to_vec());
                        self.text.clear();
                    } else if self.depth == 3 && self.child.as_deref() == Some(b"credits") && matches!(self.top, Top::Programme(_)) {
                        let kind = String::from_utf8_lossy(e.name().as_ref()).to_string();
                        self.credit = Some((kind, attr(&e, b"role").unwrap_or_default()));
                        self.credit_text.clear();
                    }
                    self.depth += 1;
                }
                Event::Empty(e) => {
                    if self.depth == 1 {
                        done = open_top(&e);
                    } else if self.depth == 2 {
                        note_child(&mut self.top, &e);
                    }
                }
                Event::End(_) => {
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth == 3 {
                        if let (Some((kind, role)), Top::Programme(p)) = (self.credit.take(), &mut self.top) {
                            let name = self.credit_text.trim();
                            if !name.is_empty() && p.credits.len() < MAX_CREDITS {
                                p.credits.push((kind, name.to_string(), role.trim().to_string()));
                            }
                        }
                    } else if self.depth == 2 {
                        if let Some(name) = self.child.take() {
                            finish_child(&mut self.top, &name, &self.text);
                        }
                    } else if self.depth == 1 {
                        done = std::mem::replace(&mut self.top, Top::Other);
                    }
                }
                Event::Text(t) => {
                    if self.credit.is_some() && self.depth == 4 {
                        self.credit_text.push_str(&text_of(&t));
                    }
                    // <rating><value>PG</value></rating>: the value is one level deeper.
                    if self.child.is_some() && (self.depth == 3 || (self.depth == 4 && matches!(self.child.as_deref(), Some(b"rating" | b"video")))) {
                        self.text.push_str(&text_of(&t));
                    }
                }
                Event::CData(c) => {
                    if self.depth == 3 && self.child.is_some() {
                        self.text.push_str(&cdata_of(&c));
                    }
                }
                Event::Eof => return Ok(None),
                _ => {}
            }
            match done {
                Top::Channel(c) => return Ok(Some(Item::Channel(c))),
                Top::Programme(p) => return Ok(Some(Item::Programme(p))),
                Top::Other => {}
            }
        }
    }
}

#[cfg(test)]
pub fn scan(xml: &[u8]) -> Result<Scan> {
    let mut out = Scan::default();
    let mut s = Scanner::new(xml);
    while let Some(i) = s.next()? {
        match i {
            Item::Channel(c) => out.channels.push(c),
            Item::Programme(p) => out.programmes.push(p),
        }
    }
    Ok(out)
}

fn write_icon<T: Write>(w: &mut Writer<T>, src: &str) -> Result<()> {
    let mut el = BytesStart::new("icon");
    el.push_attribute(("src", src));
    w.write_event(Event::Empty(el))?;
    Ok(())
}

fn write_text_el<T: Write>(w: &mut Writer<T>, name: &str, text: &str) -> Result<()> {
    w.write_event(Event::Start(BytesStart::new(name)))?;
    w.write_event(Event::Text(BytesText::new(text)))?;
    w.write_event(Event::End(BytesEnd::new(name)))?;
    Ok(())
}

fn write_prog_additions<T: Write>(w: &mut Writer<T>, p: &ProgPlan) -> Result<()> {
    if let Some(s) = &p.sub_title {
        write_text_el(w, "sub-title", s)?;
    }
    if let Some(d) = &p.desc {
        write_text_el(w, "desc", d)?;
    }
    if let Some(c) = &p.credits {
        w.write_event(Event::Start(BytesStart::new("credits")))?;
        for (kind, list) in [("director", &c.directors), ("actor", &c.actors), ("writer", &c.writers)] {
            for n in list {
                write_text_el(w, kind, n)?;
            }
        }
        w.write_event(Event::End(BytesEnd::new("credits")))?;
    }
    if let Some(y) = p.year {
        write_text_el(w, "date", &y.to_string())?;
    }
    if let Some(c) = &p.category {
        write_text_el(w, "category", c)?;
    }
    for g in &p.genres {
        write_text_el(w, "category", g)?;
    }
    if let Some(l) = &p.language {
        write_text_el(w, "language", l)?;
    }
    if let Some(m) = p.length {
        let mut el = BytesStart::new("length");
        el.push_attribute(("units", "minutes"));
        w.write_event(Event::Start(el))?;
        w.write_event(Event::Text(BytesText::new(&m.to_string())))?;
        w.write_event(Event::End(BytesEnd::new("length")))?;
    }
    if let Some(i) = &p.icon {
        write_icon(w, i)?;
    }
    if let Some(b) = &p.backdrop {
        write_icon(w, b)?;
    }
    if let Some(c) = &p.country {
        write_text_el(w, "country", c)?;
    }
    if let Some((s, e)) = p.episode {
        for (system, value) in [("xmltv_ns", format!("{}.{}.", s.saturating_sub(1), e.saturating_sub(1))), ("onscreen", onscreen(s, e))] {
            let mut el = BytesStart::new("episode-num");
            el.push_attribute(("system", system));
            w.write_event(Event::Start(el))?;
            w.write_event(Event::Text(BytesText::new(&value)))?;
            w.write_event(Event::End(BytesEnd::new("episode-num")))?;
        }
    }
    if let Some((system, value)) = &p.rating {
        let mut el = BytesStart::new("rating");
        el.push_attribute(("system", system.as_str()));
        w.write_event(Event::Start(el))?;
        write_text_el(w, "value", value)?;
        w.write_event(Event::End(BytesEnd::new("rating")))?;
    }
    if let Some((system, value)) = &p.star {
        let mut el = BytesStart::new("star-rating");
        el.push_attribute(("system", system.as_str()));
        w.write_event(Event::Start(el))?;
        write_text_el(w, "value", value)?;
        w.write_event(Event::End(BytesEnd::new("star-rating")))?;
    }
    // HD or 4K from the channel's name (only planned where the source has no <video> quality).
    if p.tags & (TAG_HD | TAG_UHD) != 0 {
        w.write_event(Event::Start(BytesStart::new("video")))?;
        write_text_el(w, "quality", if p.tags & TAG_UHD != 0 { "UHD" } else { "HDTV" })?;
        w.write_event(Event::End(BytesEnd::new("video")))?;
    }
    for (bit, name) in [(TAG_LIVE, "live"), (TAG_REPEAT, "previously-shown"), (TAG_PREMIERE, "premiere"), (TAG_NEW, "new")] {
        if p.tags & bit != 0 {
            let mut el = BytesStart::new(name);
            if let (TAG_REPEAT, Some(a)) = (bit, &p.aired) {
                el.push_attribute(("start", a.as_str()));
            }
            w.write_event(Event::Empty(el))?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub fn rewrite(xml: &[u8], channel_logo: &HashMap<String, String>, plans: &[ProgPlan]) -> Result<Vec<u8>> {
    let mut plans = plans.iter().cloned();
    rewrite_into(xml, channel_logo, || Ok(plans.next()), Vec::new())
}

/// Copy everything through and add what is planned: `next_plan` is asked for the
/// plan of each programme, in order. From a stream into a file, so nothing large is held in memory.
/// `channel_logo` maps channel id to a logo URL for channels without one.
pub fn rewrite_into<R: BufRead, T: Write>(
    input: R,
    channel_logo: &HashMap<String, String>,
    mut next_plan: impl FnMut() -> Result<Option<ProgPlan>>,
    out: T,
) -> Result<T> {
    let mut reader = Reader::from_reader(input);
    let mut writer = Writer::new(out);
    let mut buf = Vec::new();
    let mut depth = 0usize;
    // While Some(d), events are dropped until the depth returns to d.
    let mut skip_to: Option<usize> = None;
    let mut pending_plan: Option<ProgPlan> = None;
    let mut pending_logo: Option<&String> = None;
    // A programme's <image>link</image> is held back until its link is known.
    let mut image: Option<(usize, Vec<Event<'static>>, String)> = None;

    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(ev) => ev,
            Err(e) => return Err(xml_err(e, reader.buffer_position())),
        };

        if let Some(target) = skip_to {
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => {
                    depth = depth.saturating_sub(1);
                    if depth == target {
                        skip_to = None;
                    }
                }
                Event::Eof => break,
                _ => {}
            }
            buf.clear();
            continue;
        }

        if let Some((level, held, link)) = image.as_mut() {
            match &event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth = depth.saturating_sub(1),
                Event::Text(t) => link.push_str(&text_of(t)),
                Event::CData(c) => link.push_str(&cdata_of(c)),
                _ => {}
            }
            let eof = matches!(event, Event::Eof);
            held.push(event.into_owned());
            if depth == *level && !eof {
                if is_web_link(link) {
                    for ev in std::mem::take(held) {
                        writer.write_event(ev)?;
                    }
                }
                image = None;
            }
            if eof {
                break;
            }
            buf.clear();
            continue;
        }

        // What we put in takes the place of everything of that kind the source has for the programme.
        let replaces = |e: &BytesStart, depth: usize| {
            depth == 2
                && pending_plan.as_ref().is_some_and(|p| match e.name().as_ref() {
                    b"icon" | b"image" => p.replace_icon && p.icon.is_some(),
                    b"rating" => p.replace_rating && p.rating.is_some(),
                    b"desc" => p.replace_desc && p.desc.is_some(),
                    b"star-rating" => p.replace_star && p.star.is_some(),
                    _ => false,
                })
        };

        // An empty <icon src=""/> is replaced when we have a real one to add.
        let replacing_icon = pending_logo.is_some() || pending_plan.as_ref().is_some_and(|p| p.icon.is_some());

        match event {
            Event::Start(e) => {
                let mut drop_it = false;
                if depth == 1 {
                    match e.name().as_ref() {
                        b"programme" => {
                            let plan = next_plan()?;
                            if plan.as_ref().is_some_and(|p| p.drop) {
                                drop_it = true;
                            } else {
                                pending_plan = plan;
                            }
                        }
                        b"channel" => {
                            pending_logo = attr(&e, b"id").and_then(|id| channel_logo.get(&id));
                        }
                        _ => {}
                    }
                } else if is_bad_icon(&e) || replaces(&e, depth) || (depth == 2 && drops_icon(&e, pending_logo.is_some(), replacing_icon)) {
                    drop_it = true;
                } else if depth >= 2 && e.name().as_ref() == b"image" {
                    image = Some((depth, vec![Event::Start(e.into_owned())], String::new()));
                    depth += 1;
                    buf.clear();
                    continue;
                }
                if drop_it {
                    skip_to = Some(depth);
                } else {
                    writer.write_event(Event::Start(e))?;
                }
                depth += 1;
            }
            Event::Empty(e) => {
                if depth == 1 {
                    let name = e.name().as_ref().to_vec();
                    if name == b"programme" {
                        match next_plan()? {
                            Some(p) if p.drop => {}
                            Some(p) if p.has_additions() => {
                                let end = e.to_end().into_owned();
                                writer.write_event(Event::Start(e))?;
                                write_prog_additions(&mut writer, &p)?;
                                writer.write_event(Event::End(end))?;
                            }
                            _ => writer.write_event(Event::Empty(e))?,
                        }
                    } else if name == b"channel" {
                        let logo = attr(&e, b"id").and_then(|id| channel_logo.get(&id));
                        if let Some(url) = logo {
                            let end = e.to_end().into_owned();
                            writer.write_event(Event::Start(e))?;
                            write_icon(&mut writer, url)?;
                            writer.write_event(Event::End(end))?;
                        } else {
                            writer.write_event(Event::Empty(e))?;
                        }
                    } else {
                        writer.write_event(Event::Empty(e))?;
                    }
                } else if is_bad_icon(&e) || replaces(&e, depth) || (depth == 2 && drops_icon(&e, pending_logo.is_some(), replacing_icon)) {
                    // dropped
                } else {
                    writer.write_event(Event::Empty(e))?;
                }
            }
            Event::End(e) => {
                depth = depth.saturating_sub(1);
                if depth == 1 {
                    if let Some(p) = pending_plan.take() {
                        write_prog_additions(&mut writer, &p)?;
                    }
                    if let Some(url) = pending_logo.take() {
                        write_icon(&mut writer, url)?;
                    }
                }
                writer.write_event(Event::End(e))?;
            }
            Event::Eof => break,
            other => writer.write_event(other)?,
        }
        buf.clear();
    }
    Ok(writer.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_credits_first_shown_and_season_episode() {
        let xml = br#"<tv><programme start="1" stop="2" channel="a"><title>T</title><credits><director>D One</director><actor role="Frank">Tom S</actor><actor>No Role</actor></credits><episode-num system="dd_progid">EP01.0001</episode-num><episode-num system="xmltv_ns">3.6.</episode-num><previously-shown start="20131108"/></programme></tv>"#;
        let s = scan(xml).unwrap();
        let p = &s.programmes[0];
        assert_eq!(p.episode.as_deref(), Some("S04E07"));
        assert_eq!(p.aired.as_deref(), Some("20131108"));
        assert_eq!(p.credits, vec![("director".into(), "D One".into(), String::new()), ("actor".into(), "Tom S".into(), "Frank".into()), ("actor".into(), "No Role".into(), String::new())]);
        assert_eq!(p.title.as_deref(), Some("T"));
    }

    const SAMPLE: &[u8] = include_bytes!("../tests/sample.xml");

    #[test]
    fn scan_detects_logos_and_programme_details() {
        let s = scan(SAMPLE).unwrap();
        assert_eq!(s.channels.len(), 3);
        let icons: Vec<bool> = s.channels.iter().map(|c| c.has_icon).collect();
        assert_eq!(icons, vec![true, false, false], "empty src must not count as a logo");
        assert_eq!(s.channels[1].names, vec!["Empty Icon HD".to_string()]);

        assert_eq!(s.programmes.len(), 4);
        let p0 = &s.programmes[0];
        assert_eq!(p0.title.as_deref(), Some("The Sample Movie"));
        assert_eq!(p0.date.as_deref(), Some("1999"));
        assert_eq!(p0.categories, vec!["Film".to_string()]);
        assert!(p0.has_desc && !p0.is_tv && !p0.has_icon);
        assert!(s.programmes[1].is_tv);
        assert!(s.programmes[2].has_icon && s.programmes[2].has_rating);
        assert_eq!(s.programmes[3].channel, "NoLogo.ca");
        assert!(s.channels[0].icon.is_some() && s.channels[1].icon.is_none());
        assert_eq!(s.programmes[2].icon.as_deref(), Some("https://example.com/news.png"));
        assert_eq!(s.programmes[2].rating.as_deref(), Some("TV-G"));
        assert_eq!(s.programmes[1].episode.as_deref(), Some("S02E05"));
        assert_eq!(p0.desc.as_deref(), Some("A film about samples & tests."));
        assert_eq!(p0.stop, "20261126200000 +0000");
    }

    #[test]
    fn episode_labels() {
        assert_eq!(episode_label("0.4.0/1"), "S01E05");
        assert_eq!(episode_label(".11."), "E12");
        assert_eq!(episode_label("S3 E7"), "S3 E7");
    }

    #[test]
    fn rewrite_adds_only_missing_things_and_keeps_the_rest() {
        let mut logos = HashMap::new();
        logos.insert("EmptyIcon.uk".to_string(), "https://x/e.png".to_string());
        logos.insert("NoLogo.ca".to_string(), "https://x/n.png".to_string());
        let plans = vec![
            ProgPlan { category: Some("Movie".into()), genres: vec!["Thriller".into(), "Crime".into()], ..Default::default() },
            ProgPlan {
                icon: Some("https://image.tmdb.org/t/p/w500/p.jpg".into()),
                rating: Some(("VCHIP".into(), "TV-PG".into())),
                desc: Some("Fish & chips <3".into()),
                tags: TAG_NEW | TAG_PREMIERE,
                ..Default::default()
            },
            ProgPlan::default(),
            ProgPlan { drop: true, ..Default::default() },
        ];
        let out = rewrite(SAMPLE, &logos, &plans).unwrap();
        let text = String::from_utf8(out.clone()).unwrap();

        // Original content survives byte for byte where untouched.
        assert!(text.contains("<!DOCTYPE tv SYSTEM \"xmltv.dtd\">"));
        assert!(text.contains("generator-info-name=\"sample\""));
        assert!(text.contains("samples &amp; tests"));
        assert!(text.contains("<icon src=\"https://example.com/haslogo.png\" width=\"100\" height=\"100\"/>"));
        // Our text is escaped, the empty icon is replaced, the dropped programme is gone.
        assert!(text.contains("Fish &amp; chips &lt;3"));
        assert!(!text.contains("src=\"\""));
        assert!(!text.contains("Premier League"));

        let s = scan(&out).unwrap();
        assert!(s.channels.iter().all(|c| c.has_icon));
        assert_eq!(s.programmes.len(), 3);
        assert_eq!(s.programmes[0].categories, vec!["Film", "Movie", "Thriller", "Crime"], "genres follow the main group");
        let p1 = &s.programmes[1];
        assert!(p1.has_icon && p1.has_rating && p1.has_desc);
        assert_eq!(tag_list(p1.tags).as_deref(), Some("New,Premiere"), "tags from the lookups are written");
        assert!(text.contains("<rating system=\"VCHIP\"><value>TV-PG</value></rating>"));
    }

    #[test]
    fn details_are_written_as_xmltv() {
        let xml = br#"<tv><channel id="A"><display-name>A</display-name></channel>
<programme start="20240101000000 +0000" channel="A"><title>The Show</title><icon src="https://x/p.jpg"/></programme></tv>"#;
        let plan = ProgPlan {
            sub_title: Some("Pilot".into()),
            desc: Some("A teacher.".into()),
            episode: Some((1, 5)),
            credits: Some(Credits { directors: vec!["D".into()], actors: vec!["A1".into(), "A2".into()], writers: vec!["V".into()] }),
            year: Some(2008),
            length: Some(47),
            country: Some("United States of America".into()),
            language: Some("English".into()),
            backdrop: Some("https://x/wide.jpg".into()),
            tags: TAG_REPEAT,
            aired: Some("20080120".into()),
            ..Default::default()
        };
        let out = rewrite(xml, &HashMap::new(), &[plan]).unwrap();
        let text = String::from_utf8(out.clone()).unwrap();
        for part in [
            "<sub-title>Pilot</sub-title>",
            "<credits><director>D</director><actor>A1</actor><actor>A2</actor><writer>V</writer></credits>",
            "<date>2008</date>",
            "<language>English</language>",
            "<length units=\"minutes\">47</length>",
            "<icon src=\"https://x/wide.jpg\"/>",
            "<country>United States of America</country>",
            "<episode-num system=\"xmltv_ns\">0.4.</episode-num><episode-num system=\"onscreen\">S01E05</episode-num>",
            "<previously-shown start=\"20080120\"/>",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        assert!(text.find("https://x/p.jpg") < text.find("https://x/wide.jpg"), "the wide picture comes after the poster");
        let p = &scan(&out).unwrap().programmes[0];
        assert_eq!(p.icon.as_deref(), Some("https://x/p.jpg"));
        assert_eq!((p.sub_title.as_deref(), p.episode.as_deref(), p.aired.as_deref()), (Some("Pilot"), Some("S01E05"), Some("20080120")));
        assert_eq!(p.credits.len(), 4);
        assert!(p.has_length && p.has_country && p.has_language && p.is_tv);
    }

    #[test]
    fn rewrite_without_plans_is_identity() {
        let out = rewrite(SAMPLE, &HashMap::new(), &[]).unwrap();
        assert_eq!(out, SAMPLE);
    }

    #[test]
    fn a_poster_picked_by_hand_replaces_the_sources_pictures() {
        let xml = br#"<tv><channel id="A"><display-name>A</display-name><icon src="https://x/a.png"/></channel>
<programme start="20240101000000 +0000" channel="A"><title>T</title><icon src="https://x/old.jpg"/><icon src="https://x/old2.jpg"></icon><image type="poster">https://x/old3.jpg</image><credits><actor>Al<image>https://x/al.jpg</image></actor></credits></programme>
<programme start="20240101010000 +0000" channel="A"><title>U</title><icon src="https://x/keep.jpg"/></programme></tv>"#;
        let by_hand = ProgPlan { icon: Some("https://x/mine.jpg".into()), replace_icon: true, ..Default::default() };
        let out = String::from_utf8(rewrite(xml, &HashMap::new(), &[by_hand, ProgPlan::default()]).unwrap()).unwrap();
        assert!(!out.contains("old"), "{out}");
        assert_eq!(out.matches("https://x/mine.jpg").count(), 1);
        for kept in ["https://x/a.png", "https://x/al.jpg", "https://x/keep.jpg"] {
            assert!(out.contains(kept), "{kept} in {out}");
        }
    }

    #[test]
    fn live_new_repeat_and_the_like_are_read() {
        let xml = br#"<tv><programme start="1" channel="A"><title>A</title><live/><new/><previously-shown/><video><present>yes</present><quality>HDTV</quality></video><subtitles type="teletext"/></programme>
<programme start="2" channel="A"><title>B</title><previously-shown start="20200101"/><premiere>First time</premiere><last-chance/></programme>
<programme start="3" channel="A"><title>C</title><video><quality>UHD</quality></video><subtitles type="deaf-signed"/></programme>
<programme start="4" channel="A"><title>D</title></programme></tv>"#;
        let s = scan(xml).unwrap();
        let tags: Vec<Option<String>> = s.programmes.iter().map(|p| tag_list(p.tags)).collect();
        assert_eq!(
            tags,
            vec![Some("Live,New,HD,CC".into()), Some("Premiere,Repeat,Last chance".into()), Some("4K".into()), None]
        );
        // Passed through untouched.
        assert_eq!(rewrite(xml, &HashMap::new(), &[]).unwrap(), xml.to_vec());
    }

    #[test]
    fn what_the_services_found_replaces_the_sources_own() {
        let xml = br#"<tv><programme start="20240101000000 +0000" channel="A"><title>T</title><desc lang="en">old desc</desc><desc lang="fr">vieux</desc><icon src="https://x/old.jpg"/><rating system="X"><value>old-r</value></rating><star-rating><value>1/10</value></star-rating></programme>
<programme start="20240101010000 +0000" channel="A"><title>U</title><desc>keep desc</desc><rating><value>keep-r</value></rating></programme></tv>"#;
        let new = ProgPlan {
            desc: Some("new desc".into()),
            icon: Some("https://x/new.jpg".into()),
            rating: Some(("MPAA".into(), "PG".into())),
            star: Some(("IMDb".into(), "7.8/10".into())),
            replace_icon: true,
            replace_rating: true,
            replace_desc: true,
            replace_star: true,
            ..Default::default()
        };
        // Planned without replacing: added next to the source's own.
        let added = ProgPlan { star: Some(("IMDb".into(), "6.0/10".into())), ..Default::default() };
        let out = String::from_utf8(rewrite(xml, &HashMap::new(), &[new, added]).unwrap()).unwrap();
        for gone in ["old", "vieux", "1/10"] {
            assert!(!out.contains(gone), "{gone} in {out}");
        }
        for there in ["new desc", "https://x/new.jpg", "PG", "7.8/10", "keep desc", "keep-r", "6.0/10"] {
            assert!(out.contains(there), "{there} not in {out}");
        }
    }

    #[test]
    fn only_http_pictures_are_passed_on() {
        let xml = br#"<tv><channel id="A"><display-name>A</display-name><icon src="javascript:alert(1)"/></channel>
<channel id="B"><display-name>B</display-name><icon src="https://x/b.png"></icon></channel>
<programme start="20240101000000 +0000" channel="A"><title>T</title><icon src="data:text/html,x"></icon><image type="poster">file:///etc/passwd</image><image>https://x/p.jpg</image><credits><actor>Al<image type="person">javascript:1</image></actor></credits><rating><value>PG</value><icon src="//x/r.png"/></rating><desc>kept</desc></programme></tv>"#;
        let s = scan(xml).unwrap();
        assert!(!s.channels[0].has_icon && s.channels[0].icon.is_none() && s.channels[1].has_icon);
        assert!(!s.programmes[0].has_icon && s.programmes[0].icon.is_none());
        let out = String::from_utf8(rewrite(xml, &HashMap::new(), &[ProgPlan::default()]).unwrap()).unwrap();
        for bad in ["javascript:", "data:", "file:", "//x/r.png"] {
            assert!(!out.contains(bad), "{bad} in {out}");
        }
        for ok in ["https://x/b.png", "<image>https://x/p.jpg</image>", "<value>PG</value>", "<actor>Al</actor>", "<desc>kept</desc>", "</programme></tv>"] {
            assert!(out.contains(ok), "{ok} missing in {out}");
        }
        // With a logo and a poster to add, they take the dropped ones' places.
        let logos = HashMap::from([("A".to_string(), "https://x/a.png".to_string())]);
        let plan = ProgPlan { icon: Some("https://x/new.jpg".into()), ..Default::default() };
        let out = String::from_utf8(rewrite(xml, &logos, &[plan]).unwrap()).unwrap();
        assert!(out.contains("https://x/a.png") && out.contains("https://x/new.jpg"));
    }

    #[test]
    fn a_custom_logo_replaces_the_channel_icon() {
        let xml = br#"<tv><channel id="A"><display-name>A</display-name><icon src="http://old/a.png"/></channel></tv>"#;
        let mut logos = HashMap::new();
        logos.insert("A".to_string(), "http://new/a.png".to_string());
        let text = String::from_utf8(rewrite(xml, &logos, &[]).unwrap()).unwrap();
        assert!(!text.contains("old/a.png"), "{text}");
        assert_eq!(text.matches("<icon").count(), 1, "{text}");
        assert!(text.contains("new/a.png"), "{text}");
    }

    #[test]
    fn hd_from_the_channel_name_and_live_from_the_title() {
        for (name, q) in [("BBC One HD", Some(TAG_HD)), ("Sky NewsHD", Some(TAG_HD)), ("Disney JuniorHD", Some(TAG_HD)), ("ESPN FHD", Some(TAG_HD)),
            ("Sports 4K", Some(TAG_UHD)), ("UHD 1", Some(TAG_UHD)), ("HDNet Movies", None), ("HDL", None), ("CBS RaleighDurham", None), ("CNN", None)]
        {
            assert_eq!(quality_of_name(name), q, "{name}");
        }
        for (t, live) in [("Live: College Basketball", true), ("LIVE - Darts", true), ("Golf (Live)", true), ("[LIVE] Snooker", true),
            ("Saturday Night Live", false), ("Live with Kelly and Mark", false), ("Live PD Presents", false), ("Liverpool v Leeds", false)]
        {
            assert_eq!(live_in_title(t), live, "{t}");
        }
        // Planned HD goes in as <video><quality>.
        let xml = br#"<tv><programme start="1" channel="a"><title>T</title></programme></tv>"#;
        let out = rewrite(xml, &HashMap::new(), &[ProgPlan { tags: TAG_HD | TAG_LIVE, ..Default::default() }]).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("<video><quality>HDTV</quality></video><live/>"), "{s}");
        assert_eq!(scan(s.as_bytes()).unwrap().programmes[0].tags, TAG_HD | TAG_LIVE, "read back the same");
    }
}
