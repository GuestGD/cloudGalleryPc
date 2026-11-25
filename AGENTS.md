# AGENTS.md — CloudGalleryPc

Desktop Windows application built with **Tauri 2 + Rust + React + TypeScript**.
Core priorities: **modular architecture** (easy to add new cloud providers & UI tabs without touching existing features), **minimal RAM/CPU footprint in background**, and **crash-safe file downloads**.

## Architecture Principles (CRITICAL)

1. **4-Layer Separation (`src-tauri/src/`)**:
   - `storage/`: SQLite (`rusqlite` with `bundled` feature, `WAL` mode), Windows Credential Manager (`keyring`) for secrets, non-secret JSON config.
   - `providers/`: `CloudProvider` trait + implementations (`vk.rs` first; future `telegram.rs`, `s3.rs`, etc.). UI and downloader must NEVER call VK-specific APIs directly.
   - `core/`: `EventBus`, `SyncScheduler`, `DownloadQueue`, `FileOrganizer`. Must have **0% idle CPU** (sleep/timer driven, no tight polling loops).
   - `commands.rs`: thin Tauri IPC layer exposing commands to React.

2. **Minimal RAM & CPU Rules**:
   - **Never buffer downloaded files in RAM**: stream HTTP response chunks directly to disk (`tokio::io` / chunked writes) using a temporary `.part` suffix, then atomically rename after size/status verification.
   - **Bounded concurrency**: download pool capped (default 2–3 concurrent files).
   - **System tray + WebView unloading**: closing the main window hides/destroys the WebView (`RunEvent::ExitRequested` prevented unless explicit Quit from tray), keeping background RAM minimal (~15–25 MB) until reopened from tray.
   - **Event throttling**: progress updates emitted to frontend at most every 150–250 ms, and skipped when no UI window is open.
   - **No giant DOM lists**: frontend Status view shows only recent entries (e.g. last 50–100 items) backed by SQLite queries.

3. **Frontend Modularity (`src/`)**:
   - Organize UI screens as independent feature tabs registered in one place (`src/tabs/`), reading state via Tauri commands/events.
   - Keep `vite.config.ts` bound to `127.0.0.1:1420` (matching `devUrl` in `src-tauri/tauri.conf.json`) to avoid Windows IPv4/IPv6 localhost stalls.

## Verification Commands

Run these before declaring any task done:

```bash
npx tsc --noEmit
npm run build
cargo check --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml
```

## Windows Terminal Rules

- Never start long-running dev servers (npm run tauri dev, npm run dev, vite) in agent runs — they block until timeout.
- Never redirect to nul / NUL (creates undeletable NTFS device node on Windows).
- Never pipe build commands into head / tail.
- Never leave temporary scratch files or scripts behind.
- When adding Tauri v2 plugins, use npm run tauri add <plugin> (or cargo add + npm install + update src-tauri/capabilities/default.json), never guess v1 APIs.
