# Agent guide

Read [README.md](README.md), [PUBLIC_BOUNDARY.md](PUBLIC_BOUNDARY.md), and [CONTRIBUTING.md](CONTRIBUTING.md) before changing anything.

- **This repository is public-facing.** [PUBLIC_BOUNDARY.md](PUBLIC_BOUNDARY.md) says what may live here. Never add personal writing or audio, training/pipeline code, design documents, machine names, account identifiers, personal email addresses or links to private repositories.
- **Every commit passes `tools/check_public_boundary.py`.** Run `tools/install_hooks.sh` once per clone; the hooks need the private denied-term list described in [CONTRIBUTING.md](CONTRIBUTING.md). Never bypass the hooks with `--no-verify`. If the check fails, remove the material; never weaken the check to make it pass. Never print, log or commit the denied terms.
- **No pointers to private material:** no design-document paths, short names or numbers, no decision or finding numbers from them, and no pull request numbers from other repositories. Restate the fact in plain words instead.
- **Identity:** commit as `fakoli <fakoli@users.noreply.github.com>`, unsigned, with `TZ=UTC`. The check refuses any other author or committer anywhere in history, so set it before the first commit.
- Never commit credentials, datasets, model weights, recordings or generated outputs. Fixtures are fictional text and synthetic audio only.
- Default checks are synthetic, CPU-only and zero-secret (`cargo test`, `cargo build`, `python3 tools/check_public_boundary.py`, `python3 tools/check_repository.py`, `python3 -m unittest discover -s tests`).
- Keep the application offline by default, render model output as plain text only, never store raw secrets in UI state or on disk, and trigger clipboard copy or native OS Share only on explicit user action.
- Work in a branch, one pull request per change. Merge only after checks pass and an independent review, by fast-forward (see [CONTRIBUTING.md](CONTRIBUTING.md)).
