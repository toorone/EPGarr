# EPGarr documentation

How to install, use and look after EPGarr, page by page and setting by setting.

_This document describes EPGarr **0.15.29**. It is updated with every release; what changed in each one is in [CHANGELOG.md](CHANGELOG.md)._

## Contents

1. [What EPGarr does](#1-what-epgarr-does)
2. [Install](#2-install)
3. [First start](#3-first-start)
4. [Add a guide to your media server](#4-add-a-guide-to-your-media-server)
5. [The pages](#5-the-pages)
6. [Dashboard](#6-dashboard)
7. [TV Guide](#7-tv-guide)
8. [Activity](#8-activity)
9. [Guides and Local Lineup](#9-guides-and-local-lineup)
10. [Settings](#10-settings)
11. [How a guide is built](#11-how-a-guide-is-built)
12. [Where the extras come from](#12-where-the-extras-come-from)
13. [Categories (groups)](#13-categories-groups)
14. [Background lookups](#14-background-lookups)
15. [Users and logging in](#15-users-and-logging-in)
16. [Backups and restoring](#16-backups-and-restoring)
17. [Updating EPGarr](#17-updating-epgarr)
18. [Behind a reverse proxy](#18-behind-a-reverse-proxy)
19. [The data folder](#19-the-data-folder)
20. [Logs](#20-logs)
21. [Security](#21-security)
22. [Limits and times at a glance](#22-limits-and-times-at-a-glance)
23. [Problems and answers](#23-problems-and-answers)
24. [Command line](#24-command-line)
25. [License](#25-license)

---

## 1. What EPGarr does

A **guide source** is an XMLTV file somewhere on the internet (or on your server): a list of TV channels and what is on. EPGarr reads your sources on a schedule, matches every programme it can with the services below, and offers the result at an address of its own for your media server.

It adds:

| What | From |
|---|---|
| Channel logos | tv-logos, then iptv-org |
| Posters, age ratings, descriptions | TMDB, then TVmaze for series |
| Posters for sports matches | TheSportsDB |
| NEW, REPEAT and PREMIERE tags the source does not give | TVmaze (episode air dates, and the daily schedule) |
| LIVE for sports matches | TheSportsDB (kick-off times) |
| Groups nothing else gives | TVmaze (show type and genres) |
| Star ratings | IMDb |
| One main category for each programme | the source itself, TMDB, or the title |
| Genres (Thriller, Crime, …) as extra categories | TMDB, and TVmaze for series |
| Cast and crew, year, running time, country, language, a wide picture | TMDB, and TVmaze for series |
| A known episode's number, title, own summary and first airing | TVmaze (episode list) |

**Programmes:** every programme is looked up (except filler; news and sports are not looked up on TMDB), also when the source has its own poster or age rating. What a service finds **replaces** the source's poster, age rating and star rating; where no service finds anything, the source's stays. The source's own **descriptions and categories are always kept**: a description is only added where there is none, and the main category is added next to the source's own. With **Look up every programme…** off in Settings › Artwork & info, only what the source is missing is filled in.

**Channel logos:** the source's own logo is kept; a missing one is filled in.

Also: a logo or a match **you** set always replaces the source's, logo and poster links that are not http(s) addresses are dropped, and programmes past the **days to keep** are left out.

Everything runs in one Docker container and is set up in its web pages.

## 2. Install

You need Docker. Make a folder for EPGarr with this `docker-compose.yml` in it:

```yaml
services:
  epgarr:
    image: ghcr.io/toorone/epgarr:latest
    container_name: epgarr
    restart: unless-stopped
    ports:
      - "8080:80"
    environment:
      - TZ=America/New_York   # your time zone
      - PUID=1000             # user that owns ./data (run "id" on the host)
      - PGID=1000             # group that owns ./data
    volumes:
      - ./data:/data          # database, users, backups, logs, guide files, logos
    logging:                  # Docker's own log (docker logs): at most 3 files of 10 MB
      driver: json-file
      options:
        max-size: "10m"
        max-file: "3"
```

Start it:

```bash
docker compose up -d
```

Without Compose, the same in one command:

```bash
docker run -d --name epgarr --restart unless-stopped --log-opt max-size=10m --log-opt max-file=3 -p 8080:80 -e TZ=America/New_York -e PUID=1000 -e PGID=1000 -v "$PWD/data:/data" ghcr.io/toorone/epgarr:latest
```

Then open `http://<server>:8080`.

| Part | Meaning |
|---|---|
| `8080:80` | The pages are on port 8080 of the host. Change the first number for another port. |
| `TZ` | Your time zone, for the times in the pages and the log. Without it: UTC. |
| `PUID`, `PGID` | The user and group EPGarr runs as, so the files in `./data` belong to you. Default 1000:1000. Run `id` on the host to see yours. Numbers only. |
| `./data:/data` | Everything EPGarr keeps. Back this folder up and you have everything. |
| `logging:` | Keeps Docker's own copy of the log small. |

Image tags: `latest` is the newest release, and every release has its number, e.g. `ghcr.io/toorone/epgarr:0.15.29`.

**Memory and disk.** Builds read and write a guide one programme at a time, so memory depends little on its size. GitHub builds a test guide of 5,000 channels and 450,000 programmes in a container limited to 320 MB on every change. Several large guides at the same time need more; the log says how much the builds used. While a guide is built it needs about as much free space in `./data` as its `.xml` file is large.

## 3. First start

1. **Create your account.** The first person to open the pages makes the first account, an admin. Do this right after installing.
2. **Get started** then shows on the Dashboard with three steps. It stays until there is a guide and the key step is done:
   1. **Add your first guide**: an XMLTV source (**Add a guide**), or your local channels (**Local Lineup**: zip code, provider, **Make a guide**; cable and satellite need a Schedules Direct account). See [Guides](#9-guides-and-local-lineup).
   2. **Keys for artwork and info** (optional; guides from Schedules Direct already have descriptions, cast and artwork): a TMDB key (free) and, if you have one, your own TheSportsDB key. Each field has a button to the site where you get it. **Skip** ends this step; keys can be added later in Settings › Artwork & info.
   3. **Build it and add it to your media server.** If your media server reaches EPGarr at another address than your browser does, set it in Settings › Advanced › Address.
3. Press **Build now** on the guide's card in Settings › Guides. Follow it on the Activity page.

Without a TMDB key a guide still gets channel logos, TVmaze, TheSportsDB and categories. IMDb star ratings need a match from TMDB (or one you made yourself).

## 4. Add a guide to your media server

Each guide has two addresses with the same contents:

```
http://<server>:8080/guides/<name>.xml
http://<server>:8080/guides/<name>.xml.gz
```

Copy one from the guide's card in Settings › Guides, or with **Copy address** in the TV Guide. The **XML | GZ** switch changes which one is shown.

In Emby, Plex, Jellyfin or another program that reads XMLTV, add an **XMLTV guide source** with that address. The menu names are the server's own. No login is needed for guide files and logos, so the server can fetch them.

Notes:

- Map your tuner's channels to the guide's channels in the media server if it does not do so itself.
- For the category mapping use the category names as they are: `Movie`, `Series`, `News`, `Weather`, `Sports`, `Kids`, `Music`, `Documentary`.
- The media server fetches the guide on its own schedule; a change shows there after its next refresh.
- Logos you uploaded are served by EPGarr, at the address the pages were opened with when you saved them. If that address changes, set them again.

## 5. The pages

The menu on the left: **Dashboard**, **TV Guide**, **Activity**, **Settings**. Viewers only have the TV Guide.

- **TV Guide** (admins) shows an arrow when you point at it, and a list to its right: **XML Lineup**, the guide grid of your built guides ([TV Guide](#7-tv-guide)), and **Local Lineup**, the channels at a zip code. Clicking TV Guide itself opens the grid. On a phone or tablet, where nothing can be pointed at, tapping TV Guide opens the list; tap outside it to close it.
- Your guides (add, edit, build) are in **Settings › Guides**, the first tab of Settings.

- The **Activity** entry lights up while something runs.
- **Padlock** next to your name: **yellow** while you have no two-factor sign-in (no authenticator app or security key), **green** when it is on. Point at it for what to do; click it for Your account.
- Above your name: the **version** (it links to the changelog) and **Live**. When a newer release is out, the version turns into "v… available".
- **Live** shows how the page is kept up to date: green = at once over a WebSocket, orange = by asking every few seconds, red = no connection, trying again.
- Your name opens **Your account**: your password and two-factor sign-in (see [Two-factor sign-in](#two-factor-sign-in)). Next to it: log out.

Pages update by themselves. They wait while you type, have a dialog open or drag something.

## 6. Dashboard

- **The bar at the top**: guides (and how many are on), channels, programmes, how many programmes have a poster and how many channels a logo. Hover for the exact numbers.
- **Get started**, until it is done.
- **Last builds**: one line per guide, replaced by each build. Click a line for everything recorded: where logos came from, what was added, TMDB figures, file sizes, warnings and errors.
  - Logos, Posters and Groups are totals for the whole guide that came from EPGarr. A green **+** or orange **−** is the change since the build before.
  - If the last build did not succeed, you see its result, with the numbers of the guide in use.

A guide's status is the same everywhere:

| Status | Meaning |
|---|---|
| In progress | It is being built now. |
| Up to date | The last build succeeded. |
| Not built yet | It has never been built. |
| Last build failed | The previous guide file stays in use. The reason is on its card and in Last builds. A new guide whose first build failed (its source was not found, say) shows this too, with the reason. |
| Off | Not built on the schedule. Its file stays as it is. |

Results in Last builds: **OK**, **Failed**, **Cancelled** (you stopped it), **Interrupted** (cut short by a restart or update; it is built again by itself), **In progress**.

## 7. TV Guide

TV Guide › **XML Lineup** in the menu. The guide as it was built, channel by channel.

| Control | What it does |
|---|---|
| ‹ day › | The day before and after |
| Now | Today, at the present time (the red line) |
| Group chips (All, Kids, News, …) | Only channels of that group |
| Genre drop-down (next to the group chips: All genres, Comedy (150), Crime (50), …) | Only channels with a programme of that genre on the day shown; their other programmes are greyed out. Works with a group chip and the search. The guide's 40 most common genres, the source's own included, with how many programmes have each. On screens narrower than about 1600 pixels the groups and the drop-down get a line of their own |
| Guide name | Choose another guide. **+ Add guide…** for admins. The last one is remembered. |
| Copy address | The guide's address for a media server |
| Channels / Programmes | What the search box searches |
| Search box | **Channels** filters the list as you type. **Programmes** lists programmes that are on or still to come, by title or subtitle (50 at most); choose one to go there. The × or Esc clears it. |
| A–Z button (top left corner) | Sort: channel name, source order, or group |
| Arrow button (bottom right) | Back to the top |

Your place, day and group are remembered for 30 minutes when you go to another page and back. Programmes that ended more than a day ago are not shown.

### Tags: Live, New, Repeat…

When the source says so, a programme shows small tags before its title. A programme can have several at once, e.g. **LIVE** and **NEW**, or **PREMIERE**, **NEW** and **LAST CHANCE**:

| Tag | When the source has |
|---|---|
| **LIVE** (red) | `<live/>` |
| **NEW** (green) | `<new/>` |
| **PREMIERE** (green) | `<premiere>` |
| **REPEAT** (grey) | `<previously-shown>` (not shown together with NEW) |
| **LAST CHANCE** (orange) | `<last-chance>` |

The details also show **HD** or **4K** (from `<video><quality>`) and **CC** (from `<subtitles>`). Hover a programme to see its tags too. **LAST CHANCE** and **CC** only come from the source: no service says when a programme is shown for the last time or whether it has subtitles.

When the source does not mark a programme, the lookups fill some tags in, and they go into the guide file for your media server as well (`<new/>`, `<previously-shown/>`, `<premiere/>`, `<live/>`):

- **NEW** / **REPEAT** for an episode with a season and episode number (S02E05, also "S02 E05" at the start of the description), or else an episode title (`<sub-title>`, e.g. "Ozymandias") that exactly one episode of the series has, or else a description that clearly matches one episode's summary on TVmaze: TVmaze knows when that episode first aired. Airing at that time (within 4 hours, for other time zones' feeds) is NEW; later is REPEAT. **PREMIERE** is added to a new first episode of a season (S01E01, S04E01; not where TVmaze numbers seasons by year, as for talk and award shows). An episode TVmaze has no date for gets nothing.
- **NEW** / **REPEAT** from **TVmaze's daily schedule**, when the episode cannot be told that way (sources with no episode numbers or titles, such as many IPTV guides). EPGarr fetches the schedule for each day the guide covers, for every country the guide's channels are in (read from the channel ids: `bbcone.uk` is GB, `WGNTV.us` is US; up to 8 countries with at least 1% of the channels, plus the guide's **Logo country**), and the streaming services (`/schedule/web`). This works for every guide you add. A programme whose title is a show scheduled that day, airing within 4 hours of its airtime, is **NEW** (**PREMIERE** for a season's first episode; LIVE too for live shows within 90 minutes). A day whose schedule could not be fetched gets no NEW from it. A build's details show how many tags came from the schedule (**Tags added › From TVmaze's daily schedule**).
- **REPEAT** for any other airing of a series TMDB or TVmaze knows (matched as a TV show, on the schedule, or its episode list found).
- **News**: with the schedule, LIVE at its scheduled airtime (daily and morning news; weekly evening magazines such as 60 Minutes, which are taped, get NEW) and REPEAT for other airings that day. Without it, the title's first airing on that channel that day is LIVE and later ones that day are REPEAT; rolling news (the same title 6 or more times a day on a channel, like BBC News) is LIVE each time. Local news that is live at 5, 6 and 11 under one title gets LIVE only at 5.
- **Sports**: a programme titled like a match ("Leeds v Fulham", "Lakers vs Celtics", "Live: …") is LIVE at its first airing in the guide, and within an hour of it on other channels; later airings are REPEAT. Where TheSportsDB found the match, its kick-off decides. Other sports shows get NEW and LIVE from the schedule.
- **Films**: PREMIERE for 30 days from TMDB's release date. Otherwise films get no tags.
- **Filler** (Paid Programming, To Be Announced, …) gets no tags at all, not even HD.
- **LIVE** for a title that says so: "Live: College Basketball", "LIVE - Darts", "Golf (Live)", "[LIVE] Snooker" (not shows named that way, such as Saturday Night Live).
- **HD** or **4K** from the channel's name ("BBC One HD", "Sky NewsHD", "Sports 4K", "UHD 1") for programmes whose source has no `<video>` quality, written as `<video><quality>HDTV</quality></video>` (`UHD` for 4K).
- **LIVE** for a sports match found on TheSportsDB whose kick-off falls in the programme (up to 2 hours in, for the pre-match show). A replay at another time gets nothing.

A programme that already has LIVE, NEW, REPEAT or PREMIERE from its source keeps exactly those. Matching by description: the episode whose summary shares the most telling words with the description (at least three, and twice as many as the next episode) is the one; words in many of the series' episodes, such as the main characters' names, don't count. Expect about a third of such programmes to be matched, and a few wrong ones (about 1 in 20 in tests), mostly the episode next to the right one. It is only tried for titles TMDB or TVmaze know as a TV show. Programmes with none of these only get the tags their source gives. A build's details show the share of programmes that have LIVE, NEW, REPEAT or PREMIERE (**Tags added › Programmes tagged**); expect most of the rest to be films, filler and titles no service knows. Series are matched on TVmaze by title, so a series with the same name as a better-known one can get the other one's dates.

### Programme details

Click a programme: poster, title, tags, episode (season and episode, e.g. S04E07) and episode title, the year, running time, country and language, time, **First aired** (when it was first shown), channel, age rating, IMDb stars, categories, description, the wide picture, the **cast and crew** (Cast with the characters, Host, Director, Writer, Producer), and on which service it was found. Each of these comes from the guide, or from the services where the guide has none (see [Programme details](#programme-details-from-the-services)). Esc or × closes it.

### Identify: pick the right title yourself (admins)

**Identify** or **Change match** in the details opens a search with a tab for each service:

| Tab | Finds | Needs |
|---|---|---|
| TMDB | Movies and series (All / Movies / Series) | TMDB key |
| IMDb | One title by its address or id. Use **Search IMDb** to find it on imdb.com, copy its address, paste it, **Look up**. | TMDB key; without one, series only (through TVmaze) |
| TVmaze | Series and shows | nothing |
| TheSportsDB | Matches and Teams | nothing (your own key has higher limits) |

Click a result to use it.

- It counts for **every programme with exactly that title** (upper and lower case and punctuation do not matter), in all guides, now and in every later build.
- Its poster **replaces the source's own pictures** for those programmes. If the result has no picture, the present one stays. Its age rating is used, and its description where the programme has none, as described in [Where the extras come from](#12-where-the-extras-come-from).
- The TV Guide shows it at once; the guide files get it with the next build.
- **Back to automatic** undoes it from the next build on.
- A TheSportsDB match is one particular event. Its poster is used for later programmes with the same title too; pick a team instead if you prefer its badge.

### Channel logos (admins)

Click a channel's logo or name to set its logo:

- **Upload**: drop or choose an image.
- **From URL**: the address of an image.
- **Search tv-logos**: search by name, pick one, **Save**. (Available after the first build.)

PNG, JPEG, WebP or GIF, up to 2 MB, 32 to 4096 pixels a side; SVG is not accepted. It is stored as a PNG of at most 512 pixels. Your logo replaces the source's own, for this channel in all guides. The TV Guide shows it at once, the guide files with the next build. **Build** in the dialog starts one. The reset button, shown for a logo you set, goes back to the automatic one.

## 8. Activity

Three tabs at the top: **Lookups** (the first four below), **Builds** and **Log**. The tab is in the address (`activity#log`), so a bookmark or reload keeps it; **Build now** and **Cancel** come back to Builds.

- **Background lookups** (top): what they are doing, **Start** and **Pause**, progress in titles with an estimate of the time left, and below it the progress of TheSportsDB matches. Paused lookups stay paused until you press Start.
- **Cards**: titles in the TMDB cache, matched, not found; series found on TVmaze; matches found on TheSportsDB; titles still to look up; titles skipped (news, sports, filler).
- **Found by service**: for your sources, TMDB, TVmaze, TheSportsDB, IMDb, **Schedules Direct** (when a guide is made from it) and your own matches:
  - on the left, titles asked, found, not found and waiting;
  - on the right, how many programmes got a poster, age rating, star rating or description from it, as of each guide's last build (guides that are on). A "–" means it does not apply, or that a guide has not been built since 0.13.4.
  - Below, the titles themselves, per service, **Found** or **Not found**, with a filter. The first 60 are shown.
  - Schedules Direct is a guide source, not a service titles are looked up on, so its row counts the guides made from it (on): **Titles** are the titles in them, **Found** those it sent a description for, and on the right the programmes with its artwork, an age rating and a description. Its list shows the titles with their artwork.
- **Recently looked up**: the latest 20 TMDB lookups.
- **Guide build** (Builds tab): **Build all guides now**, or **Cancel** while something runs; and for each guide its status, last update, channels and **Build now**. Cancelling keeps the previous guide files and everything looked up so far.
- **Log** (Log tab): the end of EPGarr's log, live, in colour: errors red, warnings orange (also cancelled and slowed-down lookups), finished steps green, starts blue, the heading of each guide's build bold white; the time is grey, the guide's name purple and service names blue.

## 9. Guides and Local Lineup

Your guides are in **Settings › Guides**. **Local Lineup**, the channels at a zip code, is under **TV Guide** in the menu.

### Guides

**Settings › Guides** (the first tab; the menu lights Settings). Every guide has its own source and settings, and is its own file.

### Add or edit a guide

The **+ Add Guide** tile after the last guide card, or the pencil on a card.

| Field | Meaning |
|---|---|
| Name | Up to 60 characters, and unique. The address is made from it: `US Locals!` becomes `guides/us-locals.xml`. |
| Source address | An http(s) address of an XMLTV file, plain or gzipped, or a file on the server (below). **Test source** downloads it and says how many channels and programmes it has. Also `sd:<lineup>` and `gn:<file>`, which **Make a guide** on Local Lineup fills in (see [Guides from Schedules Direct](#guides-from-schedules-direct-and-gracenote-ids)). |
| Public guides | Free guides from epgshare01, iptv-epg.org and epg.guru, and **Schedules Direct**: the lineups in your Schedules Direct account (Settings › Schedules Direct & lineups; add lineups on TV Guide › Local Lineup). Choose a site, filter, and click one: its address is filled in (`sd:<lineup>` for Schedules Direct). Ones you already use are marked. |
| Days to keep | Leaves out programmes that start later than this many days from now. Empty or 0 keeps everything; at most 60. |
| Rebuild every (hours) | 0.5 to 168. Empty uses the default in Settings › Advanced. |
| Logo country | Used for channels whose id does not end in a country (like `.us`). Default: the one in Settings › Channel logos. |
| Build this guide on the schedule | Off: it is neither built on the schedule nor with Build all. |

The same source cannot be used by two guides (`http`/`https`, upper and lower case and `.gz` make no difference).

**Files on the server**: put an `.xml` or `.gz` file in `./data/sources` and use `/data/sources/<file>` as the source. No other place is read.

**Addresses in your own network** (and the server itself) are refused unless **Allow LAN sources** is on in Settings › Advanced.

### A guide's card

- Next to its status, a tag says where the guide comes from: **Schedules Direct**, **Gracenote IDs**, **epgshare01**, **iptv-epg.org**, **epg.guru**, **Web address** or **Your file**. The line under it has the detail: the site's name (never the full address, which may hold a password), the lineup id, or the file name; then the days kept and how often it is rebuilt.
- The eye opens it in the TV Guide, the pencil edits it.
- **⋯**: **Test source**, **Turn off** / **Turn on**, **Delete**. Deleting removes its guide files too. The only guide cannot be deleted, only turned off.
- **Build now** builds just this guide. It is not available while a build runs or the guide is off.
- Drag a card by its grip (or use the arrow keys on it) to change the order. It shows with two or more guides.

### Renaming

A new name means a new address. The form warns you before saving. The old address keeps working until the next build; then the new file is there and the old one is removed. Change the address in your media server.

### Local Lineup

TV Guide › **Local Lineup** (admins). Enter a US zip code and see the channels you can get there, how each is found in your guides, and an M3U and XMLTV for them.

**Lineup tabs.** The page has a numbered tab per lineup, as many as a Schedules Direct account may hold (EPGarr asks the account, so an account allowed 6 shows 6; without an account there are 4). Each tab is a lineup of its own, with its own zip code, provider, ticks, numbers, matches and exports (e.g. your antenna at home in tab 1 and your cable provider in tab 2). A tab shows its provider and zip code, or Empty. **Clear this lineup** (under the provider list) empties a tab.

**Area and provider** is folded into one line once a tab is set up (e.g. `57104 · Over the air · 50 miles · national networks`); **Change** opens it. It is open while the tab has no zip code or no channels.

**Area**

| Field | Meaning |
|---|---|
| Zip code | 5 digits. Its location comes from the Census Bureau's list of zip code areas (downloaded once, kept a year in `data/cache`). A zip code where nobody lives (a P.O. box only) is not in it: use one nearby. |
| Distance for antenna stations | 25, 50 (default), 75 or 100 miles around the zip code. |
| Add national networks | Adds a built-in list of 76 well-known US cable networks (CNN, ESPN, HGTV…). |

**Find providers** saves these and lists the providers there.

**Provider**: **Over the air**, the **Schedules Direct** lineups at the zip code and in your account (with an account, see below; those in your account are marked), and each **Gracenote-ID file** in `data/sources`. Without a Schedules Direct account the list has only Over the air (and your Gracenote-ID files): cable and satellite lineups are owned by Gracenote, and there is no free source EPGarr may use for them, so the page links to Schedules Direct, which sells them for personal use. Type in **Search providers** to narrow the list (e.g. `comcast`, `satellite`, `antenna`), choose one and press **Show channels**.

**Channels**: the totals (channels, found, fuzzy, not found), a search box and **All / Found / Fuzzy / Not found** to narrow the table, and the table itself. Changes in the table are saved at once, without reloading the page: ticks, your channel numbers and your matches.

**Your own channel numbers.** Click a number in the **No.** column (or the dash where there is none, e.g. the national networks) and type your own: digits, dots or dashes, up to 10, e.g. `9.1` or `202`. It is saved when you press Enter or leave the box, shows in blue, and is used in the M3U (`tvg-chno`, and `{number}` in the stream address) and the XMLTV. Empty the box to go back to the lineup's number.

**Refresh** at the top fetches the providers and channels again (they are otherwise kept in memory for an hour).

**Where the channels come from**

- **Over the air**: licensed full-power, Class A and low-power digital stations within the distance, from the FCC's public TV station data. Each station's network comes from its FCC public file (kept 30 days in `data/cache`). The number is the station's virtual channel with `.1` (e.g. `9.1`), its main subchannel; some low-power stations have no number in the FCC data. Subchannels (`9.2`, `9.3`…) are not listed: the FCC data does not have them.
- **National networks**: names and ids only; they have no channel number, which depends on your provider.
- **Schedules Direct**: the exact cable, satellite or antenna lineups of the zip code, with channel numbers and Gracenote station ids. The list shows the lineups in your account and those at the zip code. One that is not in your account shows as a preview (without station ids); **Add to my account** adds it (Schedules Direct allows 4 lineups per account and a few changes a day).
- **Gracenote-ID file**: a file you put in `data/sources`, either an M3U (`.m3u`, `.m3u8`) with `tvc-guide-stationid` (also `gracenote-id`, or a `tvg-id` that is only digits), `tvg-chno` and the stream address under each channel, or a CSV/TSV (`.csv`, `.tsv`, `.txt`) with a header row naming the columns, such as `Channel,Name,Call Sign,Station ID,URL`.

**Ids.** Each channel gets a call-sign style id: the call sign without the dash, plus `.us`, e.g. `WGN-TV` → `WGNTV.us`. If two channels of a lineup have the same call sign, the second gets its number added.

**In your guides.** Each channel is looked for in the channels of all your guides:

| Status | Means |
|---|---|
| Found | The guide channel's id is the same (`WGNTV.us`), or starts with the call sign, or its name is the call sign or the channel's name, or its id holds the channel's Gracenote station id. |
| Fuzzy match | A guess from the names: the call sign without its ending (`WLS` of `WLS-TV`) is a word in the guide channel's name or id, or the words of the names agree once HD, East, Channel and the like are left out. Whole words only: `KELO` is not found in `Nickelodeon`. Check these. |
| Matched by you | You chose or confirmed it (below). Counts as found. |
| Not found | None of your guides has it. |

The guide and channel it was found in are shown next to it.

**Matching by hand**, on the right of each row:

- **Confirm** (fuzzy matches): it is the right channel; it becomes **Matched by you**.
- **Match…** (not found) or **Change**: a search over all your guides' channels opens, searching for the channel's name to start with (up to 80 results; type to narrow). Click the right one. **None of my guides has it** marks it as not found, also if a guess was wrong.
- **Undo**: back to what EPGarr works out by itself.

Your matches are used by the XMLTV export, and kept when the lineup is fetched again. They belong to the channel's id (e.g. `WGNTV.us`), so they also apply in other lineups with that channel. If the guide channel you chose is no longer in your guides, the automatic match is used again.

**Exports** (head of the list; they have the ticked channels):

- **Export M3U**: `lineup.m3u` (`lineup-2.m3u` for tab 2 and so on), one entry per channel with `tvg-id`, `tvg-chno`, `tvg-name`, a logo (from the matched guide channel if the lineup has none), `tvc-guide-stationid` if known, and `group-title` Local, National, Provider or File. The stream address is made from **Stream address for the M3U** in Settings › Schedules Direct & lineups (default `http://hdhomerun.local:5004/auto/v{number}`, for an HDHomeRun). Channels from a Gracenote-ID file keep their own address. Channels without a number are left out when the address needs `{number}`.
- **Export XMLTV**: `lineup.xml` (`lineup-2.xml` for tab 2), the channels with these ids, and the programmes of those found in your guides (fuzzy matches too) from the TV Guide's data, as of the last build.

**Make a guide** (for a Schedules Direct lineup in your account, or a Gracenote-ID file) adds a guide in Settings › Guides whose source is that lineup; press **Build now** there.

What is saved, for each tab: the zip code, distance, provider, the national-networks box, the channels you unticked, your numbers and your matches (tab 1 as `lineup_zip` and so on, tab 2 as `lineup_zip_2`; all are in backups). EPGarr keeps no lineup database of its own: lineups are fetched when the page is shown.

### Guides from Schedules Direct and Gracenote IDs

A guide whose source is `sd:<lineup id>` (e.g. `sd:USA-IL57303-X`) or `gn:<file in data/sources>` is downloaded from Schedules Direct when it is built: the lineup's stations (or the file's Gracenote station ids), their schedules for **Days to download** (Settings › Schedules Direct & lineups, 7 by default, 1 to 21) and the programmes' details. They are written as XMLTV into a temporary file in `data/cache`, which the build then reads like any other source and removes. Apart from the finished guide, only the artwork (below) is kept.

What it has: title, episode title, description, **cast and crew** (`<credits>`: director, actors with their characters, writers, producers, hosts, guests), genres plus Movie, Series or Sports, the date (the year of a film, the original air date of an episode), **season/episode numbers** (`xmltv_ns`, first, so media servers and the TV Guide use them) and `dd_progid`, New, Live, Premiere and Repeat (with the original air date in `<previously-shown>`), HD or 4K, subtitles, US TV and film ratings, and the show's or film's **artwork** (`<icon>`). Channel ids are call-sign style (`WGNTV.us`), with the channel number and the station's logo.

**Artwork.** Schedules Direct's pictures need your account to download, so media servers cannot fetch them themselves. EPGarr downloads one picture per show or film (a landscape picture for shows, a poster for films) into `data/sdart` and links it in the guide as `<address>/sdart/<file>`, which media servers can open without a login. `<address>` is **EPGarr's address for media servers** (Settings › Advanced › Address), or, when that is empty, the address you last opened EPGarr's pages at as an admin; until there is one the guide is built without artwork. Schedules Direct guides keep their own artwork, age ratings and descriptions even with **Look up every programme…** on: TMDB, TVmaze and TheSportsDB only fill in what Schedules Direct has not sent. Pictures are kept and used again: a build downloads at most 300 new ones, because Schedules Direct limits picture downloads a day (when the limit is reached the rest come with a later build). Pictures no guide has used for 30 days are removed by the [cache cleanup](#14-background-lookups).

A Gracenote-ID guide needs a Schedules Direct account too: Schedules Direct is where the programmes for those ids come from.

## 10. Settings

The sections are tabs across the top: **Guides** (your guides: see [Guides](#guides)), Artwork & info, Channel logos, Schedules Direct & lineups, Users, Backups, Display, Advanced. Guides is a page of its own with the same tabs on top; it has no Save bar, as each guide is saved by itself. Changes are saved with the **Save settings** bar that appears at the bottom as soon as something changed ("You have unsaved changes", with **Discard**). They apply from the next build. Saving also tests the internet connection, the TMDB key and the first guide's source (see Advanced).

### Artwork & info

| Setting | Default | Meaning |
|---|---|---|
| TMDB API key or read access token | none | v3 key or v4 token. Once saved only its last 4 characters are shown; leave the field empty to keep it, or tick **Remove the saved key**. |
| TheSportsDB API key | the free key `123` | Your own (paid) key has higher limits. Letters and digits. |
| Language | English (United States) | For titles, descriptions and genre names from TMDB |
| Rating country | United States | Whose age ratings to use |
| Keep looking up titles and sports matches in the background until all are done | on | See [Background lookups](#14-background-lookups) |
| Look up every programme and use what the services find, even when the source has its own poster or rating | on | Off: only what the source is missing is filled in. The source's own descriptions and categories are always kept. Guides from Schedules Direct always keep their own (as if off). |
| Add IMDb star ratings | on | e.g. 7.8/10, for titles with at least 50 votes. IMDb data is for personal, non-commercial use. |
| Add genres from the lookups | on | The match's genres as extra categories (see [Categories](#13-categories-groups)) |
| Programme details to fill in where the guide has none | all on | Cast and crew; Year; Running time; Season and episode number, and the episode title; The episode's own description; When the episode first aired; Wide picture, as a second image; Country and language. See [Programme details](#programme-details-from-the-services). |
| Use TVmaze | on | For series TMDB has no match or no poster for, groups nothing else gives, and the episode dates for NEW, REPEAT and PREMIERE |
| Use TheSportsDB | on | Posters for sports matches, and LIVE at their kick-off |

Titles already looked up are kept per language and rating country; changing either means looking them up again.

### Channel logos

| Setting | Default | Meaning |
|---|---|---|
| Fill in missing logos from tv-logos, then iptv-org | on | Logos in the source are always kept |
| Default logo country | United States | For channels whose id has no country |

### Schedules Direct & lineups

For [Local Lineup](#local-lineup) and guides from Schedules Direct. Over-the-air stations need nothing here.

| Setting | Default | Meaning |
|---|---|---|
| Schedules Direct username and password | none | An account at schedulesdirect.org (paid). Only the SHA-1 hash of the password is saved, as Schedules Direct asks; leave the field empty to keep it, or tick **Remove the saved account**. |
| Days to download | 7 | For guides from Schedules Direct, 1 to 21. |
| Stream address for the M3U | `http://hdhomerun.local:5004/auto/v{number}` | `{number}` is the channel number; also `{callsign}`, `{id}` (e.g. `WGNTV.us`), `{station}` (Gracenote id) and `{name}`. |

### Users

See [Users and logging in](#15-users-and-logging-in).

### Backups

See [Backups and restoring](#16-backups-and-restoring).

### Display

**Text and button size**: a slider from 80% to 140% in steps of 5%, with **Reset to 100%**. Text, buttons and spacing on every page change at once. It is kept in this browser (each browser and device has its own) and needs no Save. Viewers have no Settings, so they see the size set in their browser before, or 100%.

### Advanced

- **Program**: version and database version. **Check now** asks GitHub for the newest release at once. **Check GitHub for new versions** does so every hour and when someone logs in; only the version number is fetched.
- **System checks**: program, scheduler, data volume, and the result of the last connection tests.
- **Address**: **EPGarr's address for media servers**, e.g. `http://192.168.1.20:8080` (http or https, a name or IP address, a port and a path if needed; no `/` at the end). Guide addresses on the pages, logos you set and Schedules Direct artwork are linked with it. Empty (the default): the address the page is open at is used, and for artwork built on the schedule the address an admin last opened EPGarr at (the hint shows it). Set it when you open EPGarr at another address than your media server does (e.g. as `localhost`, or through a proxy). Logos set before the change keep their old address until set again.
- **Schedule**: **Rebuild guides every (hours)**, 12 by default, 0.5 to 168, for guides without a time of their own.
- **Allow LAN sources**: off by default. Off, sources are only downloaded from the internet: addresses of your own network or this server are refused, however they are written, also when a name or a redirect leads there. Turn it on if a source is a device at home. Restoring a backup never turns it on.
- **Largest guide source (GB)**: 4 by default, 1 to 64. A source whose download is larger stops with an error that names this setting; a gzipped one may unpack to twice this. Raise it for very large guides; they need more free space in `/data` while they are built (the download plus the guide file written from it) and more time (a download may take 10 minutes, or 150 seconds per GB above 4 GB).
- **Folders in the container**.

## 11. How a guide is built

The scheduler looks every minute which guides are due: those whose interval has passed since their last build started, and those whose build was cut short. A build cut short twice in a row is tried again after half an hour. Scheduled builds run in a process of their own.

**Build all guides now**, scheduled builds and the rebuild after background lookups build several guides at the same time: up to four, one per processor, at least two. A failing guide does not stop the others.

For each guide:

1. **Download** the source to `data/cache` (removed afterwards). Up to 4 GB by default (**Largest guide source** in Settings › Advanced); gzip is recognised by its contents; unpacked up to twice that. If nothing arrives for 60 seconds (no answer, or the download stops), the build gives up with "The provider sent no guide". The start of the download must look like XMLTV, plain or gzipped; an error page, JSON or an empty answer stops it at once, with what was sent instead. A guide that waits on its provider holds up only itself: the other guides are built meanwhile.
2. **Read** it once: channels, and which titles need a lookup.
3. **Channel logos**.
4. **Lookups**: what is already known is used at once. New titles are looked up for at most 2 minutes on TMDB and 1 minute on TVmaze, soonest on air first; the rest is left to the background lookups.
5. **Write** the new `.xml` and `.xml.gz` next to the old ones, which they replace only when complete.
6. **Store** the guide for the TV Guide page, about 20,000 programmes at a time, a few channels each, so the background lookups and other guides can save in between. A channel shows either its old or its new programmes while this runs, never none. When the guide's channel list changed, it is stored in one go instead.

If any step fails, or you cancel, the previous files stay. If you change a logo or a match while a build runs, the TV Guide keeps it and the next build puts it in the files.

## 12. Where the extras come from

### Channel logos

In this order: a logo **you set**, the **source's own**, **tv-logos**, **iptv-org**.

tv-logos is searched in the channel's country (the end of its id, like `BBCOne.uk`, else the guide's logo country) by name; then for the same name, if exactly one other country has it; then, in the channel's own country, for one that differs by a few letters at the end, if exactly one fits. Words such as HD and UHD are ignored. iptv-org is matched by channel id, then by name. The tv-logos list is refreshed weekly, the iptv-org lists daily. Logos are linked, not copied (except your own).

### TMDB

- Every title is searched once. A result counts only if its title or original title **equals** the programme's, apart from upper and lower case and punctuation.
- Programmes with an episode number match series only. A year in the source favours the film of that year.
- **Not looked up**: news and sports (they give mostly wrong matches) and filler such as "Paid Programming". Titles you identified yourself are always used. (With **Look up every programme…** off, also programmes that already have both a poster and an age rating.)
- What is found replaces the source's poster, age rating and IMDb star rating. A description, up to 300 characters, is added only where there is none: the source's own is always kept. With the setting off, all of this is only filled in where the source has nothing.
- Found titles are kept 90 days, titles not found 14 days. Then they are looked up again.
- About 35 requests a second for the whole program.

### TVmaze

For programmes with an episode number that TMDB has no match, or no poster, for. Poster (it replaces the source's), and a description if there is none; other programmes without a description get the summary of the show when its name is the title. Also for titles nothing gives a group: the show's type and genres give one (see [Categories](#13-categories-groups)). Kept 30 days (not found: 14). One guide at a time, about two requests a second.

**Episode dates.** For series whose programmes have a season and episode number, an episode title or (for titles known as TV shows) a description, the list of episodes with their titles, summaries, minutes and the time each first aired (one request per series), for the tags and the [episode details](#programme-details-from-the-services) (see [Tags](#tags-live-new-repeat)). Looked up **only in the background**, next to TMDB; when they are in, the guides are rebuilt at once (without waiting for TMDB; if a build is running then, as soon as it ends). Kept 7 days (series get new episodes; not found: 14). The first time this takes about half a second per series; the Log tab shows the progress ("Episode dates: …"). It needs **Keep looking up … in the background** on.

**Daily schedule.** TVmaze's schedule of each day the guides cover (from 2 days back to 14 ahead), for each country the guide's channels are in (up to 8) and streaming: one request per country and day, plus one for streaming, fetched during builds, asked for again after 6 hours for days still to come, removed 2 days after. For the NEW and REPEAT tags of programmes whose episode cannot be told (see [Tags](#tags-live-new-repeat)).

### Programme details from the services

What a TV provider's guide shows, added **only where the source has none** (also with **Look up every programme…** on), each with its own switch in Settings › Artwork & info:

| Detail | XMLTV | From |
|---|---|---|
| Cast and crew | `<credits>`: up to 5 `<actor>`, the `<director>`, and for series who created it as `<writer>` (XMLTV has no "creator") | TMDB (only when the source has no `<credits>` at all) |
| Year | `<date>2008</date>` | A film's release year. A series: the year the episode first aired when it is known, else the year the series started (TMDB, else TVmaze) |
| Running time | `<length units="minutes">47</length>` | The episode's minutes (TVmaze), a film's (TMDB), else a series' usual length (TVmaze, then TMDB) |
| Country and language | `<country>`, `<language>` | TMDB: the first production country and the original language, in English ("United States of America", "English") |
| Wide picture | a second `<icon>`, after the poster | TMDB's backdrop (1280 pixels wide). Only next to a poster (the source's or EPGarr's) |
| Season and episode | `<episode-num system="xmltv_ns">0.4.</episode-num>` and `<episode-num system="onscreen">S01E05</episode-num>` | The known episode (when the source has no season and episode number) |
| Episode title | `<sub-title>` | The known episode |
| The episode's own description | `<desc>` | The known episode's summary (up to 300 characters), before the show's |
| First aired | `<previously-shown start="20080120"/>` | The known episode's air date, where it was shown. Only on programmes that get REPEAT |

**The episode is known** when TVmaze's episode list for the series has it: by the source's season and episode number, else by the episode title, else by the description (see [Episode dates](#tvmaze)). That needs **Use TVmaze** and the background lookups on. Guides without episode numbers depend on the title or description match, so only part of their airings get episode details; the show-level details cover nearly every matched programme.

TMDB's cast, year and the like come from the same details request that gives the age rating (no extra requests), kept as long as the rest of the match. A build's details show how many of each were added (**Details added**).

### TheSportsDB

For programmes in the Sports group, titled like a match (with the setting off: only those without a poster, or without LIVE or REPEAT from the source, for the LIVE tag): `A vs B`, `A v B`, `A at B`, `A @ B`, also after a competition ("Premier League: Leeds v Fulham"). Looked up **only in the background**. Kept 3 days (not found: 14).

The free key allows few requests, and the site's connections hang at times, so EPGarr is patient: 10 seconds per request, one more try, a pause of 5 minutes after three failures in a row, and when told to slow down it goes down to one lookup every 15 seconds. Many matches can take hours the first time.

### IMDb

Star ratings come from IMDb's public ratings file, downloaded at most once a day. The IMDb id comes from the TMDB match (or your own match), so nothing is guessed by name. At least 50 votes.

## 13. Categories (groups)

Each programme gets one main category, unless it already has it: **Movie, Series, News, Weather, Sports, Kids, Music, Documentary**. The source's other categories are kept. The first of these that fits:

1. the source's own categories: one of the eight names (Weather before News when it has both), else the `[[category_rule]]` entries in `rules.toml`;
2. the match: genre (kids, documentary, news, music), then movie, series or sports;
3. a `[[keyword_rule]]` in `rules.toml` that fits the title;
4. the TVmaze show (with **Use TVmaze** on), when its name is the title or starts it: a news show named like a forecast is Weather; genre Children is Kids; type Documentary, News or Sports, or genre Sports or Music, gives that group; any other show is Series;
5. Series, if it has an episode number.

Titles that nothing gives a group are looked up on TVmaze (in the build, then in the background lookups), also when the source already has a poster and a rating. News, Weather, Sports and filler such as "Paid Programming" are never looked up. A build's details show how many groups came from TVmaze.

**Genres.** Next to the main group, a programme gets its match's genres as more `<category>` elements: TMDB's (Action, Comedy, Crime, Drama, Thriller, …; for series also "Sci-Fi & Fantasy", "Action & Adventure" and the like, as TMDB names them), and for series TVmaze's (also Medical, Legal, Espionage, Travel, Food, …). Genres the source already has and the main group are not added again, and a programme gets **at most 3** (TMDB's first, in TMDB's order). The names are in the **Language** set above, from TMDB's genre lists (fetched with a TMDB key, once a month); TVmaze's genres that TMDB also has get the same names, the others stay in English. Without a key, or until the lists are fetched, the names are English. Media servers show these as the programme's genres; the TV Guide shows them in a programme's details and in its Genre drop-down. Turn it off with **Add genres from the lookups** in Settings › Artwork & info. A build's details show how many were added.

Weather comes from the source's categories ("Weather", "Forecast", "Meteorology") and from title words such as weather, forecast, AccuWeather, WeatherNation and "storm tracker". TVmaze has no weather type, so it only helps for news shows named like a forecast.

A channel's group (the chips in the TV Guide) is the group most of its programmes have.

To change the rules, edit `data/rules.toml` (written there at the first start). It is read at the start of every build:

```toml
[[keyword_rule]]
group = "Music"
match = ["big film", "top 40"]
```

Rules match whole words, ignoring case and punctuation; they are tried from top to bottom, so put your own above the others.

When EPGarr is updated and your `rules.toml` is an unchanged copy of the old built-in rules, it is replaced with the new ones. One you edited is left alone; the log says so at the start. To add Weather to an edited one, put these above the News rules, and take "weather" out of the News rules:

```toml
[[category_rule]]
group = "Weather"
match = ["weather", "forecast", "meteorology"]

[[keyword_rule]]
group = "Weather"
match = ["weather", "forecast", "accuweather", "weathernation", "weatherscan", "weather channel", "storm tracker"]
```

(Put the keyword rule below the News keyword rule, so "News and Weather" stays News.)

## 14. Background lookups

They look up everything the builds left, without a time limit, and save as they go. TMDB (and TVmaze), TheSportsDB and the episode dates run side by side. They start by themselves, at most a minute after a build left something, and after a restart. When they found something new, the guides are rebuilt.

- **Pause** and **Start** on the Activity page. Pausing keeps all results.
- Failed lookups are tried again with growing pauses.
- A TheSportsDB run makes room after an hour, so new titles and posters get into the guides, then goes on.
- If the site cannot be reached or keeps refusing, it is left alone for half an hour.
- Without a TMDB key only TheSportsDB and the episode dates are looked up in the background; TVmaze shows are then only looked up during builds.
- With **Keep looking up …** off in Settings, they run only when you press Start.
- While guides are being stored the database can be busy. The lookups then wait and try again (after 5, 15, 30 and 60 seconds), keep what they find meanwhile and save it with the next ones; the log says so once, it is not an error. The IMDb ratings file is loaded the same way, in parts, and swapped in when complete.

**Cache cleanup.** Once a day, after a run of the background lookups, EPGarr removes what no guide has wanted for **30 days**:

| What | Removed when |
|---|---|
| TMDB titles, TVmaze shows, episode lists, TheSportsDB matches | No guide's last build asked for the title (or match) for 30 days. Guides that are off count: their titles stay. A deleted guide's titles start counting when it is deleted. |
| Schedules Direct pictures (`data/sdart`) | No guide links to the picture, and no build has used it for 30 days |
| IMDb ratings | Only with **Add IMDb star ratings** off. While it is on, the ratings are IMDb's whole file, replaced every day, so nothing is left over in them |

Always kept: the matches you made with **Identify** (and what TMDB and TVmaze saved for those titles), your channel logos and groups (Overrides), and your settings. A title removed and wanted again later is simply looked up again. The Activity **Log** shows each cleanup: "Cache cleanup: removed 12 TMDB titles, 3 TVmaze shows, …", then up to 10 names per kind. The database file does not shrink by itself; the space is reused for new entries.

## 15. Users and logging in

Settings › **Users**.

| Role | Can |
|---|---|
| Admin | everything |
| Viewer | see the TV Guide, search it, and copy a guide's address. Nothing can be changed. |

Add users, change passwords, make someone admin or viewer, disable, enable or delete them, and **Reset 2FA** (below). The **2FA** column shows each user's two-factor sign-in: App, Key, App, key, or Off. You cannot disable, delete or change the role of yourself, and the last active admin stays. A disabled or deleted user is out at once.

- Names: 2 to 32 letters, digits, dots, dashes or underscores; upper and lower case do not matter when logging in. Passwords: 8 to 72 characters.
- Changing a password ends that user's other sessions.
- A login lasts until 14 days without a visit, also across restarts and updates.
- After 8 wrong logins from one address (or 40 for one name) within 15 minutes, no more are accepted for a while.

### Two-factor sign-in

Every user (viewers too) can turn it on under **Your account** (click your name at the bottom of the menu). Admins also find it at the top of Settings › Users: **Set up two-factor sign-in** (or **Manage two-factor sign-in** once it is on), and **Set up** in their own row of the users table. Then the password alone is not enough: a second step follows on its own page. It has to be done within 5 minutes, with at most 5 wrong tries; then you log in again.

**Authenticator app (TOTP).** **Set up an authenticator app** shows a QR code and the key as text, for any app that makes 6-digit codes every 30 seconds (Google or Microsoft Authenticator, 1Password, Bitwarden, Aegis…). Enter a code to turn it on, or **Cancel** to stop without turning it on. A code works once; one 30 seconds early or late is accepted. Check the time on the phone if codes are refused.

**Backup codes.** Turning the app on makes 10 backup codes, shown once (**Copy** them). Each works once instead of a code. **New backup codes** (with your password) makes 10 new ones and the old ones stop working. **Turn off** (with your password) turns the app off.

**Security keys and passkeys (WebAuthn).** **Add a security key or passkey**: a USB or NFC key such as a YubiKey, or a passkey of Windows Hello, Touch ID, Android or iCloud Keychain. Give it a name; up to 10 per user; **Remove** takes one away. At login, **Use a security key or passkey** asks for it. Passkeys only work when EPGarr is opened by a **name with https** (behind a reverse proxy) or on `localhost`; browsers refuse them on an IP address or plain http, and the page says so up front, also where it does work. A key belongs to the name it was added on: opened by another name, add it again.

With both set up, either one will do at login.

**Lost phone or key:** an admin presses **Reset 2FA** for that user in Settings › Users; that user then logs in with the password only and can set it up again. If it is your own and you are the only admin: use a backup code, or stop the container, edit `data/users.json` and remove the `totp`, `backup_codes` and `passkeys` lines of your user, and start it again.

Backups hold the users with their two-factor settings (the authenticator key and the keys' public parts; backup codes as hashes): keep them private.

**Forgotten password, no other admin:** stop the container, delete `data/users.json`, start it again and open the pages at once: the first visitor creates a new account. Guides and settings stay; all other users are gone.

## 16. Backups and restoring

Settings › **Backups**. One is made every calendar day, always, shortly after midnight (or at start-up), and before every restore. **Back up now** makes one yourself.

- **Holds**: settings (with your keys, and the Schedules Direct password's hash), guides, your channel logos, your matches, users (with password hashes and two-factor settings).
- **Does not hold**: the guide files, looked-up titles and the log. They can be made again.
- **Daily backups to keep**: 5 by default, 1 to 30; the oldest go. Your own and those made before a restore are kept apart from these, the newest 30.
- They are in `data/backups` as `.json.gz`. **Download** one to keep it elsewhere. Keep them private.

**Restore** one from the list, or **Restore from a file…**. The present state is backed up first. Everything the backup holds replaces what is there; then build the guides. EPGarr only takes over what its pages would accept; a restored backup cannot turn on Allow LAN sources. A file may unpack to at most 256 MB.

**Moving to another server:** copy the whole `data` folder; or install fresh, create an account, and restore a downloaded backup.

## 17. Updating EPGarr

```bash
docker compose pull
docker compose up -d
```

The database is upgraded when the container starts; your data stays. Read "When you update" in [CHANGELOG.md](CHANGELOG.md). A build that was running starts again by itself. If a page looks odd afterwards, reload it with Ctrl+F5.

To stay on a version, use its number instead of `latest`. Going back to an older version is not supported once the database was upgraded; restore the `data` folder from before instead.

## 18. Behind a reverse proxy

Give EPGarr a host name of its own and proxy it to port 8080. Pass these headers:

| Header | Why |
|---|---|
| `Host` | The guide addresses shown in the pages use it |
| `X-Forwarded-Proto` | `https` in those addresses; the login cookie is then sent over https only |
| `X-Forwarded-For` | The visitor's address for the wrong-login limit (only believed from a proxy in your own network) |

Live updates use a WebSocket at `/api/live`. Most proxies pass it by themselves; for nginx:

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_read_timeout 1h;
    client_max_body_size 64m;
}
```

Without the WebSocket the pages still update, by asking every few seconds.

## 19. The data folder

| In `./data` | What |
|---|---|
| `epg.db` (and `-wal`, `-shm`) | The database: settings and keys, guides, lookups, build history, the TV Guide |
| `users.json`, `sessions.json`, `login-attempts.json` | Users, logins, failed logins |
| `rules.toml` | The category rules (edit this one) |
| `guides/` | The guide files and a status file for each guide |
| `logos/custom/` | Logos you set |
| `sdart/` | Artwork for Schedules Direct guides |
| `sources/` | Put guide files for EPGarr to read here, and Gracenote-ID files for Local Lineup |
| `backups/` | Backups |
| `logs/` | The log |
| `cache/` | Logo lists, the zip code list, the FCC stations' networks, and temporary files during builds |
| `check*.json`, `*_status.json`, `*.lock`, others | Test results, progress, and what is running |

The folder is private: it holds your keys and password hashes.

## 20. Logs

One log for everything: the Activity page, `docker logs epgarr`, and `data/logs/epgarr.log` show the same lines. The file keeps three old ones of 3 MB (12 MB in all). Page visits are not logged. On the Activity page the lines are coloured by what they say (see [Activity](#8-activity)). While several guides are built, each line starts with the guide's name, like `[us-locals]`. The last line of a build says how long it took and how much memory the builds used. Source addresses with passwords and your keys are never logged.

## 21. Security

- Every page needs a login. Open without one: guide files (`/guides/…`), logos (`/logos/…`), Schedules Direct artwork (`/sdart/…`) and the pages' style files, because media servers cannot log in. Anyone who can reach EPGarr and knows a guide's name can read that guide.
- The container runs as your `PUID`, not as root.
- Sources: no addresses in your own network unless you allow them, files only from `data/sources`.
- Only http(s) logo and poster links are passed on or shown.
- A strict Content-Security-Policy on every page; guide files opened in a browser cannot run anything.
- Passwords are stored as bcrypt hashes; forms are protected against other sites; the number of wrong logins is limited.
- Two-factor sign-in per user: an authenticator app with backup codes, or security keys and passkeys. Admins can reset it for a user.
- To reach EPGarr from the internet, put it behind a reverse proxy with https.
- **Set a channel logo from URL** lets an admin have the server fetch any address. Make only people you trust admins.
- The code is checked on GitHub with CodeQL code scanning on every change and weekly, and Dependabot watches the Rust crates, the Docker base image and the GitHub Actions for known vulnerabilities. Third-party GitHub Actions are pinned to exact commits.

**Found a security problem?** Please report it privately, not in a public issue: see [SECURITY.md](SECURITY.md).

What EPGarr itself contacts: your sources; TMDB, TVmaze, TheSportsDB; IMDb's ratings file; tv-logos and iptv-org on GitHub; the public guide sites when you open that tab; GitHub for the newest release; for Local Lineup the Census Bureau (zip code list), the FCC (stations) and, with an account, Schedules Direct (lineups and their guides). Posters and logos are loaded by your browser from where they are.

## 22. Limits and times at a glance

| | |
|---|---|
| Source | 4 GB downloaded, 8 GB unpacked (setting: 1 to 64 GB, unpacked twice that); download time 10 minutes, or 150 seconds per GB above 4 GB; it stops after 60 seconds without data |
| Guide name / days to keep / rebuild interval | 60 characters / 60 days / 0.5 to 168 hours |
| Guides built at the same time | up to 4 (one per processor, at least 2) |
| Lookups during a build | TMDB 2 minutes, TVmaze 1 minute per guide |
| Kept: TMDB | found 90 days, not found 14 |
| Kept: TVmaze | found 30 days, not found 14 |
| Kept: episode dates | found 7 days, not found 14 |
| Kept: TheSportsDB | found 3 days, not found 14 |
| Logo lists | tv-logos 7 days, iptv-org 1 day |
| IMDb ratings file | 1 day |
| Cache cleanup | once a day; removes what no guide wanted for 30 days |
| Busy database | a save waits up to 1 minute, then the lookups try again after 5, 15, 30 and 60 seconds; guides are stored 20,000 programmes at a time |
| Public guide lists | 12 hours |
| Channel logo | 2 MB, 32 to 4096 pixels, stored at up to 512 |
| Daily backups | 5 (1 to 30), others 30 |
| Log | 12 MB |
| Login | 14 days without a visit |
| New version check | hourly, at login, and Check now |
| Local Lineup | lineup kept in memory 1 hour; FCC networks 30 days; zip code list 1 year |
| Schedules Direct guides | 1 to 21 days (7) |
| Two-factor step | 5 minutes, 5 wrong tries; 10 backup codes; up to 10 keys per user |

## 23. Problems and answers

| Problem | What to do |
|---|---|
| A build failed | The reason is on the guide's card, in Last builds (click the line) and in the log. The previous guide stays in use. |
| "That address is on a private network" | Turn on **Allow LAN sources** in Settings › Advanced. |
| "The provider sent no guide" | The provider did not send XMLTV. The rest of the message says what happened: an HTTP error such as 404 (the address is wrong or the guide is gone), nothing arriving for 60 seconds (the provider is down or overloaded; the next build tries again), a web page (often a wrong address, user name or password), JSON, or an empty answer. Open the address in a browser, or use **Test source** on the guide's card. |
| "is it really XMLTV?" | The address gives an XMLTV file with no channels or programmes in it. Open it in a browser. |
| No posters | Check the TMDB key in Settings › Advanced › System checks, and Activity › Found by service. Lookups may still be running. |
| A wrong poster or a missing one | TV Guide › the programme › **Identify**. |
| A wrong logo | TV Guide › click the channel's logo. |
| TheSportsDB is slow or says "request limit reached" | Normal with the free key; it goes on by itself. |
| "the database is busy (a guide is being saved)" in the log | Normal while large guides are saved: the background lookups wait and try again (after 5, 15, 30 and 60 seconds) and keep what they found meanwhile. Nothing is lost. |
| "database is locked" as an error | The database stayed busy for several minutes. If it keeps coming, check that only one EPGarr uses the data folder, and that the data folder is on a local disk (not a network share). |
| The media server shows old data | It refreshes on its own schedule; refresh its guide there. After renaming a guide, change the address. |
| Addresses show the wrong name or `http` | The proxy does not pass `Host` and `X-Forwarded-Proto`. |
| Live is orange | No WebSocket through the proxy; see [Behind a reverse proxy](#18-behind-a-reverse-proxy). |
| "The form expired" | Reload the page and try again. |
| "attempt to write a readonly database", "not writable" | `./data` must be writable for `PUID`:`PGID`. |
| The container does not start: "PUID and PGID must be numbers" | Give both as numbers. |
| "the build was ended by the system; was there enough memory?" | The machine ran out of memory. Give it more, or build fewer large guides. |
| Too many failed attempts | Wait 15 minutes. |
| Authenticator codes are refused | The phone's clock is off: set it to automatic time. Or use a backup code. |
| "Security keys and passkeys need …" | Open EPGarr by its name over https (reverse proxy), or on `localhost`. |
| Local Lineup: "not a zip code with people living in it" | Use a zip code nearby; P.O.-box-only zip codes have no area. |
| Local Lineup shows few or no stations | Try a larger distance. The FCC lists licensed transmitters only; subchannels are not listed. |
| "Schedules Direct: … (code …)" | The account's message, e.g. a wrong password or an expired subscription. Check it at schedulesdirect.org. |
| Scheduler "not running" | Restart the container. |
| Garbled letters | The source is not UTF-8. |

Reporting a problem: the version, what you did, and the log lines around it. Check them for private addresses first.

## 24. Command line

Not needed in daily use. In the container (`docker exec epgarr epg-loader …`):

| Command | What it does |
|---|---|
| `build [--guide <name>]` | Build every guide that is on, or one (its address name, e.g. `us-locals`) |
| `check [--guide <name>]` | Test internet, TMDB key and source; prints JSON |
| `enrich` | The background lookups, now |
| `migrate` | Create or upgrade the database |
| `info` | Version and database version |
| `serve` | The pages and the scheduler (what the container runs) |
| `watch` | The scheduler without the pages |

`docker exec` runs as root; add `-u <PUID>:<PGID>` so new files belong to you:

```bash
docker exec -u 1000:1000 epgarr epg-loader build --guide us-locals
```

Options: `--dry-run` (write no guide files and record no build), `--no-tmdb` (no TMDB requests; what is known already is used). Environment: `TMDB_API_KEY` overrides the saved key in builds and lookups; `EPGARR_LISTEN` changes the address inside the container (default `0.0.0.0:80`; keep port 80, the container's health check asks there. For another port on the host change the first number in `ports:`).

How the program is put together is in [epg-loader/README.md](epg-loader/README.md).

## 25. License

EPGarr is free software under the [GNU General Public License, version 3 or later](LICENSE). You may use it, change it and share it. If you share a changed version, or images built from it, its source code must be shared under the same license.
