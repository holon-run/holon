#!/usr/bin/env python3
"""Stable CLI entry point for the Holon release Docker E2E suite."""

from docker_e2e.runner import main


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except KeyboardInterrupt:
        # Per-case cleanup and the bind-mount ownership audit already ran in
        # the runner's ``finally`` blocks; exit cleanly with SIGINT status.
        print("interrupted: per-case cleanup already ran; exiting", file=__import__("sys").stderr)
        raise SystemExit(130)
    except (AssertionError, ValueError) as error:
        print(f"error: {error}", file=__import__("sys").stderr)
        raise SystemExit(2)
