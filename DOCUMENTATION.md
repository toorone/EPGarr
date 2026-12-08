# EPGarr documentation

How to install, use and look after EPGarr, page by page and setting by setting.

_This document describes EPGarr **0.14.2**. It is updated with every release; what changed in each one is in [CHANGELOG.md](CHANGELOG.md)._

## Contents

1. [What EPGarr does](#1-what-epgarr-does)
2. [Install](#2-install)
3. [First start](#3-first-start)
4. [Add a guide to your media server](#4-add-a-guide-to-your-media-server)
5. [The pages](#5-the-pages)
6. [Dashboard](#6-dashboard)
7. [TV Guide](#7-tv-guide)
8. [Activity](#8-activity)
9. [Guides](#9-guides)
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

---

## 1. What EPGarr does

A **guide source** is an XMLTV file somewhere on the internet (or on your server): a list of TV channels and what is on. EPGarr reads your sources on a schedule, matches every programme it can with the services below, and offers the result at an address of its own for your media server.

It adds:

| What | From |
|---|---|
| Channel logos | tv-logos, then iptv-org |
| Posters, age ratings, descriptions | TMDB, then TVmaze for series |
| Posters for sports matches | TheSportsDB |
| Star ratings | IMDb |
| One main category for each programme | the source itself, TMDB, or the title |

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

Image tags: `latest` is the newest release, and every release has its number, e.g. `ghcr.io/toorone/epgarr:0.14.2`.

**Memory and disk.** Builds read and write a guide one programme at a time, so memory depends little on its size. GitHub builds a test guide of 5,000 channels and 450,000 programmes in a container limited to 320 MB on every change. Several large guides at the same time need more; the log says how much the builds used. While a guide is built it needs about as much free space in `./data` as its `.xml` file is large.

## 3. First start

1. **Create your account.** The first person to open the pages makes the first account, an admin. Do this right after installing.
2. **Get started** then shows on the Dashboard with three steps. It stays until there is a guide and the key step is done:
   1. **Add your first guide**: see [Guides](#9-guides).
   2. **Keys for artwork and info** (optional): a TMDB key (free) and, if you have one, your own TheSportsDB key. Each field has a button to the site where you get it. **Skip** ends this step; keys can be added later in Settings › Artwork & info.
   3. **Build it and add it to your media server.**
3. Press **Build now** on the guide's card in Settings › Guides. Follow it on the Activity page.

Without a TMDB key a guide still gets channel logos, TVmaze, TheSportsDB and categories. IMDb star ratings need a match from TMDB (or one you made yourself).

## 4. Add a guide to your media server

Each guide has two addresses with the same contents:

```
http://<server>:8080/guides/<name>.xml
http://<server>:8080/guides/<name>.xml.gz
```

Copy one from the Dashboard, from the guide's card in Settings › Guides, or with **Copy address** in the TV Guide. The **XML | GZ** switch changes which one is shown.

In Emby, Plex, Jellyfin or another program that reads XMLTV, add an **XMLTV guide source** with that address. The menu names are the server's own. No login is needed for guide files and logos, so the server can fetch them.

Notes:

- Map your tuner's channels to the guide's channels in the media server if it does not do so itself.
- For the category mapping use the category names as they are: `Movie`, `Series`, `News`, `Sports`, `Kids`, `Music`, `Documentary`.
- The media server fetches the guide on its own schedule; a change shows there after its next refresh.
- Logos you uploaded are served by EPGarr, at the address the pages were opened with when you saved them. If that address changes, set them again.

## 5. The pages

The menu on the left: **Dashboard**, **TV Guide**, **Activity**, **Settings** (it opens on its first section, Guides). Viewers only have the TV Guide.

- The **Activity** entry lights up while something runs.
- Above your name: the **version** (it links to the changelog) and **Live**. When a newer release is out, the version turns into "v… available".
- **Live** shows how the page is kept up to date: green = at once over a WebSocket, orange = by asking every few seconds, red = no connection, trying again.
- Next to your name: log out.

Pages update by themselves. They wait while you type, have a dialog open or drag something.

## 6. Dashboard

- **The bar at the top**: guides (and how many are on), channels, programmes, how many programmes have a poster and how many channels a logo. Hover for the exact numbers.
- **Get started**, until it is done.
- **Your guides**: name and status, when each was updated and will be next, channels, and its address with **XML | GZ** and **Copy**. **Manage guides** opens Settings › Guides, where guides are built and changed.
- **Last builds**: one line per guide, replaced by each build. Click a line for everything recorded: where logos came from, what was added, TMDB figures, file sizes, warnings and errors.
  - Logos, Posters and Groups are totals for the whole guide that came from EPGarr. A green **+** or orange **−** is the change since the build before.
  - If the last build did not succeed, you see its result, with the numbers of the guide in use.

A guide's status is the same everywhere:

| Status | Meaning |
|---|---|
| In progress | It is being built now. |
| Up to date | The last build succeeded. |
| Not built yet | It has never been built. |
| Last build failed | The previous guide file stays in use. The reason is on its card and in Last builds. |
| Off | Not built on the schedule. Its file stays as it is. |

Results in Last builds: **OK**, **Failed**, **Cancelled** (you stopped it), **Interrupted** (cut short by a restart or update; it is built again by itself), **In progress**.

## 7. TV Guide

The guide as it was built, channel by channel.

| Control | What it does |
|---|---|
| ‹ day › | The day before and after |
| Now | Today, at the present time (the red line) |
| Group chips (All, Kids, News, …) | Only channels of that group |
| Guide name | Choose another guide. **+ Add guide…** for admins. The last one is remembered. |
| Copy address | The guide's address for a media server |
| Channels / Programmes | What the search box searches |
| Search box | **Channels** filters the list as you type. **Programmes** lists programmes that are on or still to come, by title or subtitle (50 at most); choose one to go there. The × or Esc clears it. |
| A–Z button (top left corner) | Sort: channel name, source order, or group |
| Arrow button (bottom right) | Back to the top |

Your place, day and group are remembered for 30 minutes when you go to another page and back. Programmes that ended more than a day ago are not shown.

### Tags: Live, New, Repeat…

When the source says so, a programme shows small tags before its title:

| Tag | When the source has |
|---|---|
| **LIVE** (red) | `<live/>` |
| **NEW** (green) | `<new/>` |
| **PREMIERE** (green) | `<premiere>` |
| **REPEAT** (grey) | `<previously-shown>` (not shown together with NEW) |
| **LAST CHANCE** (orange) | `<last-chance>` |

The details also show **HD** or **4K** (from `<video><quality>`) and **CC** (from `<subtitles>`). Hover a programme to see its tags too. Sources that do not mark their programmes get no tags. The guide files are not changed: these come from the source and stay in it.

### Programme details

Click a programme: poster, title, tags, episode, time, channel, age rating, IMDb stars, categories, description, and on which service it was found. Esc or × closes it.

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

- **Background lookups** (top): what they are doing, **Start** and **Pause**, progress in titles with an estimate of the time left, and below it the progress of TheSportsDB matches. Paused lookups stay paused until you press Start.
- **Cards**: titles in the TMDB cache, matched, not found; series found on TVmaze; matches found on TheSportsDB; titles still to look up; titles skipped (news, sports, filler).
- **Found by service**: for your sources, TMDB, TVmaze, TheSportsDB, IMDb and your own matches:
  - on the left, titles asked, found, not found and waiting;
  - on the right, how many programmes got a poster, age rating, star rating or description from it, as of each guide's last build (guides that are on). A "–" means it does not apply, or that a guide has not been built since 0.13.4.
  - Below, the titles themselves, per service, **Found** or **Not found**, with a filter. The first 60 are shown.
- **Recently looked up**: the latest 20 TMDB lookups.
- **Guide build**: **Build all guides now**, or **Cancel** while something runs; and for each guide its status, last update, channels and **Build now**. Cancelling keeps the previous guide files and everything looked up so far.
- **Log**: the end of EPGarr's log, live, in colour: errors red, warnings orange (also cancelled and slowed-down lookups), finished steps green, starts blue, the heading of each guide's build bold white; the time is grey, the guide's name purple and service names blue.

## 9. Guides

Settings › **Guides**. Every guide has its own source and settings, and is its own file.

### Add or edit a guide

**+ Add guide**, or the pencil on a card.

| Field | Meaning |
|---|---|
| Name | Up to 60 characters, and unique. The address is made from it: `US Locals!` becomes `guides/us-locals.xml`. |
| Source address | An http(s) address of an XMLTV file, plain or gzipped, or a file on the server (below). **Test source** downloads it and says how many channels and programmes it has. |
| Public guides | Free guides from epgshare01, iptv-epg.org and epg.guru. Choose a site, filter, and click one: its address is filled in. Ones you already use are marked. |
| Days to keep | Leaves out programmes that start later than this many days from now. Empty or 0 keeps everything; at most 60. |
| Rebuild every (hours) | 0.5 to 168. Empty uses the default in Settings › Schedule. |
| Logo country | Used for channels whose id does not end in a country (like `.us`). Default: the one in Settings › Channel logos. |
| Build this guide on the schedule | Off: it is neither built on the schedule nor with Build all. |

The same source cannot be used by two guides (`http`/`https`, upper and lower case and `.gz` make no difference).

**Files on the server**: put an `.xml` or `.gz` file in `./data/sources` and use `/data/sources/<file>` as the source. No other place is read.

**Addresses in your own network** (and the server itself) are refused unless **Allow LAN sources** is on in Settings › Advanced.

### A guide's card

- The eye opens it in the TV Guide, the pencil edits it.
- **⋯**: **Test source**, **Turn off** / **Turn on**, **Delete**. Deleting removes its guide files too. The only guide cannot be deleted, only turned off.
- **Build now** builds just this guide. It is not available while a build runs or the guide is off.
- Drag a card by its grip (or use the arrow keys on it) to change the order. It shows with two or more guides.

### Renaming

A new name means a new address. The form warns you before saving. The old address keeps working until the next build; then the new file is there and the old one is removed. Change the address in your media server.

## 10. Settings

Changes are saved with the **Save settings** bar that appears at the bottom. They apply from the next build. Saving also tests the internet connection, the TMDB key and the first guide's source (see Advanced).

### Artwork & info

| Setting | Default | Meaning |
|---|---|---|
| TMDB API key or read access token | none | v3 key or v4 token. Once saved only its last 4 characters are shown; leave the field empty to keep it, or tick **Remove the saved key**. |
| TheSportsDB API key | the free key `123` | Your own (paid) key has higher limits. Letters and digits. |
| Language | English (United States) | For titles and descriptions from TMDB |
| Rating country | United States | Whose age ratings to use |
| Keep looking up titles and sports matches in the background until all are done | on | See [Background lookups](#14-background-lookups) |
| Look up every programme and use what the services find, even when the source has its own poster or rating | on | Off: only what the source is missing is filled in. The source's own descriptions and categories are always kept. |
| Add IMDb star ratings | on | e.g. 7.8/10, for titles with at least 50 votes. IMDb data is for personal, non-commercial use. |
| Use TVmaze | on | For series TMDB has no match or no poster for |
| Use TheSportsDB | on | Posters for sports matches |

Titles already looked up are kept per language and rating country; changing either means looking them up again.

### Channel logos

| Setting | Default | Meaning |
|---|---|---|
| Fill in missing logos from tv-logos, then iptv-org | on | Logos in the source are always kept |
| Default logo country | United States | For channels whose id has no country |

### Schedule

**Rebuild every (hours)**: 12 by default, 0.5 to 168, for guides without a time of their own.

### Users

See [Users and logging in](#15-users-and-logging-in).

### Backups

See [Backups and restoring](#16-backups-and-restoring).

### Advanced

- **Program**: version and database version. **Check now** asks GitHub for the newest release at once. **Check GitHub for new versions** does so every hour and when someone logs in; only the version number is fetched.
- **System checks**: program, scheduler, data volume, and the result of the last connection tests.
- **Allow LAN sources**: off by default. Off, sources are only downloaded from the internet: addresses of your own network or this server are refused, however they are written, also when a name or a redirect leads there. Turn it on if a source is a device at home. Restoring a backup never turns it on.
- **Folders in the container**.

## 11. How a guide is built

The scheduler looks every minute which guides are due: those whose interval has passed since their last build started, and those whose build was cut short. A build cut short twice in a row is tried again after half an hour. Scheduled builds run in a process of their own.

**Build all guides now**, scheduled builds and the rebuild after background lookups build several guides at the same time: up to four, one per processor, at least two. A failing guide does not stop the others.

For each guide:

1. **Download** the source to `data/cache` (removed afterwards). Up to 4 GB; gzip is recognised by its contents; up to 8 GB unpacked.
2. **Read** it once: channels, and which titles need a lookup.
3. **Channel logos**.
4. **Lookups**: what is already known is used at once. New titles are looked up for at most 2 minutes on TMDB and 1 minute on TVmaze, soonest on air first; the rest is left to the background lookups.
5. **Write** the new `.xml` and `.xml.gz` next to the old ones, which they replace only when complete.
6. **Store** the guide for the TV Guide page.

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

For programmes with an episode number that TMDB has no match, or no poster, for. Poster (it replaces the source's), and a description if there is none. Kept 30 days (not found: 14). One guide at a time, about two requests a second.

### TheSportsDB

For programmes in the Sports group, titled like a match (with the setting off: only those without a poster): `A vs B`, `A v B`, `A at B`, `A @ B`, also after a competition ("Premier League: Leeds v Fulham"). Looked up **only in the background**. Kept 3 days (not found: 14).

The free key allows few requests, and the site's connections hang at times, so EPGarr is patient: 10 seconds per request, one more try, a pause of 5 minutes after three failures in a row, and when told to slow down it goes down to one lookup every 15 seconds. Many matches can take hours the first time.

### IMDb

Star ratings come from IMDb's public ratings file, downloaded at most once a day. The IMDb id comes from the TMDB match (or your own match), so nothing is guessed by name. At least 50 votes.

## 13. Categories (groups)

Each programme gets one main category, unless it already has it: **Movie, Series, News, Sports, Kids, Music, Documentary**. The source's other categories are kept. The first of these that fits:

1. the source's own categories: one of the seven names, else the `[[category_rule]]` entries in `rules.toml`;
2. the match: genre (kids, documentary, news, music), then movie, series or sports;
3. a `[[keyword_rule]]` in `rules.toml` that fits the title;
4. Series, if it has an episode number.

A channel's group (the chips in the TV Guide) is the group most of its programmes have.

To change the rules, edit `data/rules.toml` (written there at the first start). It is read at the start of every build:

```toml
[[keyword_rule]]
group = "Music"
match = ["big film", "top 40"]
```

Rules match whole words, ignoring case and punctuation; they are tried from top to bottom, so put your own above the others.

## 14. Background lookups

They look up everything the builds left, without a time limit, and save as they go. TMDB (and TVmaze) and TheSportsDB run side by side. They start by themselves, at most a minute after a build left something, and after a restart. When they found something new, the guides are rebuilt.

- **Pause** and **Start** on the Activity page. Pausing keeps all results.
- Failed lookups are tried again with growing pauses.
- A TheSportsDB run makes room after an hour, so new titles and posters get into the guides, then goes on.
- If the site cannot be reached or keeps refusing, it is left alone for half an hour.
- Without a TMDB key only TheSportsDB is looked up in the background.
- With **Keep looking up …** off in Settings, they run only when you press Start.

## 15. Users and logging in

Settings › **Users**.

| Role | Can |
|---|---|
| Admin | everything |
| Viewer | see the TV Guide, search it, and copy a guide's address. Nothing can be changed. |

Add users, change passwords, make someone admin or viewer, disable, enable or delete them. You cannot disable, delete or change the role of yourself, and the last active admin stays. A disabled or deleted user is out at once.

- Names: 2 to 32 letters, digits, dots, dashes or underscores; upper and lower case do not matter when logging in. Passwords: 8 to 72 characters.
- Changing a password ends that user's other sessions.
- A login lasts until 14 days without a visit, also across restarts and updates.
- After 8 wrong logins from one address (or 40 for one name) within 15 minutes, no more are accepted for a while.

**Forgotten password, no other admin:** stop the container, delete `data/users.json`, start it again and open the pages at once: the first visitor creates a new account. Guides and settings stay; all other users are gone.

## 16. Backups and restoring

Settings › **Backups**. One is made every calendar day, always, shortly after midnight (or at start-up), and before every restore. **Back up now** makes one yourself.

- **Holds**: settings (with your keys), guides, your channel logos, your matches, users (with password hashes).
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
| `sources/` | Put guide files for EPGarr to read here |
| `backups/` | Backups |
| `logs/` | The log |
| `cache/` | Logo lists, and temporary files during builds |
| `check*.json`, `*_status.json`, `*.lock`, others | Test results, progress, and what is running |

The folder is private: it holds your keys and password hashes.

## 20. Logs

One log for everything: the Activity page, `docker logs epgarr`, and `data/logs/epgarr.log` show the same lines. The file keeps three old ones of 3 MB (12 MB in all). Page visits are not logged. On the Activity page the lines are coloured by what they say (see [Activity](#8-activity)). While several guides are built, each line starts with the guide's name, like `[us-locals]`. The last line of a build says how long it took and how much memory the builds used. Source addresses with passwords and your keys are never logged.

## 21. Security

- Every page needs a login. Open without one: guide files (`/guides/…`), logos (`/logos/…`) and the pages' style files, because media servers cannot log in. Anyone who can reach EPGarr and knows a guide's name can read that guide.
- The container runs as your `PUID`, not as root.
- Sources: no addresses in your own network unless you allow them, files only from `data/sources`.
- Only http(s) logo and poster links are passed on or shown.
- A strict Content-Security-Policy on every page; guide files opened in a browser cannot run anything.
- Passwords are stored as bcrypt hashes; forms are protected against other sites; the number of wrong logins is limited.
- To reach EPGarr from the internet, put it behind a reverse proxy with https.
- **Set a channel logo from URL** lets an admin have the server fetch any address. Make only people you trust admins.

What EPGarr itself contacts: your sources; TMDB, TVmaze, TheSportsDB; IMDb's ratings file; tv-logos and iptv-org on GitHub; the public guide sites when you open that tab; GitHub for the newest release. Posters and logos are loaded by your browser from where they are.

## 22. Limits and times at a glance

| | |
|---|---|
| Source | 4 GB downloaded, 8 GB unpacked |
| Guide name / days to keep / rebuild interval | 60 characters / 60 days / 0.5 to 168 hours |
| Guides built at the same time | up to 4 (one per processor, at least 2) |
| Lookups during a build | TMDB 2 minutes, TVmaze 1 minute per guide |
| Kept: TMDB | found 90 days, not found 14 |
| Kept: TVmaze | found 30 days, not found 14 |
| Kept: TheSportsDB | found 3 days, not found 14 |
| Logo lists | tv-logos 7 days, iptv-org 1 day |
| IMDb ratings file | 1 day |
| Public guide lists | 12 hours |
| Channel logo | 2 MB, 32 to 4096 pixels, stored at up to 512 |
| Daily backups | 5 (1 to 30), others 30 |
| Log | 12 MB |
| Login | 14 days without a visit |
| New version check | hourly, at login, and Check now |

## 23. Problems and answers

| Problem | What to do |
|---|---|
| A build failed | The reason is on the guide's card, in Last builds (click the line) and in the log. The previous guide stays in use. |
| "That address is on a private network" | Turn on **Allow LAN sources** in Settings › Advanced. |
| "is it really XMLTV?" | The address gives something else, often a web page or an error. Open it in a browser. |
| No posters | Check the TMDB key in Settings › Advanced › System checks, and Activity › Found by service. Lookups may still be running. |
| A wrong poster or a missing one | TV Guide › the programme › **Identify**. |
| A wrong logo | TV Guide › click the channel's logo. |
| TheSportsDB is slow or says "request limit reached" | Normal with the free key; it goes on by itself. |
| The media server shows old data | It refreshes on its own schedule; refresh its guide there. After renaming a guide, change the address. |
| Addresses show the wrong name or `http` | The proxy does not pass `Host` and `X-Forwarded-Proto`. |
| Live is orange | No WebSocket through the proxy; see [Behind a reverse proxy](#18-behind-a-reverse-proxy). |
| "The form expired" | Reload the page and try again. |
| "attempt to write a readonly database", "not writable" | `./data` must be writable for `PUID`:`PGID`. |
| The container does not start: "PUID and PGID must be numbers" | Give both as numbers. |
| "the build was ended by the system; was there enough memory?" | The machine ran out of memory. Give it more, or build fewer large guides. |
| Too many failed attempts | Wait 15 minutes. |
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
