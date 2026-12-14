#!/usr/bin/env python3
"""Dependency-free deterministic OpenAI Responses API scheduler stub."""
from __future__ import annotations
import argparse, json, re, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

CALLBACK_CAPABILITY_PATTERN = re.compile(
    r"(/api/callbacks/(?:wake|enqueue)/)[A-Za-z0-9_-]+"
)
SCENARIOS = (
    "runtime-agent-lifecycle",
    "runtime-shared-credential-delete",
    "runtime-upgrade-v030",
    "runtime-upgrade-interrupted-schema47",
    "scheduler-task-wait",
    "scheduler-provider-retry",
    "scheduler-multi",
    "scheduler-external",
    "scheduler-operator",
    "scheduler-concurrent",
    "scheduler-interject",
    "scheduler-compaction",
    "scheduler-worktree",
    "scheduler-spawn",
    "scheduler-checkpoint",
    "scheduler-timer-admission",
)


def redact_evidence(value: Any) -> Any:
    if isinstance(value, dict):
        return {key: redact_evidence(item) for key, item in value.items()}
    if isinstance(value, list):
        return [redact_evidence(item) for item in value]
    if isinstance(value, str):
        return CALLBACK_CAPABILITY_PATTERN.sub(r"\1<redacted>", value)
    return value


def response(items: list[dict[str, Any]], rid: str) -> dict[str, Any]:
    return {
        "id": rid,
        "status": "completed",
        "usage": {"input_tokens": 100, "output_tokens": 10},
        "output": items,
    }


def text_item(text: str) -> dict[str, Any]:
    return {
        "type": "message",
        "role": "assistant",
        "content": [{"type": "output_text", "text": text}],
    }


def call_item(cid: str, name: str, args: dict[str, Any]) -> dict[str, Any]:
    return {
        "type": "function_call",
        "id": f"fc_{cid}",
        "call_id": cid,
        "name": name,
        "arguments": json.dumps(args, separators=(",", ":")),
    }


class Scenario:
    def __init__(self, name: str) -> None:
        self.name, self.phase, self.work_ids, self.markers = name, 0, [], {}
        self.task_ids: list[str] = []
        self.workspace_ids: list[str] = []
        self.execution_root_ids: list[str] = []
        self.first_turn_closed = False
        self.current_inputs: list[dict[str, Any]] = []
        self.extra_requests = 0
        self.lock = threading.Lock()
        self.interrupted_schema47_seen = False
        self.interrupted_schema47_kinds: set[str] = set()
        self.timer_ids: list[str] = []
        self.timer_dispatch_requests: list[dict[str, Any]] = []
        self.shared_delete_operations: dict[str, dict[str, Any]] = {}
        self.shared_delete_children: set[str] = set()
        self.shared_delete_pending: dict[str, str] = {}
        self.upgrade_markers_seen: set[str] = set()

    def observe(self, request: dict[str, Any]) -> str:
        raw = json.dumps(request, ensure_ascii=False)
        for wid in re.findall(r"work_[0-9a-f]{15}", raw):
            if wid not in self.work_ids:
                self.work_ids.append(wid)
        for task_id in re.findall(r"task_[0-9a-f]{15}", raw):
            if task_id not in self.task_ids:
                self.task_ids.append(task_id)
        for timer_id in re.findall(r"timer_[0-9a-f]{15}", raw):
            if timer_id not in self.timer_ids:
                self.timer_ids.append(timer_id)
        for workspace_id in re.findall(r"ws_[0-9a-f]+", raw):
            if workspace_id not in self.workspace_ids:
                self.workspace_ids.append(workspace_id)
        for execution_root_id in re.findall(r"git_worktree_root:[^\"\\\\]+", raw):
            if execution_root_id not in self.execution_root_ids:
                self.execution_root_ids.append(execution_root_id)
        for key, pattern in {
            "multi_a": r"SCHEDULER-MULTI-A-[0-9a-f]+",
            "multi_b": r"SCHEDULER-MULTI-B-[0-9a-f]+",
            "multi_complete_a": r"SCHEDULER-MULTI-COMPLETE-A-[0-9a-f]+",
            "multi_complete_b": r"SCHEDULER-MULTI-COMPLETE-B-[0-9a-f]+",
            "external": r"SCHEDULER-EXTERNAL-WAIT-[0-9a-f]+",
            "external_complete": r"SCHEDULER-EXTERNAL-COMPLETE-[0-9a-f]+",
            "operator": r"SCHEDULER-OPERATOR-WAIT-[0-9a-f]+",
            "operator_complete": r"SCHEDULER-OPERATOR-COMPLETE-[0-9a-f]+",
            "task": r"SCHEDULER-TASK-WAIT-[0-9a-f]+",
            "task_result": r"SCHEDULER-TASK-RESULT-[0-9a-f]+",
            "task_complete": r"SCHEDULER-TASK-WAIT-COMPLETE-[0-9a-f]+",
            "provider": r"SCHEDULER-PROVIDER-RETRY-[0-9a-f]+",
            "provider_complete": r"SCHEDULER-PROVIDER-RETRY-COMPLETE-[0-9a-f]+",
            "concurrent_a": r"SCHEDULER-CONCURRENT-A-[0-9a-f]+",
            "concurrent_b": r"SCHEDULER-CONCURRENT-B-[0-9a-f]+",
            "concurrent_complete_a": r"SCHEDULER-CONCURRENT-COMPLETE-A-[0-9a-f]+",
            "concurrent_complete_b": r"SCHEDULER-CONCURRENT-COMPLETE-B-[0-9a-f]+",
            "interject_a": r"SCHEDULER-INTERJECT-A-[0-9a-f]+",
            "interject_b": r"SCHEDULER-INTERJECT-B-[0-9a-f]+",
            "interject_complete_a": r"SCHEDULER-INTERJECT-COMPLETE-A-[0-9a-f]+",
            "interject_complete_b": r"SCHEDULER-INTERJECT-COMPLETE-B-[0-9a-f]+",
            "compaction": r"SCHEDULER-COMPACTION-[0-9a-f]+",
            "compaction_complete": r"SCHEDULER-COMPACTION-COMPLETE-[0-9a-f]+",
            "worktree": r"SCHEDULER-WORKTREE-[0-9a-f]+",
            "worktree_complete": r"SCHEDULER-WORKTREE-COMPLETE-[0-9a-f]+",
            "spawn": r"SCHEDULER-SPAWN-[0-9a-f]+",
            "spawn_complete": r"SCHEDULER-SPAWN-COMPLETE-[0-9a-f]+",
            "spawn_child": r"SCHEDULER-SPAWN-CHILD-[0-9a-f]+",
            "checkpoint_a": r"SCHEDULER-REPLAY-A-[0-9a-f]+",
            "checkpoint_b": r"SCHEDULER-REPLAY-B-[0-9a-f]+",
            "checkpoint_complete_a": r"SCHEDULER-REPLAY-COMPLETE-A-[0-9a-f]+",
            "checkpoint_complete_b": r"SCHEDULER-REPLAY-COMPLETE-B-[0-9a-f]+",
            "branch": r"e2e-worktree-[0-9a-f]+",
            "callback": r"docker-e2e:[0-9a-f]+",
        }.items():
            match = re.search(pattern, raw)
            if match:
                self.markers[key] = match.group(0)
        return raw

    @staticmethod
    def current_input_items(request: dict[str, Any]) -> list[dict[str, Any]]:
        texts = [
            content["text"]
            for item in request.get("input", [])
            if isinstance(item, dict)
            for content in item.get("content", [])
            if isinstance(content, dict) and isinstance(content.get("text"), str)
        ]
        for text in reversed(texts):
            section = re.search(r"(?m)^## current_input\n", text)
            if section is None:
                continue
            current = text[section.end():]
            if current.startswith(
                "Current input batch (receive order; each item retains its own "
                "authority and reply route):\n"
            ):
                headers = list(re.finditer(
                    r"(?m)^- reply_context_id: [^\n]+\n"
                    r"  source_ref: [^\n]+\n  provenance: ([^\n]+)\n",
                    current,
                ))
                items = []
                for index, header in enumerate(headers):
                    end = headers[index + 1].start() if index + 1 < len(headers) else len(current)
                    rendered = current[header.end():end]
                    body = re.search(
                        r"(?m)^  representation: (?:full|bounded_preview)\n"
                        r"  body(?: preview)?:\n",
                        rendered,
                    )
                    provenance = json.loads(header[1])
                    if body is None or not isinstance(provenance, dict):
                        raise ValueError("Invalid current input batch item")
                    items.append({
                        "provenance": provenance,
                        "body": rendered[body.end():].strip(),
                    })
                return items
            if current.startswith("Current input:\n"):
                # Retained upgrade fixtures still use the pre-batch projection.
                headers = list(re.finditer(
                    r"(?m)^- ((?:\[[^\]\n]+\])+)[ \t]*", current,
                ))
                items = []
                for index, header in enumerate(headers):
                    tags = re.findall(r"\[([^\]]+)\]", header[1])
                    end = headers[index + 1].start() if index + 1 < len(headers) else len(current)
                    items.append({
                        "provenance": {
                            "kind": next(
                                (tag.removeprefix("trigger:") for tag in tags
                                 if tag.startswith("trigger:")),
                                None,
                            ),
                            "authority_class": (
                                "runtime_instruction" if "runtime_instruction" in tags else None
                            ),
                            "origin": {"kind": tags[0]},
                        },
                        "body": current[header.end():end].strip(),
                    })
                return items
        return []

    @staticmethod
    def current_input(request: dict[str, Any]) -> str:
        return "\n".join(item["body"] for item in Scenario.current_input_items(request))

    @staticmethod
    def is_runtime_input(item: dict[str, Any], kind: str) -> bool:
        provenance = item["provenance"]
        return (
            provenance.get("kind") == kind
            and provenance.get("authority_class") == "runtime_instruction"
            and provenance.get("origin", {}).get("kind") == "system"
        )

    def has_runtime_input(self, kind: str, marker: str) -> bool:
        return any(
            self.is_runtime_input(item, kind) and marker in item["body"]
            for item in self.current_inputs
        )

    def call(
        self, name: str, args: dict[str, Any], text: str | None = None
    ) -> tuple[int, dict[str, Any]]:
        cid = f"{self.name}-{self.phase}-{name.lower()}"
        self.phase += 1
        items = ([text_item(text)] if text else []) + [call_item(cid, name, args)]
        return 200, response(items, f"resp_{cid}")

    def consume(self, request: dict[str, Any]) -> tuple[int, dict[str, Any]]:
        if self.name == "runtime-upgrade-interrupted-schema47":
            raw = self.observe(request)
            # #3025 keeps interrupted-turn operator input in the serialized
            # history, so candidate recovery prompts replay the old-phase
            # markers in the full payload. Collect the interrupted kinds from
            # the raw payload (the status endpoint attests both blockers),
            # but stall only while the live current_input still carries the
            # marker; candidate turns must not be blocked by replayed history.
            current = self.current_input(request)
            if "UPGRADE-SCHEMA47-LIFECYCLE-" in raw:
                with self.lock:
                    self.interrupted_schema47_kinds.add("agent_lifecycle")
                    self.interrupted_schema47_seen = True
            if "UPGRADE-SCHEMA47-WORKITEM-" in raw:
                with self.lock:
                    self.interrupted_schema47_kinds.add("work_item")
                    self.interrupted_schema47_seen = True
            if "UPGRADE-SCHEMA47-LIFECYCLE-" in current:
                threading.Event().wait(300)
            if "UPGRADE-SCHEMA47-WORKITEM-" in current:
                threading.Event().wait(300)
            markers = re.findall(r"UPGRADE-SCHEMA47-CANDIDATE-[0-9a-f]+", raw)
            return 200, response(
                [text_item(markers[-1] if markers else "Recovered schema 47 runtime.")],
                "resp_runtime_upgrade_interrupted_schema47",
            )
        with self.lock:
            raw = self.observe(request)
            if request.get("instructions") == "Reply with exactly OK.":
                return 200, response([text_item("OK")], "resp_doctor")
            self.current_inputs = self.current_input_items(request)
            current_input = "\n".join(item["body"] for item in self.current_inputs)
            if (
                self.name == "scheduler-spawn"
                and "SCHEDULER-SPAWN-CHILD-" in current_input
                and "Scheduler Docker E2E case" not in current_input
            ):
                marker = self.markers.get(
                    "spawn_child", "SCHEDULER-SPAWN-CHILD-deterministic"
                )
                return 200, response(
                    [text_item(f"Child completed {marker}.")],
                    "resp_scheduler_spawn_child",
                )
            if self.current_inputs and all(
                self.is_runtime_input(item, "internal_followup")
                and item["body"].startswith("This is the first run of Holon")
                for item in self.current_inputs
            ):
                return 200, response(
                    [text_item("Deterministic Holon test runtime ready.")], "resp_intro"
                )
            if self.current_inputs and all(
                self.is_runtime_input(item, "internal_followup")
                and item["body"].startswith(
                    "This agent was just created without an initial message"
                )
                for item in self.current_inputs
            ):
                # #2795: agents created without an explicit initial_message run
                # one runtime-owned bootstrap initialization turn. Answer it
                # deterministically without consuming a scripted phase.
                return 200, response(
                    [text_item("Agent bootstrap initialization complete.")],
                    "resp_agent_bootstrap_intro",
                )
            if self.name == "runtime-upgrade-v030":
                # History must never consume a phase intended for a new prompt.
                markers = re.findall(
                    r"UPGRADE-V030-(?:OLD|NEW)-[0-9a-f]+", current_input
                )
                if (
                    markers
                    and markers[-1] not in self.upgrade_markers_seen
                    and self.phase < self.expected_phase()
                ):
                    self.upgrade_markers_seen.add(markers[-1])
                    self.phase += 1
                    return 200, response(
                        [text_item(markers[-1])],
                        f"resp_runtime_upgrade_v030_{self.phase}",
                    )
                self.extra_requests += 1
                return 409, {
                    "error": {"type": "transcript_exhausted", "message": str(self.phase)}
                }
            if self.name == "runtime-shared-credential-delete":
                return self.shared_credential_delete(request, current_input)
            if self.name == "runtime-agent-lifecycle":
                markers = re.findall(
                    r"AGENT-LIFECYCLE-(?:BEFORE|AFTER)-[0-9a-f]+",
                    raw,
                )
                if markers and self.phase < self.expected_phase():
                    self.phase += 1
                    return 200, response(
                        [text_item(markers[-1])],
                        f"resp_runtime_agent_lifecycle_{self.phase}",
                    )
            if self.phase >= self.expected_phase():
                self.extra_requests += 1
                return 409, {
                    "error": {
                        "type": "transcript_exhausted",
                        "message": str(self.phase),
                    }
                }
            if self.name == "scheduler-multi":
                return self.multi()
            if self.name == "scheduler-task-wait":
                return self.task_wait()
            if self.name == "scheduler-provider-retry":
                return self.provider_retry()
            if self.name in {"scheduler-external", "scheduler-operator"}:
                kind = self.name.removeprefix("scheduler-")
                wake = "operator_input" if kind == "operator" else kind
                return self.wait(kind, kind, wake)
            if self.name == "scheduler-concurrent":
                return self.concurrent()
            if self.name == "scheduler-compaction":
                return self.compaction()
            if self.name == "scheduler-interject":
                return self.interject("interject", "operator_input")
            if self.name == "scheduler-worktree":
                return self.worktree()
            if self.name == "scheduler-spawn":
                return self.spawn()
            if self.name == "scheduler-checkpoint":
                return self.checkpoint()
            if self.name == "scheduler-timer-admission":
                return self.timer_admission(raw)
            return 409, {"error": {"type": "unknown_scenario", "message": self.name}}

    def timer_admission(self, raw: str) -> tuple[int, dict[str, Any]]:
        markers = re.findall(r"SCHEDULER-TIMER-ADMISSION-[0-9a-f]+", raw)
        marker = markers[-1] if markers else "SCHEDULER-TIMER-ADMISSION-missing"
        todos = [
            {"text": "timer-dispatch-1", "state": "pending"},
            {"text": "timer-dispatch-2", "state": "pending"},
        ]
        if self.phase == 0:
            return self.call(
                "CreateWorkItem",
                {"objective": marker, "plan_status": "ready", "todo_list": todos},
            )
        if len(self.work_ids) != 1:
            return 409, {"error": {"type": "timer_work_item_identity"}}
        wid = self.work_ids[0]
        if self.phase == 1:
            return self.call("PickWorkItem", {"work_item_id": wid})
        if self.phase == 2:
            # The harness checks the first stable exact wait before restarting;
            # this interval leaves room for that barrier, not a blind sleep.
            return self.call(
                "CreateTimer",
                {"duration_ms": 30000, "interval_ms": 30000, "summary": marker},
            )
        if len(self.timer_ids) != 1:
            return 409, {"error": {"type": "timer_identity"}}
        timer_id = self.timer_ids[0]
        if self.phase in {3, 6}:
            return self.call(
                "WaitFor",
                {
                    "wake": "timer", "resource": timer_id, "delivery": "silent",
                    "reason": f"exact timer admission dispatch {1 if self.phase == 3 else 2}",
                },
            )
        if self.phase in {4, 7}:
            ticks = [
                item["provenance"] for item in self.current_inputs
                if item["provenance"].get("kind") == "timer_tick"
                and item["provenance"].get("authority_class") == "runtime_instruction"
                and item["provenance"].get("origin", {}).get("kind") == "timer"
                and item["provenance"].get("origin", {}).get("timer_id") == timer_id
                and item["provenance"].get("work_item_id") == wid
            ]
            if len(ticks) != 1 or any(
                entry["message_id"] == ticks[0].get("id")
                for entry in self.timer_dispatch_requests
            ):
                return 409, {"error": {"type": "missing_exact_timer_dispatch"}}
            self.timer_dispatch_requests.append({
                "phase": self.phase, "message_id": ticks[0]["id"],
                "work_item_id": wid, "timer_id": timer_id,
            })
            return self.call(
                "GetWorkItem", {"work_item_id": wid, "include_todo_list": True}
            )
        if self.phase in {5, 8}:
            todos[0]["state"] = "completed"
            if self.phase == 8:
                todos[1]["state"] = "completed"
            return self.call(
                "UpdateWorkItem", {"work_item_id": wid, "todo_list": todos}
            )
        if self.phase == 9:
            return self.call("CancelTimer", {"timer_id": timer_id})
        return self.call("CompleteWorkItem", {"work_item_id": wid}, f"{marker}-COMPLETE")

    def multi(self) -> tuple[int, dict[str, Any]]:
        if self.phase == 0:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get("multi_a", "SCHEDULER-MULTI-A"),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": "seed-a", "state": "completed"},
                        {"text": "complete-a", "state": "pending"},
                    ],
                },
            )
        if self.phase == 1:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get("multi_b", "SCHEDULER-MULTI-B"),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": "seed-b", "state": "completed"},
                        {"text": "complete-b", "state": "pending"},
                    ],
                },
            )
        if self.phase == 2:
            self.phase += 1
            return 200, response(
                [text_item("Created two deterministic WorkItems.")], "resp_multi_seeded"
            )
        index = 0 if self.phase < 7 else 1
        if len(self.work_ids) <= index:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        wid = self.work_ids[index]
        if self.phase == 7 and not self.has_runtime_input(
            "system_tick", self.markers["multi_b"]
        ):
            if self.first_turn_closed:
                return 409, {
                    "error": {
                        "type": "transcript_exhausted",
                        "message": str(self.phase),
                    }
                }
            self.first_turn_closed = True
            return 200, response(
                [text_item("Completed the first deterministic WorkItem.")],
                "resp_multi_first_complete",
            )
        steps = {
            3: ("GetAgent", {}),
            4: ("ListWorkItems", {"filter": "current", "include_todo_list": True}),
            5: (
                "UpdateWorkItem",
                {
                    "work_item_id": wid,
                    "todo_list": [
                        {"text": "seed-a", "state": "completed"},
                        {"text": "complete-a", "state": "completed"},
                    ],
                },
            ),
            7: ("GetWorkspaceState", {}),
            8: ("ListWorkItems", {"filter": "current", "include_todo_list": True}),
            9: (
                "UpdateWorkItem",
                {
                    "work_item_id": wid,
                    "todo_list": [
                        {"text": "seed-b", "state": "completed"},
                        {"text": "complete-b", "state": "completed"},
                    ],
                },
            ),
        }
        if self.phase in steps:
            return self.call(*steps[self.phase])
        if self.phase == 6:
            completion = self.markers.get("multi_complete_a") or self.markers[
                "multi_a"
            ].replace("SCHEDULER-MULTI-A-", "SCHEDULER-MULTI-COMPLETE-A-")
            return self.call("CompleteWorkItem", {"work_item_id": wid}, completion)
        if self.phase == 10:
            completion = self.markers.get("multi_complete_b") or self.markers[
                "multi_b"
            ].replace("SCHEDULER-MULTI-B-", "SCHEDULER-MULTI-COMPLETE-B-")
            return self.call("CompleteWorkItem", {"work_item_id": wid}, completion)
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def wait(
        self, marker_key: str, todo_prefix: str, wake: str
    ) -> tuple[int, dict[str, Any]]:
        if self.phase == 0:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get(
                        marker_key, f"SCHEDULER-{marker_key.upper()}-WAIT"
                    ),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": f"{todo_prefix}-wait", "state": "pending"},
                        {"text": f"{todo_prefix}-complete", "state": "pending"},
                    ],
                },
            )
        if not self.work_ids:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        wid = self.work_ids[0]
        if self.phase == 1:
            return self.call("PickWorkItem", {"work_item_id": wid})
        if self.phase == 2:
            args: dict[str, Any] = {
                "wake": wake,
                "reason": f"deterministic {marker_key} wait",
                "delivery": "silent",
            }
            if wake == "external":
                args["resource"] = self.markers.get(
                    "callback", "docker-e2e:deterministic"
                )
            return self.call("WaitFor", args)
        if wake == "external":
            if self.phase == 3:
                return self.call(
                    "PickWorkItem",
                    {
                        "work_item_id": wid,
                        "clear_blocker": True,
                        "reason": "external inbox wake received",
                    },
                )
            if self.phase == 4:
                self.phase += 1
                return 200, response(
                    [text_item("Resumed waiting WorkItem after external inbox wake.")],
                    "resp_external_inbox_wake_resumed",
                )
            if self.phase == 5:
                return self.call(
                    "GetWorkItem", {"work_item_id": wid, "include_todo_list": True}
                )
            if self.phase == 6:
                return self.call(
                    "UpdateWorkItem",
                    {
                        "work_item_id": wid,
                        "todo_list": [
                            {"text": f"{todo_prefix}-wait", "state": "completed"},
                            {"text": f"{todo_prefix}-complete", "state": "completed"},
                        ],
                    },
                )
            if self.phase == 7:
                completion = self.markers.get(f"{marker_key}_complete") or self.markers[
                    marker_key
                ].replace(
                    f"SCHEDULER-{marker_key.upper()}-WAIT-",
                    f"SCHEDULER-{marker_key.upper()}-COMPLETE-",
                )
                return self.call("CompleteWorkItem", {"work_item_id": wid}, completion)
            return 409, {
                "error": {"type": "transcript_exhausted", "message": str(self.phase)}
            }
        if self.phase == 3:
            return self.call(
                "GetWorkItem", {"work_item_id": wid, "include_todo_list": True}
            )
        if self.phase == 4:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": wid,
                    "todo_list": [
                        {"text": f"{todo_prefix}-wait", "state": "completed"},
                        {"text": f"{todo_prefix}-complete", "state": "completed"},
                    ],
                },
            )
        if self.phase == 5:
            completion = self.markers.get(f"{marker_key}_complete") or self.markers[
                marker_key
            ].replace(
                f"SCHEDULER-{marker_key.upper()}-WAIT-",
                f"SCHEDULER-{marker_key.upper()}-COMPLETE-",
            )
            return self.call("CompleteWorkItem", {"work_item_id": wid}, completion)
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def task_wait(self) -> tuple[int, dict[str, Any]]:
        if self.phase == 0:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get("task", "SCHEDULER-TASK-WAIT"),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": "task-continuation", "state": "pending"},
                        {"text": "external-continuation", "state": "pending"},
                    ],
                },
            )
        if self.phase == 1:
            self.phase += 1
            return 200, response(
                [text_item("Created deterministic task-wait WorkItem.")],
                "resp_task_wait_created",
            )
        if not self.work_ids:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        wid = self.work_ids[0]
        if self.phase == 2:
            marker = self.markers.get("task_result", "SCHEDULER-TASK-RESULT")
            return self.call(
                "ExecCommand",
                {
                    "cmd": f"sleep 15; printf {marker}",
                    "yield_time_ms": 50,
                    "max_output_tokens": 100,
                },
            )
        if self.phase == 3:
            if not self.task_ids:
                return 409, {
                    "error": {"type": "missing_task_id", "message": str(self.phase)}
                }
            return self.call(
                "WaitFor",
                {
                    "wake": "task_result",
                    "resource": self.task_ids[-1],
                    "reason": "deterministic task completion",
                    "delivery": "silent",
                },
            )
        if self.phase == 4:
            return self.call(
                "GetWorkItem",
                {"work_item_id": wid, "include_todo_list": True},
            )
        if self.phase == 5:
            return self.call(
                "WaitFor",
                {
                    "wake": "external",
                    "resource": self.markers.get(
                        "callback", "docker-e2e:deterministic"
                    ),
                    "reason": "deterministic external completion",
                    "delivery": "silent",
                },
            )
        if self.phase == 6:
            return self.call(
                "PickWorkItem",
                {
                    "work_item_id": wid,
                    "clear_blocker": True,
                    "reason": "external inbox wake received",
                },
            )
        if self.phase == 7:
            self.phase += 1
            return 200, response(
                [text_item("Resumed task-wait WorkItem after external inbox wake.")],
                "resp_task_wait_external_resumed",
            )
        if self.phase == 8:
            return self.call(
                "GetWorkItem",
                {"work_item_id": wid, "include_todo_list": True},
            )
        if self.phase == 9:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": wid,
                    "todo_list": [
                        {"text": "task-continuation", "state": "completed"},
                        {"text": "external-continuation", "state": "completed"},
                    ],
                },
            )
        if self.phase == 10:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": wid},
                self.markers.get("task_complete", "SCHEDULER-TASK-WAIT-COMPLETE"),
            )
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def provider_retry(self) -> tuple[int, dict[str, Any]]:
        if not self.work_ids:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        wid = self.work_ids[0]
        if self.phase == 0:
            return self.call(
                "ListWorkItems",
                {"filter": "current", "include_todo_list": True},
            )
        if self.phase == 1:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": wid},
                self.markers.get(
                    "provider_complete", "SCHEDULER-PROVIDER-RETRY-COMPLETE"
                ),
            )
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def concurrent(self) -> tuple[int, dict[str, Any]]:
        if self.phase == 0:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get("concurrent_a", "concurrent-a"),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": "concurrent-wait", "state": "pending"},
                        {"text": "concurrent-complete", "state": "pending"},
                    ],
                },
            )
        if not self.work_ids:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        if self.phase == 1:
            return self.call("PickWorkItem", {"work_item_id": self.work_ids[0]})
        if self.phase == 2:
            return self.call(
                "WaitFor",
                {
                    "wake": "external",
                    "resource": self.markers.get(
                        "callback", "docker-e2e:deterministic"
                    ),
                    "reason": "deterministic concurrent wait",
                    "delivery": "silent",
                },
            )
        if len(self.work_ids) < 2:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        if self.phase == 3:
            return self.call(
                "ListWorkItems",
                {"filter": "current", "include_todo_list": True},
            )
        if self.phase == 4:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": self.work_ids[1],
                    "todo_list": [
                        {"text": "concurrent-b-seed", "state": "completed"},
                        {"text": "concurrent-b-complete", "state": "completed"},
                    ],
                },
            )
        if self.phase == 5:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": self.work_ids[1]},
                self.markers.get("concurrent_complete_b", "concurrent-complete-b"),
            )
        if self.phase == 6:
            if not self.has_runtime_input("system_tick", "inbox wake"):
                self.phase += 1
                return 200, response(
                    [text_item("Completed deterministic concurrent WorkItem B.")],
                    "resp_concurrent_b_complete",
                )
            self.phase += 1
        if self.phase == 7:
            return self.call(
                "PickWorkItem",
                {
                    "work_item_id": self.work_ids[0],
                    "clear_blocker": True,
                    "reason": "external inbox wake received",
                },
            )
        if self.phase == 8:
            self.phase += 1
            return 200, response(
                [text_item("Resumed deterministic concurrent WorkItem A after inbox wake.")],
                "resp_concurrent_a_resumed",
            )
        if self.phase == 9:
            return self.call(
                "GetWorkItem",
                {"work_item_id": self.work_ids[0], "include_todo_list": True},
            )
        if self.phase == 10:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": self.work_ids[0],
                    "todo_list": [
                        {"text": "concurrent-wait", "state": "completed"},
                        {"text": "concurrent-complete", "state": "completed"},
                    ],
                },
            )
        if self.phase == 11:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": self.work_ids[0]},
                self.markers.get("concurrent_complete_a", "concurrent-complete-a"),
            )
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def compaction(self) -> tuple[int, dict[str, Any]]:
        if self.phase == 0:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get("compaction", "SCHEDULER-COMPACTION"),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": "compaction-wait", "state": "pending"},
                        {"text": "compaction-complete", "state": "pending"},
                    ],
                },
            )
        if not self.work_ids:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        wid = self.work_ids[0]
        if self.phase == 1:
            return self.call("PickWorkItem", {"work_item_id": wid})
        if self.phase in {2, 3, 4}:
            return self.call(
                "ExecCommand",
                {
                    "cmd": (
                        'i=0; while [ "$i" -lt 16000 ]; do '
                        f"printf 'compaction-payload-{self.phase}-%04d\\n' \"$i\"; "
                        "i=$((i+1)); done"
                    ),
                    "max_output_tokens": 64000,
                },
            )
        if self.phase == 5:
            return self.call(
                "WaitFor",
                {
                    "wake": "operator_input",
                    "reason": "deterministic compaction wait",
                    "delivery": "silent",
                },
            )
        if self.phase == 6:
            return self.call(
                "GetWorkItem",
                {"work_item_id": wid, "include_todo_list": True},
            )
        if self.phase == 7:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": wid,
                    "todo_list": [
                        {"text": "compaction-wait", "state": "completed"},
                        {"text": "compaction-complete", "state": "completed"},
                    ],
                },
            )
        if self.phase == 8:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": wid},
                self.markers.get(
                    "compaction_complete", "SCHEDULER-COMPACTION-COMPLETE"
                ),
            )
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def interject(self, prefix: str, wake: str) -> tuple[int, dict[str, Any]]:
        if self.phase == 0:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get(f"{prefix}_a", prefix),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": f"{prefix}-wait", "state": "pending"},
                        {"text": f"{prefix}-complete", "state": "pending"},
                    ],
                },
            )
        if not self.work_ids:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        if self.phase == 1:
            return self.call("PickWorkItem", {"work_item_id": self.work_ids[0]})
        if self.phase == 2:
            args: dict[str, Any] = {
                "wake": wake,
                "reason": f"deterministic {prefix} wait",
                "delivery": "silent",
            }
            if wake == "external":
                args["resource"] = self.markers.get(
                    "callback", "docker-e2e:deterministic"
                )
            return self.call("WaitFor", args)
        if self.phase == 3:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get(f"{prefix}_b", f"{prefix}-b"),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": f"{prefix}-b-seed", "state": "completed"},
                        {"text": f"{prefix}-b-complete", "state": "pending"},
                    ],
                },
            )
        if self.phase == 4:
            self.phase += 1
            return 200, response(
                [text_item("Created deterministic interject WorkItem.")],
                f"resp_{prefix}_interject_created",
            )
        if len(self.work_ids) < 2:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        if self.phase == 5:
            return self.call(
                "ListWorkItems",
                {"filter": "current", "include_todo_list": True},
            )
        if self.phase == 6:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": self.work_ids[1],
                    "todo_list": [
                        {"text": f"{prefix}-b-seed", "state": "completed"},
                        {"text": f"{prefix}-b-complete", "state": "completed"},
                    ],
                },
            )
        if self.phase == 7:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": self.work_ids[1]},
                self.markers.get(f"{prefix}_complete_b", f"{prefix}-complete-b"),
            )
        if self.phase == 8:
            return self.call(
                "GetWorkItem",
                {"work_item_id": self.work_ids[0], "include_todo_list": True},
            )
        if self.phase == 9:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": self.work_ids[0],
                    "todo_list": [
                        {"text": f"{prefix}-wait", "state": "completed"},
                        {"text": f"{prefix}-complete", "state": "completed"},
                    ],
                },
            )
        if self.phase == 10:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": self.work_ids[0]},
                self.markers.get(f"{prefix}_complete_a", f"{prefix}-complete-a"),
            )
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def worktree(self) -> tuple[int, dict[str, Any]]:
        if self.phase == 0:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get("worktree", "SCHEDULER-WORKTREE"),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": "worktree-create", "state": "pending"},
                        {"text": "worktree-cleanup", "state": "pending"},
                    ],
                },
            )
        if not self.work_ids:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        wid = self.work_ids[0]
        if self.phase == 1:
            return self.call("PickWorkItem", {"work_item_id": wid})
        if self.phase in {2, 4, 6, 8}:
            return self.call("GetWorkspaceState", {})
        if self.phase == 3:
            if not self.workspace_ids:
                return 409, {
                    "error": {
                        "type": "missing_workspace_id",
                        "message": str(self.phase),
                    }
                }
            return self.call(
                "CreateWorktree",
                {
                    "workspace_id": self.workspace_ids[0],
                    "base_ref": "main",
                    "branch": self.markers.get("branch", "e2e-worktree-deterministic"),
                    "activate": True,
                },
            )
        if self.phase == 5:
            return self.call(
                "SwitchWorkspace",
                {"workspace_id": self.workspace_ids[0]},
            )
        if self.phase == 7:
            if not self.execution_root_ids:
                return 409, {
                    "error": {
                        "type": "missing_execution_root_id",
                        "message": str(self.phase),
                    }
                }
            return self.call(
                "RemoveWorktree",
                {
                    "execution_root_id": self.execution_root_ids[-1],
                    "branch_policy": "keep",
                },
            )
        if self.phase == 9:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": wid,
                    "todo_list": [
                        {"text": "worktree-create", "state": "completed"},
                        {"text": "worktree-cleanup", "state": "completed"},
                    ],
                },
            )
        if self.phase == 10:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": wid},
                self.markers.get("worktree_complete", "SCHEDULER-WORKTREE-COMPLETE"),
            )
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def spawn(self) -> tuple[int, dict[str, Any]]:
        if self.phase == 0:
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get("spawn", "SCHEDULER-SPAWN"),
                    "plan_status": "ready",
                    "todo_list": [
                        {"text": "spawn-child", "state": "pending"},
                        {"text": "verify-child", "state": "pending"},
                    ],
                },
            )
        if not self.work_ids:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        wid = self.work_ids[0]
        if self.phase == 1:
            return self.call("PickWorkItem", {"work_item_id": wid})
        if self.phase == 2:
            marker = self.markers.get(
                "spawn_child", "SCHEDULER-SPAWN-CHILD-deterministic"
            )
            return self.call(
                "InvokeAgent",
                {
                    "target": {
                        "kind": "new_subagent",
                        "workspace_mode": "inherit",
                    },
                    "initial_message": (
                        f"Respond with one sentence containing the marker {marker} "
                        "and then stop."
                    ),
                },
            )
        if self.phase == 3:
            if not self.task_ids:
                return 409, {
                    "error": {"type": "missing_task_id", "message": str(self.phase)}
                }
            return self.call("TaskStatus", {"task_id": self.task_ids[-1]})
        if self.phase == 4:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": wid,
                    "todo_list": [
                        {"text": "spawn-child", "state": "completed"},
                        {"text": "verify-child", "state": "completed"},
                    ],
                },
            )
        if self.phase == 5:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": wid},
                self.markers.get("spawn_complete", "SCHEDULER-SPAWN-COMPLETE"),
            )
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def checkpoint(self) -> tuple[int, dict[str, Any]]:
        if self.phase in {0, 1}:
            key = "checkpoint_a" if self.phase == 0 else "checkpoint_b"
            suffix = "a" if self.phase == 0 else "b"
            return self.call(
                "CreateWorkItem",
                {
                    "objective": self.markers.get(key, f"SCHEDULER-REPLAY-{suffix}"),
                    "plan_status": "ready",
                    "todo_list": [
                        {
                            "text": "replay-wait" if suffix == "a" else "replay-seed",
                            "state": "pending" if suffix == "a" else "completed",
                        },
                        {"text": "replay-complete", "state": "pending"},
                    ],
                },
            )
        if self.phase == 2:
            return self.call("ListWorkItems", {"include_todo_list": True})
        if self.phase == 3:
            self.phase += 1
            return 200, response(
                [text_item("Created deterministic checkpoint WorkItems.")],
                "resp_checkpoint_created",
            )
        if len(self.work_ids) < 2:
            return 409, {
                "error": {"type": "missing_work_item_id", "message": str(self.phase)}
            }
        if self.phase == 4:
            return self.call(
                "WaitFor",
                {
                    "wake": "external",
                    "resource": self.markers.get(
                        "callback", "docker-e2e:deterministic"
                    ),
                    "reason": "deterministic checkpoint wait",
                    "delivery": "silent",
                },
            )
        if self.phase == 5:
            return self.call(
                "ListWorkItems",
                {"filter": "current", "include_todo_list": True},
            )
        if self.phase == 6:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": self.work_ids[1],
                    "todo_list": [
                        {"text": "replay-seed", "state": "completed"},
                        {"text": "replay-complete", "state": "completed"},
                    ],
                },
            )
        if self.phase == 7:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": self.work_ids[1]},
                self.markers.get(
                    "checkpoint_complete_b", "SCHEDULER-REPLAY-COMPLETE-B"
                ),
            )
        if self.phase == 8:
            if not self.has_runtime_input("system_tick", "inbox wake"):
                self.phase += 1
                return 200, response(
                    [text_item("Completed deterministic checkpoint WorkItem B.")],
                    "resp_checkpoint_b_complete",
                )
            self.phase += 1
        if self.phase == 9:
            return self.call(
                "PickWorkItem",
                {
                    "work_item_id": self.work_ids[0],
                    "clear_blocker": True,
                    "reason": "external inbox wake received",
                },
            )
        if self.phase == 10:
            self.phase += 1
            return 200, response(
                [text_item("Resumed deterministic checkpoint WorkItem A after inbox wake.")],
                "resp_checkpoint_a_resumed",
            )
        if self.phase == 11:
            return self.call(
                "GetWorkItem",
                {"work_item_id": self.work_ids[0], "include_todo_list": True},
            )
        if self.phase == 12:
            return self.call(
                "UpdateWorkItem",
                {
                    "work_item_id": self.work_ids[0],
                    "todo_list": [
                        {"text": "replay-wait", "state": "completed"},
                        {"text": "replay-complete", "state": "completed"},
                    ],
                },
            )
        if self.phase == 13:
            return self.call(
                "CompleteWorkItem",
                {"work_item_id": self.work_ids[0]},
                self.markers.get(
                    "checkpoint_complete_a", "SCHEDULER-REPLAY-COMPLETE-A"
                ),
            )
        return 409, {
            "error": {"type": "transcript_exhausted", "message": str(self.phase)}
        }

    def shared_credential_delete(
        self, request: dict[str, Any], current_input: str,
    ) -> tuple[int, dict[str, Any]]:
        """Route concurrent children by current input, never serialized history."""
        child = re.search(r"SHARED-DELETE-CHILD-(?:target|sibling)-[0-9a-f]+", current_input)
        marker = re.search(r"SHARED-DELETE-RESULT-[A-Za-z0-9-]+", current_input)
        if child and marker is None:
            if child[0] in self.shared_delete_children:
                self.extra_requests += 1
                return 409, {"error": {"type": "duplicate_child_request"}}
            self.shared_delete_children.add(child[0])
            self.phase += 1
            return 200, response([text_item(child[0])], f"resp_{child[0]}")

        outputs = {
            item.get("call_id"): item.get("output")
            for item in request.get("input", [])
            if isinstance(item, dict) and item.get("type") == "function_call_output"
        }
        pending = [cid for cid in outputs if cid in self.shared_delete_pending]
        if pending:
            cid = pending[-1]
            key = self.shared_delete_pending.pop(cid)
            operation = self.shared_delete_operations[key]
            output = outputs[cid]
            if isinstance(output, str):
                try:
                    output = json.loads(output)
                except json.JSONDecodeError:
                    pass
            if isinstance(output, dict):
                output = output.get("envelope", {}).get("result", output.get("result", output))
            if operation["operation"] == "spawn" and operation["stage"] == 1:
                if not isinstance(output, dict) or not isinstance(output.get("agent_id"), str):
                    return 409, {"error": {"type": "missing_invoke_identity"}}
                operation["stage"] = 2
                return self.shared_delete_call(
                    key, "GetAgent", {"agent_id": output["agent_id"]},
                )
            if operation["operation"] == "stale" and "agent_cleanup_parent_not_authorized" not in json.dumps(output):
                return 409, {"error": {"type": "missing_stale_rejection"}}
            operation["stage"] = 3
            self.phase += 1
            return 200, response([text_item(key)], f"resp_{key}")
        if marker is None:
            self.extra_requests += 1
            return 409, {"error": {"type": "missing_current_delete_operation"}}
        key = marker[0]
        if key in self.shared_delete_operations:
            self.extra_requests += 1
            return 409, {"error": {"type": "duplicate_delete_operation"}}
        operation_match = re.search(r"SHARED-DELETE-OP:(spawn|delete|stale|alive)", current_input)
        data_match = re.search(r"SHARED-DELETE-DATA:(\{[^\n]*\})", current_input)
        if operation_match is None or data_match is None:
            return 409, {"error": {"type": "missing_delete_operation_data"}}
        operation = operation_match[1]
        data = json.loads(data_match[1])
        self.shared_delete_operations[key] = {"operation": operation, "stage": 1}
        if operation == "spawn":
            return self.shared_delete_call(key, "InvokeAgent", {
                "target": {"kind": "new_subagent", "workspace_mode": "inherit"},
                "initial_message": (
                    f"Reply exactly {data['child_marker']}. Do not create any files "
                    "or user deliverables; do not call tools."
                ),
            })
        if operation in {"delete", "stale"}:
            return self.shared_delete_call(key, "DeleteAgent", data)
        self.shared_delete_operations[key]["stage"] = 3
        self.phase += 1
        return 200, response([text_item(key)], f"resp_{key}")

    def shared_delete_call(
        self, marker: str, name: str, args: dict[str, Any],
    ) -> tuple[int, dict[str, Any]]:
        cid = f"shared-delete-{self.phase}-{name}"
        self.shared_delete_pending[cid] = marker
        self.phase += 1
        return 200, response([call_item(cid, name, args)], f"resp_{cid}")

    def expected_phase(self) -> int:
        return {
            "runtime-agent-lifecycle": 2,
            "runtime-shared-credential-delete": 21,
            "runtime-upgrade-v030": 6,
            "runtime-upgrade-interrupted-schema47": 0,
            "scheduler-task-wait": 11,
            "scheduler-provider-retry": 2,
            "scheduler-multi": 11,
            "scheduler-external": 8,
            "scheduler-operator": 6,
            "scheduler-concurrent": 12,
            "scheduler-interject": 11,
            "scheduler-compaction": 9,
            "scheduler-worktree": 11,
            "scheduler-spawn": 6,
            "scheduler-checkpoint": 14,
            "scheduler-timer-admission": 11,
        }[self.name]

    def status(self) -> dict[str, Any]:
        if self.name == "runtime-upgrade-interrupted-schema47":
            with self.lock:
                complete = self.interrupted_schema47_kinds == {
                    "agent_lifecycle",
                    "work_item",
                }
            return {
                "scenario": self.name,
                "phase": 0,
                "expected_phase": 0,
                "extra_requests": 0,
                "complete": complete,
            }
        expected = self.expected_phase()
        status = {
            "scenario": self.name,
            "phase": self.phase,
            "expected_phase": expected,
            "extra_requests": self.extra_requests,
            "complete": self.phase == expected and self.extra_requests == 0,
        }
        if self.name == "scheduler-timer-admission":
            status["timer_dispatch_requests"] = self.timer_dispatch_requests
        return status


def make_handler(scenario: Scenario, log: Path) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        def send_json(self, status: int, value: dict[str, Any]) -> None:
            body = json.dumps(value, separators=(",", ":")).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:
            (
                self.send_json(200, {"status": "ok"})
                if self.path == "/healthz"
                else (
                    self.send_json(200, scenario.status())
                    if self.path == "/status"
                    else self.send_json(404, {"error": {"type": "not_found"}})
                )
            )

        def do_POST(self) -> None:
            if self.path != "/v1/responses":
                self.send_json(404, {"error": {"type": "not_found"}})
                return
            try:
                request = json.loads(
                    self.rfile.read(int(self.headers.get("Content-Length", "0")))
                )
                if not isinstance(request, dict):
                    raise ValueError
            except (ValueError, json.JSONDecodeError):
                self.send_json(400, {"error": {"type": "invalid_json"}})
                return
            if (
                scenario.name == "runtime-shared-credential-delete"
                and "SHARED-DELETE-" in json.dumps(request)
                and self.headers.get("Authorization") != "Bearer deterministic-shared-credential"
            ):
                scenario.extra_requests += 1
                self.send_json(401, {"error": {"type": "shared_credential_required"}})
                return
            log.parent.mkdir(parents=True, exist_ok=True)
            with log.open("a") as stream:
                stream.write(
                    json.dumps(redact_evidence(request), separators=(",", ":")) + "\n"
                )
            self.send_json(*scenario.consume(request))

        def log_message(self, format: str, *args: Any) -> None:
            return

    return Handler


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--listen", default="0.0.0.0")
    parser.add_argument("--port", type=int, default=8080)
    parser.add_argument("--scenario", required=True, choices=SCENARIOS)
    parser.add_argument(
        "--request-log", type=Path, default=Path("/data/stub-requests.jsonl")
    )
    args = parser.parse_args()
    scenario = Scenario(args.scenario)
    ThreadingHTTPServer(
        (args.listen, args.port), make_handler(scenario, args.request_log)
    ).serve_forever()


if __name__ == "__main__":
    main()
