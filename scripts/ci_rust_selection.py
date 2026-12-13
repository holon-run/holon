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
    from . import ci_test_shards as test_shards
else:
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
    if path.parts[0] == "tests":
        return True
    if path.parts[0] != "src":
        return False
    return any(part == "tests" or part.endswith("_tests") for part in path.parts[:-1]) or (
        path.suffix == ".rs" and (path.stem == "tests" or path.stem.endswith("_tests"))
    )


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
        if path.parts[:2] == ("docs", "rfcs") and path.suffix == ".md":
            continue
        if path.parts[0] == "src":
            production.add("holon")
        elif path.parts[0] == "tests" and len(path.parts) == 2 and path.suffix == ".rs":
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


def cli_source(path):
    return path in (PurePosixPath("src/cli.rs"), PurePosixPath("src/tail.rs")) or (
        path.parts[:2] in (("src", "cli"), ("src", "tail")) and path.suffix == ".rs"
    )


def runtime_test_group(path):
    """Recognize an existing test file with a single explicit module gate."""
    if path.parts[:2] != ("crates", "holon-runtime"):
        return None
    relative = PurePosixPath(*path.parts[2:])
    if relative.suffix != ".rs" or relative.name == "mod.rs" or not test_only(relative):
        return None
    source = ROOT / path
    if not source.is_file():
        return None

    group = rf'holon_lib_test_shard = "([{"".join(LIB_GROUPS)}])"'
    # A compact build adds a second selector without changing full ownership.
    group = rf'(?:{group}|any\({group}, holon_lib_test_shard = "core-[ab]"\))'
    gates = [
        rf'#\[cfg\(all\(test, {group}\)\)\]',
        rf'#\[cfg\({group}\)\]\s*#\[cfg\(test\)\]',
        rf'#\[cfg\(test\)\]\s*#\[cfg\({group}\)\]',
    ]
    # runtime::tests is itself test-only, but some of its fixture modules
    # are shared across compile groups. Only a gated child can be selected.
    if relative.parent == PurePosixPath("src/runtime/tests"):
        gates.append(rf'#\[cfg\({group}\)\]')
    declaration = re.compile(
        rf'(?m)^(?:{"|".join(gates)})\s*mod {re.escape(source.stem)};[ \t]*$'
    )
    parents = [source.parent / "mod.rs", source.parent.with_suffix(".rs")]
    if relative.parent == PurePosixPath("src"):
        parents.append(source.parent / "lib.rs")
    groups = {
        group
        for parent in parents
        if parent.is_file()
        for match in declaration.finditer(parent.read_text(encoding="utf-8"))
        for group in match.groups()
        if group is not None
    }
    if len(groups) == 1:
        return groups.pop()
    return None


def plan_outputs(paths, manifests, dependency_graph):
    rust_paths = [
        PurePosixPath(path) for path in paths
        if not (path.startswith("docs/rfcs/") and path.endswith(".md"))
    ]
    cli_only = bool(rust_paths) and all(map(cli_source, rust_paths))
    groups = [runtime_test_group(path) for path in rust_paths]
    runtime_tests_only = bool(groups) and all(groups)
    if cli_only:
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

    return {
        "root": root,
        "crates": crates,
        "crate_tests_only": tests_only,
        "cli_only": cli_only,
        "runtime_tests_only": runtime_tests_only,
        "runtime_test_groups": runtime_groups,
        "rust_test_shards": shards,
    }


# Retain the large matrices when their implementation or fixtures change.
# Core is a positive contract list, so changed test files require full coverage.
RUNTIME_FULL_GROUPS = {
    "runtime/input_consumption": "a",
    "runtime/task_result": "ae",
    "runtime/turn": "a",
    "runtime_db/current_query": "b",
    "runtime_db/task_result_settlement": "ae",
    "runtime_db/transitions": "ae",
    "runtime_db/repositories": "b",
    "memory/": "c",
    "storage/": "d",
    "workspace": "cd",
}


def runtime_tiers(paths, outputs):
    """Choose tiers only within the runtime groups selected for a PR."""
    if not (outputs["root"] or outputs["runtime_tests_only"]):
        return {}
    groups = outputs["runtime_test_groups"]

    def full(reason):
        return {group: ("full", reason) for group in groups}

    if not paths:
        return full("Comparison unavailable or empty")
    if outputs["runtime_tests_only"]:
        return full("Changed runtime tests")

    affected = set()
    for path in paths:
        file = PurePosixPath(path)
        if file.name in {"Cargo.toml", "Cargo.lock", "build.rs", "Makefile"} or path.startswith(
            (".github/workflows/", "scripts/ci_", "crates/holon-storage/", "tests/support/")
        ):
            return full("Build, CI or storage change")
        if not path.startswith("crates/holon-runtime/"):
            continue
        if not path.startswith("crates/holon-runtime/src/") or "migration" in path:
            return full("Shared runtime input or migration")
        relative = path.removeprefix("crates/holon-runtime/src/")
        if (not (ROOT / file).is_file() or file.stem in {"lib", "support", "test_support"}
                or {"support", "test_support"} & set(file.parts)):
            return full("Shared or deleted runtime input")
        if test_only(PurePosixPath("src", relative)):
            # Nested test files may lack their own cfg. This can only promote
            # an already selected group to full, never drop other groups.
            module = PurePosixPath(relative).with_suffix("")
            affected.add(runtime_test_group(file) or test_shards.lib_compile_group("::".join(module.parts)))
        for prefix, owners in RUNTIME_FULL_GROUPS.items():
            if relative.startswith(prefix):
                affected.update(owners)
    return {
        group: ("full", "Changed test or extended matrix dependency")
        if group in affected else ("core", "PR default")
        for group in groups
    }


def runtime_changed_modules(paths):
    """Expand core with matching module families, including sibling test modules."""
    modules = set()
    for path in paths:
        prefix = "crates/holon-runtime/src/"
        if not path.startswith(prefix) or not path.endswith(".rs"):
            continue
        parts = PurePosixPath(path.removeprefix(prefix)).with_suffix("").parts
        if parts[-1] == "mod":
            parts = parts[:-1]
        if not parts:
            continue
        # The runtime and database namespaces are split into many subsystems.
        # Other owners (host, config, provider, etc.) are small enough to run whole.
        if parts[0] in ("runtime", "runtime_db") and len(parts) > 1:
            owner, module = parts[:2]
            modules.update((f"{owner}::{module}", f"{owner}::{module}_tests",
                            f"{owner}::tests::{module}"))
        else:
            modules.add(parts[0])
    return sorted(modules)


def tier_summary(tiers):
    lines = [
        "### Runtime test tiers",
        "",
        "Scheduled and manually dispatched sweeps always run full.",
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
        outputs = plan_outputs(
            paths, manifests,
            lambda: reverse_dependencies({"holon": ROOT / "Cargo.toml", **manifests}),
        )
    except (subprocess.SubprocessError, ValueError, KeyError, OSError) as error:
        print(f"::warning::Rust selection fell back to all checks ({type(error).__name__})")
        paths = []
        outputs = plan_outputs(paths, manifests, None)
    if os.environ.get("GITHUB_EVENT_NAME") in (None, "pull_request"):
        try:
            tiers = runtime_tiers(paths, outputs)
        except (OSError, UnicodeError):
            tiers = runtime_tiers([], outputs)
        outputs["runtime_core_groups"] = [
            group for group, (tier, _) in tiers.items() if tier == "core"
        ]
        if outputs["runtime_core_groups"]:
            outputs["runtime_changed_modules"] = runtime_changed_modules(paths)
        summary = tier_summary(tiers)
        print(summary, file=sys.stderr)
        if dest := os.environ.get("GITHUB_STEP_SUMMARY"):
            try:
                with open(dest, "a", encoding="utf-8") as file:
                    file.write(summary)
            except OSError:
                print("::warning::Could not append runtime test tiers")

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
    plan_parser = subcommands.add_parser("plan")
    plan_parser.add_argument("base")
    run_parser = subcommands.add_parser("run")
    run_parser.add_argument("mode", choices=["check", "test"])
    subcommands.add_parser("run-local", help="test all independent crates or filter with CRATES")
    args = parser.parse_args()
    if args.action == "plan":
        plan(args.base)
    elif args.action == "run":
        run_crates(args.mode)
    else:
        run_local_crates(os.environ.get("CRATES"))


if __name__ == "__main__":
    main()
