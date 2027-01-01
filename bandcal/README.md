# BandCal (application)

This is the BandCal application (Tauri 2.0 + React 19 + Rust).
See the [top-level README](../README.md) for an overview, features, and the full
development guide.

## Quick start

```bash
npm install
npm run tauri dev      # dev window with HMR
npm run build          # type-check + production build
npm run tauri build    # native installer (.msi / .exe)
```

- Frontend: `src/` (React + TypeScript)
- Backend: `src-tauri/` (Rust commands, SQLite, SMTP, HTTP)

BandCal runs as a single instance per identifier, also in debug builds.
`npm run tauri dev` and an installed BandCal share the identifier
`com.bandcal.app` and the same database. While the installed app is running,
`tauri dev` therefore exits right away and only brings the running window to the
front, so close the installed app first. For a separate test profile, pass a
config file that sets another `identifier`:
`npm run tauri dev -- --config <file>`.
