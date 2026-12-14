<div align="center">

<img src="docs/assets/logo.svg" alt="Anvil Scribe logo" width="128">

# Anvil Scribe

**Record-first dictation studio, standalone backend with real-time STT/LLM routing, and MemoMind One smart-glasses companion plugin.**

[![Source checks](https://github.com/fakoli/anvil-scribe/actions/workflows/checks.yml/badge.svg)](https://github.com/fakoli/anvil-scribe/actions/workflows/checks.yml)
[![Docs](https://github.com/fakoli/anvil-scribe/actions/workflows/docs.yml/badge.svg)](https://github.com/fakoli/anvil-scribe/actions/workflows/docs.yml)
[![Docs Site](https://img.shields.io/badge/docs-fakoli.github.io%2Fanvil--scribe-b89a65?logo=materialformkdocs&logoColor=white)](https://fakoli.github.io/anvil-scribe/)
[![License: MIT](https://img.shields.io/badge/license-MIT-yellow.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/desktop-Rust%20%2B%20gpui-dea584?logo=rust&logoColor=white)](Cargo.toml)
[![Python 3.11+](https://img.shields.io/badge/server-Python%203.11%2B%20stdlib-3776ab?logo=python&logoColor=white)](server/pyproject.toml)
[![MemoMind One](https://img.shields.io/badge/MemoMind%20One-v0.7.0-111111)](memomind/manifest.json)

[Documentation](https://fakoli.github.io/anvil-scribe/) ·
[Getting Started](docs/getting-started.md) ·
[Deployment](docs/deployment.md) ·
[MemoMind Plugin](docs/memomind-plugin.md) ·
[API Reference](docs/api.md)

</div>

---

- **Desktop Studio (`src/`):** Cross-platform GPU-accelerated native app built with Rust and Zed's [`gpui`](https://gpui.rs) framework (Metal on macOS, Vulkan/Blade on Linux, DirectX on Windows).
- **Standalone Backend & Real-Time Router (`server/`, `deploy/`):** Zero-dependency Python 3.11+ Scribe v3 API server and explicit STT/LLM capability router. Deploy everything with Docker Compose against any OpenAI-compatible speech-to-text (Parakeet, Whisper, Faster-Whisper, Speaches) and LLM backend (Ollama, vLLM, llama.cpp, SGLang, or an Anvil Serving gateway).
- **MemoMind Smart-Glasses Plugin (`memomind/`):** Offline-by-default Web plugin for MemoMind One glasses with layout parity to the desktop Source + Notebook workspace, live push-to-talk transcription, 600×350 GRAY_4 HUD paging, and portable Settings.

## Screenshots (MemoMind Companion)

| Compose (Source + Ruled Notebook) | History (Profile Badges) | Portable Settings |
| --- | --- | --- |
| ![Compose view](docs/screenshots/memomind-scribe-compose.png) | ![History view](docs/screenshots/memomind-scribe-history.png) | ![Settings view](docs/screenshots/memomind-scribe-settings.png) |

## Quick Start

- **New to Anvil Scribe?** Start with [Getting Started](docs/getting-started.md).
- **Deploy the full backend + real-time router:** see [Deployment Guide](docs/deployment.md).
- **Install the MemoMind One glasses plugin:** see [MemoMind Plugin Guide](docs/memomind-plugin.md).
- **HTTP API & real-time routing contract:** see [API Reference](docs/api.md).
- **Security & privacy invariants:** see [SECURITY.md](SECURITY.md) and [PUBLIC_BOUNDARY.md](PUBLIC_BOUNDARY.md).

## Highlights

- **Offline by default:** Both the desktop app and MemoMind plugin launch offline with zero background network calls. Connecting to your server over HTTPS (or loopback `http://127.0.0.1`) is strictly opt-in.
- **Live dictation:** Before recording, choose **Task list** or enter your own formatting instructions. Speak a task, then correct it out loud. Watch the **Live draft** update as you speak. Stop to save the audio and transcript with the formatted draft in the Notebook.
- **Rewrite a saved memo:** Raw audio and transcripts are stored first and never overwritten. Each rewrite appends a new tab in the Notebook using any of the 8 built-in profiles (`Email`, `Technical doc`, `Clean note`, `Message`, `Meeting minutes`, `Task list`, `Say it better`, `Summary`) or your own custom profiles.
- **Provenance firewall:** Smart-glasses memos carry an immutable `excluded_device_terms` non-training policy and the memo directory carries a `.evaluation-excluded` marker.
- **Serving-engine agnostic routing:** The bundled real-time router maps explicit route aliases to any OpenAI-compatible `/v1/audio/transcriptions` and `/v1/chat/completions` engine with zero hidden fallback or model substitution.
- **Desktop features:** Native macOS vibrancy, menu bar & keyboard shortcuts (`⌘↵` Rewrite, `⌘⇧C` Copy, `⌘N` New memo, `⌘R` Record/Stop, `⌘I` Import audio, `⌘1`/`⌘2`/`⌘3` Tabs, `⌘,` Settings), opt-in `cpal` capture, and OS Keychain token storage.

## Run & Test Locally

### Desktop App (Rust)

```sh
cargo test
cargo run
```

Build a macOS `.app` bundle:

```sh
tools/bundle_macos.sh
```

Pass `--skip-build` to reuse an existing release binary or `--install` to copy the bundle to `/Applications/Anvil Scribe.app`.

### Browser Studio

Serve the `memomind/` directory over HTTPS or loopback and open `index.html?studio=1` in desktop Chrome. For a local preview, run `python3 -m http.server 8080 --bind 127.0.0.1 --directory memomind` and open [Browser Studio](http://127.0.0.1:8080/index.html?studio=1). In Settings, connect to a Scribe v3 server that permits this origin and authenticates the device. Studio does not store API keys. A private deployment can serve a same-origin `config.json` containing only `endpoint` and the initial `profile` ID. Keep deployment settings outside the repository.

Choose a profile and model. Both desktop and browser remember your last profile and a separate model choice for each profile on that device. New memo keeps those choices. **Task list** turns requests into checklist lines and applies spoken corrections to earlier items. Edit Instructions to try a custom prompt. In Browser Studio, choose **Expand** for a larger editor or **Reset to profile** to recover the original instructions. Browser preferences do not save your prompt edits.

Click the microphone in Source to begin. The circular arrow beside Microphone requests permission to list inputs. Live previews send audio to Scribe as you speak. The stop square saves the recording, transcript and last draft. Cancel releases the microphone without saving a memo. Recording ends automatically after five minutes. You can also import a WAV or Ogg file or type a note and choose Rewrite. Use History to reopen a memo.

### Backend, Real-Time Router & MemoMind Plugin Tests

```sh
# Python backend, real-time router, and repository guard tests
python3 -m unittest discover -s tests -v

# MemoMind plugin config & HUD paging unit tests
node --test tools/test_memomind_config.mjs tools/test_memomind_paging.mjs

# End-to-end Playwright test (MemoMind plugin <-> bundled Scribe v3 backend)
uv run --with playwright python3 tools/test_memomind_playwright.py

# Browser Studio with installed Chrome, a synthetic microphone and an isolated test server
uv run --with playwright python3 -m unittest tests.test_browser_studio
```

### Deploy Backend with Docker Compose

Keep secrets and custom router config outside the repository:

```sh
mkdir -p ~/.config/anvil-scribe && chmod 700 ~/.config/anvil-scribe
cp deploy/env.example ~/.config/anvil-scribe/runtime.env && chmod 600 ~/.config/anvil-scribe/runtime.env
cp deploy/router.example.toml ~/.config/anvil-scribe/router.toml
# Edit ~/.config/anvil-scribe/runtime.env (tokens) and router.toml (your STT/LLM URLs)
SCRIBE_ROUTER_CONFIG=~/.config/anvil-scribe/router.toml \
  docker compose -f deploy/docker-compose.yml --env-file ~/.config/anvil-scribe/runtime.env up --build -d
```

See [docs/deployment.md](docs/deployment.md) for TLS (Caddy), Tailscale Serve, and Anvil Serving router integration.

## License

[MIT](LICENSE). Third-party software, model weights, datasets and services keep
their own terms. This repository distributes no model weights and no private
corpus.
