#!/usr/bin/env python3
"""Self-contained Playwright E2E test for the Anvil Scribe MemoMind Web plugin.

Runs the MemoMind plugin directly against the real bundled `anvil_scribe_server`
on loopback 127.0.0.1 (with synthetic in-process transcriber/rewriter, zero network).
If `memomind/vendor/gm-plugin-web-sdk.esm.js` is not present locally (the default in
public checkouts), the local test server serves a minimal in-memory SDK test shim.

Run with:
    uv run --with playwright python3 tools/test_memomind_playwright.py
"""
from __future__ import annotations

import http.server
import json
import pathlib
import socketserver
import sys
import tempfile
import threading
from typing import Any

from playwright.sync_api import Page, sync_playwright

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "server"))

from anvil_scribe_server import service  # noqa: E402

# Minimal test-only ESM stub used when the user has not installed MemoMind's PhoneSDK bundle.
SDK_TEST_SHIM = r"""
export function opusRecordingToOgg({ data }) {
  return new Blob([data || new Uint8Array([0x4f, 0x67, 0x67, 0x53])], { type: 'audio/ogg' });
}

export function createGMPlugin() {
  const listeners = new Map();
  let seq = 0;
  const pending = new Map();

  window.__memoPluginBootstrap = () => {};
  window.__memoPluginResolve = (resp) => {
    const p = pending.get(resp.requestId);
    if (!p) return;
    pending.delete(resp.requestId);
    if (resp.ok) p.resolve(resp.result);
    else p.reject(Object.assign(new Error(resp.error?.message || 'error'), { code: resp.error?.code || 'ERROR' }));
  };
  window.__memoPluginEmit = (event) => {
    for (const fn of listeners.get(event.name) || []) fn(event.data, event);
  };

  function call(method, params = {}) {
    const requestId = `req-${++seq}`;
    return new Promise((resolve, reject) => {
      pending.set(requestId, { resolve, reject });
      window.MemoPluginBridge.postMessage(JSON.stringify({
        version: '2.0',
        requestId,
        runtimeGeneration: 1,
        method,
        params,
      }));
    });
  }

  return {
    ready: () => call('runtime.ready'),
    on: (name, fn) => {
      if (!listeners.has(name)) listeners.set(name, new Set());
      listeners.get(name).add(fn);
      return () => listeners.get(name)?.delete(fn);
    },
    runtime: {
      getCapabilities: () => call('runtime.getCapabilities'),
      getLifecycleState: () => call('runtime.getLifecycleState'),
    },
    device: {
      getInfo: () => call('device.getInfo'),
      subscribeEvents: (types) => call('device.subscribeEvents', { types }),
      unsubscribeEvents: (subscriptionId) => call('device.unsubscribeEvents', { subscriptionId }),
    },
    display: {
      createPage: () => call('display.createPage'),
      updateText: (p) => call('display.updateText', p),
      closePage: () => call('display.closePage'),
    },
    storage: {
      get: (key) => call('storage.get', { key }),
      set: (key, value) => call('storage.set', { key, value }),
      remove: (key) => call('storage.remove', { key }),
      clear: () => call('storage.clear'),
    },
    audio: {
      openCapture: async (options = {}) => {
        const ticket = await call('audio.openCapture', options);
        let stopped = false;
        let timer = null;
        let ctrl = null;
        const stream = new ReadableStream({
          start(controller) {
            ctrl = controller;
            controller.enqueue({
              frameLengths: [6, 6],
              droppedFrameCount: 0,
              data: new Uint8Array(12).fill(0x78),
            });
            timer = setInterval(() => {
              if (stopped) return;
              controller.enqueue({
                frameLengths: [6, 6],
                droppedFrameCount: 0,
                data: new Uint8Array(12).fill(0x78),
              });
            }, 35);
          },
          cancel() {
            stopped = true;
            clearInterval(timer);
          },
        });
        return {
          sessionId: ticket.sessionId,
          stream,
          async stop() {
            if (!stopped) {
              stopped = true;
              clearInterval(timer);
              try { ctrl?.close(); } catch {}
            }
            return call('audio.stopCapture', { sessionId: ticket.sessionId });
          },
        };
      },
    },
    close: () => {},
  };
}
"""

BRIDGE_INIT_SCRIPT = r"""
(() => {
  const GEN = 1;
  let audioSeq = 0;
  function respond(requestId, result) {
    window.__memoPluginResolve({ version: '2.0', requestId, runtimeGeneration: GEN, ok: true, result });
  }
  window.__mockEmitButton = (action) => {
    window.__memoPluginEmit({ version: '2.0', runtimeGeneration: GEN, name: 'device.button', data: { action } });
  };
  window.MemoPluginBridge = {
    postMessage(raw) {
      const req = JSON.parse(raw);
      const { requestId, method, params } = req;
      Promise.resolve().then(async () => {
        if (method === 'runtime.ready') respond(requestId, { ready: true });
        else if (method === 'runtime.getCapabilities') {
          respond(requestId, { display: ['text'], events: ['button', 'connection'], audio: { codec: 'opus', sampleRate: 16000, channels: 1 }, storage: true });
        } else if (method === 'runtime.getLifecycleState') respond(requestId, { state: 'running' });
        else if (method === 'device.getInfo') respond(requestId, { connected: true });
        else if (method === 'device.subscribeEvents') respond(requestId, { subscriptionId: 'sub-1' });
        else if (method === 'device.unsubscribeEvents') respond(requestId, { unsubscribed: true });
        else if (method === 'display.createPage') { await window.__pwRecordHud('create', ''); respond(requestId, { pageId: 'p1' }); }
        else if (method === 'display.updateText') { await window.__pwRecordHud('update', params?.text ?? ''); respond(requestId, { updated: true }); }
        else if (method === 'display.closePage') { await window.__pwRecordHud('close', ''); respond(requestId, { closed: true }); }
        else if (method === 'storage.get') respond(requestId, await window.__pwStorageGet(params.key));
        else if (method === 'storage.set') { await window.__pwStorageSet(params.key, params.value); respond(requestId, { saved: true }); }
        else if (method === 'storage.remove') { await window.__pwStorageRemove(params.key); respond(requestId, { removed: true }); }
        else if (method === 'storage.clear') { await window.__pwStorageClear(); respond(requestId, { cleared: true }); }
        else if (method === 'audio.openCapture') {
          const sessionId = `audio-${++audioSeq}`;
          respond(requestId, { sessionId });
        } else if (method === 'audio.stopCapture') {
          respond(requestId, { sessionId: params?.sessionId || 'audio-1', durationMs: 1200, frameCount: 60, opusBytes: 360, deliveredFrameCount: 60, droppedFrameCount: 0 });
        }
      });
    },
  };
  const t = setInterval(() => {
    if (typeof window.__memoPluginBootstrap === 'function') {
      clearInterval(t);
      window.__memoPluginBootstrap('pw-session', GEN);
    }
  }, 5);
})();
"""


class ThreadedHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def start_plugin_static_server(plugin_dir: pathlib.Path) -> ThreadedHTTPServer:
    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=str(plugin_dir), **kwargs)

        def log_message(self, format: str, *args: Any) -> None:
            return

        def do_GET(self):
            if self.path.split("?", 1)[0] == "/vendor/gm-plugin-web-sdk.esm.js":
                # Always serve the hermetic test shim so E2E works identically
                # whether or not a local PhoneSDK bundle is installed in vendor/.
                body = SDK_TEST_SHIM.encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/javascript; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            super().do_GET()

    srv = ThreadedHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


def run_e2e() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        cfg = service.ScribeConfig(
            router_url="http://127.0.0.1:8000",
            router_key="synthetic-router-key",
            allowed_logins=frozenset(),
            data_dir=pathlib.Path(tmp) / "data",
            client_token="demo-scribe-token",
            listen_host="127.0.0.1",
            listen_port=0,
            targets={
                "fast": service.Target(label="Fast", model="llm-fast", detail="Low latency", default=True),
                "heavy": service.Target(label="Heavy", model="llm-heavy", detail="Higher capacity", default=False),
            },
        )
        preview_n = {"n": 0}

        def fake_transcribe(audio: bytes) -> str:
            preview_n["n"] += 1
            return "Ship the docs site on Friday after Alex reviews the changelog."

        def fake_rewrite(prompt: str, alias: str, text: str) -> tuple[str, str]:
            return f"Subject: Docs Launch ({alias})\n\nHi,\n\n{text}\n\nBest,", alias

        scribe_srv = service.make_server(cfg, transcribe=fake_transcribe, rewrite=fake_rewrite)
        scribe_port = scribe_srv.server_address[1]
        threading.Thread(target=scribe_srv.serve_forever, daemon=True).start()

        static_srv = start_plugin_static_server(REPO_ROOT / "memomind")
        static_url = f"http://127.0.0.1:{static_srv.server_address[1]}"
        scribe_url = f"http://127.0.0.1:{scribe_port}"

        storage: dict[str, Any] = {}
        hud_log: list[tuple[str, str]] = []
        errors: list[str] = []

        try:
            with sync_playwright() as p:
                browser = p.chromium.launch(headless=True)
                try:
                    ctx = browser.new_context(viewport={"width": 390, "height": 844})
                    page: Page = ctx.new_page()
                    page.on("pageerror", lambda err: errors.append(f"pageerror: {err}"))
                    page.on("console", lambda msg: errors.append(f"console.error: {msg.text}") if msg.type == "error" else None)
                    page.expose_function("__pwStorageGet", lambda key: {"found": key in storage, "value": storage.get(key)})
                    page.expose_function("__pwStorageSet", lambda key, value: storage.__setitem__(key, value))
                    page.expose_function("__pwStorageRemove", lambda key: storage.pop(key, None))
                    page.expose_function("__pwStorageClear", lambda: storage.clear())
                    page.expose_function("__pwRecordHud", lambda op, text: hud_log.append((op, text)))
                    page.add_init_script(BRIDGE_INIT_SCRIPT)

                    page.goto(f"{static_url}/index.html", wait_until="domcontentloaded")
                    page.wait_for_selector("#setup-banner:not([hidden])")
                    assert page.locator("#glasses-state").text_content() == "Connected"

                    # Configure real loopback Scribe v3 backend with Bearer token
                    page.click("#btn-open-setup")
                    page.fill("#cfg-server-url", scribe_url)
                    page.fill("#cfg-api-key", "demo-scribe-token")
                    page.click("#cfg-test")
                    page.wait_for_function("document.querySelector('#cfg-feedback').textContent.includes('Connected (8 profiles, 2 model targets)')")
                    page.check("#cfg-remember-key")
                    page.click("#cfg-save")
                    page.wait_for_selector("#view-compose:not([hidden])")
                    page.wait_for_function("document.querySelector('#conn-sub').textContent.includes('Connected')")

                    # Record memo -> live preview -> saves to real Scribe v3 store -> rewrite in Notebook
                    page.click("#record")
                    page.wait_for_function("document.querySelector('#record').dataset.state === 'recording'")
                    page.wait_for_timeout(200)
                    page.click("#record")
                    page.wait_for_function("document.querySelector('#live').textContent.includes('Alex reviews the changelog')", timeout=6000)

                    # Pick Email chip and run Rewrite -> Notebook sheet renders rewritten email
                    page.locator("#profile-chips button", has_text="Email").click()
                    page.click("#run")
                    page.wait_for_function("document.querySelector('#nb-text').textContent.includes('Subject: Docs Launch')", timeout=6000)
                    assert page.locator("#tab-history-count").text_content() == "(1)"

                    # Push Notebook page to glasses HUD
                    hud_before = len(hud_log)
                    page.click("#nb-hud")
                    page.wait_for_function("document.querySelector('#toast').textContent.includes('glasses')")
                    assert len(hud_log) > hud_before and "Docs Launch" in hud_log[-1][1]

                    # Verify real Scribe v3 store recorded glasses provenance
                    memos = list((cfg.data_dir).glob("*.json"))
                    memo_docs = [json.loads(m.read_text(encoding="utf-8")) for m in memos if m.name != "profiles.json"]
                    assert memo_docs and memo_docs[0]["trainingPolicy"] == "excluded_device_terms"

                    assert not errors, f"unexpected browser errors: {errors}"
                    print("PASS: Anvil Scribe MemoMind plugin <-> bundled Scribe v3 server E2E")
                    ctx.close()
                finally:
                    browser.close()
        finally:
            static_srv.shutdown()
            static_srv.server_close()
            scribe_srv.shutdown()
            scribe_srv.server_close()


if __name__ == "__main__":
    run_e2e()
