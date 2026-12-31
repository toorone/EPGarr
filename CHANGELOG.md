# Changelog

Every change to EPGarr is written down here, newest first. Each release lists
what was added, changed, fixed and removed, and anything you must do when you
update.

## 0.15.29 — 2026-12-31: a missing guide fails fast

### Changed
- **A provider that sends no guide fails fast.** If nothing arrives for 60
  seconds (no answer, or a download that stops), the build gives up instead
  of waiting up to 10 minutes. The start of what was downloaded must look
  like XMLTV, plain or gzipped; an error page, JSON, a broken gzip file or
  an empty answer now stops the build at once. The guide's card says
  **"The provider sent no guide"** and what was sent instead, e.g. "(HTTP
  404 Not Found)", "nothing arrived for 60 seconds" or "it sent a web page
  instead (often a wrong address, user name or password)". **Test source**
  says the same. A file in `/data/sources` that is not XMLTV says "The file
  is not a guide".
- A guide that waits on its provider holds up only itself: the other guides
  in the same build go on and finish meanwhile, and the build ends at the
  latest 60 seconds after the provider stops sending.

### Fixed
- **A guide whose source is not found no longer looks stuck.** Settings ›
  Guides did not follow builds as they ran: after Build now, the button
  stayed greyed out and the card kept its old status until you reloaded the
  page. It now updates by itself when a build starts and ends, like the
  Dashboard and Activity pages.
- A new guide whose first build failed (a source that answers "404 Not
  Found", an unknown address) showed "Not built yet" with no reason. It now
  shows **Last build failed** with the error on its card, on the Dashboard
  and on the Activity page. A first build that you cancelled still shows
  "Not built yet".

## 0.15.28 — 2026-12-15: guides larger than 4 GB

### Added
- **Largest guide source** in Settings › Advanced › Sources: how large a
  guide's source may be, from 1 to 64 GB. The default stays 4 GB (8 GB
  unpacked); a gzipped source may unpack to twice the setting. A source that
  is too large now says which setting to raise. Larger limits also give the
  download more time: 10 minutes as before, or 150 seconds per GB above
  4 GB. Guide files in `/data/sources` follow the same limit.

## 0.15.27 — 2026-12-11: tags for every guide, no more "database is locked"

### Added
- **NEW / REPEAT from TVmaze's daily schedule**, for guides with no episode
  numbers or episode titles (such as privateiptvaccess, where no programme
  got a tag). Builds fetch TVmaze's schedule for each guide day: US broadcast
  and cable (`/schedule?country=US`) and streaming (`/schedule/web`). A
  programme whose title is a scheduled show, airing within 4 hours of its
  airtime, gets NEW (PREMIERE for S01E01); any other airing of a series
  TVmaze knows gets REPEAT (not News, Sports or Weather, which only get NEW,
  and never films). When the episode itself is known (number, episode title
  or description), that still decides. On the privateiptvaccess guide this
  tagged 12,432 programmes in one build (6,811 NEW, 5,621 REPEAT), before any
  episode lists were looked up. The build details show it under Tags added
  as "From TVmaze's daily schedule".
- **More tags, for every guide.** All of these work for any guide you add,
  not only privateiptvaccess, and only where the source has no tag of its own:
  - **PREMIERE** for every season's first episode (S04E01 too, not only
    S01E01), from the schedule and from the episode lists. Not for shows whose
    seasons are years (talk and award shows) nor news and sports.
  - **LIVE** for sports and live news at their scheduled airtime (within 90
    minutes): daily news and morning shows such as Today, Good Morning America
    or Meet the Press; not weekly evening magazines such as 60 Minutes or
    Dateline, which are taped.
  - **LIVE** for titles that say so: "Live: College Basketball", "Golf (Live)".
  - **HD** / **4K** from the channel's name ("BBC One HD", "Sky NewsHD"),
    written into the guide file as `<video><quality>`.
  On privateiptvaccess one build now adds 6,811 NEW, 5,621 REPEAT, 16
  PREMIERE, 2,106 LIVE and 748 HD. The build details show HD / 4K under Tags
  added. LAST CHANCE and CC still only come from the source.
- **Tags for every programme that can have one**, in every guide. Where the
  source has none:
  - **REPEAT for every series TMDB or TVmaze knows**, unless the daily
    schedule or the episode match says NEW (also on days the schedule does not
    cover).
  - **Schedules for every country the guide's channels are in** (from the
    channel ids: `bbcone.uk` is GB, `WGNTV.us` is US), up to 8 countries with
    at least 1% of the channels, plus the guide's own country. privateiptvaccess
    now gets US, GB, CA, DE, IN, MX, PL and PT.
  - **News: LIVE at its regular airtime, REPEAT for later replays the same
    day.** With the schedule: at the scheduled airtime LIVE, other airings that
    day REPEAT. Without it: the title's first airing on that channel that day
    is LIVE, later ones REPEAT. Rolling news (the same title 6 or more times a
    day on a channel, like BBC News) is LIVE each time.
  - **Matches: LIVE at their airtime without TheSportsDB.** A Sports
    programme titled like a match ("Leeds v Fulham", "Lakers vs Celtics",
    "Live: …") is LIVE at its first airing in the guide (and within an hour of
    it on other channels), REPEAT later. TheSportsDB still decides where it
    found the match.
  - **Films: PREMIERE for 30 days from TMDB's release date.** TMDB's release
    date is now kept; films from this year and last are looked up on TMDB once
    more to get it (one request each), the others keep what they have.
  - **Filler** (Paid Programming, To Be Announced, …) gets no tags at all.
  - The build details' Tags added starts with **Programmes tagged**: the share
    of programmes with LIVE, NEW, REPEAT or PREMIERE (their own or added).

### Changed
- **The episode-dates rebuild no longer waits for TMDB when a build is
  running.** When the background episode lookups were done while a guide was
  being built, the rebuild with their tags was left until the TMDB lookups
  finished, which can take hours after an update. It now starts as soon as
  the running build ends.

### Fixed
- **"error: saving the TMDB cache: database is locked"** when the background
  lookups saved while guides were being built (right after an update, when
  every guide rebuilds and every title is looked up again). Three changes:
  - **Saves wait their turn.** Every save now takes the database's write lock
    at its start. Before, a save that had read anything first failed at once
    when a build wrote in between, without waiting at all. The wait is now up
    to a minute (was 15 seconds).
  - **Background saves try again instead of failing.** TMDB, TVmaze, episode
    dates, TheSportsDB, genre names, IMDb ratings and the cache cleanup: when
    the database stays busy, they wait 5, 15, 30 and 60 seconds and try again.
    Results found in the meantime are kept and saved with the next ones. The
    log gets one plain line ("TMDB cache: the database is busy (a guide is
    being saved); kept, saved with the next ones", then "saved; nothing was
    lost"), not an error.
  - **Builds hold the database for seconds, not minutes.** A guide's
    programmes are written about 20,000 at a time, a few channels per
    transaction, so lookups and other guides get in between. Each channel
    shows either its old or its new programmes, never none. When the guide's
    channel list changed, it is still written in one go, so no channel shows
    another's programmes. The IMDb ratings (over a million) are loaded 50,000
    at a time into a new table and swapped in at the end; the old ones stay in
    use until then. And the clean-up of the database's write-ahead file after
    a build no longer holds off every writer until all readers are done; the
    file is cut back to 64 MB after each checkpoint instead.

## 0.15.26 — 2026-12-11: provider-style details, genres, cache cleanup

### Fixed
- **Tags from episode dates came late.** The guides were only rebuilt with
  them after the whole background lookup run, including every TMDB title,
  which can take hours. They are now rebuilt as soon as the episode dates
  are in.
- **Episode numbers written as "S3 E2"** (with a space, or in small letters,
  as many sources write them on screen) are now read, so those programmes
  get NEW and REPEAT too. Before, only "S03E02" was.
- **No LIVE for matches looked up before 0.15.25.** Their saved TheSportsDB
  results had no kick-off times and were kept for days. They are now looked
  up again once (in the background, at TheSportsDB's slow pace).

### When you update
- The 30 days of the cache cleanup start with the update: nothing is
  removed before then.
- The TMDB titles already found are looked up once more, for their cast,
  year, running time, country, language and wide picture (with your key,
  within each build's time budget and in the background; two requests per
  title). Titles you identified on TMDB yourself are updated 50 per build.
- The TVmaze shows and the episode lists are fetched once more, for the
  year, running time, episode titles and summaries.
- Series whose programmes already have NEW or REPEAT from the source now
  get their episode list too (for the episode's title and summary).
- The episode dates are fetched once more, now with the episode titles and
  summary words (in the background, about half a second per series). They
  take more room in `epg.db`: roughly 100 bytes per episode.
- The TVmaze shows already found are looked up once more, for their type.
- `rules.toml` in the data folder is replaced with the new built-in rules
  (with Weather) if you never edited it. An edited one is left alone: add
  the Weather rules from the documentation yourself, and take "weather"
  out of the News rules.

### Added
- **The programme details a TV provider shows**, each only where the source
  has none:
  - **Cast and crew** (`<credits>`): the top 5 actors, the director and, for
    series, who created it (as writer: XMLTV has no "creator"), from TMDB.
  - **Year** (`<date>`): a film's release year; for a series the year the
    episode first aired when the episode is known, else the year it started.
  - **Running time** (`<length>`): the episode's or the film's minutes, from
    TVmaze and TMDB.
  - **Country and language** (`<country>`, `<language>`), from TMDB, in English.
  - **Wide picture** (TMDB's backdrop) as a second `<icon>`, after the poster.
  - For series whose episode is known (by its number, its title or its
    description, from TVmaze's episode list): the **season and episode
    number** (`<episode-num>`, both xmltv_ns and onscreen "S01E05"), the
    **episode title** (`<sub-title>`), the **episode's own summary** as the
    description, and **when it first aired** (`<previously-shown
    start="20080120">` on a repeat).
  - Each has its own switch in Settings › Artwork & info › **Programme
    details to fill in where the guide has none** (all on).
  - A build's details: **Details added**, per kind.
  - The TV Guide's details panel shows the year, running time, country,
    language and the wide picture, and the episode number, title, first
    airing and cast as before.
- **Genres as extra categories.** Next to the main group (which stays as it
  is), each programme gets its match's genres as more `<category>` elements:
  TMDB's (Thriller, Crime, Comedy, …), and TVmaze's for series (also
  Medical, Legal, Travel and the like). Genres the source already has, and
  the main group, are not added again; at most 3 per programme (TMDB's
  first). TMDB's names are in the language set
  in Settings (its genre lists, fetched once a month); TVmaze's genres that
  TMDB also has use the same names, the others stay in English. Media
  servers show them as the programme's genres. Switch: Settings › Artwork &
  info › **Add genres from the lookups** (on).
- **A Genre drop-down in the TV Guide**, next to the group chips: the
  guide's 40 most common genres (the source's own included), with how many
  programmes have each. One picked shows only the channels with such a
  programme that day, and greys out their other programmes. It works
  together with a group chip and the channel search. On screens narrower
  than about 1600 pixels the groups and the drop-down get a line of their
  own under the days and the search.
- **Cache cleanup.** Once a day, with the background lookups, what the
  lookups saved for titles no guide has wanted for 30 days is removed:
  TMDB titles, TVmaze shows, episode lists and TheSportsDB matches. So are
  Schedules Direct pictures no guide has used for 30 days. With IMDb star
  ratings off, the copy of IMDb's ratings goes too (while they are on, it is
  IMDb's whole file, replaced every day). Matches you made with Identify
  and your channel logos and groups are always kept. The Activity log says
  what was removed ("Cache cleanup: …", with up to 10 names per kind).
- A build's details: **Genres added**.
- **Groups from TVmaze.** A programme that gets no group from the source's
  categories, TMDB or the title words now takes one from its TVmaze show:
  type News → News, Sports → Sports, Documentary → Documentary, genre
  Children → Kids, Music → Music, any other show → Series. Only when the
  show's name is the title (or starts it, like "Dateline" for "Dateline
  NBC"). Titles without a group are now looked up on TVmaze too, also when
  the source already gives them a poster and a rating.
- **Weather group**, with its own colour and filter chip in the TV Guide and
  its own line in a build's details. From the source's "Weather" or
  "Forecast" categories, title words (weather, forecast, AccuWeather,
  WeatherNation, …) and TVmaze news shows named like a forecast. Weather
  programmes are not looked up on TMDB, as news isn't.
- A build's details: **Groups from TVmaze**.
- **NEW / REPEAT / PREMIERE by description.** A programme with neither an
  episode number nor an episode title is matched by its description against
  TVmaze's episode summaries: the episode sharing the most telling words
  (at least three, and twice as many as any other episode) is the one. Words
  in many episodes, such as the main characters' names, don't count. On
  25 series from a real guide about 1 in 3 descriptions found an episode;
  where the description also named the episode, about 19 in 20 were right.
  Only titles TMDB or TVmaze know as a TV show are looked up for this.
  A description that starts with "S02 E07" counts as that episode number.
- **Descriptions from TVmaze for any show.** A programme without a
  description now gets the summary of the TVmaze show named like it, not
  only programmes with an episode number.
- **NEW / REPEAT / PREMIERE by episode title.** A programme without a season
  and episode number but with an episode title (`<sub-title>`) is matched to
  the episode of that name in TVmaze's list for the series, then tagged as
  usual. Only titles exactly one episode of the series has are used (not
  "Part 1" shared by several). Series are now looked up when their
  programmes have either an episode number or an episode title.
- Activity › Builds › a build's details: **Tags added** (NEW, REPEAT,
  PREMIERE, LIVE), next to the posters and ratings.

## 0.15.25 — 2026-12-10: tags from the lookups

### Added
- **NEW, REPEAT and PREMIERE from episode air dates.** When the source does not
  mark a programme but it has a season and episode number, EPGarr asks
  TVmaze when that episode first aired: airing then (within 4 hours) is
  **NEW**, later is **REPEAT**, and a new S01E01 is also a **PREMIERE**. One
  request per series, in the background lookups, kept 7 days.
- **LIVE for sports matches.** A match found on TheSportsDB whose kick-off
  falls in the programme (up to 2 hours in) is **LIVE**. A replay at another
  time gets nothing.
- These tags show in the TV Guide and are written into the guide files
  (`<new/>`, `<previously-shown/>`, `<premiere/>`, `<live/>`), so media
  servers see them too. Builds log how many were added.

### Changed
- Tags from the source always win: a programme that already says Live, New,
  Repeat or Premiere is left as it is.
- TheSportsDB is now also asked about matches that have a poster but no
  LIVE or REPEAT from the source (for the LIVE tag).
- The background lookups run without a TMDB key too (TheSportsDB and the
  episode dates).
- Settings › Artwork & info: the TVmaze and TheSportsDB switches say what
  they are now used for.

### When you update
- The database gets two new tables and a column (done by itself). The tags
  appear after the background lookups have run and the guides were rebuilt,
  which happens by itself.

## 0.15.24 — 2026-12-10: Add Guide tile, several tags

### Changed
- **Settings › Guides:** the bar at the top (the "Guides" heading and the
  **+ Add guide** button) is gone. Adding a guide is now an empty tile with a
  big **+ Add Guide** after the last guide card. It stays last when you
  reorder guides.
- **TV Guide tags:** checked that a programme shows all its tags together,
  e.g. **LIVE** and **NEW**, or **PREMIERE**, **NEW** and **LAST CHANCE**. A
  test now covers a live, new premiere from Schedules Direct. The
  documentation says so.

## 0.15.23 — 2026-12-10: security fixes

### Fixed
- **Security keys and passkeys (RSA):** the RSA library is updated to 0.10,
  which closes the "Marvin Attack" timing advisory (RUSTSEC-2023-0071 /
  CVE-2023-49092). EPGarr only checks RS256 signatures with public keys, so
  it was not exposed, but the alert is gone and a new test checks RS256
  signatures.
- **Channel logo preview:** the preview in the Channel logo dialog only shows
  picture addresses (http/https, a picked file, an image data: address or
  one on this server). Anything else, such as a `javascript:` address typed
  into From URL, is not loaded. (Code scanning alert.)

### Changed
- The GitHub build pins its third-party actions (Rust toolchain, Rust cache,
  Docker Buildx, login and build-push) to exact commits, so a moved tag
  cannot change the build. Dependabot still proposes their updates.

## 0.15.22 — 2026-12-10: Your guides off the Dashboard

### Removed
- The **Your guides** list on the Dashboard: it repeated Settings › Guides,
  where each guide's card has its status, address and Copy. The Dashboard
  is now the numbers, Get started (until done) and Last builds.

## 0.15.21 — 2026-12-10: two-factor padlock next to your name

### Changed
- The two-factor reminder banner on the Dashboard is replaced by a padlock
  next to your name in the menu: **yellow** while two-factor sign-in still
  needs setting up, **green** when it is on. Pointing at it says what to do;
  clicking it opens Your account. Every user sees their own, viewers too.

## 0.15.20 — 2026-12-10: Last builds first on the Dashboard

### Changed
- Dashboard: **Last builds** now comes right under the numbers at the top,
  above **Your guides**, so the build results are the first thing you see.

## 0.15.19 — 2026-12-10: text size moves to Settings › Display

### Changed
- The text and button size slider is now in a new **Settings › Display**
  tab instead of behind Aa in the menu. It works as before: 80% to 140%,
  Reset to 100%, kept in this browser, no Save needed.

## 0.15.18 — 2026-12-10: text and button size

### Added
- **Aa** in the menu, next to your name: a slider that makes text and
  buttons smaller or larger (80% to 140%), with Reset to 100%. It is kept
  in your browser and applies to every page, for admins and viewers.

### Fixed
- Dashboard: the two-factor reminder wraps properly on phones.

## 0.15.17 — 2026-12-10: more depth

### Changed
- Drop shadows: cards, tiles, tabs and the menu now stand off the page
  (deeper shadows, a faint light edge on top, guide cards lift a little on
  hover), in the dark and the light look.
- Light look: the source tags on guide cards are easier to read.

## 0.15.16 — 2026-12-10: Guides moves into Settings

### Changed
- Guides is now the first tab of **Settings** (Settings › Guides) instead of
  an entry in the menu. The menu is Dashboard, TV Guide ›, Activity,
  Settings. The page and its address (`/guides`) are as before; links and
  messages point to Settings › Guides.

## 0.15.15 — 2026-12-10: TV Guide menu as you described it

### Changed
- Menu: Dashboard, **TV Guide ›**, **Guides**, Activity, Settings.
  - **TV Guide** has the arrow and list: **XML Lineup** (the guide grid of
    your built guides) and **Local Lineup** (the zip code page, moved here).
  - **Guides** is a plain entry again and opens the XML Guides page (add,
    edit, build), its old name back.
- On phones and tablets a tap on TV Guide opens its list (tap outside to
  close it); the tabs at the top of those pages are gone.

## 0.15.14 — 2026-12-10: XML Lineup and Local Lineup under TV Guide

### Changed
- The menu is now Dashboard, TV Guide, Activity, Settings. Pointing at
  **TV Guide** opens a list with **TV Guide**, **XML Lineup** and **Local
  Lineup**; there is no separate Guides entry any more. On phones, tabs at
  the top of these three pages switch between them.
- "XML Guides" is now called **XML Lineup** everywhere.

## 0.15.13 — 2026-12-09: README brought up to date

### Changed
- The README (the GitHub page) describes what is new since 0.13: Local
  Lineup and Schedules Direct, the Address setting, Activity's tabs,
  two-factor sign-in and the Get started steps. No change to the program.

## 0.15.12 — 2026-12-09: menu order, two-factor reminder

### Changed
- The menu on the left is now Dashboard, TV Guide, Guides, Activity,
  Settings (Guides above Activity).
- Your account › Security keys and passkeys says up front that they only
  work over https (e.g. behind a reverse proxy) or on localhost.

### Added
- Dashboard: a small reminder to turn on two-factor sign-in, linking to Your
  account, until the admin who is logged in has it on.

## 0.15.11 — 2026-12-09: tidier Activity, Settings and guide cards

### Changed
- Activity has three tabs: **Lookups**, **Builds** and **Log**, instead of
  one long page. The tab stays in the address, and Build now and Cancel come
  back to Builds.
- Settings › Lineups is now **Schedules Direct & lineups**.
- XML Guides: every card has a tag saying where the guide comes from
  (Schedules Direct, Gracenote IDs, epgshare01, iptv-epg.org, epg.guru, Web
  address or Your file); the line under it shows the lineup id or file name.

## 0.15.10 — 2026-12-09: EPGarr's address, Schedules Direct keeps its artwork

### Added
- Settings › Advanced › **Address**: EPGarr's address for media servers
  (e.g. http://192.168.1.20:8080). Guide addresses, logos you set and
  Schedules Direct artwork use it, so opening EPGarr as localhost or through
  a proxy no longer gives your media server links it cannot reach. Empty
  works as before.

### Changed
- Guides from Schedules Direct keep their own artwork, age ratings and
  descriptions even with "Look up every programme" on; the services only
  fill the gaps.
- Dashboard › Get started also offers Local Lineup (your local channels,
  Schedules Direct) as a way to add the first guide, and says the TMDB key is
  optional for Schedules Direct guides.

## 0.15.9 — 2026-12-09: lineup tabs, Schedules Direct in Activity

### Added
- Local Lineup: **a tab per lineup**, as many as your Schedules Direct
  account may hold (it says how many; 4 without an account). Each tab has its
  own zip code, provider, ticks, numbers, matches and exports, and shows its
  provider and zip code. **Clear this lineup** empties a tab. Your current
  lineup is tab 1.
- Activity › Found by service: a **Schedules Direct** row (titles in the
  guides made from it, and how many programmes got artwork, an age rating and
  a description from it) and a Schedules Direct tab with those titles.

### Changed
- Local Lineup is tidier: once a tab is set up, Area and Provider fold into
  one line (zip code · provider · distance) with **Change** to open them.

### Fixed
- Restoring a backup kept no matches or channel numbers from Local Lineup.

## 0.15.8 — 2026-12-09: Schedules Direct details in the TV Guide and the guide files

### Added
- Guides from Schedules Direct now have the **cast and crew** (director,
  actors with their characters, writers, producers, hosts) and the show's or
  film's **artwork** in the guide file, for your media server. The pictures
  are downloaded once into data/sdart and served by EPGarr at /sdart/…, since
  Schedules Direct's own picture links need your account (at most 300 new
  pictures a build, because of Schedules Direct's daily limit).
- TV Guide: the programme details show **First aired** and the **cast and
  crew**, from any guide that has them.

### Changed
- Season and episode numbers (S04E07) are shown even when a guide lists
  another numbering first, and Schedules Direct guides now list season and
  episode first, so media servers use them.

## 0.15.7 — 2026-12-09: Schedules Direct in Add a guide

### Added
- Guides › Add a guide › Public guides: **Schedules Direct** is now one of the
  sites. It lists the lineups in your Schedules Direct account; click one to
  make a guide from it. Without an account it tells you where to add one.

## 0.15.6 — 2026-12-09: Cancel while setting up the authenticator app

### Fixed
- Your account: **Cancel** while setting up the authenticator app said the
  code was not right instead of cancelling. It now stops the setup.

## 0.15.5 — 2026-12-09: faster Local Lineup, your own channel numbers

### Added
- Local Lineup: **type your own channel number** in the No. column, also for
  channels that have none (e.g. the national networks). It is used in the M3U
  and XMLTV; empty it to go back to the lineup's number.

### Changed
- Local Lineup is **much faster**: matching against your guides uses an index,
  and the Match dialog searches your guides' channels as you type instead of
  putting all of them in the page (with a 12,000-channel guide the page went
  from 2.9 MB to 35 KB, and from 0.6 to 0.15 seconds).
- Ticks, numbers, Confirm, Undo and Match are **saved at once without
  reloading the page**; the row and the totals change in place. The Save
  choices button is gone.
- Area is one row across the top (zip code, distance, national networks, Find
  providers), with Provider under it.

## 0.15.4 — 2026-12-09: why cable and satellite need Schedules Direct

### Changed
- Local Lineup: without a Schedules Direct account, the Provider step says
  plainly that cable and satellite lineups need one (they are Gracenote's, and
  there is no free source EPGarr may use), with **Sign up at Schedules Direct**
  and **Add your account**. Over the air and the national networks stay free.

## 0.15.3 — 2026-12-09: match channels by hand, license

### Added
- Local Lineup: **match channels by hand**. **Confirm** a fuzzy match, or
  **Match…** / **Change** to choose the right channel from a searchable list
  of your guides' channels (or "None of my guides has it"); **Undo** goes back
  to the automatic match. Your matches show as **Matched by you**, count as
  found and are used by the XMLTV export.
- EPGarr is now licensed under the **GNU GPL, version 3 or later** (the
  LICENSE file). You may use, change and share it; changed versions that are
  shared must stay open source under the same license.

### Changed
- Local Lineup: tidier spacing; the Area and Provider cards are the same
  height with their buttons at the bottom, and each row's match and buttons
  are lined up.

### Fixed
- Fuzzy matches only compare whole words: KELO-TV was matched to
  Nickelodeon.

## 0.15.2 — 2026-12-09: menu, Local Lineup and Settings tidied up

### Changed
- **Local Lineup** goes in three steps: **1 · Area** (zip code, distance,
  national networks) and **2 · Provider** side by side, then **3 ·
  Channels**. The providers at the zip code are a list with **Search
  providers**; the channels have totals, a search box and All / Found / Fuzzy
  / Not found.
- The XML Guides and Local Lineup pages no longer have tabs at the top: the
  menu's Guides flyout has them. On phones, which have no flyout, the tabs
  stay.
- **Settings** uses the whole width of the page, and its tabs fill the bar.
- The **Schedule** tab is gone: **Rebuild guides every (hours)** is now in
  Settings › Advanced.
- Settings › Users shows **your own two-factor sign-in** at the top, with
  **Set up two-factor sign-in** (or Manage); your row in the table has a
  **Set up** link too.

### Fixed
- On the TV Guide, the Guides flyout in the menu was hidden behind the guide.

## 0.15.1 — 2026-12-09: security policy and code scanning

### Added
- **SECURITY.md**: which versions get fixes and how to report a security
  problem privately (GitHub's private vulnerability reporting).
- **CodeQL code scanning** of the Rust program, the pages' JavaScript and the
  GitHub workflows, on every change and weekly.
- **Dependabot** for the Rust crates, the Docker base image and the GitHub
  Actions.

### Changed
- The build workflow's token only gets the permissions each step needs.

## 0.15.0 — 2026-12-09: Local Lineup, two-factor sign-in

### Added
- **Local Lineup** (Guides › Local Lineup): enter a US zip code and see the
  channels there.
  - Over-the-air stations near the zip code, from the FCC's public station
    data (network and channel number included), within 25 to 100 miles.
  - Optionally a list of well-known national networks.
  - Exact cable, satellite and antenna lineups from a **Schedules Direct**
    account, and lineups from a **Gracenote-ID file** you put in
    `data/sources` (M3U with `tvc-guide-stationid`, or CSV).
  - Each channel shows whether it is **found** in one of your guides, a
    **fuzzy match**, or **not found**.
  - **Export M3U** and **Export XMLTV** for the ticked channels, with
    call-sign style ids like `WGNTV.us`. The M3U's stream address is a
    template (an HDHomeRun's by default).
  - **Make a guide** from a Schedules Direct lineup or a Gracenote-ID file:
    the guide (source `sd:<lineup>` or `gn:<file>`) is downloaded from
    Schedules Direct each time it is built. Nothing from Schedules Direct or
    Gracenote is stored by EPGarr: no lineup database, only your choices.
- Settings › **Lineups**: the Schedules Direct account (only the password's
  hash is saved), days to download, and the M3U stream address.
- **Two-factor sign-in**, per user, under **Your account** (click your name in
  the menu): an authenticator app (QR code, 10 backup codes) and/or security
  keys and passkeys (WebAuthn). Admins can **Reset 2FA** for a user in
  Settings › Users, which also shows who has it on.
- **Your account** page: change your own password (viewers too).

### Changed
- The menu has **Guides**, with an arrow and a flyout to its right: **XML
  Guides** (the guides page, moved out of Settings) and **Local Lineup**.
- Settings: the sections are **tabs across the top**, like the rest of the
  app. The unsaved-changes bar stays.

### When you update
- Nothing to do. Passkeys need EPGarr opened by a name over https (a reverse
  proxy), or on localhost.

## 0.14.2 — 2026-12-07: Live, New and Repeat tags

### Added
- TV Guide: programmes show **LIVE**, **NEW**, **PREMIERE**, **REPEAT** and
  **LAST CHANCE** tags before their title when the source marks them, each in
  its own colour. The programme details show them too, with **HD** / **4K** and
  **CC** (subtitles).

### When you update
- The database is upgraded to version 7 when the container starts.
- Build your guides once (Build all guides now) to see the tags.

## 0.14.1 — 2026-12-05: the source's descriptions are kept

### Changed
- The source's own **descriptions are always kept**, also for films; a
  description from TMDB or TVmaze is only added where there is none. Posters,
  age ratings and star ratings from the services still replace the source's.
  Categories were and stay as the source has them, with the main category
  added next to them.

## 0.14.0 — 2026-12-05: match everything, coloured log

### Changed
- **Every programme is looked up**, also when the source already has its own
  poster, age rating or description, and what TMDB, TVmaze, TheSportsDB and
  IMDb find **replaces** the source's own. Where no service finds anything, the
  source's stays. Episodes keep the source's own description, because the
  services only describe the whole series. Channel logos from the source are
  still kept.
- Settings › Artwork & info: **Look up every programme and use what the
  services find…**, on by default. Turn it off to only fill in what the source
  is missing, as before.

### Added
- Activity: the **log is colour coded**: errors red, warnings orange, finished
  steps green, starts blue, each guide's build heading bold; the time is grey,
  the guide's name purple and service names blue.

### When you update
- The first builds look up many more titles than before, so they take longer
  and the background lookups have more to do. The guides get the new posters
  as the lookups finish.

## 0.13.5 — 2026-12-01: documentation

### Added
- **[DOCUMENTATION.md](DOCUMENTATION.md)**: how to install, use and look after
  EPGarr, every page and setting, linked at the top of the GitHub page. It is
  updated with every release.

### Changed
- The program's own README (epg-loader) is brought up to date and points to it.

### Fixed
- Deleting a guide also removes its list of sports matches waiting to be looked up.
- The message after **Test source** says where the result shows.

## 0.13.4 — 2026-12-01: identify with every service

### Added
- TV Guide: **Identify** works with **TMDB, IMDb, TVmaze and TheSportsDB** (matches
  and teams), each on its own tab. A match made on any of them is used for every
  programme with that title, in all guides and in every build, like the TMDB ones
  before. IMDb offers no search to other programs: find the title on imdb.com
  with the link and paste its address. TVmaze and TheSportsDB need no TMDB key.
- The programme panel says on which service a programme was found.
- Activity: **Found by service**, a table of what each service was asked, found
  and did not find, and how many programmes got a poster, age rating, star
  rating or description from your sources, TMDB, TVmaze, TheSportsDB, IMDb and
  your own matches. Below it, the titles found and not found on each service,
  with a filter.

### When you update
- Build all guides once: some numbers (what your sources had themselves, your own
  matches) are counted from this version on.

## 0.13.3 — 2026-12-01: guides built at the same time

### Changed
- **Build all guides now** builds the guides at the same time, up to four at
  once (fewer on a machine with fewer processors, at least two); more guides
  follow as the first ones are done. Scheduled builds and the rebuild after the
  background lookups do the same. Each guide shows "In progress" while it is
  built.
- While several are built, each line in the log starts with the guide's name.
- The guides share one pace for TMDB and TVmaze, and shared lists (logos, IMDb)
  are downloaded once.

## 0.13.2 — 2026-11-30: Dashboard bar, Activity cards

### Changed
- Dashboard: the numbers in the bar at the top are set apart, with a line
  between them.
- Activity: its numbers are cards again.

## 0.13.1 — 2026-11-30: memory, everywhere else

### Changed
- Scheduled builds run in a process of their own (as builds from the pages did):
  their memory goes back to the system after each build, and if the system runs
  out of memory it ends the build, not the pages.
- A build that is cut short twice in a row is tried again after half an hour
  instead of at once, so a guide that is too much for the machine can no longer
  keep it busy all the time.
- Builds and background lookups load only the TMDB results of the titles they
  need, and let go of the logo lists as soon as the logos are chosen.
- Settings no longer unpacks every backup each time the page is shown.
- The log says how much memory each build used.
- The TV Guide opens at once for a large guide: it read every programme to find
  the first and last time.

## 0.13.0 — 2026-11-30: large guides, and a tidier Dashboard

### Changed
- **Much less memory for large guides.** A guide is read and written one
  programme at a time instead of being held in memory. A test guide with 14,000
  channels and 1.26 million programmes builds with about 200 MB; one with 5,600
  channels went from 1,160 MB to 170 MB, and is built a little faster. The
  guide files are the same to the byte. Testing a source uses little memory too.
- The source is kept in `data/cache` while a guide is built, and removed after:
  that needs about as much free disk space as the guide's .xml file is large.
- Dashboard: the numbers are a small bar at the top of the page. The Activity
  page has the same bar.
- Dashboard: **Last builds** has one line per guide that changes with each build,
  instead of a line for every build. When the last build did not finish, its
  result shows with the numbers of the guide in use.
- Menu: the version and Live are on one line, above the user name.

### Fixed
- A cancelled or failed build no longer leaves a half-written temporary file
  beside the guide files.

## 0.12.4 — 2026-11-29: what you change stays changed

### Fixed
- The poster of a programme you identified on TMDB was replaced by the source's
  own poster with the next build. Yours now takes the place of the source's
  pictures, in the TV Guide and in the guide files.
- A channel logo or programme changed in the TV Guide while a build was running
  was undone there by that build. It stays now, and the next build puts it in
  the guide files.

## 0.12.3 — 2026-11-29: name and links

### Changed
- EPGarr has its name and links the same everywhere.

## 0.12.2 — 2026-11-29: README

### Changed
- The README opens with a shorter introduction; what comes from where is in a
  list further down. The Backups and Logs parts match 0.12.0. The program itself
  is the same as 0.12.0.

## 0.12.1 — 2026-11-29: README

### Changed
- The README's introduction says in plain words what EPGarr does and adds. The
  program itself is the same as 0.12.0.

## 0.12.0 — 2026-11-29: backups and logs

### Added
- **Daily backups to keep** (Settings › Backups): 5 by default, 30 at most. A
  backup is made every calendar day, always, also when you made one yourself
  that day. Your own backups and those made before a restore are kept apart from
  these (the newest 30).
- `docker-compose.yml` limits Docker's own log to 3 files of 10 MB.

### Changed
- TheSportsDB: when its request limit is reached, the lookups go slower (up to
  one every 15 seconds) and say so once per step, instead of running into the
  limit again and again and writing a line each time. A long run stops after an
  hour so that new TMDB titles and posters get into the guides, then goes on.
- The log `data/logs/epgarr.log` keeps 3 old files of 3 MB (before: one of 5
  MB), 12 MB in all, and can no longer outgrow that.

### When you update
- Daily backups past the newest 5 are deleted; set another number in Settings ›
  Backups right after updating if you want more.
- For Docker's log limit, add the `logging:` lines from the README to your own
  `docker-compose.yml`, then `docker compose up -d`.

## 0.11.6 — 2026-11-29: build history

### Changed
- Recent builds: the numbers are totals for the whole guide, and the headings
  say so (Logos, Posters and Groups instead of "added"). Next to each one is the
  change since that guide's previous successful build, e.g. +132,753; nothing
  when it did not change.
- A build cut short by a restart says "Interrupted" instead of "Failed".

## 0.11.5 — 2026-11-29: guide cards

### Fixed
- Guide cards all have the same layout and height, whatever the length of the
  guide's name (a long name is shortened, the whole name shows on hover).

## 0.11.4 — 2026-11-29: Dashboard

### Removed
- The Build now buttons on the Dashboard. Guides are built under **Manage
  guides** (Settings › Guides) or on the Activity page.

## 0.11.3 — 2026-11-29: the same layout everywhere

### Changed
- **TheSportsDB API key** is right below the TMDB key, in Settings and in Get
  started, with a link to get your own key. The TMDB key has its link as a
  button too.
- Every page follows the same layout: a card's own buttons are at its top right
  (Build all guides now, Start / Pause, Back up now, Restore, Check now, Build
  now on a guide), a table row's buttons at the right end of the row, and a
  form's Save and Cancel below its fields at the left.
- A guide's status has the same words and look on the Dashboard, Guides and
  Activity pages, and only the guide being built says "In progress" (before,
  building all guides marked every one of them). Build buttons say "Build now"
  everywhere.

## 0.11.2 — 2026-11-29: TheSportsDB in the background; Activity page

### Changed
- TheSportsDB lookups run in the background job, at the same time as TMDB, and
  save every result at once. Builds no longer wait for them (the 60 seconds are
  gone) and use what is already found; when new posters were found the guides
  are rebuilt, as with TMDB. They run without a TMDB key too.
- The Activity page shows their progress under TMDB's.
- Activity, Guide build: **Cancel** sits at the top right of the card, and the
  guide being built says "in progress" instead of "not built yet" (or its
  previous status).

### Fixed
- Connections to TheSportsDB hang at times. A request now waits 10 seconds
  instead of 20 and is tried once more after 3; after 3 lookups in a row without
  an answer it pauses for 5 minutes, and after 3 such pauses it stops and tries
  again half an hour later. When the site's request limit is reached it waits a
  minute.
- The log says what went wrong ("timed out after 10 s") instead of "error sending
  request".

### When you update
- With "Keep looking up titles ... in the background" off in Settings, press
  Start on the Activity page to look up matches.

## 0.11.1 — 2026-11-29: new versions show sooner

### Added
- **Check now** in Settings › Advanced: asks GitHub for the newest published
  release at once and shows the answer.

### Fixed
- The new-version light could come up to 6 hours late. EPGarr now looks every
  hour and when someone logs in.
- It announces published releases only. Before, it read the version in the
  source code and could announce one whose image was not out yet.

## 0.11.0 — 2026-11-29: security hardening

### Security
- **Sources from the internet only.** Addresses in a private network, on this
  server, or otherwise special, are refused, however they are written, also when
  a name or a redirect leads there. New setting **Allow LAN sources** (Settings
  › Advanced, off by default; a restored backup cannot turn it on).
- **Files only from `/data/sources`** (`.xml` or `.gz`; links out of it do not
  count).
- **Only http(s) logo and poster links** from feeds (`<icon>`, `<image>`), TMDB,
  TVmaze, TheSportsDB, logo lists and overrides are used or passed on; anything
  else is dropped, also from what earlier builds stored.
- **Strict Content-Security-Policy** on every page: no inline scripts, handlers
  or styles any more, nothing loaded from elsewhere but pictures. Guide files
  opened in a browser are sandboxed: before, a hostile feed could have run a
  script there.

### When you update
- If a source is a device at home, turn on **Allow LAN sources**, or its builds
  fail (the previous guide file stays).
- If a guide reads a file on the server, move it to `./data/sources` and change
  the guide's source to `/data/sources/<file>`.
- Press Ctrl+F5 once if a page looks off.

## 0.10.0 — 2026-11-29: input and security check

### Changed
- **Language**, **rating country** and **logo country** (Settings and the guide
  dialog) are lists to pick from instead of boxes to type in, with a filter.
  The server only accepts values from the same lists, whatever a browser
  sends, and the program ignores anything else it finds saved.
- Drop-downs have EPGarr's own style.
- A source must be a real http(s) address, or an `.xml` / `.gz` file on the
  server outside EPGarr's own and system folders (links are followed and
  checked too).

### Security
- Logging in gives a new session id; one known before the login is worthless.
- Failed logins are counted per visitor. Before, everyone without a reverse
  proxy shared one count, so a stranger could lock everybody out, and a made-up
  `X-Forwarded-For` got around it. Names cannot be found out by timing.
- Restoring a backup keeps only what the pages would accept: a tampered file
  can no longer place files elsewhere, set hidden settings or leave you without
  an admin. Files that unpack to a huge size are refused.
- Visitors who never log in are forgotten after 4 hours, so they cannot fill
  the memory. Guide sources have a size limit (4 GB, 8 GB unpacked).
- A Content-Security-Policy on every page; the cookie is https-only when you
  reach EPGarr over https. Passwords are at most 72 characters (more was never
  used).

### When you update
- Everyone stays logged in. A language or country typed earlier that is not in
  the lists falls back to the default; check Settings › Artwork & info.
- A guide that reads a file on the server needs a path ending in `.xml` or
  `.gz`.

## 0.9.0 — 2026-11-29: live pages

### Added
- **Every page updates live**, over a WebSocket (`/api/live`): no reloading.
  - Dashboard: the tiles, each guide's status, times and channel count, and
    Recent builds (an opened build stays open).
  - Settings › Guides: status, counts, times, source-test results, the order.
  - Activity: progress, figures, recently looked up titles and the log.
  - Settings: the users, backups and system checks.
  - TV Guide: a finished build, a new logo or TMDB match shows by itself and
    you keep your place, day and group. Viewers get this too.
  - The menu: the Activity light and "v… available".
  - Numbers that change light up for a moment. "3 min ago" keeps counting.
- A small **Live** light under the version: green is live, amber means the
  page asks every few seconds (a proxy does not pass WebSockets; see the
  README), red means EPGarr cannot be reached.
- When something bigger changes (a guide added, other settings saved, your
  role changed, logged out elsewhere) the page reloads, but never while you
  type, drag, or have a dialog or menu open.

### Changed
- The Activity page, the Activity light and the Dashboard no longer poll or
  reload themselves.

### Fixed
- Looking whether a build was running briefly took the build's lock and could,
  with bad luck, make a build think another one was running.

## 0.8.3 — 2026-11-29

### Fixed
- Setup: after adding the first guide you are taken back to **Get started**,
  which now stays on the Dashboard (with the guide ticked off) until you save
  a TMDB key or press **Skip, I don't need a key**. Before, it disappeared as
  soon as the guide was added and you had to find the key setting yourself.
- The Dashboard no longer refreshes while you are typing a key there.
- Get started: the mark on a finished step is a tick (it was a garbled
  character).

## 0.8.2 — 2026-11-28

### Fixed
- The same XMLTV source can no longer be added twice under different names:
  saving says which guide already uses it. Small differences in the address
  don't matter (http/https, capitals, a trailing slash, `.xml` vs `.xml.gz`).
- Public guides: guides you already added are greyed out in the list with
  "Already added as …".

## 0.8.1 — 2026-11-28

### Changed
- Guides are rebuilt every **12 hours** by default (was 6). A saved default of
  6 hours is moved to 12 when you update; change it in Settings › Schedule. A
  guide with its own interval on the Guides page keeps it.

## 0.8.0 — 2026-11-28: admins and viewers

### Added
- **User roles.** Settings › Users now has two kinds of user:
  - **Admin**: everything, as before.
  - **Viewer**: read-only. Viewers only see the **TV Guide**: they can browse
    and search it, open programme details, switch guides and **copy a guide's
    address** for their media server. They cannot add or change guides, logos
    or TMDB matches, and have no Dashboard, Activity or Settings. This is
    enforced by the server, not just hidden.
  - Pick the role when adding a user; **Make viewer / Make admin** changes it.
    You cannot change your own role, and the last active admin stays an admin.
  - The menu shows "Admin" or "Viewer" under the name.
- TV Guide: a **Copy address** button next to the guide picker copies the
  guide's address (`/guides/<name>.xml`), for admins and viewers.

### When you update
- Existing users stay admins.

## 0.7.2 — 2026-11-28

### Changed
- Add / edit guide: the source has two tabs, **Source address** (type or paste
  an address, Test source) and **Public guides** (choose epgshare01,
  iptv-epg.org or epg.guru, filter, click one). Picking a public guide fills
  in the address and a name and goes back to the Source address tab. This
  replaces the "Or pick a public guide…" link under the address.

## 0.7.1 — 2026-11-28

### Added
- **Pick a public guide** when adding a guide: "Or pick a public guide…" under
  the source address lists the guides of
  [epgshare01](https://epgshare01.online/epgshare01/),
  [iptv-epg.org](https://iptv-epg.org/guides) and [epg.guru](https://epg.guru/)
  (its 7-day IPTV guides). Filter the list (e.g. "United States"), click one,
  and the source address and a name are filled in. The lists are read from the
  sites themselves (kept for 12 hours), so new guides there show up by
  themselves.

## 0.7.0 — 2026-11-28: sorting and logo search

### Added
- TV Guide: a small **sort** button next to the channel count (top left of the
  guide). Sort channels by **channel name** (the default, A–Z with numbers in
  order, so "Channel 2" comes before "Channel 10"), by the **source's order**,
  or by **group**. Your choice is remembered.
- Channel logo dialog: a **Search tv-logos** tab next to Upload and From URL.
  It searches the [tv-logo/tv-logos](https://github.com/tv-logo/tv-logos) list
  (starting with the channel's name), shows the logos with their country, and
  the channel's own country first. Pick one (or double-click it) and Save; it
  is stored like an uploaded logo.

## 0.6.3 — 2026-11-28

### Changed
- **One log for everything.** The Activity page has a single **Log** instead of
  a separate background-lookups log and guide-build log. It shows everything
  EPGarr does, with the date and time on every line: guide builds (scheduled
  and started from the pages), source tests, background lookups, start-up,
  shutdown and warnings. The same lines go to `docker logs epgarr` and to
  `logs/epgarr.log` in the data folder (kept to 5 MB, the previous one as
  `epgarr.log.1`).
- The background lookups now also get `docker stop`, so they save their work
  before the container stops.

### Removed
- The separate `logs/guide-build.log`, `logs/check*.log` and
  `logs/enrich.log` files.

## 0.6.2 — 2026-11-28

### Added
- TV Guide remembers where you were: go to another page and back, and the
  guide opens at the same spot (scroll position, time of day, day and group
  filter). It is kept for 30 minutes, per guide; after that it opens at "Now"
  again.
- TV Guide: a small round **back to the top** button in the guide's
  bottom-right corner, shown once you have scrolled down.

## 0.6.1 — 2026-11-28

### Added
- **Get started** asks for the keys too: paste your TMDB key (and,
  optionally, a TheSportsDB key) right there and press **Save keys**. A
  **Get a free key ↗** button opens the TMDB page where your key is
  (https://www.themoviedb.org/settings/api). The key is tested straight away.
- Settings › Artwork & info links to the same TMDB page when no key is saved.

## 0.6.0 — 2026-11-27: its own user

### Changed
- EPGarr runs as its own **`epgarr` user** with the ids you set in
  `docker-compose.yml`: `PUID` and `PGID` (default 1000:1000). Files in
  `./data` belong to you on the host. It used to run as `www-data` (uid 82).

### Removed
- `epg-loader build --if-due` and the "every 15 minutes" schedule wording: the
  built-in scheduler in `epg-loader serve` decides when to build.
- The start-up step that changed the owner of files "from an older install".
- Leftover mentions of `status.json`, the single `epg.xml` and `channels.toml`
  in the README and comments.

### When you update
- Add `PUID` and `PGID` to your `docker-compose.yml` (see the README; run `id`
  on the host for your ids).
- Your current `./data` was written as uid 82, so give it to the new user once:
  `sudo chown -R 1000:1000 ./data` (use your PUID:PGID), then
  `docker compose up -d`.

## 0.5.1 — 2026-11-27

### Changed
- Settings opens on **Guides**, its first section: the Settings item in the
  menu goes straight there.
- Settings › Guides: "+ Add guide" sits on the same row as the "Guides" title
  inside the section, instead of in a bar above the page that pushed the whole
  page down. Guides now lines up with the other Settings sections.

## 0.5.0 — 2026-11-27: identify programmes on TMDB yourself

### Added
- **Identify on TMDB** in the TV Guide. Click a programme, movie, show or
  event; the details panel shows what it is matched to on TMDB ("set by you"
  or "matched automatically", with a link to TMDB) and an **Identify on TMDB**
  button. Search TMDB (all, movies or series), see posters, years and a short
  description, and pick the right one.
  - The match is saved in the database and used for **every programme with
    that title, in every guide and every build from now on**. It wins over the
    automatic search, never expires, and works even for titles EPGarr would
    normally skip (news, sports).
  - The poster shows in the TV Guide straight away; your media server gets the
    poster, age rating, description and IMDb rating with the next build.
  - **Back to automatic** removes your match.
  - Your matches are included in backups.
  - Needs a TMDB key (Settings › Artwork & info).

## 0.4.3 — 2026-11-27

### Fixed
- TV Guide: the whole page had a scroll bar of its own next to the guide's.
  The guide now fills the rest of the window exactly and scrolls inside
  itself.
- TV Guide: the guide picker was the browser's own drop-down (system font,
  white list, light-blue highlight). It is now a menu in EPGarr's style: the
  current guide is ticked, guides that are turned off are marked "off", and
  "+ Add guide…" opens the add dialog. Works with the keyboard too.
- TV Guide: a guide that is built but has no programmes from today on no longer
  says it "has not been built yet".

## 0.4.2 — 2026-11-27

### Removed
- The last pieces of the old single-guide setup:
  - the global "source URL" and "days to keep" settings (each guide has its
    own, on the Guides page), and the connection test's fallback to them;
  - the `output_dir` setting the Settings page used to save: guide files and
    logos go to the data folder (`/data`) unless `EPG_OUTPUT_DIR` says
    otherwise;
  - the hidden "legacy guide" switch in the add/edit guide dialog;
  - the old config-file format support in the settings code, and some unused
    code.

## 0.4.1 — 2026-11-27

### Changed
- Activity: the time left for the background lookups is shown as an estimate
  ("~12 min est. left"), since it is worked out from the current speed.

### Removed
- Activity: the note "Resumes on its own every 15 minutes until every title is
  done…"; the lookups simply keep going. The note that automatic lookups are
  off is still shown when they are turned off in Settings.

## 0.4.0 — 2026-11-27: picks up where it left off

### Added
- **Work cut short by a shutdown starts again by itself.** If the container is
  stopped, restarted or the server loses power while something is running:
  - a task started from the pages (a guide build, *Build all*, a source test)
    is started again when EPGarr comes back ("Resuming … which was cut short"
    in `docker logs epgarr`);
  - a scheduled guide build that was cut short is built again straight away
    instead of waiting for its next rebuild time;
  - the background lookups carry on from where they were (this already
    worked; they keep everything looked up so far).
  A task you cancel or pause yourself stays stopped.
- `docker stop` now reaches every process in the container, so a running build
  or lookup saves what it has before it stops (tini `-g`), and EPGarr waits a
  few seconds for that before it exits.

### Fixed
- A cancel left over from before a shutdown can no longer stop the first task
  after the restart.

## 0.3.0 — 2026-11-27

### Changed
- The signed-in user and Log out at the bottom of the menu are laid out
  properly: an avatar, the name with "Signed in" under it, and a separate
  Log out button on the right.
- Menu: Dashboard, TV Guide, Activity, Settings. **Guides moved into
  Settings**: it is the first section in Settings' list (still at `/guides`),
  next to Artwork & info, Channel logos, Schedule, Users, Backups and Advanced.
- **No more `.php` in any address.** The pages are now `/`, `/guides`, `/tv`
  (TV Guide), `/activity` and `/settings`; the page scripts use `/api/guide`
  and `/api/logo`. The old addresses (`index.php`, `guides.php`, `guide.php`,
  `activity.php`, `settings.php`, `guide_api.php`, `logo_api.php`) are gone.
  Guide files are unchanged (`/guides/<name>.xml`).
- Install and update from the published image: `docker pull
  ghcr.io/toorone/epgarr:latest` (README and `docker-compose.yml` now use it
  instead of building from the source).

### Added
- **GitHub releases** follow this changelog: each version here becomes a
  release (tag `vX.Y.Z`) with its section as the release notes, made
  automatically when it reaches `main`. The image is also tagged with its
  version (`ghcr.io/toorone/epgarr:0.3.0`) besides `latest`.
- The version (e.g. `EPGarr v0.3.0`) is shown at the bottom of the menu and
  links to this changelog. When GitHub has a newer version it lights up green
  with "v… available". The check runs every 6 hours and can be turned off in
  Settings › Advanced ("Check GitHub for new versions"); it only fetches the
  version number from GitHub.
- The **Activity** menu item lights up (green, glowing, with a dot) while a
  guide build, source test or background lookup is running, and goes back to
  normal when it finishes. It checks every few seconds (`/api/busy`).
- **Get started** on the Dashboard after a fresh install: until the first guide
  exists, the Dashboard shows the steps (add a guide, optional TMDB key, build
  and add the address to your media server) with buttons to each.
- The GitHub build check publishes the image to
  `ghcr.io/toorone/epgarr:latest` (and a tag per commit) on every push to `main`.

### Removed
- Everything kept only for upgrading old installs (EPGarr starts fresh from
  the published image): the redirects from the old `.php` addresses, the
  one-time import of `config.toml` / `channels.toml`, the `admin.json`
  single-password login, and the README section on moving an old install over.
- The database upgrade steps from older versions: a new database is created
  in one step with the current tables. A fresh install no longer starts with an
  empty "Main" guide (which made every scheduled build log an error); you add
  your first guide from the Dashboard's Get started steps.
- The old single `epg.xml` / `status.json` output and the code that cleaned it
  up.
- Old development leftovers: `epg-loader/config.example.toml`, ignore rules
  for the old web folder (`epg.xml`, `status*.json`, `setup-paths.php`), and
  references to the Setup page, `settings.php`, `index.html`, the web folder
  and cron in comments and docs. The program README now lists `serve`,
  `--guide`, `--listen` and `--assets` and the newer source files.

### Fixed
- GitHub build check warned that Node.js 20 is deprecated: the workflow now
  uses the Node.js 24 versions of its actions (checkout v7, setup-buildx v4,
  login v4, build-push v7).
- Logins now survive a restart or update of the container (kept in
  `/data/sessions.json`). Before, every update logged everyone out, and a page
  left open across the update failed: **Test source** said "Could not start
  the test" and reordering guides failed. If a session has ended, those now
  say "You were logged out… reload the page", and other errors say what the
  server answered.
- **Test source** in the add/edit guide dialog said "Could not start the test",
  and dragging guides into a new order did nothing: the Guides page did not
  accept the way its own script sends forms. The Guides and Activity pages now
  accept both kinds of form.
- TheSportsDB lookups all failed with HTTP 403: TheSportsDB switched off the old
  free key `3`. The free key is now `123`, and a saved `3` is treated as `123`.
- When TheSportsDB refuses the key, the lookups stop with one clear message
  instead of failing for every match.

## 0.2.0 — 2026-11-27: one program, no PHP

### Changed
- **The web pages are now part of the program.** `epg-loader serve` serves every
  page (Dashboard, Guides, TV Guide, Activity, Settings) and runs the rebuild
  schedule in the same process. PHP and nginx are gone.
- The Docker image holds only the program and the page assets (`/app/assets`).
  It still runs as `www-data` (uid 82) and listens on port 80, so
  `docker-compose.yml` is unchanged.
- Guide files and custom logos are served straight from `/data/guides/` and
  `/data/logos/` (`EPG_OUTPUT_DIR=/data`); the guide addresses stay the same.
- Builds, source tests and background lookups started from the pages run as
  child processes of the program, with their logs in `/data/logs/`.
- Page scripts moved out of the pages into static files
  (`assets/page-*.js`, `assets/tvguide.js`).
- Uploaded channel logos are always stored as PNG, at most 512 px (decoded by
  the program; no GD needed).
- Settings › Advanced › System checks now shows "All good" or the number of
  problems; the scheduler check reads the program's own state.
- The GitHub build check compiles with `--locked` and no longer checks PHP.

### Added
- A backup is made every day by the program itself (and at start-up when the
  newest is more than a day old), not only when Settings is opened.
- Two backups made in the same second no longer overwrite each other.
- Settings that fail validation keep the values you typed.
- Pages send `X-Content-Type-Options`, `X-Frame-Options` and `Referrer-Policy`
  headers; the session cookie is `HttpOnly` and `SameSite=Lax`.

### Removed
- All PHP pages (`*.php`, `epg_lib.php`), `docker/nginx.conf` and
  `docker/php.ini`.

### When you update
- Rebuild the image: `git pull` then `docker compose up -d --build`.
- Users, passwords, guides, settings, backups and custom logos carry over.
  Everyone has to log in once more (sessions are new).

## 0.1.2 — 2026-11-27: Docker only, GitHub

### Added
- `Dockerfile`, `docker-compose.yml` and `docker/entrypoint.sh`: EPGarr runs as
  a single container with all data in the `/data` volume.
- GitHub build check (`.github/workflows/build.yml`): builds and tests the
  program and builds the Docker image on every push.
- `.gitattributes` keeps line endings exactly as written.

### Removed
- The Setup page, the cron schedule, the Rust installer and host path
  detection (the container sets the paths).

## 0.1.1 — 2026-11-26

### Added
- TV Guide: programme search (Channels | Programmes), with results grouped as
  on now, later today and upcoming.
- Settings › Backups: daily and manual backups of settings, guides, channel
  overrides, users and custom logos; download, restore, upload a file to
  restore, delete. The newest 30 are kept; a backup is made before every
  restore.

### Changed
- Activity: "Recently looked up" shows one full row of posters.

### Fixed
- Dashboard was slow: poster and logo coverage is now cached until the next
  build instead of scanning every guide on each visit.
- Memory use on very large sources (several GB): guide output is streamed to
  disk, and background lookups use the saved title lists instead of reading the
  sources again.

## 0.1.0 — 2026-11-26: first snapshot

The state of EPGarr when version history started.

- Several guides, each with its own XMLTV source, days to keep, rebuild
  interval and logo country; drag-and-drop order; `.xml` and `.xml.gz` per
  guide, named after the guide.
- Channel logos from the source, channel overrides, tv-logos and iptv-org;
  set a channel's logo from the TV Guide by upload or URL.
- Posters, ratings and descriptions from TMDB, IMDb star ratings, TVmaze for
  series and TheSportsDB for sports; background lookups with progress on the
  Activity page.
- One main category per programme (Movie, Series, News, Sports, Kids, Music,
  Documentary).
- TV Guide viewer: 2-hour view, guide selector, group filters in a one-line
  scrollable toolbar, details for programmes already started.
- Dashboard with coverage and Recent Builds (full stats per run).
- Users with username and password; only the login page is visible until you
  log in.
- Renamed to EPGarr, with its own icon.
