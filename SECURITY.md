# Security & Privacy Policy

## Core Invariants

1. **Offline by default:** Neither the desktop studio nor the MemoMind plugin opens network sockets or probes audio hardware until the user explicitly configures a server and initiates an action.
2. **Strict transport validation:** Remote server URLs must use `https://`. Plaintext `http://` is permitted strictly for loopback (`127.0.0.1` or `[::1]`). Embedded credentials, query strings, fragments, and HTTP redirects (`redirect: 'error'`) are rejected.
3. **Credential hygiene:**
   - The desktop app stores API keys in the OS Keychain and writes only non-secret preference labels (`0600`) to disk.
   - The MemoMind plugin keeps optional Bearer keys in memory (session-only) by default; persistence in MemoMind's per-account `gm.storage` requires explicit user opt-in. Keys are dropped automatically if the server origin changes.
   - The Scribe server and real-time router fail closed at startup if authentication is not configured, validate private key file permissions (`0600`, no symlinks), and never log audio, transcripts, prompts, replies, or tokens.
4. **Plain-text rendering:** Model outputs and transcripts are always rendered as plain text (`textContent`), never HTML.
5. **Non-training provenance firewall:** Smart-glasses memos are assigned an immutable `excluded_device_terms` policy, and the memo store writes a `.evaluation-excluded` marker so recordings are never used to train, fine-tune, or evaluate models.

## Reporting a Vulnerability

Please open a private security advisory on GitHub rather than posting exploit details in a public issue. Never include real tokens, personal transcripts, or private hostnames in bug reports.
