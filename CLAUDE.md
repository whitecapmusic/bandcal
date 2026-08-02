# CLAUDE.md

## Project Overview

BandCal is a **Tauri 2.0 desktop app** for managing band schedules — events, member availability (blockers), ICS email invitations, and CalDAV/iCloud calendar sync. The UI is entirely in **German**. Targets Windows and macOS.

## Repository Layout

The main project lives in `bandcal/`. The root also contains `.planning/` (roadmap, requirements, state docs).

- `bandcal/src/` — React 19 + TypeScript frontend
- `bandcal/src-tauri/` — Rust backend (Tauri commands, SQLite, SMTP, HTTP)
- `bandcal/src-tauri/migrations/` — SQLx migration files (sequential SQL)

## Development Commands

All commands run from `bandcal/`:

```bash
cd bandcal

# Start dev (Vite HMR + Tauri window)
npm run tauri dev

# Type-check + production build
npm run build

# Build native installer (.msi / .dmg)
npm run tauri build

# Rust-only type check (faster feedback)
cd src-tauri && cargo check

# Lint (ESLint)
npm run lint

# Format all files / check formatting (Prettier)
npm run format
npm run format:check
```

A Husky pre-commit hook (`prepare` script, `.husky/` in `bandcal/`) runs `lint-staged`: Prettier on `*.{ts,tsx,css,json}` plus `eslint --fix --max-warnings 0` on `*.{ts,tsx}`.

Tests: Vitest on the frontend (`cd bandcal && npm run test`, config in `bandcal/vitest.config.ts` — covers hooks/lib) and Rust unit tests on the backend (`cd bandcal/src-tauri && cargo test`). Coverage is partial; remaining validation is manual. For QA, tests, and regression checks use the `qa-bandcal` skill.

## Architecture

```
React (TypeScript)  ──invoke()──>  Tauri Commands (Rust)  ──>  SQLite / SMTP / HTTP
```

**Frontend → Backend bridge:** All backend calls go through `src/lib/api.ts`, which wraps `@tauri-apps/api/core` `invoke()`. TypeScript interfaces for all domain types live in this file. Tauri v2 auto-converts camelCase JS params to snake_case Rust params.

**State management:** React hooks + Context. No Redux/Zustand. Key hooks: `useSyncState` (feed sync progress), `useTheme` (dark/light from DB), `useConflicts` (blocker overlap detection).

**Routing:** `createHashRouter` (React Router v7). HashRouter is required — Tauri's custom protocol breaks HTML5 history API. Routes: `/`, `/members`, `/events`, `/calendar`, `/blockers`, `/settings`. All wrapped in `AppShell` layout.

**Styling:** Tailwind CSS v4 (CSS-first, no `tailwind.config.js`). Design tokens defined as CSS variables in `src/index.css`. shadcn/ui components (New York variant) in `src/components/ui/`. Path alias: `@/` → `./src/`. **No `'use client'` directives** in `components/ui/*.tsx` — those are Next.js Server-Components scaffolding artefacts and have no effect in a Vite + Tauri SPA. The shadcn CLI emits them; strip on copy-in.

**Rust backend:** 8 command modules in `src-tauri/src/commands/`. Each receives `State<'_, AppState>` containing `SqlitePool` + `Arc<AtomicBool>` (sync cancellation). Error handling via `AppError` enum (thiserror + serde::Serialize). Uses runtime `sqlx::query()` — no compile-time macros, no DATABASE_URL needed.

**Database:** SQLite at `{app-data-dir}/bandcal.sqlite`, WAL journal mode. Migrations run automatically on startup via `sqlx::migrate!()`. Key tables: `settings` (singleton), `members`, `events`, `event_members`, `blockers`, `member_feeds`, `event_send_log`, `icloud_events`.

## Key Conventions

- **German UI**: All labels, buttons, toasts, and error messages are in German
- **UTC timestamps**: Stored with `Z` suffix (app-wide convention for Europe/Berlin local times)
- **Event UIDs**: Generated once at INSERT (uuid v4), never regenerated; only `sequence` increments on updates
- **ICS email**: RFC 5545 compliant, CRLF line endings, dual-MIME structure (text/plain + text/html + text/calendar + .ics attachment) — see `commands/mail.rs`
- **Feed sync**: Sequential per-member (not parallel) to avoid SQLite busy errors. Webcal:// normalized to https://
- **Dynamic colors**: Event type colors use inline `style={{ backgroundColor }}` to avoid Tailwind purging dynamic hex values
- **Blocker bars**: Red (#DC2626) semi-transparent overlays in calendar views
- **Status workflow**: TENTATIVE (green, "Option") → NEGOTIATING (yellow, "Vertrag" — only for Gig/Sonstiges) → CONFIRMED (red, "Bestätigt") → CANCELLED (black, "Abgesagt"). CANCELLED is final (no transitions out).

## Adding New Tauri Commands

1. Add the handler function in the appropriate `src-tauri/src/commands/*.rs` module
2. Register it in `src-tauri/src/lib.rs` → `invoke_handler(generate_handler![...])`
3. Add the TypeScript wrapper in `bandcal/src/lib/api.ts` → `api` object

## Database Migrations

New migration files go in `bandcal/src-tauri/migrations/` with naming: `YYYYMMDDHHMMSS_descriptive_name.sql`. They run automatically on app startup.
