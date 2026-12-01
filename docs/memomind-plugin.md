# MemoMind One Smart-Glasses Plugin

The `memomind/` directory contains the official-PhoneSDK **Anvil Scribe (`0.7.0`)** Web plugin for MemoMind One glasses. It mirrors the desktop studio's **Source + Notebook**, **History**, **Profiles**, and **Settings** workflow while following MemoMind's phone UI and 600×350 GRAY_4 HUD guidelines.

## Screenshots

| Compose | History | Settings |
| --- | --- | --- |
| ![Compose view](screenshots/memomind-scribe-compose.png) | ![History view](screenshots/memomind-scribe-history.png) | ![Settings view](screenshots/memomind-scribe-settings.png) |

## Prerequisites (MemoMind PhoneSDK)

Per MemoMind's Open Platform Terms, MemoMind's proprietary Web SDK (`gm-plugin-web-sdk.esm.js`) is **not** committed to this public repository.

1. Obtain MemoMind's `plugin-open-platform` SDK (`PhoneSDK`) under your MemoMind developer account.
2. Copy the standalone ESM SDK bundle into the git-ignored `memomind/vendor/` directory using the included setup script:
   ```sh
   node memomind/setup-sdk.mjs --sdk /path/to/plugin-open-platform/PhoneSDK
   ```
3. Optionally build a `.mmpkg` package at the same time (stages only the declared plugin runtime files into a clean temporary directory so `setup-sdk.mjs` is never packaged):
   ```sh
   node memomind/setup-sdk.mjs --sdk /path/to/plugin-open-platform/PhoneSDK --pack
   ```
   This outputs `dist/anvil-scribe-0.7.0.mmpkg` (git-ignored).

## Running in MemoMind Plugin Studio

1. Run `node memomind/setup-sdk.mjs --sdk <PhoneSDK>` so `memomind/vendor/gm-plugin-web-sdk.esm.js` is present.
2. Copy the runtime files (`manifest.json`, `index.html`, `style.css`, `plugin.js`, `config.js`, `paging.js`, and `vendor/`) into your local PhoneSDK checkout's `examples` directory as `anvil-scribe` (omit `setup-sdk.mjs`).
3. Open your `plugin-open-platform` workspace in MemoMind Plugin Studio, select **Anvil Scribe**, pair with **GM Web Bridge v2**, and sideload to your phone via Developer Workbench.

## First-Time Configuration

The plugin starts **offline by default** and sends zero requests until configured:

1. Tap **Configure server** (or the gear icon in the header).
2. Enter your **Scribe server URL** (`https://...` or loopback `http://127.0.0.1:8790` for local testing).
3. Enter your optional **API key** (`Authorization: Bearer`). Leave blank if your server authenticates via Tailscale identity.
   - API keys default to **session-only in memory**. Check **Remember API key in app storage** only if you want MemoMind's per-account `gm.storage` to persist the key across reloads.
4. Tap **Test connection**, then **Save & connect**.
5. Optionally adjust **Text size** (`Compact`, `Default`, `Large`) and **Ruled notebook paper** under **Display**.

## Glasses Button Gestures

- **Press:** Start or stop recording. When viewing a multi-page result on the HUD, advance to the next page (or return to ready on the final page).
- **Double press:** Cancel an active recording; go back a page on a result; when idle, display the latest memo on the HUD.
- **Hold:** Close the glasses HUD view (press once to reopen).

## Privacy & Device Terms

- Audio and transcripts are sent exclusively to your configured Scribe server — never to MemoMind or a third-party cloud.
- Every glasses upload carries permanent `excluded_device_terms` non-training provenance.
- Live previews (`/v1/memos/preview`) transcribe a rolling 30-second window and store nothing on the server.
