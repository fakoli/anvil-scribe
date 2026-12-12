#!/usr/bin/env python3
"""Browser Studio acceptance test with an isolated synthetic Scribe API.

Run explicitly when Playwright is available:

    uv run --with playwright python3 -m unittest tests.test_browser_studio
"""

from __future__ import annotations

import http.server
import importlib.util
import json
import math
import pathlib
import re
import secrets
import sys
import socketserver
import tempfile
import threading
import unittest
import wave
from urllib.parse import urlsplit


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
MEMOMIND_DIR = REPO_ROOT / "memomind"


class ThreadedHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def synthetic_audio(path: pathlib.Path) -> None:
    samples = []
    for length, amplitude in ((16_000, 0), (9_600, 7_000), (12_800, 0), (9_600, 6_500), (64_000, 0)):
        if not amplitude:
            samples.extend([0] * length)
            continue
        samples.extend(int(amplitude * math.sin(2 * math.pi * 440 * sample / 16_000)) for sample in range(length))
    with wave.open(str(path), "wb") as output:
        output.setnchannels(1)
        output.setsampwidth(2)
        output.setframerate(16_000)
        output.writeframes(b"".join(int(sample).to_bytes(2, "little", signed=True) for sample in samples))


class BrowserStudioServer(ThreadedHTTPServer):
    def __init__(self, directory: pathlib.Path):
        self.directory = directory
        self.memos: dict[str, dict] = {}
        self.preview_requests: list[dict[str, object]] = []
        self.live_draft_request: dict[str, object] | None = None
        self.upload_has_wav = False
        self.upload_count = 0
        self.fail_next_save = False
        self.save_keys = []
        self.profile = {
            "id": "task-list", "label": "Task list", "description": "Turn speech into tasks.",
            "prompt": "Return one checkbox task per line.", "target": "fast", "builtin": False,
        }
        self.targets = [{"id": "fast", "label": "Fast", "detail": "Synthetic", "default": True}]
        super().__init__(("127.0.0.1", 0), self.make_handler())

    def make_handler(self):
        parent = self

        class Handler(http.server.SimpleHTTPRequestHandler):
            def __init__(self, *args, **kwargs):
                super().__init__(*args, directory=str(parent.directory), **kwargs)

            def log_message(self, format: str, *args) -> None:
                return

            def send_json(self, status: int, body: object) -> None:
                data = json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self) -> None:
                path = urlsplit(self.path).path
                if path == "/favicon.ico":
                    self.send_response(204)
                    self.end_headers()
                    return
                if path == "/config.json":
                    return self.send_json(200, {"endpoint": f"http://127.0.0.1:{parent.server_port}", "profile": parent.profile["id"]})
                if path == "/v1/memos/profiles":
                    return self.send_json(200, {"profiles": [parent.profile]})
                if path == "/v1/memos/targets":
                    return self.send_json(200, {"targets": parent.targets})
                if path == "/v1/memos":
                    return self.send_json(200, {"memos": list(parent.memos.values())})
                if path.startswith("/v1/memos/"):
                    memo = parent.memos.get(path.rsplit("/", 1)[-1])
                    return self.send_json(200, memo) if memo else self.send_json(404, {"error": "not found"})
                return super().do_GET()

            def do_POST(self) -> None:
                path = urlsplit(self.path).path
                if path == "/v1/memos/preview":
                    raw_form = self.rfile.read(int(self.headers.get("Content-Length", "0")))
                    form = raw_form.decode("utf-8", "replace")
                    profile = self.multipart_value(form, "profile") or parent.profile["id"]
                    target = self.multipart_value(form, "target") or "fast"
                    revision = int(self.multipart_value(form, "clientRevision") or "1")
                    parent.preview_requests.append({"profile": profile, "target": target, "steering": self.multipart_value(form, "steering"), "revision": revision, "has_wav": b"RIFF" in raw_form and b"WAVE" in raw_form})
                    return self.send_json(200, {"transcript": "Buy milk by Tuesday.", "draft": "- [ ] Buy milk by Tuesday", "profile": profile, "target": target, "clientRevision": revision})
                if path == "/v1/memos":
                    raw_form = self.rfile.read(int(self.headers.get("Content-Length", "0")))
                    parent.upload_count += 1
                    parent.upload_has_wav = b"RIFF" in raw_form and b"WAVE" in raw_form
                    memo = {"id": "memo-1", "origin": "web", "createdAt": "2026-01-01T00:00:00Z", "durationMs": 1000, "rawTranscript": "Buy milk by Tuesday.", "transcript": "Buy milk by Tuesday.", "transcriptRevision": 1, "outputs": []}
                    parent.memos[memo["id"]] = memo
                    return self.send_json(201, memo)
                if path == "/v1/memos/memo-1/live-draft":
                    memo = parent.memos["memo-1"]
                    request = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
                    parent.live_draft_request = {**request, "idempotency_key": self.headers.get("Idempotency-Key")}
                    parent.save_keys.append(self.headers.get("Idempotency-Key"))
                    if parent.fail_next_save:
                        parent.fail_next_save = False
                        return self.send_json(503, {"error": "Busy"})
                    profile = request["profile"]
                    memo["outputs"] = [{"id": "output-1", "profile": profile, "profileLabel": "Task list" if profile == parent.profile["id"] else "Freeform", "target": request["target"], "text": request["draft"], "ms": 12, "steering": request["steering"],
                                        "idempotencyKey": self.headers.get("Idempotency-Key"),
                                        "clientRevision": request["clientRevision"],
                                        "transcriptRevision": request["expectedRevision"]}]
                    return self.send_json(200, {"output": memo["outputs"][0]})
                return self.send_json(404, {"error": "not found"})

            @staticmethod
            def multipart_value(body: str, name: str) -> str:
                match = re.search(rf'name="{re.escape(name)}"\r?\n\r?\n([^\r\n]*)', body)
                return match.group(1) if match else ""

            def do_DELETE(self) -> None:
                if urlsplit(self.path).path == "/v1/memos/memo-1":
                    parent.memos.pop("memo-1", None)
                    self.send_response(204)
                    self.end_headers()
                    return
                self.send_json(404, {"error": "not found"})

        return Handler


@unittest.skipUnless(importlib.util.find_spec("playwright"), "Playwright is optional for the offline suite")
class BrowserStudioTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        from playwright.sync_api import sync_playwright

        cls.playwright = sync_playwright().start()
        cls.temporary = tempfile.TemporaryDirectory()
        cls.audio_file = pathlib.Path(cls.temporary.name) / "dictation.wav"
        synthetic_audio(cls.audio_file)
        cls.server = BrowserStudioServer(MEMOMIND_DIR)
        threading.Thread(target=cls.server.serve_forever, daemon=True).start()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.server.shutdown()
        cls.server.server_close()
        cls.playwright.stop()
        cls.temporary.cleanup()

    def setUp(self) -> None:
        self.server.memos.clear()
        self.server.preview_requests.clear()
        self.server.save_keys.clear()
        self.server.upload_count = 0
        self.server.fail_next_save = False
        self.browser = self.playwright.chromium.launch(channel="chrome", headless=True, args=["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream", f"--use-file-for-fake-audio-capture={self.audio_file}"])
        self.page = self.browser.new_page(viewport={"width": 1280, "height": 840})
        self.errors: list[str] = []
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        self.page.on("console", lambda message: self.errors.append(message.text) if message.type == "error" else None)
        self.page.goto(f"http://127.0.0.1:{self.server.server_port}/index.html?studio=1", wait_until="domcontentloaded")
        self.page.wait_for_function("document.querySelector('#status')?.textContent === 'Ready' && document.querySelector('#record:enabled')")

    def tearDown(self) -> None:
        self.browser.close()

    def test_compose_controls_record_and_fit(self) -> None:
        page = self.page
        for selector in ("#record", "#new-memo", "#browser-profile", "#target", "#browser-prompt", "#browser-mic", "#browser-devices", "#browser-draft", "#browser-transcript", "#browser-save-text", "#browser-sync"):
            self.assertTrue(page.locator(selector).is_visible(), selector)
        self.assertTrue(page.locator("#browser-draft-copy").is_hidden())
        self.assertTrue(page.locator("#browser-prompt").is_editable())

        self.assertEqual(page.locator("#record").inner_text().strip(), "")
        self.assertTrue(page.get_by_role("button", name="Start recording").is_visible())
        self.assertTrue(page.get_by_role("group", name="Live dictation controls").is_visible())
        self.assertTrue(page.get_by_role("group", name="Transcript", exact=True).is_visible())
        for width, height in ((1280, 840), (1024, 768), (820, 560), (768, 1024), (390, 844), (320, 690)):
            page.set_viewport_size({"width": width, "height": height})
            boxes = page.locator("button:visible, input:visible, select:visible, textarea:visible").evaluate_all("els => els.map(el => { const r = el.getBoundingClientRect(); return [r.left, r.top, r.right, r.bottom]; })")
            self.assertTrue(boxes)
            self.assertTrue(all(left >= 0 and right <= width for left, _top, right, _bottom in boxes))
            self.assertTrue(page.evaluate("document.documentElement.scrollWidth <= window.innerWidth"))
            self.assertTrue(page.locator("button:visible").evaluate_all(
                "buttons => buttons.every(button => button.scrollWidth <= button.clientWidth + 1)"
            ))
            if width >= 820:
                self.assertTrue(all(top >= 0 and bottom <= height for _left, top, _right, bottom in boxes))

        page.set_viewport_size({"width": 1280, "height": 840})
        self.assertEqual(page.locator("#browser-prompt").input_value(), "Return one checkbox task per line.")
        page.locator("#browser-prompt").fill("Keep a concise task list.")
        page.locator("#browser-devices").click()
        page.wait_for_function("document.querySelector('#browser-mic').options.length > 1", timeout=5_000)
        page.locator("#record").click()
        page.wait_for_function("document.querySelector('#record').dataset.state === 'recording'")
        self.assertGreater(page.locator("#browser-mic option").count(), 1)
        page.wait_for_function("document.querySelector('#browser-draft-text').textContent.includes('Buy milk')", timeout=15_000)
        self.assertTrue(page.locator("#browser-draft-copy").is_visible())
        self.assertTrue(self.server.preview_requests)
        self.assertEqual(self.server.preview_requests[0], {"profile": "freeform", "target": "fast", "steering": "Keep a concise task list.", "revision": 1, "has_wav": True})
        page.locator("#record").click()
        page.wait_for_function("document.querySelector('#record').dataset.state === 'idle'")
        page.wait_for_function("document.querySelector('#nb-text').textContent.includes('Buy milk')")
        self.assertTrue(self.server.upload_has_wav)
        self.assertIsNotNone(self.server.live_draft_request)
        self.assertEqual(self.server.live_draft_request["profile"], "freeform")
        self.assertEqual(self.server.live_draft_request["steering"], "Keep a concise task list.")
        self.assertEqual(self.server.live_draft_request["clientRevision"], 1)
        self.assertTrue(self.server.live_draft_request["idempotency_key"])
        self.assertFalse(self.errors, self.errors)

    def test_cancel_and_failed_save_recovery(self) -> None:
        page = self.page
        page.locator("#record").click()
        page.locator("#browser-cancel").click()
        page.wait_for_selector("#record:enabled[data-state=idle]")
        self.assertEqual(self.server.upload_count, 0)
        self.server.fail_next_save = True
        page.locator("#record").click()
        page.wait_for_selector("#browser-draft-copy", timeout=15_000)
        page.get_by_role("button", name="Stop and save").click()
        page.wait_for_selector("#retry:enabled")
        self.assertTrue(page.locator("#record").is_disabled())
        with page.expect_download() as recovery:
            page.locator("#browser-download").click()
        with wave.open(str(recovery.value.path()), "rb") as recording:
            self.assertEqual((recording.getnchannels(), recording.getframerate(), recording.getsampwidth()), (1, 16000, 2))
            self.assertGreater(recording.getnframes(), 0)
        page.locator("#retry").click()
        page.wait_for_selector("#nb-text")
        self.assertEqual(self.server.upload_count, 1)
        self.assertEqual(len(self.server.save_keys), 2)
        self.assertTrue(self.server.save_keys[0])
        self.assertEqual(self.server.save_keys[0], self.server.save_keys[1])
        self.assertEqual(page.inner_text("#status"), "Saved to Scribe.")

    def test_rewrite_after_lost_response_and_studio_crud(self) -> None:
        """Use the bundled backend so the browser cannot define its own save contract."""
        from unittest.mock import patch

        from playwright.sync_api import expect

        sys.path.insert(0, str(REPO_ROOT / "server"))
        try:
            from anvil_scribe_server import service
        finally:
            sys.path.pop(0)

        rewrites = []
        def rewrite(prompt, alias, transcript):
            rewrites.append(transcript)
            if len(rewrites) == 2:
                raise TimeoutError("Synthetic terminal failure")
            return f"- [ ] {transcript}", alias

        session = secrets.token_hex()
        config = service.ScribeConfig(
            router_url="http://127.0.0.1:8000", router_key=session, client_token=session,
            allowed_logins=frozenset(), data_dir=pathlib.Path(self.temporary.name) / "data",
            listen_port=0, targets={"fast": service.Target(label="Fast", model="fast", default=True)},
        )
        server = service.make_server(config, transcribe=lambda _: "Buy apples.", rewrite=rewrite)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        endpoint = f"http://127.0.0.1:{server.server_port}"
        page = self.page
        page.route("**/config.json", lambda route: route.fulfill(json={"endpoint": endpoint, "profile": "email"}))
        keys = []

        def send_to_fixture(route):
            headers = {**route.request.headers, "Authorization": f"Bearer {session}"}
            if route.request.url.endswith("/process"):
                keys.append(route.request.headers["idempotency-key"])
                if len(keys) in (1, 3):
                    # Lose both replies. Only the first receipt is pruned, while
                    # both outputs remain in the real server's saved memo.
                    limit = 0 if len(keys) == 1 else service.MAX_MEMO_JOBS
                    with patch.object(service, "MAX_MEMO_JOBS", limit):
                        response = route.fetch(headers=headers)
                    self.assertTrue(response.ok)
                    return route.abort("connectionreset")
            return route.continue_(headers=headers)

        page.route(endpoint + "/v1/**", send_to_fixture)
        page.reload()
        page.wait_for_selector("#record:enabled")
        page.click("#tab-profiles")
        page.click("#new-profile")
        page.fill("#f-label", "Errands")
        page.fill("#f-prompt", "Create a checklist.")
        page.select_option("#f-target", "fast")
        page.click("#f-save")
        profile = page.locator("#profile-list button").filter(has_text="Errands")
        profile.click()
        page.fill("#f-prompt", "Create a short checklist.")
        page.click("#f-save")
        page.wait_for_selector("#profile-form[hidden]", state="attached")
        page.click("#tab-compose")
        page.select_option("#browser-profile", label="Errands")
        expect(page.locator("#browser-prompt")).to_have_value("Create a short checklist.")
        page.fill("#browser-transcript", "Buy milk.")
        page.click("#browser-save-text")
        page.wait_for_selector("#record:enabled")
        page.fill("#browser-transcript", "Buy oat milk.")
        page.click("#run")
        page.wait_for_selector('#notebook-sheet[data-state="failed"]')
        page.click("#nb-rerun")
        expect(page.locator("#nb-text")).to_have_text("- [ ] Buy oat milk.")
        self.assertEqual(len(keys), 1)
        self.assertEqual(rewrites, ["Buy oat milk."])
        # A confirmed failed job must get a fresh key. A successful Re-run also
        # starts a distinct operation, leaving the previous page in place.
        page.click("#nb-rerun")
        page.wait_for_selector('#notebook-sheet[data-state="failed"]')
        page.click("#nb-rerun")
        page.wait_for_selector('#notebook-sheet[data-state="failed"]')
        page.click("#nb-rerun")
        page.wait_for_selector('#notebook-sheet[data-state="ready"]')
        self.assertEqual(len(keys), 3)
        self.assertEqual(len(set(keys)), 3)
        self.assertEqual(rewrites, ["Buy oat milk."] * 3)
        expect(page.locator("#notebook-tabs button")).to_have_count(2)
        page.once("dialog", lambda dialog: dialog.accept())
        page.click("#browser-delete-output")
        expect(page.locator("#notebook-tabs button")).to_have_count(1)
        page.once("dialog", lambda dialog: dialog.accept())
        page.click("#browser-delete-output")
        page.wait_for_selector("#browser-draft")
        page.click("#tab-history")
        page.locator("#history summary").first.click()
        page.get_by_role("button", name="Open in Compose").click()
        expect(page.locator("#browser-transcript")).to_have_value("Buy oat milk.")
        page.click("#new-memo")
        with page.expect_file_chooser() as chooser:
            page.click("#browser-import")
        chooser.value.set_files(self.audio_file)
        expect(page.locator("#browser-transcript")).to_have_value("Buy apples.")
        page.click("#tab-profiles")
        profile.click()
        page.click("#f-delete")
        page.click("#f-delete")
        expect(profile).to_have_count(0)

    def test_saved_import_and_malformed_replies(self) -> None:
        from playwright.sync_api import expect

        page = self.page
        memo = {"id": "import-1", "transcript": None, "transcriptRevision": 1, "outputs": []}
        self.server.memos[memo["id"]] = memo
        page.route("**/v1/memos", lambda route: route.fulfill(status=503, json={"id": memo["id"], "error": "busy"}))
        with page.expect_file_chooser() as chooser:
            page.click("#browser-import")
        chooser.value.set_files(self.audio_file)
        expect(page.locator("#status")).to_contain_text("audio is kept")
        page.fill("#browser-transcript", "Buy milk.")
        updated = {**memo, "transcript": "Buy milk.", "transcriptRevision": 2}
        page.route("**/v1/memos/import-1/transcript", lambda route: route.fulfill(json=updated))
        page.route("**/v1/memos/import-1/process", lambda route: route.fulfill(json={"output": None}))
        page.click("#run")
        page.wait_for_selector('#notebook-sheet[data-state="failed"]')
        expect(page.locator("#status")).to_have_text("Rewrite failed")
        page.route("**/v1/memos/targets", lambda route: route.fulfill(json={"targets": "bad"}))
        page.click("#browser-sync")
        page.wait_for_selector("#setup-banner")
        self.assertTrue(page.is_enabled("#btn-settings"))
        page.unroute("**/v1/memos/targets")
        page.click("#btn-open-setup")
        page.click("#cfg-save")
        page.wait_for_selector("#record:enabled")

    def test_mismatched_rewrite_receipts_and_invalid_memo(self) -> None:
        page = self.page
        memo = {"id": "new", "transcript": "Buy milk.", "transcriptRevision": 1, "outputs": []}
        page.route("**/v1/memos", lambda route: route.fulfill(json=memo))
        page.fill("#browser-transcript", memo["transcript"])
        page.click("#browser-save-text")
        page.wait_for_selector("#record:enabled")
        for wrong_field, value in (("idempotencyKey", "other-job"), ("transcriptRevision", 2)):
            def mismatch(route):
                output = {
                    "id": "page", "text": "Incorrect", "profile": "task-list", "target": "fast",
                    "idempotencyKey": route.request.headers["idempotency-key"], "transcriptRevision": 1,
                    wrong_field: value,
                }
                route.fulfill(json={"output": output})
            page.route("**/v1/memos/new/process", mismatch)
            with page.expect_response("**/v1/memos/new/process"):
                page.click("#run")
            page.wait_for_selector('#notebook-sheet[data-state="failed"]')
            self.assertNotIn("Incorrect", page.inner_text("#nb-text"))
            page.unroute("**/v1/memos/new/process")
        # No receipt and no matching output means the outcome is uncertain.
        # A retry must not silently start another rewrite.
        page.route("**/v1/memos/new/jobs/*", lambda route: route.fulfill(json={
            "memoId": memo["id"], "status": "not_found",
            "idempotencyKey": route.request.url.rsplit("/", 1)[-1],
        }))
        page.route("**/v1/memos/new", lambda route: route.fulfill(json=memo))
        page.click("#nb-rerun")
        page.locator("#nb-text").filter(has_text="Check History").wait_for(timeout=3_000)
        page.click("#new-memo")
        memo["outputs"] = {}
        page.click("#record")
        page.wait_for_selector("#browser-draft-copy", timeout=15_000)
        page.click("#record")
        page.wait_for_selector("#browser-download:enabled")
        with page.expect_download() as recovery:
            page.click("#browser-download")
        self.assertGreater(recovery.value.path().stat().st_size, 44)
        self.assertFalse(self.errors, self.errors)

    def test_ended_microphone_during_startup(self) -> None:
        page = self.page
        page.add_init_script("""window.MediaStreamTrackProcessor = class {
            readable = new ReadableStream({start(controller) { controller.close(); }});
        };""")
        page.reload()
        page.wait_for_selector("#record:enabled")
        page.click("#record")
        page.get_by_text("No audio captured.", exact=True).wait_for()
        self.assertTrue(page.is_enabled("#record"))
        self.assertEqual(self.server.upload_count, 0)

    def test_expand_instructions_and_revert_to_profile(self) -> None:
        page = self.page
        original = page.input_value("#browser-prompt")
        for width in (320, 1024):
            page.set_viewport_size({"width": width, "height": 650})
            page.click("#browser-expand")
            editor = page.get_by_role("dialog", name="Edit instructions")
            self.assertTrue(editor.is_visible())
            self.assertTrue(editor.evaluate("e => e.scrollWidth <= e.clientWidth"))
            self.assertEqual(page.input_value("#browser-editor-text"), original)
            page.fill("#browser-editor-text", "Use numbered steps.")
            page.keyboard.press("Escape")
            self.assertEqual(page.input_value("#browser-prompt"), original)
            page.click("#browser-expand")
            page.fill("#browser-editor-text", "Use numbered steps.")
            page.click("#browser-apply")
            self.assertEqual(page.input_value("#browser-prompt"), "Use numbered steps.")
            page.click("#browser-expand")
            page.click("#browser-restore")
            page.click("#browser-discard")
            self.assertEqual(page.input_value("#browser-prompt"), "Use numbered steps.")
            page.click("#browser-expand")
            page.click("#browser-restore")
            page.click("#browser-apply")
            self.assertEqual(page.input_value("#browser-prompt"), original)
        self.assertFalse(self.errors, self.errors)

    def test_compose_remembers_choices_by_profile_on_this_device(self) -> None:
        page = self.page
        profiles = [self.server.profile, dict(self.server.profile, id="notes", label="Notes", prompt="Summarize.")]
        targets = [*self.server.targets, {"id": "detailed", "label": "Detailed"}]
        page.route("**/v1/memos/profiles", lambda route: route.fulfill(json={"profiles": profiles}))
        page.route("**/v1/memos/targets", lambda route: route.fulfill(json={"targets": targets}))
        page.reload()
        page.wait_for_selector("#record:enabled")
        page.select_option("#target", "detailed")
        page.select_option("#browser-profile", "notes")
        self.assertEqual(page.input_value("#target"), "fast")
        page.select_option("#browser-profile", "task-list")
        self.assertEqual(page.input_value("#target"), "detailed")
        page.select_option("#browser-profile", "notes")
        page.select_option("#target", "detailed")
        page.fill("#browser-prompt", "Temporary instructions")
        page.click("#tab-profiles")
        page.click("#tab-history")
        page.click("#history-new-memo")
        page.click("#new-memo")
        self.assertEqual(page.input_value("#browser-profile"), "notes")
        self.assertEqual(page.input_value("#target"), "detailed")
        self.assertEqual(page.input_value("#browser-prompt"), "Temporary instructions")
        self.assertNotIn("Temporary instructions", page.evaluate("JSON.stringify(localStorage)"))
        profiles.reverse()
        targets.reverse()
        page.reload()
        page.wait_for_selector("#record:enabled")
        self.assertEqual(page.input_value("#browser-profile"), "notes")
        self.assertEqual(page.input_value("#browser-prompt"), "Summarize.")
        self.assertEqual(page.input_value("#target"), "detailed")
        page.select_option("#target", "fast")
        page.select_option("#browser-profile", "task-list")
        detailed = targets.pop(0)
        page.click("#browser-sync")
        page.wait_for_selector("#target option[value='detailed']", state="detached")
        self.assertEqual(page.input_value("#target"), "")
        self.assertTrue(page.is_disabled("#record"))
        targets.append(detailed)
        page.click("#browser-sync")
        page.wait_for_selector("#record:enabled")
        self.assertEqual(page.input_value("#target"), "detailed")
        page.select_option("#browser-profile", "notes")
        self.assertEqual(page.input_value("#target"), "fast")
        self.assertFalse(self.errors, self.errors)

    def test_tabs_profiles_history_and_settings(self) -> None:
        page = self.page
        page.locator("#tab-profiles").click()
        page.wait_for_selector("#view-profiles:not([hidden])")
        page.locator("#profile-list button").first.click()
        page.wait_for_selector("#profile-form:not([hidden])")
        self.assertTrue(page.locator("#browser-new-profile-copy").is_visible())
        page.locator("#tab-history").click()
        page.wait_for_selector("#view-history:not([hidden])")
        page.locator("#btn-settings").click()
        page.wait_for_selector("#view-settings:not([hidden])")
        page.locator("#browser-theme").select_option("dark")
        self.assertEqual(page.locator("html").get_attribute("data-theme"), "dark")
        page.locator("#browser-disconnect").click()
        page.locator("#btn-settings-back").click()
        page.wait_for_selector("#setup-banner:not([hidden])")
        page.locator("#btn-open-setup").click()
        self.assertTrue(page.locator("#cfg-remember-key").is_hidden())
        self.assertTrue(page.locator("#cfg-api-key").is_hidden())
        page.locator("#cfg-test").click()
        page.wait_for_selector('#cfg-feedback[data-tone="ok"]')
        page.locator("#cfg-save").click()
        page.wait_for_selector("#record:enabled")
        self.assertFalse(self.errors, self.errors)


if __name__ == "__main__":
    unittest.main()
