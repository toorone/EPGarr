# EPGarr

<img width="1909" height="996" alt="image" src="https://github.com/user-attachments/assets/d3510ebb-d484-457c-b0d2-5db0366900be" />

**EPGarr builds better TV guides for Plex, Emby, Jellyfin and any app that reads XMLTV.**

Point it at one or more XMLTV guide sources, or let it make a guide of the channels in your zip code, and it fills in what they're missing: channel logos, show posters, ratings, descriptions and a genre for each programme. Your media server gets one clean guide link per guide, rebuilt on a schedule.

Everything is set up in the web page: guides, your local lineups, users, backups, and a TV Guide you can browse. It runs as a single Docker container, with nothing else to install.

## What it does

- **Guides** (in Settings): any XMLTV source (a web address, a file, or a free public guide picked from a list), each its own guide with its own schedule. A tag on each card says where it comes from.
- **Local Lineup**: the channels at a zip code. Over-the-air stations come free from the FCC; cable and satellite lineups (Xfinity, Spectrum, DIRECTV, DISH…) come from a **Schedules Direct** account. One tab per lineup, as many as your account allows. Renumber channels, export an M3U for your tuner, and **Make a guide** of it.
- **Schedules Direct guides**: schedules, cast and crew, season and episode, first-aired date and Schedules Direct's own artwork, kept as they are.
- **TV Guide**: the menu entry holds **XML Lineup** and **Local Lineup**. XML Lineup browses every guide by channel and time, with posters, tags (Live, New, Repeat…), details, cast and the date it first aired. Admins can pick the right title for a programme and set channel logos.
- **Activity**: in tabs: **Lookups** (progress, and what each service found), **Builds** (build all or one guide, cancel) and **Log** (live, in colour).
- **Users and security**: admins and viewers (TV Guide only), two-factor sign-in with an authenticator app, security keys or passkeys. A padlock next to your name shows whether it is on (green) or still to set up (yellow).
- **Backups**: daily, restorable from the page.

**📖 [Documentation](DOCUMENTATION.md)**: every page, setting and function explained, from installing to fixing problems. [What changed in each version](CHANGELOG.md).

## Install

The image is published on GitHub as `ghcr.io/toorone/epgarr:latest` (every push to `main` updates it).

```bash
docker pull ghcr.io/toorone/epgarr:latest
```

Make a folder for EPGarr with this `docker-compose.yml` in it, and start it:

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

```bash
docker compose up -d
```

Without Compose, the same in one command:

```bash
docker run -d --name epgarr --restart unless-stopped --log-opt max-size=10m --log-opt max-file=3 -p 8080:80 -e TZ=America/New_York -e PUID=1000 -e PGID=1000 -v "$PWD/data:/data" ghcr.io/toorone/epgarr:latest
```

Open `http://<server>:8080` and create your account. **Get started** on the Dashboard walks you through it: add a guide (**Add a guide** for an XMLTV source, or **Local Lineup** for your local channels, under **TV Guide** in the menu), optionally a free TMDB key, then **Build now**. Each guide's address (e.g. `http://<server>:8080/guides/us-locals.xml`, or `.xml.gz`) goes into your media server as an XMLTV guide source.

Everything that matters is in `./data`. The program runs as its own `epgarr` user with the ids you give in `PUID` and `PGID` (default 1000:1000), so the files in `./data` belong to you on the host. Run `id` on the host to see your ids.

If your media server reaches EPGarr at another address than your browser does (you open it as `localhost`, or through a proxy), set that address in **Settings › Advanced › Address**. Guide addresses, logos you set and Schedules Direct artwork are linked with it.

## Sources

A guide's source is one of:

- an http(s) address of an XMLTV file, plain or gzipped;
- a free public guide (epgshare01, iptv-epg.org, epg.guru), picked in **Add guide › Public guides**;
- an `.xml` / `.gz` file you put in `./data/sources` (address: `/data/sources/guide.xml`);
- a **Schedules Direct** lineup in your account (`sd:<lineup>`), picked in **Add guide** or made on **Local Lineup**. Add the account in **Settings › Schedules Direct & lineups** (a paid subscription at [schedulesdirect.org](https://www.schedulesdirect.org/)).

Addresses in your own network or on the server are refused, also after a redirect, unless **Allow LAN sources** is on in Settings › Advanced.

## Where the extras come from

- **Channel logos:** tv-logos and iptv-org
- **Local channels:** the FCC (over the air) and Schedules Direct (cable and satellite, your own account)
- **Posters, ratings and descriptions:** TMDB and TVmaze; Schedules Direct guides bring their own
- **Sports posters:** TheSportsDB
- **NEW / REPEAT / PREMIERE / LIVE / HD tags** the source leaves out: from episode air dates and the daily schedule (TVmaze) and match kick-off times (TheSportsDB)
- **Star ratings:** IMDb
- **Genres, cast and crew, year, running time, country and language, wide pictures:** TMDB and TVmaze, where the guide has none
- **Episode numbers, titles, summaries and first airing** the source leaves out: TVmaze's episode lists

## Users

Settings › Users: **admins** can change everything; **viewers** only get the TV Guide (read-only, with a button to copy a guide's address for their media server).

Each user can turn on **two-factor sign-in** in **Your account** (bottom left): an authenticator app with backup codes, or security keys and passkeys. Security keys and passkeys only work over https (e.g. behind a reverse proxy) or on `localhost`; the authenticator app works everywhere. An admin can reset it for a user who lost their phone.

## Update

```bash
docker compose pull
docker compose up -d
```

(Without Compose: `docker pull ghcr.io/toorone/epgarr:latest`, then remove the container and run the `docker run` line again.)

The database is upgraded automatically when the container starts. Your data in `./data` stays. Read [CHANGELOG.md](CHANGELOG.md) for what changed and anything to do when updating.

To build the image yourself instead: clone the repository and run `docker build -t ghcr.io/toorone/epgarr:latest .` in it.

## Behind a reverse proxy

Proxy to port 8080. Pass `Host` and `X-Forwarded-Proto` so the guide addresses shown in the pages use your public URL, or set it once in Settings › Advanced › Address. Over https you can also use security keys and passkeys.

The pages update live over a WebSocket (`/api/live`). Most proxies pass it by themselves; in nginx add to the location:

```nginx
proxy_http_version 1.1;
proxy_set_header Upgrade $http_upgrade;
proxy_set_header Connection "upgrade";
proxy_read_timeout 1h;
```

Without it the pages still update, by asking every few seconds.

## Backups

Settings › Backups makes a backup every day and before every restore (settings, guides, overrides, users, custom logos) in `./data/backups`. The newest 5 daily ones are kept; you can choose 1 to 30. Download one to keep a copy elsewhere. Backup files contain your TMDB key and password hashes: keep them private.

## Logs and problems

- `docker logs epgarr`: the program (page requests are not logged; scheduled guide builds and background lookups are).
- Settings › Advanced › System checks: program, scheduler, data volume and connection tests.
- `./data/logs/epgarr.log`: the same lines, also on Activity › Log (3 old files are kept, 12 MB in all).

The program itself is described in [epg-loader/README.md](epg-loader/README.md). Every change is listed in [CHANGELOG.md](CHANGELOG.md).
