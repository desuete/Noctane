# Noctane

**Desktop music player**

Noctane is an experimental desktop music player built with Tauri 2, React, TypeScript and Rust.

The project explores a native desktop music experience, combining a modern frontend with a Rust-based backend.

## Architecture

Noctane uses a multi-layer architecture:

- **Frontend:** React and TypeScript, responsible for the application interface and client-side state.
- **Desktop layer:** Tauri 2, connecting the frontend to native system capabilities.
- **Backend:** Rust, handling application logic, playback integration and data operations.
- **Storage:** SQLite for local application data.

## Technology Stack

| Layer | Technology |
|---|---|
| Desktop framework | Tauri 2 |
| Frontend | React, TypeScript |
| Build tooling | Vite |
| State management | Zustand |
| Backend | Rust |
| Database | SQLite |
| Playback | MPV, yt-dlp |

## Repository Structure

```text
Noctane/
├── crates/       # Rust workspace crates
├── src/          # Frontend application
├── src-tauri/    # Native application backend
├── public/       # Static assets
├── docs/         # Project documentation
└── package.json
```

## Project Status

Noctane is a work in progress. Its architecture, features and implementation are subject to change as development continues.

---

<p align="center">
  Noctane
</p>
