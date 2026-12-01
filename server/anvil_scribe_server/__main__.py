"""Module entrypoint for ``python3 -m anvil_scribe_server``."""

from .cli import main

if __name__ == "__main__":
    raise SystemExit(main())
