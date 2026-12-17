"""Canonical model Turn evidence in runtime database snapshots."""

from __future__ import annotations

import re
from datetime import datetime
from typing import Any


def agent_binding(
    agent_id: str, *, work_item_id: str | None = None, interaction_id: str | None = None
) -> dict[str, Any]:
    attribution = {
        key: value for key, value in (
            ("work_item_id", work_item_id), ("interaction_id", interaction_id)
        ) if value is not None
    }
    return {"kind": "agent", "agent_id": agent_id, "attribution": attribution}


def agent_attribution(binding: dict[str, Any], agent_id: str) -> dict[str, str] | None:
    attribution = binding.get("attribution")
    if (
        isinstance(attribution, dict)
        and attribution.keys() <= {"work_item_id", "interaction_id"}
        and all(isinstance(value, str) and value for value in attribution.values())
        and binding == agent_binding(agent_id, **attribution)
    ):
        return attribution
    return None


def rfc3339_seconds(value: str) -> datetime:
    """Parse a Rust `to_rfc3339()` timestamp on Python 3.10 and older.

    Python <3.11 `datetime.fromisoformat` accepts only 3 or 6 fractional
    digits, while chrono emits nanoseconds and fixtures may use any length;
    normalize the fraction to exactly 6 digits and the `Z` designator to an
    explicit offset.
    """
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"invalid RFC3339 timestamp: {value!r}")
    timestamp = value.strip().replace("Z", "+00:00")
    timestamp = re.sub(
        r"\.(\d+)(?=[+-]|$)",
        lambda match: "." + match.group(1)[:6].ljust(6, "0"),
        timestamp,
    )
    return datetime.fromisoformat(timestamp)


def turn_settlement(
    outcome: dict[str, Any], effect: dict[str, Any] | None = None
) -> dict[str, Any]:
    return {
        "owner": "turn",
        "outcome": {"outcome": outcome, "work_item_effect": effect},
    }
