#!/usr/bin/env python3
"""Plan CI's Rust targets and run independent crate checks and tests."""

import argparse
import json
import os
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path, PurePosixPath

if __package__:
    from . import ci_rust_layout
    from . import ci_test_shards as test_shards
else:
    import ci_rust_layout
    import ci_test_shards as test_shards

ROOT = Path(__file__).resolve().parent.parent
SKIP_STANDALONE = test_shards.LIB_TEST_EXCLUDED_CRATES
LIB_SHARDS = test_shards.LIB_SHARDS
LIB_COMPILE_GROUPS = test_shards.LIB_COMPILE_GROUPS
LIB_GROUPS = test_shards.LIB_GROUPS
RUST_TEST_SHARDS = ("lib-a", "lib-b", "crates", "control", "cli", "misc")


def crate_manifests():
    return {path.parent.name: path for path in sorted(ROOT.glob("crates/*/Cargo.toml"))}


def test_only(path):
    # Exported test-support features can be used by other packages.
    if "test_support" in path.parts or path.name == "test_support.rs":
        return False
    return ci_rust_layout.test_file(path)


def reverse_dependencies(manifests):
    """Use Cargo's declarations, including inactive optional and target edges."""
    normal = defaultdict(set)
    dev = defaultdict(set)
    packages = {path.parent.resolve(): name for name, path in manifests.items()}
    for directory, name in packages.items():
        output = subprocess.check_output(
            ["cargo", "metadata", "--offline", "--no-deps", "--format-version", "1",
             "--manifest-path", str(directory / "Cargo.toml")],
            text=True, timeout=15,
        )
        package, = [
            package for package in json.loads(output)["packages"]
            if Path(package["manifest_path"]).parent.resolve() == directory
        ]
        for dep in package["dependencies"]:
            if not dep.get("path"):
                continue
            supplier = packages[Path(dep["path"]).resolve()]
            reverse = dev if dep["kind"] == "dev" else normal
            reverse[supplier].add(name)
    return normal, dev


SESSION_EVENTS = "web-gui/app/src/runtime/session-events.ts"
# These exact snapshots are read by the root integration tests in the CLI shard.
ROOT_SNAPSHOTS = {
    "docs/website/reference/model-tool-schema-inventory.json",
    "docs/website/reference/openapi.json",
    "docs/website/reference/runtime-status-enum-inventory.json",
    "tests/snapshots/cli_command_tree.json",
    "tests/snapshots/http_route_inventory.json",
    "tests/snapshots/prompt_topology_inventory.json",
}


def rust_input(path):
    # Web CI owns frontend sources. runtime_event.rs also reads session-events.ts.
    if path.parts[0] == "docs" and path.suffix == ".md":
        return False
    if path.parts[:3] == ("web-gui", "app", "src") and path.suffix in {
        ".ts", ".tsx", ".css", ".js", ".jsx",
    }:
        return str(path) == SESSION_EVENTS
    return True


def select(paths, manifests, dependency_graph):
    """Return (root checks, standalone crate names or all, standalone tests only)."""
    if not paths:
        return True, None, False
    production = set()
    tests = set()
    for changed in paths:
        path = PurePosixPath(changed)
        if path.name in {"Cargo.toml", "Cargo.lock"}:
            return True, None, False
        if not rust_input(path):
            continue
        if str(path) == SESSION_EVENTS or str(path) in ROOT_SNAPSHOTS:
            tests.add("holon")
        elif path.parts[0] == "src":
            production.add("holon")
        elif path.parts[0] == "tests" and path.suffix == ".rs" and (
            len(path.parts) == 2 or path.parts[1] == "support"
        ):
            # Cargo discovers top-level Rust integration targets in the root package.
            tests.add("holon")
        elif len(path.parts) >= 3 and path.parts[0] == "crates" and path.parts[1] in manifests:
            name = path.parts[1]
            if test_only(PurePosixPath(*path.parts[2:])) and name not in SKIP_STANDALONE:
                tests.add(name)
            else:
                production.add(name)
        else:
            # Shared files can affect generated, embedded, or cross-crate inputs.
            return True, None, False

    affected = production.copy()
    if production:
        normal, dev = dependency_graph()
        pending = list(production)
        while pending:
            for consumer in normal.get(pending.pop(), set()) - affected:
                affected.add(consumer)
                pending.append(consumer)
        # Dev dependencies affect the consumer's tests without changing its library.
        dev_consumers = {consumer for name in affected for consumer in dev.get(name, ())}
        affected.update(dev_consumers)
    affected.update(tests)
    root = "holon" in affected
    crates = sorted(affected - {"holon"} - SKIP_STANDALONE)
    return root, crates, bool(crates) and not root and not production


def changed_paths(base):
    if not base or base == "0" * 40:
        raise ValueError("missing comparison base")
    output = subprocess.check_output(
        ["git", "diff", "--no-renames", "--name-only", "-z", base, "HEAD", "--"],
        cwd=ROOT, timeout=15,
    )
    return [os.fsdecode(path) for path in output.split(b"\0") if path]


def outside_image(path):
    # Keep fixtures and unknown paths. Docker copies shared wire fixtures directly.
    if path.parts[0] == "tests":
        return path.suffix in {".rs", ".py"} and path.parts[1:2] != ("fixtures",)
    if path.parts[0] == "crates" and len(path.parts) >= 3:
        return path.suffix == ".rs" and test_only(PurePosixPath(*path.parts[2:]))
    if path.parts[:3] == ("web-gui", "app", "src"):
        return path.name.endswith((".test.ts", ".test.tsx"))
    return (
        path.parts[:3] == ("web-gui", "app", "e2e")
        or path.parts[:2] == (".github", "workflows")
        or (path.parts[0] == "docs" and path.suffix == ".md")
        or str(path) in {"scripts/ci_rust_selection.py", "scripts/ci_test_shards.py",
                         "scripts/ci_timing.py", "scripts/ci_rust_layout.py"}
    )


def skip_main_image(base):
    try:
        paths = changed_paths(base)
    except (subprocess.SubprocessError, ValueError, OSError):
        print("::warning::Cannot compare push tree, keeping image build")
        return False
    return bool(paths) and all(outside_image(PurePosixPath(path)) for path in paths)


def cli_source(path):
    return path in (PurePosixPath("src/cli.rs"), PurePosixPath("src/tail.rs")) or (
        path.parts[:2] in (("src", "cli"), ("src", "tail")) and path.suffix == ".rs"
    )


def runtime_test_groups(paths):
    """Map dedicated runtime tests to their unambiguous compile groups."""
    src = (ROOT / "crates/holon-runtime/src").resolve()
    cores = {group: test_shards.CORE_BUILDS[job]
             for job, groups in LIB_COMPILE_GROUPS.items() for group in groups}
    parents = None
    groups = {}
    for path in map(PurePosixPath, paths):
        if str(path) == SESSION_EVENTS:
            groups[path] = "c"
            continue
        if path.parts[:3] != ("crates", "holon-runtime", "src"):
            continue
        relative = PurePosixPath(*path.parts[2:])
        if path.suffix != ".rs" or path.name == "mod.rs" or not test_only(relative):
            continue
        if parents is None:
            parents = ci_rust_layout.module_parents(src)
        source = src.joinpath(*path.parts[3:])
        groups[path] = ci_rust_layout.runtime_group(source, src, cores, parents)
    return groups


def build_checks(paths):
    """Keep independent feature checks on their integration surfaces and shared inputs."""
    shared = not paths or os.environ.get("CI_FORCE_FULL") == "true" or any(
        PurePosixPath(path).name in {"Cargo.toml", "Cargo.lock", "build.rs", "Makefile",
                                    "rust-toolchain", "rust-toolchain.toml"}
        or path.startswith((".cargo/", ".github/workflows/", "scripts/ci_"))
        for path in paths
    )
    onnx = ("crates/decision-core/", "crates/decision-local-onnx/",
            "crates/holon-runtime/src/runtime/decision_")
    recovery = ("crates/holon-runtime/src/runtime.rs",
                "crates/holon-runtime/src/runtime/recovery_acceptance",
                "crates/holon-runtime/src/runtime/task_result_recovery",
                "crates/holon-runtime/src/runtime/scheduler_executor",
                "crates/holon-runtime/src/runtime/task_state_reducer",
                "crates/holon-runtime/src/runtime_db/task_result_settlement",
                "scripts/docker-task-result-recovery", "scripts/docker_e2e/task_recovery")
    return {
        "strict_targets": shared,
        "check_onnx": shared or any(path.startswith(onnx) for path in paths),
        "check_recovery": shared or any(path.startswith(recovery) for path in paths),
    }


def check_diagnostics(lines):
    """Forward Cargo diagnostics, blocking compiler warnings while leaving Clippy advisory."""
    failed = False
    for line in lines:
        record = json.loads(line)
        if record["reason"] != "compiler-message":
            continue
        message = record["message"]
        print(message.get("rendered") or message["message"], file=sys.stderr)
        code = (message.get("code") or {}).get("code", "")
        if message["level"] == "warning" and not code.startswith("clippy::"):
            failed = True
    if failed:
        sys.exit("Rust compiler warnings in all-target Clippy check")


def plan_outputs(paths, manifests, dependency_graph, owners_by_path=None):
    rust_paths = [
        path for path in map(PurePosixPath, paths) if rust_input(path)
    ]
    cli_only = bool(rust_paths) and all(map(cli_source, rust_paths))
    if owners_by_path is None:
        owners_by_path = runtime_test_groups(rust_paths)
    groups = [owners_by_path.get(path) for path in rust_paths]
    runtime_tests_only = bool(groups) and all(groups)
    # Root support modules are compiled by integration targets, including concurrent.
    if rust_paths and all(p.parts[:2] == ("tests", "support") and p.suffix == ".rs"
                          for p in rust_paths):
        root, crates, tests_only = True, [], False
        runtime_groups = []
        shards = ["control", "cli", "misc"]
    elif cli_only:
        root, crates, tests_only = True, [], False
        runtime_groups = []
        shards = ["lib-b", "cli"]
    elif runtime_tests_only:
        root, crates, tests_only = False, [], True
        runtime_groups = sorted(set(groups))
        owners = {group: job for job, groups in LIB_COMPILE_GROUPS.items() for group in groups}
        shards = sorted({owners[group] for group in runtime_groups})
    else:
        root, crates, tests_only = select(paths, manifests, dependency_graph)
        runtime_groups = list(LIB_GROUPS) if root else []
        shards = list(RUST_TEST_SHARDS) if root else ["crates"]
        if root and crates == []:
            shards.remove("crates")

    # crate_tests_only suppresses both Web CI and main image publication.
    if any(path.startswith("web-gui/") for path in paths):
        tests_only = False
    return {
        **build_checks(paths),
        "root": root,
        "crates": crates,
        "crate_tests_only": tests_only,
        "cli_only": cli_only,
        "runtime_tests_only": runtime_tests_only,
        "runtime_test_groups": runtime_groups,
        "rust_test_shards": shards,
    }


def runtime_tiers(paths, outputs):
    """Execution tier within the selected Rust scope. Production paths never expand Core."""
    if not paths or os.environ.get("CI_FORCE_FULL") == "true":
        tier = ("full", "Requested Full" if paths else "Comparison unavailable")
    else:
        tier = ("core", "PR contracts and directly edited tests")
    return dict.fromkeys(outputs["runtime_test_groups"], tier)


# Only ordinary rustfmt-formatted tests can be identified without macro expansion.
# Match against the compiled inventory before passing any names to libtest.
TEST_FN = re.compile(
    r'^(?P<indent>[ \t]*)#\[(?:tokio::)?test(?:\([^\n]*\))?\]\s*'
    r'(?:#\[[^\n]+\]\s*)*(?:async\s+)?fn\s+(?P<name>\w+)\s*\(', re.M
)


def changed_test_functions(source, diff):
    spans = []
    for line in diff.splitlines():
        hunk = re.match(r'^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@', line)
        if hunk:
            start = int(hunk[1])
            spans.append((start, start + int(hunk[2] or 1) - 1))
    for match in TEST_FN.finditer(source):
        start = source.count("\n", 0, match.start()) + 1
        signature = source[match.end():].split("\n", 1)[0]
        if signature.rstrip().endswith("}"):
            last = source.count("\n", 0, match.end()) + 1
        else:
            end = source.find("\n" + match["indent"] + "}", match.end())
            if end == -1:
                continue
            last = source.count("\n", 0, end) + 2
        if any(lo <= last and hi >= start for lo, hi in spans):
            yield match["name"]


def runtime_changed_tests(base, paths, owners_by_path=None):
    changed = defaultdict(set)
    if owners_by_path is None:
        owners_by_path = runtime_test_groups(paths)
    if SESSION_EVENTS in paths:
        changed["c"].add("web_gui_supports_current_runtime_event_contract")
    for path in paths:
        if not path.startswith("crates/holon-runtime/src/") or not path.endswith(".rs"):
            continue
        file = ROOT / path
        if not file.is_file():
            continue
        source = file.read_text(encoding="utf-8")
        if not TEST_FN.search(source):
            continue
        diff = subprocess.check_output(
            ["git", "diff", "--no-renames", "-U0", base, "HEAD", "--", path],
            cwd=ROOT, text=True, timeout=15,
        )
        relative = PurePosixPath(path).relative_to("crates/holon-runtime/src").with_suffix("")
        group = owners_by_path.get(PurePosixPath(path)) or test_shards.lib_compile_group(
            "::".join((*relative.parts, "test"))
        )
        for name in changed_test_functions(source, diff):
            changed[group].add(name)
    return {group: sorted(names) for group, names in changed.items()}


def scheduled_coverage():
    """Only real, successful Rust jobs count. A skipped sweep cannot seed the next one."""
    repo = os.environ["GITHUB_REPOSITORY"]
    sha = os.environ["GITHUB_SHA"]

    def api(path):
        return json.loads(subprocess.check_output(
            ["gh", "api", f"repos/{repo}/actions/{path}"], text=True, timeout=20,
        ))

    runs = api(f"workflows/ci.yml/runs?event=schedule&head_sha={sha}&status=completed&per_page=5")
    required = {f"Rust Test ({shard})" for shard in RUST_TEST_SHARDS} | {"Rust Concurrent"}
    for run in runs["workflow_runs"]:
        if run["head_sha"] != sha:
            continue
        jobs = api(f"runs/{run['id']}/jobs?per_page=100")["jobs"]
        results = {job["name"]: job["conclusion"] for job in jobs}
        if any(results.get(name) not in (None, "skipped") for name in required):
            return all(results.get(name) == "success" for name in required)
    return False


def scheduled():
    try:
        covered = scheduled_coverage()
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"::warning::Unable to verify scheduled Rust coverage ({type(error).__name__})")
        covered = False
    print("Rust Full already passed for this SHA" if covered else "Running Rust Full")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print(f"rust_sweep={json.dumps(not covered)}", file=output)


def tier_summary(tiers):
    lines = [
        "### Runtime test tiers",
        "",
        "Scheduled Rust sweeps and manual runs execute Full.",
        "",
    ]
    if tiers:
        lines += ["| Job | Group | Tier | Reason |", "| --- | --- | --- | --- |"]
        for job, groups in LIB_COMPILE_GROUPS.items():
            for group in groups:
                if group in tiers:
                    tier, reason = tiers[group]
                    lines.append(f"| {job} | {group} | {tier} | {reason} |")
    else:
        lines.append("No runtime library groups selected.")
    return "\n".join(lines) + "\n"


def plan(base):
    manifests = crate_manifests()
    try:
        paths = changed_paths(base)
        owners_by_path = runtime_test_groups(paths)
        outputs = plan_outputs(
            paths, manifests,
            lambda: reverse_dependencies({"holon": ROOT / "Cargo.toml", **manifests}),
            owners_by_path,
        )
    except (subprocess.SubprocessError, ValueError, KeyError, OSError) as error:
        print(f"::warning::Rust selection fell back to all checks ({type(error).__name__})")
        paths = []
        owners_by_path = {}
        outputs = plan_outputs(paths, manifests, None)
    if os.environ.get("GITHUB_EVENT_NAME") in (None, "pull_request"):
        if os.environ.get("CI_FORCE_FULL") == "true":
            outputs = plan_outputs([], manifests, None)
        tiers = runtime_tiers(paths, outputs)
        outputs["runtime_core_groups"] = [
            group for group, (tier, _) in tiers.items() if tier == "core"
        ]
        if outputs["runtime_core_groups"]:
            try:
                outputs["runtime_changed_tests"] = runtime_changed_tests(base, paths, owners_by_path)
            except (OSError, UnicodeError, subprocess.SubprocessError) as error:
                print(f"::warning::Cannot identify edited tests ({type(error).__name__}), running Full")
                tiers = runtime_tiers([], outputs)
                outputs["runtime_core_groups"] = []
        summary = tier_summary(tiers)
        print(summary, file=sys.stderr)
        if dest := os.environ.get("GITHUB_STEP_SUMMARY"):
            try:
                with open(dest, "a", encoding="utf-8") as file:
                    file.write(summary)
            except OSError:
                print("::warning::Could not append runtime test tiers")

    emit_outputs(outputs)


def emit_outputs(outputs):
    lines = [f"{key}={json.dumps(value)}\n" for key, value in outputs.items()]
    print("".join(lines), end="")
    if output := os.environ.get("GITHUB_OUTPUT"):
        with open(output, "a", encoding="utf-8") as file:
            file.writelines(lines)


def crate_command(mode, name, manifest):
    args = ["cargo", mode, "--manifest-path", str(manifest.relative_to(ROOT)), "--locked"]
    args.extend(test_shards.CRATE_FEATURES.get(name, ()))
    return args


def run_crates(command):
    env = test_shards.lib_environment()
    for name, manifest in test_shards.selected_crates():
        subprocess.run(crate_command(command, name, manifest), check=True, cwd=ROOT, env=env)


def local_crate_names(manifests, crate_filter):
    if crate_filter is None:
        return sorted(manifests)
    names = list(dict.fromkeys(crate_filter.split()))
    if not names:
        raise ValueError("CRATES is empty; omit it to test all independent crates")
    unknown = [name for name in names if name not in manifests]
    if unknown:
        raise ValueError(f"unknown crate(s) in CRATES: {', '.join(unknown)}")
    return names


def run_local_crates(crate_filter):
    manifests = crate_manifests()
    try:
        names = local_crate_names(manifests, crate_filter)
    except ValueError as error:
        sys.exit(f"error: {error}")
    print(f"Independent Rust crates ({len(names)}): {' '.join(names)}", flush=True)
    for name in names:
        if name == "holon-runtime":
            route = "runtime-only lib-a and lib-b"
        elif name == "decision-local-onnx":
            route = "cargo test, default features"
        else:
            route = "cargo test"
        print(f"==> {name} ({route})", flush=True)
        try:
            if name == "holon-runtime":
                env = {**os.environ, "CI_RUNTIME_TESTS_ONLY": "true", "CARGO_BUILD_JOBS": "2"}
                env.pop("CI_RUNTIME_TEST_GROUPS", None)
                for shard in LIB_SHARDS:
                    print(f"    {shard}: compile groups {', '.join(LIB_COMPILE_GROUPS[shard])}", flush=True)
                    subprocess.run(
                        [sys.executable, "scripts/ci_test_shards.py", "run", shard],
                        check=True, cwd=ROOT, env=env,
                    )
            else:
                subprocess.run(crate_command("test", name, manifests[name]), check=True, cwd=ROOT)
        except subprocess.CalledProcessError as error:
            print(f"error: {name} ({route}): {error}", file=sys.stderr)
            sys.exit(error.returncode if error.returncode > 0 else 128 - error.returncode)
        except OSError as error:
            sys.exit(f"error: {name} ({route}): {error}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subcommands = parser.add_subparsers(dest="action", required=True)
    subcommands.add_parser("scheduled")
    subcommands.add_parser("check-diagnostics")
    subcommands.add_parser("main-image").add_argument("base")
    subcommands.add_parser("check-layout").add_argument("base")
    plan_parser = subcommands.add_parser("plan")
    plan_parser.add_argument("base")
    run_parser = subcommands.add_parser("run")
    run_parser.add_argument("mode", choices=["check", "test"])
    subcommands.add_parser("run-local", help="test all independent crates or filter with CRATES")
    args = parser.parse_args()
    if args.action == "check-diagnostics":
        check_diagnostics(sys.stdin)
    elif args.action == "scheduled":
        scheduled()
    elif args.action == "main-image":
        emit_outputs({"skip": skip_main_image(args.base)})
    elif args.action == "check-layout":
        ci_rust_layout.check_layout(ROOT, args.base)
    elif args.action == "plan":
        plan(args.base)
    elif args.action == "run":
        run_crates(args.mode)
    else:
        run_local_crates(os.environ.get("CRATES"))


if __name__ == "__main__":
    main()
