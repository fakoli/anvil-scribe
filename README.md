# Anvil Scribe

Cross-platform GPU-accelerated desktop studio for **Anvil Scribe**, built with Rust and Zed’s [`gpui`](https://gpui.rs) framework (Metal on macOS, Vulkan/Blade on Linux, DirectX on Windows).

## Highlights

- **Cross-platform native GPU rendering:** Powered by `gpui 0.2.2` with native macOS vibrancy (`WindowBackgroundAppearance::Blurred`) and crisp opaque rendering on Linux and Windows.
- **Offline by default:** Ships with a deterministic in-process synthetic fixture provider (`fixture-v1`). Zero network sockets open and zero raw credentials or notes are written to disk.
- **Landscape-first editorial workspace:**
  - **Compose:** Frosted **Source** panel (`New`, `Delete`, transcript `Copy` / native macOS `Share`, Profile + Model selectors honoring per-profile default models) beside a ruled editorial **Notebook** with physical page-index tabs (`Profile · model`) and per-page `Copy`, native macOS `Share`, `Re-run`, and `Delete`.
  - **History:** Compact collapsible roll-up / roll-down table showing generated profile badges, full inline transcript, per-output actions, and inline Profile + Model re-encoding (`Generate`).
  - **Profiles:** All 8 read-only built-in Anvil Scribe profiles plus custom profile creation/duplication, with per-profile default model assignment on every profile.
  - **Settings:** Two-pane Settings (`General`, `Models`, `Display`, `About`) with Dark/Light themes, `A− / A+` text scale (`87.5%–200%`), Notebook ruled-paper toggle, Anvil Serving model aliases (`llm.voice`, `llm.primary`, `llm.secondary`), and non-secret `credential_ref` validation for custom targets.
  - **Provenance firewall:** Permanent `excluded_device_terms` non-training exclusion on smart-glasses memos.
  - **Keyboard shortcuts:** `⌘↵` / `Ctrl+↵` Rewrite, `⌘⇧C` / `Ctrl+Shift+C` Copy active Notebook page.

## Run & test

```sh
cargo test
cargo run
```
