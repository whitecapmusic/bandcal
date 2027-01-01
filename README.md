# BandCal – Band-Termin-Manager

[![CI](https://github.com/whitecapmusic/bandcal/actions/workflows/ci.yml/badge.svg)](https://github.com/whitecapmusic/bandcal/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows-0078D6.svg)](#development)
[![Built with Tauri](https://img.shields.io/badge/built%20with-Tauri%202.0-FFC131.svg)](https://tauri.app)

BandCal is a **Tauri 2.0 desktop app** for managing a band's schedule: events, member
availability, calendar invitations, and two-way calendar sync. It runs as a native
Windows application with a German-language UI.

> Status: **v0.4.0** · Single-developer hobby/portfolio project.
>
> Built installers are published on the [Releases](https://github.com/whitecapmusic/bandcal/releases) page.

<p align="center">
  <a href="https://www.whitecapmusic.de/bandcal">
    <img src="docs/media/bandcal-teaser.gif" alt="BandCal teaser animation" width="720">
  </a>
  <br>
  <sub>Teaser from <a href="https://www.whitecapmusic.de/bandcal">whitecapmusic.de/bandcal</a> ·
  <a href="docs/media/bandcal-teaser.mp4">full-quality MP4</a></sub>
</p>

## Screenshots

All screenshots use made-up demo data.

| Dashboard | Events |
|-----------|--------|
| ![Dashboard](docs/media/screen-dashboard.png) | ![Events list](docs/media/screen-events.png) |
| **Calendar with conflict markers** | **Availability matrix** |
| ![Calendar](docs/media/screen-calendar.png) | ![Blocker matrix](docs/media/screen-blockers.png) |
| **Members** | |
| ![Members](docs/media/screen-members.png) | |

## Features

- **Events** — create and manage gigs, rehearsals, and other dates with a status
  workflow (Option → Vertrag → Bestätigt → Abgesagt) and per-event-type colors.
- **Members & availability** — track band members and their blockers (unavailable
  periods); overlapping blockers are surfaced as conflicts.
- **Calendar views** — week, month and year views plus a list; week and month show
  blocker overlays.
- **ICS email invitations** — RFC 5545 compliant `.ics` invites sent via SMTP
  (dual-MIME: text/plain + text/html + text/calendar + attachment).
- **Member calendar feeds** — subscribe to each member's ICS feed.
- **CalDAV / iCloud sync** — sync events and blockers with CalDAV or iCloud calendars.
- **Local-first** — data is stored in a local SQLite database; no account with this
  project is needed. What the app transmits is described under [Privacy](#privacy).

## Tech Stack

| Layer    | Technology |
|----------|------------|
| Shell    | Tauri 2.0 (Rust) |
| Frontend | React 19, TypeScript, Vite, Tailwind CSS v4, shadcn/ui, React Router v7 |
| Backend  | Rust (Tauri commands), SQLx, SQLite (WAL), SMTP, HTTP/CalDAV |
| Storage  | SQLite, by default in the app data directory, migrations run on startup |

The frontend calls the Rust commands through the `invoke()` wrappers in
`bandcal/src/lib/api.ts`; some components also use Tauri plugins and events directly.
Backend command modules live in `bandcal/src-tauri/src/commands/`.

## Project Layout

```
.
├── bandcal/                 # the application
│   ├── src/                 # React + TypeScript frontend
│   └── src-tauri/           # Rust backend (commands, SQLite, SMTP, HTTP)
│       └── migrations/      # SQLx migration files
├── README.md
├── SECURITY.md
├── THIRD-PARTY-NOTICES.txt
└── LICENSE
```

## Development

Requires [Rust](https://www.rust-lang.org/tools/install) (CI uses 1.99.1) and
[Node.js](https://nodejs.org/) 20.19+ (22.13+ or 24+; see `engines` in
`bandcal/package.json`). All commands run from `bandcal/`:

```bash
cd bandcal
npm install

# Start dev (Vite HMR + Tauri window)
npm run tauri dev

# Type-check + production build
npm run build

# Build native installer (.msi / .exe)
npm run tauri build

# Rust-only type check (faster feedback)
cd src-tauri && cargo check
```

BandCal runs as a single instance, so close an installed BandCal before
`npm run tauri dev` (details and separate test profiles:
[bandcal/README.md](bandcal/README.md#quick-start)).

### Tests

```bash
# Frontend (Vitest — hooks, libraries, components)
cd bandcal && npm run test

# Backend (Rust unit tests)
cd bandcal/src-tauri && cargo test
```

## Conventions

- **UI language:** German throughout (labels, buttons, toasts, errors).
- **Timestamps:** event and blocker times are Europe/Berlin wall-clock time, stored with
  a `Z` suffix. They are not real UTC.
- **Event UIDs:** generated once on insert (uuid v4), never regenerated; only the
  iCalendar `sequence` increments on updates.

## Privacy

By default, BandCal keeps its database on your computer; you can move it, including to a
network drive. It sends data or contacts servers as follows:

- **Your mail server:** invitations and cancellations contain the event's title, location,
  description and times; cancellations also include the reason, if you enter one. Invitations
  contain the names and email addresses of all invited active members except managers, so
  recipients can see each other. Cancellations also name people invited earlier, even if
  since removed or deactivated. The sender is listed as organizer, and the mail server sees
  your computer name.
- **Your CalDAV/iCloud server:** title, type, status, location, description, times and
  participant names (including managers and inactive members); for blockers, initials and times.
- **Feed providers:** member calendar feeds are fetched directly from their providers.
- **Microsoft:** the installer downloads the WebView2 runtime from Microsoft if needed.

The app code contains no telemetry and no updater.

## Verifying Downloads

If a release includes a `SHA256SUMS.txt`, compare your download's hash with the matching
line in that file (PowerShell, letter case does not matter):

```powershell
Get-FileHash <file> -Algorithm SHA256
```

The checksum shows that the file is unchanged since it was uploaded, not who built it.
The installers are not signed.

## Security

To report a vulnerability, see [SECURITY.md](./SECURITY.md).

## License

[MIT](./LICENSE) © 2026 WhiteCapMusic

Licenses of the bundled third-party components are listed in
[THIRD-PARTY-NOTICES.txt](./THIRD-PARTY-NOTICES.txt).
