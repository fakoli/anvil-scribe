<div align="center">
  <img src="assets/logo.svg" alt="Anvil Scribe logo" width="128">
  <h1>Anvil Scribe</h1>
  <p><strong>Record-first dictation studio, standalone Scribe v3 backend with real-time STT/LLM routing, and MemoMind One smart-glasses plugin.</strong></p>
</div>

---

Anvil Scribe captures spoken notes first, preserves every raw audio clip and raw transcript without overwriting them, and lets you generate structured drafts on demand — emails, clean notes, technical docs, meeting minutes, and task lists — across both a native **Rust desktop studio** and **MemoMind One smart glasses**.

## Components

| Component | Stack | Role |
| --- | --- | --- |
| **Desktop Studio** | Rust + `gpui` | Native GPU-accelerated macOS/Linux/Windows studio (**Source + Notebook**, History, Profiles, Settings) with OS Keychain token storage and offline fixture mode. |
| **Scribe v3 Server (`:8790`)** | Python 3.11+ stdlib + `ffmpeg` | Stores Ogg Opus audio, raw & edited transcripts, multi-tab rewrites, custom profiles, idempotency receipts, and `.evaluation-excluded` provenance markers. |
| **Real-Time Capability Router (`:8000`)** | Python 3.11+ stdlib | Serving-engine-agnostic router mapping explicit route IDs to any OpenAI-compatible STT (`/v1/audio/transcriptions`) and LLM (`/v1/chat/completions`) engine with zero hidden fallback. |
| **MemoMind One Plugin** | HTML / CSS / ES Modules (`0.7.0`) | Offline-by-default smart-glasses companion with Source + Notebook layout parity, live push-to-talk previews, 600×350 GRAY_4 HUD paging, and portable Settings. |

## Screenshots

| Compose (Source + Ruled Notebook) | History (Profile Badges) | Portable Settings |
| --- | --- | --- |
| ![Compose view](screenshots/memomind-scribe-compose.png) | ![History view](screenshots/memomind-scribe-history.png) | ![Settings view](screenshots/memomind-scribe-settings.png) |

## Where to Start

- **[Getting Started](getting-started.md)** — Run the Rust desktop app offline, launch the Docker Compose backend, and connect your desktop or glasses client.
- **[Deployment Guide](deployment.md)** — Docker Compose, built-in Caddy HTTPS, native Python, Tailscale Serve, and Anvil Serving router integration.
- **[MemoMind Plugin Guide](memomind-plugin.md)** — Install your local MemoMind PhoneSDK bundle, run in Plugin Studio, build `.mmpkg`, and learn button gestures.
- **[API & Routing Reference](api.md)** — Complete Scribe v3 HTTP API and real-time capability router specification.
