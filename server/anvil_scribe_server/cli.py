"""CLI for running and validating the standalone Anvil Scribe server and router."""

from __future__ import annotations

import argparse
import json
import shutil
import sys

from . import router, service


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="anvil-scribe-server",
        description="Run or validate the standalone Anvil Scribe v3 API server and real-time STT/LLM router.",
    )
    top = parser.add_subparsers(dest="component", required=True, metavar="{scribe,router}")

    scribe_p = top.add_parser("scribe", help="Anvil Scribe v3 memo and rewrite API server")
    scribe_sub = scribe_p.add_subparsers(dest="action", required=True, metavar="{run,validate}")
    for action, help_text in (
        ("run", "run the Anvil Scribe server in the foreground"),
        ("validate", "validate scribe.toml offline without binding"),
    ):
        sp = scribe_sub.add_parser(action, help=help_text)
        sp.add_argument("--config", metavar="PATH", help="Path to scribe.toml (defaults to $ANVIL_SCRIBE_CONFIG)")

    router_p = top.add_parser("router", help="Real-time STT and LLM capability router")
    router_sub = router_p.add_subparsers(dest="action", required=True, metavar="{run,validate}")
    for action, help_text in (
        ("run", "run the real-time router in the foreground"),
        ("validate", "validate router.toml offline without binding"),
    ):
        sp = router_sub.add_parser(action, help=help_text)
        sp.add_argument("--config", required=True, metavar="PATH", help="Path to router.toml")

    return parser


def _run_scribe(args) -> int:
    try:
        config = service.load_config(args.config)
    except service.ConfigError as exc:
        print(f"scribe {args.action}: {exc}", file=sys.stderr)
        return 2
    if args.action == "validate":
        print("scribe validate: " + json.dumps({
            "ok": True,
            "listen": f"{config.listen_host}:{config.listen_port}",
            "router_url": config.router_url,
            "stt_route": config.route,
            "data_dir": str(config.data_dir),
            "auth_modes": [
                m for m, on in (("tailscale", bool(config.allowed_logins)), ("bearer", bool(config.client_token))) if on
            ],
            "targets": sorted(config.targets),
            "builtin_profiles": len(service.BUILTIN_PROFILES),
            "ffmpeg": shutil.which("ffmpeg") is not None,
        }, sort_keys=True))
        return 0
    if shutil.which("ffmpeg") is None:
        print("scribe run: ffmpeg is required to decode Ogg Opus recordings", file=sys.stderr)
        return 2
    try:
        server = service.make_server(config)
    except OSError as exc:
        print(f"scribe run: cannot bind or prepare the store ({exc})", file=sys.stderr)
        return 1
    print(f"scribe run: listening on http://{server.server_address[0]}:{server.server_address[1]}", file=sys.stderr, flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


def _run_router(args) -> int:
    try:
        config = router.load_router_config(args.config)
    except router.RouterConfigError as exc:
        print(f"router {args.action}: {exc}", file=sys.stderr)
        return 2
    if args.action == "validate":
        print("router validate: " + json.dumps(router.router_config_summary(config), sort_keys=True))
        return 0
    try:
        server = router.make_router_server(config)
    except OSError as exc:
        print(f"router run: cannot bind ({exc})", file=sys.stderr)
        return 1
    print(f"router run: listening on http://{server.server_address[0]}:{server.server_address[1]}", file=sys.stderr, flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


def main(argv=None) -> int:
    args = build_parser().parse_args(argv)
    if args.component == "scribe":
        return _run_scribe(args)
    return _run_router(args)


if __name__ == "__main__":
    raise SystemExit(main())
