# Security policy

## Supported versions

Only the newest release gets security fixes. Update with
`docker compose pull && docker compose up -d` (see
[DOCUMENTATION.md](DOCUMENTATION.md#17-updating-epgarr)).

| Version | Supported |
|---|---|
| Newest release (`ghcr.io/toorone/epgarr:latest`) | Yes |
| Older releases | No: please update |

## Reporting a vulnerability

Please **do not open a public issue** for a security problem.

Report it privately on GitHub: open the repository's **Security** tab and press
**Report a vulnerability** (GitHub's private vulnerability reporting). Only the
maintainer sees it.

Please include:

- the EPGarr version (bottom of the menu, or `epg-loader info`),
- what an attacker can do, and what they need (a login? an admin login? access
  to your network?),
- steps to show it, and the log lines around it (remove your own addresses and
  keys first).

What to expect:

- a first answer within 7 days;
- a fix in a new release as soon as it is ready, usually within 30 days for
  serious problems;
- credit in the release notes and the security advisory, if you want it.

## Scope

In scope: the EPGarr program and its Docker image, for example getting past the
login or two-factor sign-in, reading or changing data without permission,
making the server fetch or read what it should not, or running code through a
guide source or a page.

Not in scope:

- Guide files and logos being readable without a login: media servers cannot
  log in, so these are public by design (see
  [Security](DOCUMENTATION.md#21-security)).
- Problems that need an admin account: admins are trusted to change everything.
- EPGarr reachable from the internet over plain http without a reverse proxy.
- Problems in the services EPGarr uses (TMDB, Schedules Direct, the FCC and
  others): report those to them.

## How the code is kept safe

- Every change is built and tested on GitHub, and the Docker image is only
  published from the main branch after the tests pass.
- **CodeQL** code scanning checks the Rust, JavaScript and workflow code on
  every change and every week.
- **Dependabot** watches the Rust crates, the Docker base image and the GitHub
  Actions for known vulnerabilities and opens updates.
- Third-party GitHub Actions are pinned to exact commits.
- **Secret scanning** with push protection keeps keys out of the repository.
- The repository holds no keys, passwords or guide data.
