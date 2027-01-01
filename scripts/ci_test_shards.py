#!/usr/bin/env python3
"""Split the cargo test target set into explicit, coverage-complete shards.

Phase 3 of the CI optimization plan runs integration tests in parallel CI
matrix shards while keeping every ``cargo test --tests`` target assigned to
exactly one runner. Shards with explicit member lists are validated against
``cargo metadata``; unassigned targets fall through to the ``misc`` shard, so
a newly added test binary can never be silently skipped.

Library tests are split at compile time, before libtest enumeration. The two
library jobs each run disjoint groups, keeping private APIs and shared
fixtures in the library. Independent crates are separate packages that root
cargo metadata cannot enumerate, so the ``crates`` shard globs their manifests
and runs each selected crate's tests except the runtime's (owned by the two
library jobs). The default selector builds the complete local suite.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import subprocess
import sys
from collections import Counter
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

# Binaries already executed with Rust's default test threads by
# ``make test-concurrent`` (the Rust Concurrent job). They are excluded from
# the serial suites; tests/test_ci_test_shards.py keeps this set in sync with
# CONCURRENT_TESTS in the Makefile.
CONCURRENT_TEST_TARGETS = frozenset(
    {
        "runtime_tasks",
        "runtime_waiting_and_reactivation",
        "runtime_waiting_and_delivery_regressions",
        "http_events",
        "http_tasks",
        "wt204_parallel_worktree_workflow",
    }
)

# Control plane, daemon lifecycle and runtime integration suites.
CONTROL_SHARD = (
    "http_control",
    "http_client",
    "http_workspace",
    "http_ingress",
    "http_callback",
    "http_operator_transport",
    "http_desktop",
    "http_file_references",
    "peer_control",
    "force_delete_peer_control",
    "daemon_listen_first_startup",
    "golden_db_recovery",
    "live_agent_state_acceptance",
    "runtime_compaction",
    "runtime_subagents",
    "runtime_subagents_interleave",
    "runtime_workspace_worktree",
    "worktree_storage_test",
    "wt201_multiple_worktree_tasks",
    "wt202_worktree_task_summary",
    "wt203_task_owned_worktree_cleanup",
    "wt205_worktree_lifecycle_edge_cases",
)

# Keep the CLI-only PR scope independent of the full matrix's load distribution.
FOCUSED_CLI_TARGETS = (
    "cli_json_contract",
    "daemon_serve_profile",
    "run_once",
    "cli_snapshot",
    "openapi_snapshot",
    "http_route_snapshot",
    "runtime_status_inventory_snapshot",
    "prompt_topology_snapshot",
    "tool_schema_inventory_snapshot",
    "cli_exit_codes",
    "release_version_contract",
    "agent_relation_backfill_cli",
    "daemon_provider_recovery",
    "tail_observation",
    "tui_startup",
)
CLI_SHARD = FOCUSED_CLI_TARGETS + (
    "agent_cli_control",
    "agent_status_deprecation_cli",
    "agent_tree_and_list_filters_cli",
    "cli_inbox",
    "cli_readonly_migration_guard",
    "daemon_cli_contract",
    "daemon_validate_startup_cli",
    "deletion_decoupling_cli_contract",
    "remote_profile_cli",
)

EXPLICIT_TARGETS = frozenset(CONCURRENT_TEST_TARGETS)
EXPLICIT_TARGETS |= frozenset(CONTROL_SHARD)
EXPLICIT_TARGETS |= frozenset(CLI_SHARD)

SUITES = (
    "serial",
    "lib",
    "lib-a",
    "lib-b",
    "crates",
    "concurrent",
    "control",
    "cli",
    "misc",
)

# Each of the two CI jobs builds its libtest binaries serially.
RUNTIME_MANIFEST = "crates/holon-runtime/Cargo.toml"
RUNTIME_LIB = ["cargo", "test", "--manifest-path", RUNTIME_MANIFEST, "--locked", "--lib"]
APPLICATION_UNIT_TESTS = ["cargo", "test", "--locked", "--lib", "--bins", "--no-fail-fast"]
LIB_SHARDS = ("lib-a", "lib-b")
# Independent crates are standalone packages (path dependencies of the root
# package, not workspace members), so root-level cargo metadata cannot
# enumerate them. The crates shard owns their tests by globbing
# manifests; holon-runtime is the only exclusion because the lib-a/lib-b
# compile groups already run its library tests.
CRATE_SHARD = "crates"
LIB_TEST_EXCLUDED_CRATES = frozenset({Path(RUNTIME_MANIFEST).parent.name})
# Feature parity with ci_rust_selection.crate_command: error-sanitization is
# part of holon-domain's tested surface.
CRATE_FEATURES = {"holon-domain": ("--features", "error-sanitization")}
LIB_COMPILE_GROUPS = {"lib-a": ("a", "c", "e"), "lib-b": ("b", "d")}
CORE_BUILDS = {"lib-a": "core-a", "lib-b": "core-b"}
LIB_GROUPS = tuple(sorted(group for groups in LIB_COMPILE_GROUPS.values() for group in groups))
# Module paths include descendants. Individual names pin contracts in large
# mixed suites. Each entry must match a real test in its owning compile group.
CORE_CONTRACTS = {
    # Bootstrap, authority, scheduling, recovery and delivery.
    "a": (
        "runtime::bootstrap",
        "runtime::startup_phase_tests",
        "runtime::operator_dispatch",
        "runtime::execution_admission",
        "runtime::delivery",
        "runtime::input_recovery",
        "runtime::control_recovery",
        "runtime::provider_recovery",
        "runtime::tests::contracts",
        "runtime::tests::scheduler",
        "runtime::tests::message_dispatch",
        "runtime::tests::task_recovery",
        "runtime::tests::round_admission",
        "runtime::tests::wake_hints",
        "runtime::tests::agent_and_tools",
        "runtime::tests::input_consumption_p1::recovery_batching",
        "runtime::tests::input_consumption_p1::task_result_provider_fallback_transfers_initial_snapshot_and_converges",
        "runtime::tests::runtime_state::bootstrap_recovery_fault_rolls_back_queue_canonical_and_audit",
        "runtime::tests::runtime_state::bootstrap_recovery_interrupts_open_attempt_and_releases_message_for_reentry",
        "runtime::tests::runtime_state::enqueue_normalizes_runtime_followup_without_authority_upgrade",
        "runtime::tests::runtime_state::exact_task_rejoin_claim_is_atomic_and_restart_safe",
    ),
    # Open, migrate, validate identities, recover durable inputs and tasks.
    "b": (
        "runtime_db::migration_data_tests",
        "runtime_db::upgrade_backup_tests",
        "runtime_db::persistence",
        "runtime_db::write_queue",
        "runtime_db::authentication",
        "runtime_db::bootstrap_inputs",
        "runtime_db::input_recovery_install",
        "runtime_db::startup_ended_memory",
        "runtime_db::task_recovery",
        "runtime_db::task_result_queue",
        "runtime_db::queue_source",
        "runtime_db::turn_start",
        "runtime_db::agent_message_delivery",
        "runtime_db::dispatch_memory::tests::binding_tests",
        "runtime_db::provider_admission::recovery::tests::auth_contract",
        "runtime_db::tests::tests::agent_bootstrap_repository_round_trips_across_reopen",
        "runtime_db::tests::tests::queue_and_wait_terminal_state_survive_restart_and_second_db_handle",
        "runtime_db::tests::tests::queue_head_no_progress_budget_is_atomic_and_survives_restart",
    ),
    # Provider wiring, authentication, template loading and capability policy.
    "c": (
        "daemon",
        "agent_template",
        "policy",
        "oidc",
        "provider::tests::routing_auth_doctor",
        "provider::tests::openai_chat_completions",
        "provider::tests::openai_responses",
        "provider::tests::tool_schema",
        "tool::tools::invoke_agent",
        "tool::tools::send_agent_message",
    ),
    # Listen-first, readiness, bootstrap failures and default agent identity.
    "d": (
        "startup_validation",
        "authentication",
        "ingress",
        "config",
        "queue",
        "run_once",
        "host::tests::listen_first_tests",
        "host::tests::startup_dispatch_tests",
        "host::tests::quarantine_tests",
        "host::tests::default_runtime_materializes_default_agent_template",
        "host::tests::default_runtime_does_not_overwrite_existing_default_agents_md",
        "host::tests::first_public_named_agent_becomes_default_after_restart",
        "host::tests::bootstrap_admission_retry_does_not_duplicate_an_already_enqueued_intro",
        "host::tests::control_startup_recovery_uses_the_real_exclusive_lease_before_activation",
    ),
    # Atomic transitions, replay and settlement fences.
    "e": (
        "runtime_db::transitions::tests",
        "runtime_db::transitions::provider_queue_tests",
        "runtime_db::task_result_settlement::writes_tests",
        "runtime_db::task_result_settlement::tests::recovery_admission",
        "runtime_db::task_result_settlement::tests::recovery_budget",
        "runtime_db::control_transition::tests::complete_stop_commits_all_segments_and_exact_original_obligations",
        "runtime_db::control_transition::tests::each_intermediate_write_rolls_back_the_whole_stop",
        "runtime_db::control_transition::tests::lost_ack_and_later_start_replay_keep_the_original_stop_outcome",
    ),
}


DB_TRANSACTION_TEST_MODULES = {
    "transitions", "control_transition", "task_result_settlement", "test_support",
}
TASK_FIXTURE_MODULES = (
    "runtime_db::test_support::task_fixture_tests",
    "runtime_db::control_transition::tests::task_write_tests",
    "runtime_db::control_transition::tests::status_metadata_actor_tests",
)
LIB_C_OWNERS = frozenset(
    {
        "agent_template", "auth", "calendar", "client", "cloudflare_tunnel",
        "daemon", "domain", "fd_limit", "github",
        "github_archive", "host_registry", "http_dto", "memory",
        "model_catalog", "model_config_migration", "model_discovery",
        "object_query_cache", "object_resolver", "oidc", "otlp_exporter",
        "policy", "presentation", "provider", "runtime_event", "skills",
        "solve", "startup", "system", "tool", "tui_markdown", "utf8",
        "wake_contract", "x_search",
    }
)


def lib_compile_group(name: str) -> str:
    parts = name.split("::")
    owner = parts[0]
    if owner == "runtime":
        return "a"
    if owner == "runtime_db":
        if len(parts) > 2 and parts[1] in DB_TRANSACTION_TEST_MODULES:
            return "e"
        return "b"
    return "c" if owner in LIB_C_OWNERS else "d"


def lib_group_environment(group: str) -> dict[str, str]:
    if group not in LIB_GROUPS and group not in CORE_BUILDS.values():
        raise ValueError(f"unknown lib compile group: {group}")
    env = {**lib_environment(), "HOLON_LIB_TEST_SHARD": group}
    if "CI_RUNTIME_CORE_GROUPS" in env:
        core = json.loads(env["CI_RUNTIME_CORE_GROUPS"] or "[]")
        if not isinstance(core, list) or any(g not in LIB_GROUPS for g in core):
            raise ValueError("CI_RUNTIME_CORE_GROUPS must be a list of compile group names")
        env["HOLON_TEST_TIER"] = "core" if group in core else "full"
    if group in CORE_BUILDS.values():
        env["HOLON_TEST_TIER"] = "core"
    return env


def lib_environment() -> dict[str, str]:
    # Use one cache for the application and its separately tested runtime.
    return {"CARGO_TARGET_DIR": str(REPO_ROOT / "target"), **os.environ}


def lib_shard_scope(shard: str) -> tuple[list[str], bool]:
    selected = os.environ.get("CI_RUNTIME_TEST_GROUPS")
    groups = json.loads(selected) if selected else list(LIB_GROUPS)
    if not isinstance(groups, list) or any(group not in LIB_GROUPS for group in groups):
        raise ValueError("CI_RUNTIME_TEST_GROUPS must be a list of compile group names")
    runtime_groups = [group for group in LIB_COMPILE_GROUPS[shard] if group in groups]
    application = shard == "lib-b" and os.environ.get("CI_RUNTIME_TESTS_ONLY") != "true"
    return runtime_groups, application


def validate_lib_group(names: list[str], group: str) -> None:
    if not names:
        raise ValueError(f"lib compile group {group} has no tests")
    if len(names) != len(set(names)):
        raise ValueError(f"lib compile group {group} contains duplicate tests")
    misplaced = [name for name in names if lib_compile_group(name) != group]
    if misplaced:
        raise ValueError(
            f"lib compile group {group} contains tests owned by another group "
            f"(missing or incorrect source cfg): {', '.join(misplaced[:10])}"
        )


def verify_lib_lists(baseline: list[str], groups: list[list[str]]) -> None:
    """Compare real libtest enumerations, not counts or inferred source names."""
    actual = [name for names in groups for name in names]
    duplicates = [name for name, count in Counter(actual).items() if count > 1]
    missing = sorted((Counter(baseline) - Counter(actual)).elements())
    extra = sorted((Counter(actual) - Counter(baseline)).elements())
    if not baseline or len(groups) != len(LIB_GROUPS) or any(not group for group in groups):
        raise ValueError("coverage requires a nonempty baseline and a nonempty list for every group")
    if duplicates or missing or extra:
        raise ValueError(
            f"lib coverage mismatch: duplicates={duplicates[:10]}, "
            f"missing={missing[:10]}, extra={extra[:10]}"
        )


def command_verify_lib_lists(args: argparse.Namespace) -> None:
    baseline = args.baseline.read_text().splitlines()
    groups = []
    for group in LIB_GROUPS:
        names = json.loads((args.directory / f"lib-test-names-{group}.json").read_text())
        validate_lib_group(names, group)
        groups.append(names)
    verify_lib_lists(baseline, groups)
    print(f"lib coverage: {len(baseline)} original test names, no missing/extra/duplicates")

# Lib unit tests opt into 2 test threads after the Phase 3 acceptance runs;
# every other suite stays serial inside each binary and parallel across jobs.
THREAD_DEFAULTS = {"lib": "2"}
SERIAL_TEST_THREADS = "1"


def crate_lib_manifests() -> list[tuple[str, Path]]:
    """Manifests whose lib unit tests the crates shard owns, in stable order."""
    return [
        (manifest.parent.name, manifest)
        for manifest in sorted(REPO_ROOT.glob("crates/*/Cargo.toml"))
        if manifest.parent.name not in LIB_TEST_EXCLUDED_CRATES
    ]


def selected_crates() -> list[tuple[str, Path]]:
    manifests = dict(crate_lib_manifests())
    selected = json.loads(os.environ.get("RUST_CRATE_SELECTION") or "null")
    if selected is None:
        return list(manifests.items())
    if not isinstance(selected, list) or not all(
        isinstance(name, str) and name in manifests for name in selected
    ):
        raise ValueError(f"invalid independent crate selection: {selected!r}")
    return [(name, manifests[name]) for name in dict.fromkeys(selected)]


def crate_test_command(name: str, manifest: Path, test_threads: str | None) -> list[str]:
    threads = test_threads or THREAD_DEFAULTS["lib"]
    return [
        "cargo",
        "test",
        "--manifest-path",
        str(manifest.relative_to(REPO_ROOT)),
        "--locked",
        "--no-fail-fast",
        *CRATE_FEATURES.get(name, ()),
        "--",
        f"--test-threads={threads}",
    ]


def crate_test_commands(test_threads: str | None) -> list[list[str]]:
    """One cargo command per independent crate, including integration and doc tests."""
    return [
        crate_test_command(name, manifest, test_threads)
        for name, manifest in selected_crates()
    ]


def crate_lib_coverage_problems() -> list[str]:
    """Fail loudly if a crate's tests could be silently skipped."""
    problems: list[str] = []
    runtime_owner = Path(RUNTIME_MANIFEST).parent.name
    if set(LIB_TEST_EXCLUDED_CRATES) != {runtime_owner}:
        problems.append(
            "crates shard lib-test exclusions must stay exactly "
            f"[{runtime_owner}] (its lib tests belong to the lib-a/lib-b "
            f"shards); got {sorted(LIB_TEST_EXCLUDED_CRATES)}"
        )
    for name in sorted(LIB_TEST_EXCLUDED_CRATES):
        if not (REPO_ROOT / "crates" / name / "Cargo.toml").is_file():
            problems.append(f"crates shard excludes non-existent crate: {name}")
    for name, manifest in crate_lib_manifests():
        has_lib = (manifest.parent / "src" / "lib.rs").is_file() or bool(
            re.search(r"(?m)^\[lib\]", manifest.read_text(encoding="utf-8"))
        )
        if not has_lib:
            problems.append(f"crates shard cannot run lib tests for {name}: no lib target")
    return problems


def cargo_test_targets() -> list[str]:
    metadata = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    payload = json.loads(metadata)
    return sorted(
        target["name"]
        for package in payload["packages"]
        for target in package["targets"]
        if "test" in target.get("kind", [])
    )


def suite_members(suite: str, all_targets: list[str]) -> list[str] | None:
    """Return ``--test`` target names for a suite; ``None`` means lib+bins."""
    known = set(all_targets)
    if suite == "lib":
        return None
    if suite in LIB_SHARDS:
        return None
    if suite == CRATE_SHARD:
        return None
    if suite == "concurrent":
        return sorted(CONCURRENT_TEST_TARGETS)
    if suite == "control":
        return list(CONTROL_SHARD)
    if suite == "cli":
        if os.environ.get("CI_CLI_ONLY") == "true":
            return list(FOCUSED_CLI_TARGETS)
        return list(CLI_SHARD)
    if suite == "misc":
        return [name for name in all_targets if name not in EXPLICIT_TARGETS]
    if suite == "serial":
        return [
            name for name in all_targets if name not in CONCURRENT_TEST_TARGETS
        ]
    raise ValueError(f"unknown suite: {suite}")


def validation_problems(all_targets: list[str]) -> list[str]:
    known = set(all_targets)
    problems: list[str] = []
    for shard, members in (("concurrent", CONCURRENT_TEST_TARGETS), ("control", CONTROL_SHARD), ("cli", CLI_SHARD)):
        unknown = sorted(name for name in members if name not in known)
        if unknown:
            problems.append(
                f"{shard} shard lists non-existent test targets: {', '.join(unknown)}"
            )
    overlap = sorted(
        frozenset(CONTROL_SHARD)
        & frozenset(CLI_SHARD)
        | frozenset(CONTROL_SHARD) & CONCURRENT_TEST_TARGETS
        | frozenset(CLI_SHARD) & CONCURRENT_TEST_TARGETS
    )
    if overlap:
        problems.append(f"test targets assigned to multiple shards: {', '.join(overlap)}")
    problems.extend(crate_lib_coverage_problems())
    return problems


def suite_command(suite: str, all_targets: list[str], test_threads: str | None) -> list[str]:
    if suite in LIB_SHARDS:
        raise ValueError("lib CI shards must use run_lib_shard, not a full libtest build")
    if suite == CRATE_SHARD:
        raise ValueError("crates shard must use crate_test_commands, not one cargo invocation")
    members = suite_members(suite, all_targets)
    command = ["cargo", "test"]
    if members is None:
        command += ["--lib", "--bins"]
    else:
        for name in members:
            command += ["--test", name]
    threads = test_threads or THREAD_DEFAULTS.get(suite, SERIAL_TEST_THREADS)
    return command + ["--", f"--test-threads={threads}"]


def timed_lib_command(command: list[str], label: str) -> list[str]:
    if os.environ.get("CI_LIB_COMPILE_TIMING") == "true":
        return ["/usr/bin/time", "-f", f"{label}: %e s elapsed, %M KiB peak RSS", *command]
    return command


def lib_test_names(group: str) -> list[str]:
    """Enumerate tests in one runtime libtest group."""
    env = lib_group_environment(group)
    completed = subprocess.run(
        timed_lib_command([*RUNTIME_LIB, "--", "--list"], f"libtest listing {group} (runtime)"),
        cwd=REPO_ROOT,
        stdout=subprocess.PIPE,
        text=True,
        check=True,
        env=env,
    )
    names: list[str] = []
    for line in completed.stdout.splitlines():
        name, separator, kind = line.partition(": ")
        if separator and kind == "test" and name:
            names.append(name)
    return names


def core_test_names(group: str, names: list[str]) -> list[str]:
    """Resolve contract modules against the compiled inventory, without substring matches."""
    validate_lib_group(names, group)
    selected = set()
    for path in CORE_CONTRACTS[group]:
        matches = {name for name in names
                   if (name == path or name.startswith(path + "::"))
                   and "extended_tests" not in name.split("::")[:-1]}
        if not matches:
            raise ValueError(f"group {group}: missing core contract {path}")
        selected.update(matches)
    core = sorted(selected)
    validate_lib_group(core, group)
    return core


def changed_tests() -> dict[str, list[str]]:
    changed = json.loads(os.environ.get("CI_RUNTIME_CHANGED_TESTS") or "{}")
    if not isinstance(changed, dict) or any(
        g not in LIB_GROUPS or not isinstance(tests, list) or not tests
        or not all(isinstance(name, str) and name.isidentifier() for name in tests)
        for g, tests in changed.items()
    ):
        raise ValueError("CI_RUNTIME_CHANGED_TESTS must map groups to test function names")
    return changed


def pr_selection(group: str, names: list[str]) -> list[str]:
    core = core_test_names(group, names)
    edited = set(changed_tests().get(group, ()))
    # Resolve Rust function names to actual libtest paths. Retain all collisions.
    matches = [name for name in names if name.split("::")[-1] in edited]
    missing = sorted(edited - {name.split("::")[-1] for name in matches})
    if missing:
        # A selected test that is not compiled here would otherwise be skipped silently.
        raise ValueError(f"group {group}: changed tests missing from the compiled inventory: "
                         f"{', '.join(missing)}")
    if matches and os.environ.get("CI_RUNTIME_TESTS_ONLY") == "true":
        return sorted(matches)
    return sorted(set(core).union(matches))


def lib_build_plan(shard: str, groups: list[str]) -> dict[str, list[str]]:
    # Only edits to test functions can require an original binary on a Core PR.
    expanded = changed_tests()
    compact = [g for g in groups if g not in expanded
               and lib_group_environment(g).get("HOLON_TEST_TIER") == "core"]
    if not compact or len(groups) == 1:
        return {g: [g] for g in groups}
    return {CORE_BUILDS[shard]: compact, **{g: [g] for g in groups if g not in compact}}


def compact_selection(names: list[str], groups: list[str]) -> list[str]:
    selected = []
    for group in groups:
        owned = [name for name in names if lib_compile_group(name) == group]
        selected.extend(core_test_names(group, owned))
    return sorted(selected)


def verify_compact(shard: str, expected: dict[str, list[str]]) -> None:
    build = CORE_BUILDS[shard]
    names = lib_test_names(build)
    actual = set(compact_selection(names, list(expected)))
    baseline = {name for tests in expected.values() for name in tests}
    if actual != baseline:
        raise ValueError(f"{build} contract mismatch: missing={sorted(baseline - actual)}, "
                         f"extra={sorted(actual - baseline)}")
    print(f"{build}: {len(actual)} contracts match full inventories", file=sys.stderr)


def command_verify_tiers(args: argparse.Namespace) -> None:
    for shard, groups in LIB_COMPILE_GROUPS.items():
        expected = {}
        for group in groups:
            if group in args.groups:
                full = lib_test_names(group)
                expected[group] = core_test_names(group, full)
                print(f"group {group}: full={len(full)}, core={len(expected[group])}")
        if expected:
            verify_compact(shard, expected)


def run_lib_shard(shard: str, test_threads: str | None = None) -> None:
    threads = test_threads or THREAD_DEFAULTS["lib"]
    groups, application = lib_shard_scope(shard)
    if not groups and not application:
        raise ValueError(f"no library or binary targets selected for {shard}")
    failures = []
    expected = {}
    for group, owners in lib_build_plan(shard, groups).items():
        names = lib_test_names(group)
        env = lib_group_environment(group)
        tier = env.get("HOLON_TEST_TIER", "full")
        if tier not in ("core", "full"):
            raise ValueError("HOLON_TEST_TIER must be core or full")
        if group in CORE_BUILDS.values():
            selected = compact_selection(names, owners)
        elif tier == "core":
            selected = pr_selection(group, names)
        else:
            validate_lib_group(names, group)
            selected = names
            if "CI_RUNTIME_CORE_GROUPS" in env:
                expected[group] = core_test_names(group, names)
        # Always retain the complete inventory for union/overlap audits.
        output = Path(os.environ.get("CARGO_TARGET_DIR", REPO_ROOT / "target"))
        if not output.is_absolute():
            output = REPO_ROOT / output
        output = output / "ci-timing"
        output.mkdir(parents=True, exist_ok=True)
        (output / f"lib-test-names-{group}.json").write_text(
            json.dumps(sorted(names), indent=2) + "\n"
        )
        (output / f"lib-test-selected-{group}.json").write_text(
            json.dumps(sorted(selected), indent=2) + "\n"
        )
        print(f"lib compile group {group}: {len(selected)}/{len(names)} tests ({tier})",
              file=sys.stderr)
        filters = ["--exact", *selected] if tier == "core" else []
        completed = subprocess.run(
            [*RUNTIME_LIB, "--", f"--test-threads={threads}", *filters],
            cwd=REPO_ROOT,
            env=env,
        )
        if completed.returncode:
            failures.append(completed)
    # Full CI already built every owner. Check exact parity without rerunning tests.
    if set(expected) == set(LIB_COMPILE_GROUPS[shard]):
        verify_compact(shard, expected)
    if application:
        env = lib_environment()
        env.pop("HOLON_LIB_TEST_SHARD", None)
        completed = subprocess.run(
            timed_lib_command(
                [*APPLICATION_UNIT_TESTS, "--", f"--test-threads={threads}"],
                "application unit tests",
            ),
            cwd=REPO_ROOT,
            env=env,
        )
        if completed.returncode:
            failures.append(completed)
    if failures:
        raise subprocess.CalledProcessError(failures[0].returncode, failures[0].args)


def run_crate_tests(test_threads: str | None = None) -> None:
    """Run every independent crate's tests; later crates still run on failure."""
    env = lib_environment()
    env.pop("HOLON_LIB_TEST_SHARD", None)
    failures = []
    for name, manifest in selected_crates():
        command = timed_lib_command(
            crate_test_command(name, manifest, test_threads),
            f"crate tests {name}",
        )
        print(f"$ {' '.join(command)}", file=sys.stderr)
        completed = subprocess.run(command, cwd=REPO_ROOT, env=env)
        if completed.returncode:
            failures.append(completed)
    if failures:
        raise subprocess.CalledProcessError(failures[0].returncode, failures[0].args)


def command_task_fixtures(_: argparse.Namespace) -> None:
    """Run the focused fixture regressions without weakening full shard gates."""
    group = "e"
    names = lib_test_names(group)
    validate_lib_group(names, group)
    selections = []
    for module in TASK_FIXTURE_MODULES:
        selected = [name for name in names if name.startswith(f"{module}::")]
        if not selected:
            raise ValueError(f"task fixture module {module} has no tests")
        selections.append(selected)
    duplicates = [
        name for name, count in Counter(
            name for selected in selections for name in selected
        ).items() if count > 1
    ]
    if duplicates:
        raise ValueError(f"task fixture modules contain duplicate tests: {duplicates}")

    failures = []
    for module, selected in zip(TASK_FIXTURE_MODULES, selections):
        command = [
            *RUNTIME_LIB, f"{module}::",
            "--", "--test-threads=2",
        ]
        print(f"task fixture module {module}: {len(selected)} tests", file=sys.stderr)
        print(f"$ HOLON_LIB_TEST_SHARD={group} {' '.join(command)}", file=sys.stderr)
        completed = subprocess.run(
            command, cwd=REPO_ROOT, env=lib_group_environment(group),
        )
        if completed.returncode:
            failures.append(completed)
    if failures:
        raise subprocess.CalledProcessError(failures[0].returncode, failures[0].args)


def suite_commands(
    suite: str, all_targets: list[str], test_threads: str | None
) -> list[list[str]]:
    """Return every cargo command a suite runs, in order."""
    if suite == CRATE_SHARD:
        return crate_test_commands(test_threads)
    command = suite_command(suite, all_targets, test_threads)
    if suite == "lib":
        return [RUNTIME_LIB + command[-2:], command]
    return [command]


def command_list(args: argparse.Namespace) -> None:
    all_targets = cargo_test_targets()
    problems = validation_problems(all_targets)
    if problems:
        for problem in problems:
            print(f"error: {problem}", file=sys.stderr)
        sys.exit(1)
    members = suite_members(args.suite, all_targets)
    if args.suite == CRATE_SHARD:
        for name, _ in selected_crates():
            print(name)
        return
    if members is None:
        print("(lib and binary unit tests; no --test targets)")
        return
    for name in members:
        print(name)


def command_args(args: argparse.Namespace) -> None:
    all_targets = cargo_test_targets()
    problems = validation_problems(all_targets)
    if problems:
        for problem in problems:
            print(f"error: {problem}", file=sys.stderr)
        sys.exit(1)
    if args.suite in LIB_SHARDS:
        threads = args.test_threads or THREAD_DEFAULTS.get("lib", SERIAL_TEST_THREADS)
        groups, application = lib_shard_scope(args.suite)
        for group, owners in lib_build_plan(args.suite, groups).items():
            if lib_group_environment(group).get("HOLON_TEST_TIER") == "core":
                changed = shlex.quote(json.dumps(changed_tests()))
                print(f"CI_RUNTIME_CHANGED_TESTS={changed} "
                      f"HOLON_TEST_TIER=core CI_RUNTIME_TEST_GROUPS='{json.dumps(owners)}' "
                      f"CI_RUNTIME_TESTS_ONLY=true python3 scripts/ci_test_shards.py "
                      f"run {args.suite} --test-threads={threads}")
                continue
            print(
                f"HOLON_LIB_TEST_SHARD={group} "
                f"{' '.join(RUNTIME_LIB)} -- --test-threads={threads}"
            )
        if application:
            print(
                f"env -u HOLON_LIB_TEST_SHARD {' '.join(APPLICATION_UNIT_TESTS)} "
                f"-- --test-threads={threads}"
            )
        return
    for command in suite_commands(args.suite, all_targets, args.test_threads):
        print(" ".join(command))


def command_run(args: argparse.Namespace) -> None:
    all_targets = cargo_test_targets()
    problems = validation_problems(all_targets)
    if problems:
        for problem in problems:
            print(f"error: {problem}", file=sys.stderr)
        sys.exit(1)
    if args.suite in LIB_SHARDS:
        run_lib_shard(args.suite, args.test_threads)
        return
    if args.suite == CRATE_SHARD:
        run_crate_tests(args.test_threads)
        return
    commands = suite_commands(args.suite, all_targets, args.test_threads)
    for command in commands:
        printable = " ".join(command)
        if len(printable) > 200:
            printable = f"{' '.join(command[:6])} <{len(command) - 7} test names>"
        print(f"$ {printable}", file=sys.stderr)
        completed = subprocess.run(
            command, cwd=REPO_ROOT, env=lib_environment() if args.suite == "lib" else None,
        )
        if completed.returncode != 0:
            sys.exit(completed.returncode)
    sys.exit(0)


def command_validate(_: argparse.Namespace) -> None:
    all_targets = cargo_test_targets()
    problems = validation_problems(all_targets)
    if problems:
        for problem in problems:
            print(f"error: {problem}", file=sys.stderr)
        sys.exit(1)
    for suite in SUITES:
        members = suite_members(suite, all_targets)
        if suite == CRATE_SHARD:
            manifests = crate_lib_manifests()
            print(
                f"{suite}: {len(manifests)} independent crate lib manifests "
                f"(excluded: {', '.join(sorted(LIB_TEST_EXCLUDED_CRATES))})"
            )
        elif members is None:
            if suite in LIB_SHARDS:
                print(f"{suite}: lib compile groups {LIB_COMPILE_GROUPS[suite]}")
            else:
                print(f"{suite}: lib + bins unit tests")
        else:
            print(f"{suite}: {len(members)} test targets")
    print(f"total cargo test targets: {len(all_targets)}")
    print("coverage: explicit shards + concurrent + misc = full target set")
    print(
        "crate lib coverage: every crates/*/Cargo.toml except "
        f"{', '.join(sorted(LIB_TEST_EXCLUDED_CRATES))} runs in the crates shard"
    )
    print(
        "lib ownership: source cfg and actual per-group lists are checked by "
        "the lib jobs; use verify-lib-lists for baseline union/overlap validation"
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    for name, func in (("list", command_list), ("args", command_args), ("run", command_run)):
        sub = subparsers.add_parser(name)
        sub.add_argument("suite", choices=SUITES)
        if name != "list":
            sub.add_argument("--test-threads", default=None)
        sub.set_defaults(func=func)

    validate = subparsers.add_parser("validate")
    validate.set_defaults(func=command_validate)
    task_fixtures = subparsers.add_parser("task-fixtures")
    task_fixtures.set_defaults(func=command_task_fixtures)
    tiers = subparsers.add_parser("verify-tiers", help="compare full and core runtime test names")
    tiers.add_argument("groups", nargs="+", choices=LIB_GROUPS)
    tiers.set_defaults(func=command_verify_tiers)
    verify = subparsers.add_parser("verify-lib-lists")
    verify.add_argument("--baseline", type=Path, required=True)
    verify.add_argument("--directory", type=Path, required=True)
    verify.set_defaults(func=command_verify_lib_lists)
    return parser


def main() -> None:
    args = build_parser().parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
