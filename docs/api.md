# API & Real-Time Routing Reference

## Anvil Scribe v3 Server (`:8790`)

All `/v1/memos*` endpoints require either `Authorization: Bearer <SCRIBE_CLIENT_TOKEN>` or an allowlisted `Tailscale-User-Login` header (depending on `scribe.toml`).

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/healthz` | Unauthenticated liveness probe (`{"ok": true}`) |
| `POST` | `/v1/memos/preview` | Transcribe a multipart audio segment. Include a profile to request a revised live draft. Previews create no memo. |
| `POST` | `/v1/memos` | Multipart Ogg Opus or 16 kHz mono PCM16 WAV audio upload (`audio`, `durationMs`, `origin`) **or** JSON text memo (`{"transcript": "...", "origin": "desktop_typed"}`) |
| `GET` | `/v1/memos?limit=50&before=<id>` | Paginated memo history (newest first) |
| `GET` | `/v1/memos/<id>` | Fetch one memo with transcript and all generated rewrite outputs |
| `PATCH` | `/v1/memos/<id>/transcript` | Update editable transcript with optimistic concurrency (`expectedRevision`); `origin`, `trainingPolicy`, and `rawTranscript` are immutable |
| `DELETE` | `/v1/memos/<id>` | Delete a memo, its audio file, and its job receipts |
| `POST` | `/v1/memos/<id>/process` | Rewrite memo with `profile`, optional `target`, optional `steering`, optional `expectedRevision`, and optional `Idempotency-Key` header |
| `GET` | `/v1/memos/<id>/jobs/<key>` | Inspect an idempotent rewrite job receipt |
| `POST` | `/v1/memos/<id>/live-draft` | Save the client’s completed live draft alongside the recorded memo |
| `DELETE` | `/v1/memos/<id>/outputs/<outputId>` | Delete a single generated Notebook output |
| `GET` | `/v1/memos/profiles` | List all 8 built-in profiles and custom profiles |
| `POST` | `/v1/memos/profiles` | Create a custom profile (`label`, `prompt`, optional `description`, optional `target`) |
| `PUT` | `/v1/memos/profiles/<id>` | Update a custom profile (built-ins are read-only) |
| `PATCH` | `/v1/memos/profiles/<id>/target` | Set or clear the default model target for any built-in or custom profile |
| `DELETE` | `/v1/memos/profiles/<id>` | Delete a custom profile |
| `GET` | `/v1/memos/targets` | List configured rewrite model targets |

### Formatted dictation while recording

Send successive, non-overlapping phrases to `POST /v1/memos/preview` as multipart form data. Supply `audio`, `profile`, and optionally `target` and `steering`. Include the last accepted `priorDraft` and an increasing integer `clientRevision`. The response contains the new segment's literal `transcript`, the complete revised `draft`, and the echoed revision. A plain audio preview returns the transcript alone.

Keep one request in flight per recording. Advance the audio cursor only after accepting the matching response. Silence preserves the previous draft. The selected model's context limit applies to the prompt, previous draft and new phrase. A failed preview leaves the client responsible for the segment.

Size the memo upload limit for the recording duration you allow. A minute of native WAV takes 1.92 MB. A full 15 minutes needs 28.8 MB plus the multipart envelope.

When recording ends, finish the outstanding audio, upload the complete recording, and post the final `draft`, `profile`, `clientRevision` and the memo’s `expectedRevision` to `/v1/memos/<id>/live-draft` with an `Idempotency-Key`. Send the concrete `target` from the preview response and any selected `steering`. The server stores the draft as client-submitted text. The profile ID, target and steering describe the client's selection. History retains the profile ID selected by the client. The standalone server uses the catalog label at save time for display. Deleting a custom profile removes its prompt and label from the catalog. Existing memo outputs keep the label captured at save time. A draft still in progress can be saved against any of the 64 most recently deleted profile IDs, with the opaque ID as its display label. Older deletions require an active profile for a new save. Previously saved outputs can still be replayed with their original key. Each retry uses the original key, body and expected memo revision.

When transcription succeeds, the memo contains the raw transcript. An upload can also return a memo ID when the audio was stored but transcription failed. The client can fetch that recording and save its completed draft against the current recorded revision. The transcript remains unavailable until a transcription succeeds.

## Real-Time Capability Router (`:8000`)

All `/v1/*` endpoints require `Authorization: Bearer <SCRIBE_ROUTER_TOKEN>`. Unknown route IDs return `404` with no hidden fallback.

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/healthz` | Unauthenticated liveness probe (`{"ok": true}`) |
| `GET` | `/v1/models` | OpenAI-style list of declared route IDs and capabilities |
| `POST` | `/v1/audio/transcriptions` | Accepts either OpenAI `multipart/form-data` (`file` + `model`) or Scribe's normalized JSON STT envelope (`{"purpose": "stt", "format": "wav", "audio_b64": "...", "route": "..."}`) and forwards to `audio_routes.<route>` (converting JSON envelopes to OpenAI multipart by default) |
| `POST` | `/v1/chat/completions` | Chat JSON forwarded to the matching `chat_routes.<model>` upstream (`stream: false`) |
