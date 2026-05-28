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
