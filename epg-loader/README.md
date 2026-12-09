# epg-loader

The program inside the EPGarr container: the web pages, the schedule, the builds and the lookups.

How to install and use EPGarr, and how builds, lookups and categories work, is in [DOCUMENTATION.md](../DOCUMENTATION.md). This page is about the program itself.

## How it fits together

| In the container | What |
|---|---|
| `/app/assets` | The pages' style sheet, scripts and icon. The pages themselves are built into the program. |
| `/usr/local/bin/epg-loader` | This program, built into the image. |
| `/data` (the volume) | `epg.db` (settings including the TMDB key, guides, overrides, TMDB cache, run history), `users.json`, `backups/`, `logs/`, `cache/`, `rules.toml`, the guide files in `guides/`, custom logos in `logos/custom/`, your own source files in `sources/` and Schedules Direct artwork in `sdart/`. |

The container runs `epg-loader serve`: the web pages on port 80 (`EPGARR_LISTEN`), plus the schedule, which rebuilds each guide when its interval has passed and resumes the background lookups. Builds and tests started from the pages run as child processes of the program. The program is given `EPG_LOADER_DIR=/data` and `EPG_OUTPUT_DIR=/data`; guide files are served from `/data/guides/` and custom logos from `/data/logos/`.

`epg.db` is SQLite in WAL mode with a busy timeout, so the pages and a running build can use it at the same time. The TMDB key is never written to the status files, the logs or the guide files, and the pages only show its last 4 characters.

## Commands

```
epg-loader --data-dir DIR [--output-dir DIR] [--dry-run] [--no-tmdb] [--guide SLUG] <command>

  build     build once (the default)
  serve     the web pages and the schedule (what the container runs)
  enrich    the background lookups, now
  watch     the schedule only, without the pages
  migrate   create or upgrade epg.db and write rules.toml
  check     test internet, the TMDB key and the source URL; prints JSON
  info      print version and expected schema version as JSON

  --data-dir / EPG_LOADER_DIR     the data folder (required)
  --output-dir / EPG_OUTPUT_DIR   where guides/ and logos/ go (default: the data folder)
  --guide SLUG                    build or check one guide only
  --listen / EPGARR_LISTEN        serve: address to listen on (default 0.0.0.0:80)
  --assets / EPGARR_ASSETS        serve: page assets folder (default /app/assets)
  --dry-run                       write no output and record no run
  --no-tmdb                       make no TMDB requests (cached results still used)
```

`build` builds every enabled guide, several at the same time; one failing source does not stop the others. `TMDB_API_KEY` overrides the saved key.

## Files in this folder

| File | Purpose |
|---|---|
| `src/main.rs` | CLI, build pipeline, schedule, lock, status and run history |
| `src/web/` | The web pages: login and users, two-factor sign-in (`mfa.rs`: TOTP, backup codes, WebAuthn), Dashboard, Guides, Local Lineup, TV Guide, Activity, Settings, backups, channel logo uploads |
| `src/lineup.rs` | Local lineups: FCC stations, national networks, Gracenote-ID files, the Schedules Direct client, `sd:`/`gn:` guide sources, matching, M3U |
| `src/db.rs` | epg.db schema, migrations, settings, overrides, runs |
| `src/checks.rs` | `check` command (connection and source tests) |
| `src/xmltv.rs` | Streaming parse and pass-through rewrite (quick-xml) |
| `src/logos.rs` | iptv-org logo matching by channel id or display name |
| `src/tmdb.rs` | TMDB search, ratings, cache, rate limiting |
| `src/imdb.rs`, `tvmaze.rs`, `sportsdb.rs`, `tvlogos.rs` | IMDb ratings, TVmaze, TheSportsDB, tv-logos |
| `src/enrich.rs` | Background lookups |
| `src/groups.rs` | Group selection and `rules.toml` |
| `src/source.rs` | Download, gzip detection by magic bytes; `sd:` and `gn:` sources are written by `lineup.rs` |
| `src/config.rs`, `timeutil.rs`, `output.rs` | Settings, XMLTV dates, atomic writes |
| `rules.toml` | Default category rules, built in and copied to the data folder |
| `tests/sample.xml` | Sample XMLTV for the unit tests |

## Tests

```bash
cargo test --locked
```
