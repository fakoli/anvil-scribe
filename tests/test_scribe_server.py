"""Hermetic unit and integration tests for the standalone Scribe v3 backend and real-time router."""

from __future__ import annotations

import contextlib
import http.client
import http.server
import io
import json
import os
import pathlib
import stat
import sys
import tempfile
import threading
import unittest
from unittest import mock

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "server"))

from anvil_scribe_server import auth, cli, router, service  # noqa: E402


def _request(port: int, method: str, path: str, *, headers=None, body=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request(method, path, body=body, headers=headers or {})
        resp = conn.getresponse()
        raw = resp.read()
        data = json.loads(raw.decode("utf-8")) if raw else None
        return resp.status, dict(resp.getheaders()), data
    finally:
        conn.close()


def _multipart(fields: dict[str, bytes | tuple[str, bytes]], boundary="anvil-test-boundary", line_end=b"\r\n"):
    parts = []
    for name, val in fields.items():
        if isinstance(val, tuple):
            filename, payload = val
            parts.append(
                b"--" + boundary.encode("ascii") + line_end
                + f'Content-Disposition: form-data; name="{name}"; filename="{filename}"'.encode("utf-8") + line_end
                + b"Content-Type: application/octet-stream" + line_end + line_end
                + payload + line_end
            )
        else:
            parts.append(
                b"--" + boundary.encode("ascii") + line_end
                + f'Content-Disposition: form-data; name="{name}"'.encode("utf-8") + line_end + line_end
                + val + line_end
            )
    parts.append(b"--" + boundary.encode("ascii") + b"--" + line_end)
    return f"multipart/form-data; boundary={boundary}", b"".join(parts)


class ScribeServerTests(unittest.TestCase):
    def test_auth_private_file_permissions_and_symlink_rejection(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp)
            secret_file = p / "token.key"
            secret_file.write_text("top-secret-token\n", encoding="utf-8")
            os.chmod(secret_file, 0o644)
            with self.assertRaises(auth.AuthFileError):
                auth.read_private_auth_file(secret_file)
            os.chmod(secret_file, 0o600)
            self.assertEqual(auth.read_private_auth_file(secret_file).decode("utf-8").strip(), "top-secret-token")

            link = p / "link.key"
            link.symlink_to(secret_file)
            with self.assertRaises(auth.AuthFileError):
                auth.read_private_auth_file(link)

    def test_config_fail_closed_auth_bind_and_credentials(self):
        with tempfile.TemporaryDirectory() as tmp:
            cfg_path = pathlib.Path(tmp) / "scribe.toml"
            cfg_path.write_text(
                '[scribe]\nrouter_url = "http://127.0.0.1:8000"\nrouter_key_env = "RK"\n'
                f'data_dir = "{tmp}"\n',
                encoding="utf-8",
            )
            with self.assertRaises(service.ConfigError):
                service.load_config(str(cfg_path), env={"RK": "router-secret"})

            # Embedded credentials in router_url must be refused.
            cfg_path.write_text(
                '[scribe]\nrouter_url = "https://user:pass@router.example.test:8000"\nrouter_key_env = "RK"\n'
                'client_token_env = "CT"\n'
                f'data_dir = "{tmp}"\n',
                encoding="utf-8",
            )
            with self.assertRaises(service.ConfigError):
                service.load_config(str(cfg_path), env={"RK": "router-secret", "CT": "client-secret"})

            # Non-loopback bind with trusted identity header must be refused.
            cfg_path.write_text(
                '[scribe]\nrouter_url = "http://127.0.0.1:8000"\nrouter_key_env = "RK"\n'
                'allowed_logins_env = "LOGINS"\nlisten_host = "0.0.0.0"\nallow_container_bind = true\n'
                f'data_dir = "{tmp}"\n',
                encoding="utf-8",
            )
            with self.assertRaises(service.ConfigError):
                service.load_config(str(cfg_path), env={"RK": "router-secret", "LOGINS": "user@example.test"})

            # Bearer-only auth allows container bind cleanly.
            cfg_path.write_text(
                '[scribe]\nrouter_url = "http://127.0.0.1:8000"\nrouter_key_env = "RK"\n'
                'client_token_env = "CT"\nlisten_host = "0.0.0.0"\nallow_container_bind = true\n'
                f'data_dir = "{tmp}"\n',
                encoding="utf-8",
            )
            loaded = service.load_config(str(cfg_path), env={"RK": "router-secret", "CT": "client-secret"})
            self.assertEqual(loaded.client_token, "client-secret")
            self.assertEqual(loaded.allowed_logins, frozenset())

            # Router config rejects string typo allow_container_bind = "false" and non-string model.
            rcfg_path = pathlib.Path(tmp) / "router.toml"
            rcfg_path.write_text(
                '[router]\nlisten_host = "0.0.0.0"\nallow_container_bind = "false"\nclient_token_env = "RT"\n'
                '[router.audio_routes.stt]\nupstream_url = "http://127.0.0.1:30110"\nmodel = "whisper-1"\n',
                encoding="utf-8",
            )
            with self.assertRaises(router.RouterConfigError):
                router.load_router_config(str(rcfg_path), env={"RT": "tok"})

            rcfg_path.write_text(
                '[router]\nlisten_host = "127.0.0.1"\nclient_token_env = "RT"\n'
                '[router.audio_routes.stt]\nupstream_url = "http://127.0.0.1:30110"\nmodel = 123\n',
                encoding="utf-8",
            )
            with self.assertRaises(router.RouterConfigError):
                router.load_router_config(str(rcfg_path), env={"RT": "tok"})

    def test_scribe_v3_auth_hardening_cors_provenance_and_crud(self):
        with tempfile.TemporaryDirectory() as tmp:
            cfg = service.ScribeConfig(
                router_url="http://127.0.0.1:8000",
                router_key="rkey",
                allowed_logins=frozenset(),
                data_dir=pathlib.Path(tmp) / "data",
                client_token="demo-client-token",
                listen_host="127.0.0.1",
                listen_port=0,
                targets={
                    "fast": service.Target(label="Fast", model="llm-fast", detail="demo", default=True),
                },
            )
            prompts = []

            def rewrite(prompt, alias, text):
                prompts.append(prompt)
                return f"[{alias}] {text}", alias

            srv = service.make_server(
                cfg,
                transcribe=lambda audio: f"transcribed {len(audio)} bytes",
                rewrite=rewrite,
            )
            port = srv.server_address[1]
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            try:
                status, _, data = _request(port, "GET", "/healthz")
                self.assertEqual(status, 200)
                self.assertTrue(data["ok"])

                # Unauthenticated rejected with 401
                status, _, _ = _request(port, "GET", "/v1/memos")
                self.assertEqual(status, 401)

                # Non-ASCII Authorization header returns clean 401 (no TypeError crash)
                status, _, _ = _request(port, "GET", "/v1/memos", headers={"Authorization": "Bearer \xe9\xe8"})
                self.assertEqual(status, 401)

                # MemoMind iOS origin preflight allows Authorization header
                memo_origin = "memo-plugin://0123456789abcdef0123456789abcdef.plugin.invalid"
                status, hdrs, _ = _request(port, "OPTIONS", "/v1/memos", headers={"Origin": memo_origin})
                self.assertEqual(status, 204)
                self.assertIn("Authorization", hdrs.get("Access-Control-Allow-Headers", ""))

                # Disallowed origin rejected
                auth_hdr = {"Authorization": "Bearer demo-client-token"}
                status, _, _ = _request(port, "GET", "/v1/memos", headers={**auth_hdr, "Origin": "https://evil.example.test"})
                self.assertEqual(status, 403)

                # Preview does not store a memo
                ct, body = _multipart({"audio": ("preview.ogg", b"synthetic-ogg-bytes")})
                status, _, prev = _request(port, "POST", "/v1/memos/preview", headers={**auth_hdr, "Content-Type": ct}, body=body)
                self.assertEqual(status, 200)
                self.assertEqual(prev["transcript"], "transcribed 19 bytes")

                # Glasses upload creates evaluation-excluded memo with immutable policy
                ct, body = _multipart({"audio": ("memo.ogg", b"synthetic-audio"), "durationMs": b"1200", "origin": b"glasses"})
                status, _, memo = _request(port, "POST", "/v1/memos", headers={**auth_hdr, "Content-Type": ct}, body=body)
                self.assertEqual(status, 200)
                self.assertEqual(memo["origin"], "glasses")
                self.assertEqual(memo["trainingPolicy"], service.TRAINING_POLICY_EXCLUDED)
                self.assertTrue((cfg.data_dir / service.EVALUATION_EXCLUDED_MARKER).is_file())

                # Text memo creation + custom profile CRUD + delete
                status, _, text_memo = _request(
                    port, "POST", "/v1/memos",
                    headers={**auth_hdr, "Content-Type": "application/json"},
                    body=json.dumps({"transcript": "Draft release notes", "origin": "desktop_typed"}).encode(),
                )
                self.assertEqual(status, 201)
                self.assertEqual(text_memo["origin"], "desktop_typed")

                status, _, created_prof = _request(
                    port, "POST", "/v1/memos/profiles",
                    headers={**auth_hdr, "Content-Type": "application/json"},
                    body=json.dumps({"label": "Changelog", "prompt": "Write bullet points."}).encode(),
                )
                self.assertEqual(status, 200)
                prof_id = created_prof["profile"]["id"]
                status, _, _ = _request(port, "DELETE", f"/v1/memos/profiles/{prof_id}", headers=auth_hdr)
                self.assertEqual(status, 204)

                # Attempting to mutate trainingPolicy is refused
                status, _, _ = _request(
                    port, "PATCH", f"/v1/memos/{memo['id']}/transcript",
                    headers={**auth_hdr, "Content-Type": "application/json"},
                    body=json.dumps({"transcript": "x", "expectedRevision": 1, "trainingPolicy": "none"}).encode(),
                )
                self.assertEqual(status, 403)

                # Desktop sends only a profile ID and the optional user instructions.
                for instructions in ("", "Keep the list short."):
                    status, _, _ = _request(
                        port, "POST", f"/v1/memos/{text_memo['id']}/process",
                        headers={**auth_hdr, "Content-Type": "application/json"},
                        body=json.dumps({"profile": "tasks", "target": "fast", "steering": instructions}).encode(),
                    )
                    self.assertEqual(status, 200)
                    self.assertEqual(prompts[-1].count(service._TASK_LIST_PROMPT), 1)
                    if instructions:
                        self.assertEqual(prompts[-1].count(instructions), 1)
                    else:
                        self.assertEqual(prompts[-1], service._TASK_LIST_PROMPT)

                # Process with Idempotency-Key deduplicates identical retries and rejects mismatched payloads
                proc_hdrs = {**auth_hdr, "Content-Type": "application/json", "Idempotency-Key": "req-001"}
                proc_body = json.dumps({"profile": "email", "target": "fast"}).encode()
                status, _, out1 = _request(port, "POST", f"/v1/memos/{memo['id']}/process", headers=proc_hdrs, body=proc_body)
                self.assertEqual(status, 200)
                status, _, out2 = _request(port, "POST", f"/v1/memos/{memo['id']}/process", headers=proc_hdrs, body=proc_body)
                self.assertEqual(status, 200)
                self.assertEqual(out1["output"]["id"], out2["output"]["id"])

                bad_body = json.dumps({"profile": "summary", "target": "fast"}).encode()
                status, _, _ = _request(port, "POST", f"/v1/memos/{memo['id']}/process", headers=proc_hdrs, body=bad_body)
                self.assertEqual(status, 409)

                # Delete output and delete memo
                status, _, _ = _request(port, "DELETE", f"/v1/memos/{memo['id']}/outputs/{out1['output']['id']}", headers=auth_hdr)
                self.assertEqual(status, 200)
                status, _, _ = _request(port, "DELETE", f"/v1/memos/{text_memo['id']}", headers=auth_hdr)
                self.assertEqual(status, 204)
            finally:
                srv.shutdown()
                srv.server_close()

    def test_native_wav_live_draft_round_trip(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = service.ScribeConfig(
                router_url="http://127.0.0.1:8000", router_key="fixture",
                allowed_logins=frozenset(), data_dir=pathlib.Path(tmp) / "memos",
                client_token="fixture-client", listen_port=0,
                targets={"local": service.Target(label="Local", model="test-model", default=True)},
            )
            wav = service.wav_header(32000) + bytes(32000)
            def transcribe(audio):
                self.assertEqual(service.wav_to_wav(audio), wav)
                return "Move the call to Friday."
            def rewrite(prompt, model, text):
                self.assertTrue(prompt.startswith(service._TASK_LIST_PROMPT))
                self.assertNotIn("Additional user steering", prompt)
                self.assertIn("Tuesday", text)
                self.assertIn("Friday", text)
                return "- [ ] Call Friday", model
            server = service.make_server(config, transcribe=transcribe, rewrite=rewrite)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            self.addCleanup(server.server_close)
            self.addCleanup(server.shutdown)
            port = server.server_address[1]
            headers = {"Authorization": "Bearer fixture-client"}
            fields = {"audio": ("segment.wav", wav), "profile": b"tasks",
                      "priorDraft": b"- [ ] Call Tuesday", "clientRevision": b"2"}
            content_type, body = _multipart({k: v for k, v in fields.items() if k != "clientRevision"})
            status, _, failure = _request(port, "POST", "/v1/memos/preview",
                                          headers={**headers, "Content-Type": content_type}, body=body)
            self.assertEqual(status, 400)
            self.assertIn("clientRevision", failure["error"])
            content_type, body = _multipart(fields)
            status, _, preview = _request(port, "POST", "/v1/memos/preview",
                                          headers={**headers, "Content-Type": content_type}, body=body)
            self.assertEqual(status, 200, preview)
            self.assertEqual(preview["draft"], "- [ ] Call Friday")
            self.assertEqual(preview["clientRevision"], 2)
            self.assertFalse(list(config.data_dir.glob("*.wav")))

            content_type, body = _multipart({"audio": ("recording.wav", wav), "origin": b"desktop_mic"})
            status, _, memo = _request(port, "POST", "/v1/memos",
                                       headers={**headers, "Content-Type": content_type}, body=body)
            self.assertEqual(status, 200, memo)
            path = "/v1/memos/" + memo["id"]
            self.assertEqual(memo["rawTranscript"], "Move the call to Friday.")
            payload = {"profile": "tasks", "target": preview["target"], "draft": preview["draft"], "clientRevision": 2,
                       "expectedRevision": memo["transcriptRevision"]}
            save_headers = {**headers, "Content-Type": "application/json", "Idempotency-Key": "live-2"}
            def save(data):
                return _request(port, "POST", path + "/live-draft", headers=save_headers,
                                body=json.dumps(data).encode())
            status, _, saved = save(payload)
            self.assertEqual(status, 200, saved)
            self.assertEqual(saved["output"]["text"], preview["draft"])
            self.assertEqual(save(payload)[2]["output"]["id"], saved["output"]["id"])
            self.assertEqual(save({**payload, "draft": "Different draft"})[0], 409)
            _, _, stored = _request(port, "GET", path, headers=headers)
            self.assertEqual(stored["rawTranscript"], memo["rawTranscript"])
            self.assertEqual(len(stored["outputs"]), 1)
            profiles = "/v1/memos/profiles"
            js_headers = {**headers, "Content-Type": "application/json"}
            status, _, created = _request(port, "POST", profiles, headers=js_headers,
                                          body=json.dumps({"label": "Checklist", "prompt": "Only tasks."}).encode())
            self.assertEqual(status, 200, created)
            custom = created["profile"]["id"]
            def save_as(profile, key):
                return _request(port, "POST", path + "/live-draft",
                                headers={**js_headers, "Idempotency-Key": key},
                                body=json.dumps({**payload, "profile": profile}).encode())
            self.assertEqual(save_as(custom, "active-profile")[2]["output"]["profileLabel"], "Checklist")
            self.assertEqual(_request(port, "DELETE", profiles + "/" + custom, headers=headers)[0], 204)
            self.assertEqual(save_as(custom, "earlier-recording")[2]["output"]["profileLabel"], custom)
            self.assertEqual(save_as("custom-never-issued", "unknown-profile")[0], 400)
            with mock.patch.object(service, "MAX_RECENTLY_DELETED_PROFILES", 1):
                _, _, second = _request(port, "POST", profiles, headers=js_headers,
                                        body=json.dumps({"label": "Notes", "prompt": "Use notes."}).encode())
                second_id = second["profile"]["id"]
                self.assertEqual(_request(port, "DELETE", profiles + "/" + second_id, headers=headers)[0], 204)
                self.assertEqual(save_as(custom, "new-save")[0], 400)
                self.assertEqual(save_as(custom, "active-profile")[2]["output"]["profileLabel"], "Checklist")
                self.assertEqual(save_as(second_id, "latest")[2]["output"]["profileLabel"], second_id)
            catalog = (config.data_dir / service._PROFILES_FILE).read_text()
            self.assertEqual(json.loads(catalog)["retiredProfileIds"], [second_id])
            self.assertNotIn("Checklist", catalog)
            self.assertNotIn("Only tasks.", catalog)
            self.assertEqual(_request(port, "DELETE", path, headers=headers)[0], 204)
            self.assertFalse(list(config.data_dir.glob("*.wav")))

    def test_task_list_profile_exposes_the_shared_checklist_prompt(self):
        task_list = next(profile for profile in service._builtin_profiles()
                         if profile["id"] == "tasks")
        self.assertEqual(task_list["label"], "Task list")
        self.assertEqual(task_list["prompt"], service._TASK_LIST_PROMPT)
        desktop = (REPO_ROOT / "src" / "core.rs").read_text(encoding="utf-8")
        self.assertIn('r#"' + task_list["prompt"] + '"#', desktop)
        self.assertIn("Use only explicitly requested actions", task_list["prompt"])
        self.assertIn("Copy every other checklist line exactly and in order", task_list["prompt"])
        self.assertIn("Do not invent details.", task_list["prompt"])
        self.assertIn("Keep existing checkboxes as they are", task_list["prompt"])
        self.assertIn("Return the updated checklist once", task_list["prompt"])

    def test_end_to_end_scribe_to_router_to_openai_upstreams_and_edge_cases(self):
        seen_upstream = []

        class UpstreamHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):
                return

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or "0")
                raw = self.rfile.read(length)
                seen_upstream.append({
                    "path": self.path,
                    "auth": self.headers.get("Authorization"),
                    "ct": self.headers.get("Content-Type", ""),
                    "body": raw,
                })
                if self.path == "/v1/audio/transcriptions":
                    # Verify OpenAI-compatible multipart form-data with file + model
                    ct = self.headers.get("Content-Type", "")
                    if not ct.startswith("multipart/form-data"):
                        self.send_response(415)
                        self.end_headers()
                        return
                    _, parts = router._parse_multipart_parts(ct, raw)
                    fields = {name: payload for _, name, payload in parts if name}
                    payload = json.dumps({
                        "text": f"stt({fields.get('model', b'').decode()}):{len(fields.get('file', b''))}B",
                    }).encode("utf-8")
                elif self.path == "/v1/chat/completions":
                    req = json.loads(raw.decode("utf-8"))
                    payload = json.dumps({
                        "model": req["model"],
                        "choices": [{"message": {"content": f"rewritten by {req['model']}"}}],
                    }).encode("utf-8")
                else:
                    self.send_response(404)
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        upstream_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), UpstreamHandler)
        up_port = upstream_srv.server_address[1]
        threading.Thread(target=upstream_srv.serve_forever, daemon=True).start()

        rcfg = router.RouterConfig(
            listen_host="127.0.0.1",
            listen_port=0,
            client_token="router-token-xyz",
            audio_routes={
                "stt-fast": router.RouteTarget("stt-fast", f"http://127.0.0.1:{up_port}", "parakeet-v2", "/v1/audio/transcriptions", "up-stt-key"),
            },
            chat_routes={
                "llm-fast": router.RouteTarget("llm-fast", f"http://127.0.0.1:{up_port}", "qwen-7b", "/v1/chat/completions", "up-llm-key"),
            },
            default_audio_route="stt-fast",
        )
        rsrv = router.make_router_server(rcfg)
        rport = rsrv.server_address[1]
        threading.Thread(target=rsrv.serve_forever, daemon=True).start()

        try:
            # Non-ASCII Bearer token returns 401 cleanly (no crash)
            status, _, _ = _request(rport, "GET", "/v1/models", headers={"Authorization": "Bearer \xe9"})
            self.assertEqual(status, 401)

            rauth = {"Authorization": "Bearer router-token-xyz"}
            status, _, models = _request(rport, "GET", "/v1/models", headers=rauth)
            self.assertEqual(status, 200)
            self.assertEqual({m["id"] for m in models["data"]}, {"stt-fast", "llm-fast"})

            # Real Scribe client functions -> real-time router -> OpenAI multipart STT & Chat upstreams!
            scfg = service.ScribeConfig(
                router_url=f"http://127.0.0.1:{rport}",
                router_key="router-token-xyz",
                allowed_logins=frozenset(),
                data_dir=pathlib.Path(tempfile.gettempdir()),
                route="stt-fast",
                client_token="ct",
            )
            wav_bytes = service.wav_header(32) + (b"\x01\x02" * 16)
            transcript = service.transcribe_segment(scfg, wav_bytes)
            self.assertEqual(transcript, f"stt(parakeet-v2):{len(wav_bytes)}B")
            self.assertEqual(seen_upstream[-1]["auth"], "Bearer up-stt-key")

            rewritten, model_used = service.rewrite_transcript(scfg, "Rewrite clearly", "llm-fast", transcript)
            self.assertEqual(rewritten, "rewritten by qwen-7b")
            self.assertEqual(model_used, "qwen-7b")
            self.assertEqual(seen_upstream[-1]["auth"], "Bearer up-llm-key")

            # Unknown explicit audio route in JSON envelope returns 404 (no silent fallback to default_audio_route!)
            status, _, _ = _request(
                rport, "POST", "/v1/audio/transcriptions",
                headers={**rauth, "Content-Type": "application/json"},
                body=json.dumps({"route": "missing-route", "audio_b64": "AAAA"}).encode(),
            )
            self.assertEqual(status, 404)

            # Multipart edge case: filename="model" and LF-only line endings must preserve audio bytes intact!
            raw_audio = b"RIFF0000WAVEbinary-audio-payload"
            ct, body = _multipart({"file": ("model", raw_audio)}, line_end=b"\n")
            status, _, stt = _request(rport, "POST", "/v1/audio/transcriptions", headers={**rauth, "Content-Type": ct}, body=body)
            self.assertEqual(status, 200)
            self.assertEqual(stt["text"], f"stt(parakeet-v2):{len(raw_audio)}B")
            self.assertIn(raw_audio, seen_upstream[-1]["body"])

            # router_auth = "none" omits Authorization header completely when calling upstream directly
            noauth_cfg = service.ScribeConfig(
                router_url=f"http://127.0.0.1:{up_port}",
                router_key="",
                allowed_logins=frozenset(),
                data_dir=pathlib.Path(tempfile.gettempdir()),
                client_token="ct",
            )
            text, _ = service.rewrite_transcript(noauth_cfg, "sys", "direct-model", "hello")
            self.assertEqual(text, "rewritten by direct-model")
            self.assertIsNone(seen_upstream[-1]["auth"])

            # CLI validate works offline on the real tracked deploy/*.example.toml files
            with mock.patch.dict(os.environ, {
                "SCRIBE_ROUTER_TOKEN": "synthetic-router-token",
                "SCRIBE_CLIENT_TOKEN": "synthetic-client-token",
            }, clear=False):
                buf = io.StringIO()
                with contextlib.redirect_stdout(buf):
                    rc = cli.main(["router", "validate", "--config", str(REPO_ROOT / "deploy" / "router.example.toml")])
                self.assertEqual(rc, 0)
                self.assertIn("stt-fast", buf.getvalue())

                buf = io.StringIO()
                with contextlib.redirect_stdout(buf):
                    rc = cli.main(["scribe", "validate", "--config", str(REPO_ROOT / "deploy" / "scribe.example.toml")])
                self.assertEqual(rc, 0)
                self.assertIn('"fast"', buf.getvalue())
        finally:
            rsrv.shutdown()
            rsrv.server_close()
            upstream_srv.shutdown()
            upstream_srv.server_close()


if __name__ == "__main__":
    unittest.main()
