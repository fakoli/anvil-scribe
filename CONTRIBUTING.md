# Contributing

## Set up a clone

```sh
git config user.name fakoli
git config user.email fakoli@users.noreply.github.com
git config commit.gpgsign false
git config tag.gpgsign false
tools/install_hooks.sh
```

The hooks need the denied-term list, a private file the owner keeps outside the repository. It lives at `~/.config/xenon-writing/public-boundary-terms`, or the path in `XENON_BOUNDARY_TERMS_FILE`. It has one `category: term` per line. Without it every hook refuses to run. Never commit it, and never put its terms in an issue, pull request or log.

Commit dates carry your time zone. To leave it out, commit with `TZ=UTC`.

## Make a change

1. Branch from `main` and keep each pull request to one change.
2. Run the local checks before pushing:
   ```sh
   cargo test
   cargo build
   python3 tools/check_public_boundary.py --tree --staged
   python3 tools/check_repository.py
   python3 -m unittest discover -s tests
   node --test tools/test_memomind_config.mjs tools/test_memomind_paging.mjs
   node --check memomind/*.js memomind/setup-sdk.mjs
   ```
   Tests use fictional text and synthetic fixtures only; no live service, microphone or network.
3. Open a pull request. The `public-boundary` job and the Rust checks must pass; `main` requires `public-boundary`.
4. For a change the owner has authorized for delivery, an independent Anvil Review can approve the outgoing patch and serve as the merge review. Validate the case with `anvil-review validate`, match its repository and full head SHA to the branch, and record the latest completed `Approve` verdict and case ID. Review each new head. Check the staged PR text and attachments against [PUBLIC_BOUNDARY.md](PUBLIC_BOUNDARY.md) before pushing. Required checks, branch protections and any explicitly requested human review still apply.

A new top-level file, tool or file type under `src/`, `server/`, `memomind/`, `deploy/`, `docs/` or `tests/` must first be added to the layout allowlist in `tools/check_public_boundary.py`. Land that in its own pull request, then add the file in the next one; `main`'s scanner checks every pull request.

## Merge

GitHub's merge, squash and rebase buttons create commits whose committer is GitHub's own address, and the boundary check refuses those. Merge by fast-forwarding `main` to the reviewed branch once its checks have passed:

```sh
git fetch origin
git switch main
git merge --ff-only origin/<branch>
git push origin main
```

If the branch is behind `main`, merge `main` into the branch, let the checks run again, then fast-forward.
