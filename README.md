# Anvil Scribe

Cross-platform GPU-accelerated desktop studio for **Anvil Scribe**, built with Rust and Zed’s [`gpui`](https://gpui.rs) framework (Metal on macOS, Vulkan/Blade on Linux, DirectX on Windows).

## Highlights

- **Cross-platform native GPU rendering:** Powered by `gpui 0.2.2` with native macOS vibrancy (`WindowBackgroundAppearance::Blurred`), native macOS menu bar integration, and crisp opaque rendering on Linux and Windows.
- **Offline by default:** Launches offline with a deterministic in-process synthetic fixture provider (`fixture-v1`) — zero network sockets open and zero audio hardware probed at startup. Connecting to a live Anvil Scribe v3 server over HTTPS or loopback HTTP is strictly opt-in (with an optional off-by-default auto-connect setting).
- **Persistent non-secret preferences:** Saves appearance, text scale, ruled-paper mode, validated server URL, non-secret OS Keychain reference labels, per-profile default targets, and custom model targets atomically to your local config directory (`0600` on Unix) — never writing raw secrets, transcripts, or drafts to disk.
- **Native audio & OS Keychain:** Opt-in `cpal` live microphone capture with live preview streaming, native `.wav`/`.ogg` file import, and direct in-process macOS Keychain storage (`com.fakoli.anvil-scribe`) for Bearer tokens and custom target credentials.
- **Landscape-first editorial workspace:**
  - **Compose:** Frosted **Source** panel (live recording, audio import, transcript `Copy` / native macOS `Share`, Profile + Model selectors honoring per-profile default models) beside a ruled editorial **Notebook** with physical page-index tabs (`Profile · model`) and per-page `Copy`, native macOS `Share`, `Re-run`, and `Delete`.
  - **History:** Compact collapsible roll-up / roll-down table showing generated profile badges, full inline transcript, per-output actions, and inline Profile + Model re-encoding (`Generate`).
  - **Profiles:** Master–detail view with all 8 read-only built-in Anvil Scribe profiles plus custom profile creation/duplication and per-profile default model assignment.
  - **Settings:** Two-pane Settings (`General`, `Models`, `Display`, `About`) with Dark/Light themes, `A− / A+` text scale (`87.5%–200%`), Notebook ruled-paper toggle, OS Keychain credential management, and non-secret `credential_ref` validation.
  - **Provenance firewall:** Permanent `excluded_device_terms` non-training exclusion on smart-glasses memos.
  - **Native menu bar & keyboard shortcuts:** `⌘↵` / `Ctrl+↵` Rewrite, `⌘⇧C` / `Ctrl+Shift+C` Copy Notebook page, `⌘N` New memo, `⌘R` Record / Stop, `⌘I` Import audio, `⌘1`/`⌘2`/`⌘3` Switch tabs, `⌘,` Settings, `⌘=`/`⌘-`/`⌘0` Text zoom, `⌘Q` Quit.

## Run & test

```sh
cargo test
cargo run
```

## Build a macOS `.app` bundle

```sh
tools/bundle_macos.sh
```

This builds the release binary, generates a Retina `AnvilScribe.icns` icon at build time, validates `Info.plist` with `plutil`, and writes `target/bundle/Anvil Scribe.app`. Pass `--skip-build` to reuse an existing release binary or `--install` to copy the bundle to `/Applications/Anvil Scribe.app`.
