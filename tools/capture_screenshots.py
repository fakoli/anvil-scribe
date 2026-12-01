#!/usr/bin/env python3
"""Capture synthetic-data screenshots of the Anvil Scribe MemoMind plugin into docs/screenshots/."""
from __future__ import annotations

import pathlib
import sys
import tempfile
import threading

from playwright.sync_api import sync_playwright

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "server"))
sys.path.insert(0, str(REPO_ROOT / "tools"))

from anvil_scribe_server import service  # noqa: E402
from test_memomind_playwright import BRIDGE_INIT_SCRIPT, start_plugin_static_server  # noqa: E402


def main() -> None:
    out_dir = REPO_ROOT / "docs" / "screenshots"
    out_dir.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory() as tmp:
        cfg = service.ScribeConfig(
            router_url="http://127.0.0.1:8000",
            router_key="synthetic-router-key",
            allowed_logins=frozenset(),
            data_dir=pathlib.Path(tmp) / "data",
            client_token="demo-token",
            listen_host="127.0.0.1",
            listen_port=0,
            targets={
                "fast": service.Target(label="Fast", model="llm-fast", detail="Low latency", default=True),
                "heavy": service.Target(label="Heavy", model="llm-heavy", detail="Higher capacity", default=False),
            },
        )
        store = service.MemoStore(cfg.data_dir)
        m1 = store.create_text(
            "Ship the documentation site on Friday once Alex finishes reviewing the changelog and Jordan uploads the demo walkthrough.",
            origin="desktop_typed",
        )
        store.update(m1["id"], lambda rec: rec.update({
            "createdAt": "2026-04-15T13:05:00Z",
        }))
        m2 = store.create(b"synthetic-ogg", duration_ms=14000, origin="glasses")
        store.update(m2["id"], lambda rec: rec.update({
            "createdAt": "2026-04-15T14:22:00Z",
            "rawTranscript": "Send Sam a quick update that the release build is green and we will cut the tag tomorrow morning.",
            "transcript": "Send Sam a quick update that the release build is green and we will cut the tag tomorrow morning.",
        }))

        def fake_rewrite(prompt: str, alias: str, text: str) -> tuple[str, str]:
            if "email" in prompt.lower():
                return (
                    "Subject: Release Build Update\n\nHi Sam,\n\nThe release build is green and we plan to cut the tag tomorrow morning.\n\nBest,",
                    alias,
                )
            return (
                "- Release build is green\n- Cut the release tag tomorrow morning\n- Share update with Sam",
                alias,
            )

        srv = service.make_server(cfg, transcribe=lambda _: "", rewrite=fake_rewrite)
        scribe_url = f"http://127.0.0.1:{srv.server_address[1]}"
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        static_srv = start_plugin_static_server(REPO_ROOT / "memomind")
        static_url = f"http://127.0.0.1:{static_srv.server_address[1]}"

        storage = {
            "anvil-scribe.config.v1": {
                "serverUrl": scribe_url,
                "rememberKey": True,
                "textScale": "default",
                "ruledPaper": True,
            },
            "anvil-scribe.key.v1": "demo-token",
        }

        try:
            with sync_playwright() as p:
                browser = p.chromium.launch(headless=True)
                try:
                    ctx = browser.new_context(viewport={"width": 390, "height": 844}, device_scale_factor=2)
                    page = ctx.new_page()
                    page.expose_function("__pwStorageGet", lambda key: {"found": key in storage, "value": storage.get(key)})
                    page.expose_function("__pwStorageSet", lambda key, value: storage.__setitem__(key, value))
                    page.expose_function("__pwStorageRemove", lambda key: storage.pop(key, None))
                    page.expose_function("__pwStorageClear", lambda: storage.clear())
                    page.expose_function("__pwRecordHud", lambda op, text: None)
                    page.add_init_script(BRIDGE_INIT_SCRIPT)

                    page.goto(f"{static_url}/index.html", wait_until="domcontentloaded")
                    page.wait_for_function("document.querySelector('#tab-history-count').textContent === '(2)'")

                    # Open newest memo in Compose and generate Email + Summary Notebook tabs
                    page.click("button[role='tab'][data-tab='history']")
                    page.wait_for_selector("#history li")
                    page.locator("#history li summary").first.click()
                    page.locator("#history li button:has-text('Open in Compose')").first.click()
                    page.wait_for_selector("#view-compose:not([hidden])")

                    page.locator("#profile-chips button", has_text="Email").click()
                    page.click("#run")
                    page.wait_for_function("document.querySelector('#nb-text').textContent.includes('Release Build Update')")

                    page.locator("#profile-chips button", has_text="Summary").click()
                    page.select_option("#target", "heavy")
                    page.click("#run")
                    page.wait_for_function("document.querySelectorAll('#notebook-tabs button').length === 2")
                    page.locator("#notebook-tabs button").first.click()
                    page.wait_for_timeout(150)

                    def mask_display_host() -> None:
                        page.evaluate("""() => {
                            const sub = document.querySelector('#conn-sub');
                            if (sub) sub.textContent = 'Connected · scribe.example.test:8454';
                            const foot = document.querySelector('#foot');
                            if (foot) foot.textContent = 'Audio and text go only to scribe.example.test:8454. Nothing leaves your server.';
                        }""")

                    mask_display_host()
                    page.screenshot(path=str(out_dir / "memomind-scribe-compose.png"), full_page=True)

                    # History view screenshot
                    page.click("button[role='tab'][data-tab='history']")
                    page.wait_for_selector("#history li summary .badge")
                    page.wait_for_timeout(150)
                    mask_display_host()
                    page.screenshot(path=str(out_dir / "memomind-scribe-history.png"), full_page=True)

                    # Settings view screenshot (mask port to generic display placeholder)
                    page.click("#btn-settings")
                    page.wait_for_selector("#view-settings:not([hidden])")
                    page.fill("#cfg-server-url", "https://scribe.example.test:8454")
                    page.wait_for_timeout(150)
                    mask_display_host()
                    page.screenshot(path=str(out_dir / "memomind-scribe-settings.png"), full_page=True)
                    ctx.close()
                finally:
                    browser.close()
        finally:
            static_srv.shutdown()
            static_srv.server_close()
            srv.shutdown()
            srv.server_close()

    for img in sorted(out_dir.glob("*.png")):
        print(f"CAPTURED {img.relative_to(REPO_ROOT)} ({img.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
