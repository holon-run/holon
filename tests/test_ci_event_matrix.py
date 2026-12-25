"""Static event selection and stubbed command contracts, not real CI runs."""

import json
import os
import re
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

from scripts.ci_rust_selection import SKIP_STANDALONE, crate_manifests, plan_outputs
from scripts.ci_test_shards import CLI_SHARD, LIB_COMPILE_GROUPS, RUNTIME_MANIFEST


ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = (ROOT / ".github/workflows/ci.yml").read_text()
parts = re.split(r"(?m)^  ([\w-]+):\n", WORKFLOW.split("jobs:\n", 1)[1])
JOBS = dict(zip(parts[1::2], parts[2::2]))
EVENTS = ("push", "pull_request", "schedule", "workflow_dispatch")
APPLE = {"swift-sdk", "ios-app", "macos-rust-check", "macos-rust-cross-check", "macos-app"}


def field(block, name, indent):
    match = re.search(rf"(?m)^{' ' * indent}{name}: (.+)$", block)
    return match.group(1) if match else None


def steps(job):
    result = {}
    for block in re.split(r"(?m)^      - ", JOBS[job])[1:]:
        if block.startswith("name: "):
            name, _, body = block.partition("\n")
            result[name.removeprefix("name: ")] = body
    return result


def command(step):
    match = re.search(r"(?m)^        run: (.+)$", step)
    if match.group(1) != "|":
        return match.group(1)
    lines = []
    for line in step[match.end() + 1 :].splitlines():
        if line and not line.startswith("          "):
            break
        lines.append(line)
    return textwrap.dedent("\n".join(lines))


def condition(expression, event, changed=(), labels=(), docker="success"):
    """Evaluate only the expressions used by this workflow, with fixed inputs."""
    if expression is None:
        return True
    expression = expression.removeprefix("${{").removesuffix("}}").strip()
    expression = re.sub(
        r"contains\(github.event.pull_request.labels.\*.name, '([^']+)'\)",
        lambda m: repr(m.group(1) in labels),
        expression,
    )
    expression = expression.replace("github.event.action", "'synchronize'").replace("github.event.label.name", "''")
    expression = expression.replace("github.event_name", repr(event))
    expression = expression.replace("github.ref", repr("refs/heads/main"))
    expression = expression.replace("needs.docker.result", repr(docker))
    expression = expression.replace("needs.rust-build.result", repr("success"))
    expression = re.sub(
        r"needs.changes.outputs.(\w+)",
        lambda m: repr(
            "true"
            if (event in EVENTS[2:] and "rust_sweep" not in changed if m.group(1) == "full_sweep" else m.group(1) in changed)
            else "false"
        ),
        expression,
    )
    expression = expression.replace("always()", "True").replace("&&", " and ").replace("||", " or ")
    return eval(expression, {"__builtins__": {}}, {})


def selected(event, changed=(), labels=()):
    return {
        name for name, body in JOBS.items()
        if condition(field(body, "if", 4), event, changed, labels)
    }


class CiEventMatrixTests(unittest.TestCase):
    def test_main_push_component_matrix(self):
        for component, expected in {
            "web": {"web", "docker"},
            "conversation_sdk": {"conversation-sdk"},
            "android": {"android"},
            "docker": {"docker"},
            "template_validation": set(),
        }.items():
            with self.subTest(component=component):
                self.assertEqual(selected("push", {component}), expected | {"changes"})
        self.assertEqual(
            selected("push", {"rust", "root_rust"}),
            {"changes", "rust-build", "conversation-sdk", "docker", "timing"},
        )
        self.assertEqual(selected("push"), {"changes"})

    def test_main_image_skip_preserves_other_checks(self):
        self.assertIn("skip_main_image: ${{ steps.image.outputs.skip }}", JOBS["changes"])
        step = steps("changes")["Check main image inputs"]
        self.assertEqual(field(step, "if", 8), "github.event_name == 'push'")
        self.assertIn('main-image "$PUSH_BASE"', step)
        for scope in ({"web"}, {"rust", "root_rust"}, {"docker", "rust", "root_rust"}):
            self.assertEqual(selected("push", scope | {"skip_main_image"}),
                             selected("push", scope) - {"docker"})

    def test_pr_and_full_sweep_coverage(self):
        rust = {
            "changes", "conversation-sdk", "rust-lint", "rust-build",
            "rust-test", "rust-concurrent", "scheduler-e2e-required", "timing",
        }
        self.assertEqual(selected("pull_request", {"rust", "root_rust"}), rust)
        self.assertEqual(selected("pull_request", {"web"}), {"changes", "web"})
        self.assertEqual(
            selected("pull_request", {"rust", "web", "crate_tests_only"}),
            {"changes", "rust-lint", "rust-test", "timing"},
        )
        self.assertEqual(
            selected("push", {"rust", "web", "crate_tests_only"}),
            {"changes", "rust-build", "timing"},
        )
        opt_in = selected(
            "pull_request",
            {"rust", "web", "crate_tests_only"},
            {"e2e-scheduler", "recovery-acceptance"},
        )
        self.assertTrue({"e2e-scheduler", "task-result-controlled-required"} <= opt_in)
        for job, step_name in (
            ("rust-build", "Build application binaries"),
            ("rust-lint", "Clippy"),
        ):
            expression = field(steps(job)[step_name], "if", 8)
            self.assertFalse(condition(expression, "pull_request", {"rust", "crate_tests_only"}))
            self.assertTrue(condition(expression, "pull_request", {"rust", "root_rust"}))
        self.assertEqual(selected("pull_request", {"android"}), {"changes", "android"})
        for event in EVENTS[2:]:
            self.assertEqual(selected(event), set(JOBS) - {"e2e-scheduler"})
        for event in EVENTS[:2]:
            self.assertFalse(selected(event, {"rust", "web", "android"}) & APPLE)
        self.assertIn(
            "task-result-controlled-required",
            selected("pull_request", {"rust", "root_rust"}, {"recovery-acceptance"}),
        )
        self.assertIn("e2e-scheduler", selected("pull_request", {"rust", "root_rust"}, {"e2e-scheduler"}))
        self.assertIn('cron: "40 2 * * *"', WORKFLOW)

    def test_mixed_steps_only_test_outside_push(self):
        for job, names in {
            "web": ["Test and build web GUI", "Set up Rust", "Set up Java", "Set up Gradle"],
            "conversation-sdk": ["Test conversation SDK protocol"],
            "docker": [
                "Smoke test image", "Validate Docker E2E runner",
                "Export image for downstream E2E jobs", "Upload image for downstream E2E jobs",
            ],
            "android": ["Verify Android screenshots and lint"],
        }.items():
            for name in names:
                expression = field(steps(job)[name], "if", 8)
                for event in EVENTS:
                    with self.subTest(job=job, step=name, event=event):
                        self.assertEqual(
                            bool(condition(expression, event, {"rust", "root_rust", "docker"})),
                            event != "push",
                        )
        for job, name in [("web", "Build web GUI"), ("conversation-sdk", "Build conversation SDK")]:
            step = steps(job)[name]
            self.assertEqual(field(step, "if", 8), "github.event_name == 'push'")
        self.assertEqual(command(steps("conversation-sdk")["Build conversation SDK"]),
                         "npm ci && npm run build")
        self.assertEqual(command(steps("web")["Build web GUI"]), "make web")
        self.assertEqual(command(steps("web")["Test and build web GUI"]), "make web-ci")
        self.assertEqual(command(steps("conversation-sdk")["Test conversation SDK protocol"]),
                         "make conversation-sdk-ci")
        self.assertIn("holon-web-retrieval/Cargo.toml -- --check",
                      command(steps("rust-lint")["Check independent crate formatting"]))

    def test_shared_and_feature_checks_have_independent_pr_gates(self):
        for name, flag in (
            ("Check complete test crate with warnings denied", "strict_targets"),
            ("Check with local-onnx feature", "check_onnx"),
            ("Check controlled recovery acceptance feature", "check_recovery"),
        ):
            self.assertNotIn(name, steps("rust-build"))
            expression = field(steps("rust-lint")[name], "if", 8)
            root = {"rust", "root_rust"}
            with self.subTest(name=name):
                self.assertFalse(condition(expression, "pull_request", root))
                self.assertTrue(condition(expression, "pull_request", root | {flag}))
                self.assertFalse(condition(expression, "push", root | {flag}))
                self.assertTrue(condition(expression, "schedule"))
                self.assertTrue(condition(expression, "workflow_dispatch"))
                self.assertEqual(condition(expression, "pull_request", root, {"recovery-acceptance"}),
                                 flag == "check_recovery")

    def test_strict_checks_can_run_in_parallel_with_scheduler_acceptance(self):
        # ci:full can force root scope even when the path filter did not match Rust.
        forced = {"root_rust", "strict_targets", "check_onnx", "check_recovery"}
        self.assertIn("rust-lint", selected("pull_request", forced))
        self.assertEqual(field(JOBS["rust-lint"], "needs", 4), "changes")
        self.assertNotIn("rust-lint", JOBS["scheduler-e2e-required"])
        self.assertEqual(field(JOBS["rust-lint"], "RUSTFLAGS", 6), "-D warnings")
        lint = steps("rust-lint")
        strict = lint["Check complete test crate with warnings denied"]
        self.assertEqual(field(strict, "HOLON_LIB_TEST_SHARD", 10), "all")
        self.assertIn("cargo check --locked --all-targets", command(strict))
        self.assertIn(f"--manifest-path {RUNTIME_MANIFEST} --target-dir target --all-targets",
                      command(strict))
        for step in (strict, lint["Check with local-onnx feature"],
                     lint["Check controlled recovery acceptance feature"]):
            self.assertTrue(condition(field(step, "if", 8), "pull_request", forced))
            self.assertIsNone(field(step, "RUSTFLAGS", 10))
            self.assertIsNone(field(step, "continue-on-error", 8))

    def test_all_target_lint_propagates_cargo_and_compiler_failures(self):
        script = command(steps("rust-lint")["Clippy"])
        with tempfile.TemporaryDirectory() as directory:
            cargo = Path(directory, "cargo")
            cargo.write_text("""#!/bin/bash
echo "$@" >> "$LOG"
echo "$DIAGNOSTIC"
exit "$STATUS"
""")
            cargo.chmod(0o755)
            for status, code, success in ((0, "clippy::too_many_arguments", True),
                                          (0, "unused_imports", False), (1, "clippy::style", False)):
                log = Path(directory, "log")
                log.write_text("")
                diagnostic = {"reason": "compiler-message", "message": {
                    "level": "warning", "code": {"code": code}, "rendered": "example lint"}}
                result = self.run_shell(script, ROOT, {
                    "PATH": f"{directory}:{os.environ['PATH']}", "LOG": str(log),
                    "STATUS": str(status), "DIAGNOSTIC": json.dumps(diagnostic),
                    "CI_CLI_ONLY": "false",
                })
                self.assertIn("example lint", result.stderr)
                self.assertEqual(result.returncode == 0, success)
                if success:
                    commands = log.read_text().splitlines()
                    self.assertEqual(len(commands), 2)
                    self.assertTrue(all("--all-targets" in call for call in commands))
                    self.assertIn(RUNTIME_MANIFEST, commands[1])

    def test_focused_rust_checks_keep_their_event_gates(self):
        cli = {"rust", "root_rust", "cli_only"}
        jobs = selected("pull_request", cli)
        self.assertIn("rust-test", jobs)
        self.assertNotIn("rust-concurrent", jobs)
        self.assertIn("scheduler-e2e-required", jobs)
        for job, name in (("rust-build", "Build all targets, including benchmarks"),
                          ("rust-lint", "Check complete test crate with warnings denied")):
            self.assertFalse(condition(field(steps(job)[name], "if", 8), "pull_request", cli))
        self.assertTrue(condition(
            field(steps("rust-build")["Check main application"], "if", 8),
            "push", cli,
        ))
        runtime_tests = {"rust", "web", "crate_tests_only", "runtime_tests_only"}
        self.assertEqual(
            selected("pull_request", runtime_tests),
            {"changes", "rust-lint", "rust-test", "timing"},
        )
        self.assertEqual(
            selected("push", runtime_tests),
            {"changes", "timing"},
        )
        self.assertIn(
            'shard: ${{ fromJSON(needs.changes.outputs.rust_test_shards || '
            '\'["lib-a","lib-b","crates","control","cli","misc"]\') }}',
            JOBS["rust-test"],
        )

    def test_runtime_tier_reductions_only_reach_pull_requests(self):
        self.assertIn("runtime_core_groups: ${{ steps.rust-selection.outputs.runtime_core_groups }}",
                      JOBS["changes"])
        self.assertEqual(field(JOBS["rust-test"], "CI_RUNTIME_CORE_GROUPS", 6),
                         "${{ github.event_name == 'pull_request' && "
                         "needs.changes.outputs.runtime_core_groups || '[]' }}")
        self.assertEqual(field(JOBS["rust-test"], "CI_RUNTIME_CHANGED_TESTS", 6),
                         "${{ needs.changes.outputs.runtime_changed_tests }}")
        self.assertNotIn("CI_RUNTIME_CORE_GROUPS", JOBS["rust-build"])
        self.assertIn("lib-test-selected-*.json", JOBS["rust-test"])

    def test_beta_waits_for_both_full_runtime_jobs_on_candidate(self):
        release = (ROOT / ".github/workflows/release-e2e.yml").read_text()
        job = re.split(r"\n  [a-z][a-z0-9-]*:\n",
                       release.split("  beta-runtime-full:\n", 1)[1], 1)[0]
        self.assertIn("if: contains(inputs.release_tag, '-beta.')", job)
        self.assertIn("ref: ${{ needs.candidate.outputs.sha }}", job)
        self.assertIn("shard: [lib-a, lib-b]", job)
        self.assertIn("HOLON_TEST_TIER: full", job)
        self.assertNotIn("CI_RUNTIME_TEST_GROUPS:", job)
        self.assertNotIn("CI_RUNTIME_CORE_GROUPS:", job)
        self.assertNotIn("continue-on-error", job)
        self.assertIn("make test-shard SHARD=${{ matrix.shard }}", job)
        train = (ROOT / ".github/workflows/beta-train.yml").read_text()
        self.assertLess(train.index('gh run watch "$run_id" --repo "$GITHUB_REPOSITORY" --exit-status'),
                        train.index('git tag "$beta_tag" "$GITHUB_SHA"'))

    def test_full_rust_test_matrix_covers_the_shared_checks(self):
        plan = plan_outputs(["Makefile"], {}, None)
        self.assertIn("lib-a", plan["rust_test_shards"])
        self.assertIn("c", plan["runtime_test_groups"])
        self.assertIn("c", LIB_COMPILE_GROUPS["lib-a"])
        self.assertIn("cli", plan["rust_test_shards"])
        self.assertIn("crates", plan["rust_test_shards"])

        makefile = (ROOT / "Makefile").read_text()
        snapshot_recipe = makefile.split("\nsnapshots-check:", 1)[1].split("\n\n", 1)[0]
        snapshots = re.findall(r"(?m)^\tcargo test --test (\w+)$", snapshot_recipe)
        self.assertTrue(snapshots)
        self.assertTrue(set(snapshots) <= set(CLI_SHARD))
        self.assertNotIn("make snapshots-check", JOBS["rust-build"])

    def run_shell(self, script, cwd, env):
        return subprocess.run(
            ["bash", "-e", "-o", "pipefail", "-c", script],
            cwd=cwd, env={**os.environ, **env}, text=True, capture_output=True, timeout=30,
        )

    def stub(self, path, log):
        path.write_text(
            "#!/usr/bin/env python3\nimport json, os, sys\n"
            f"with open({str(log)!r}, 'a') as f:\n"
            "    f.write(json.dumps([os.getcwd(), sys.argv]) + '\\n')\n"
            "code = int(os.environ.get('STUB_EXIT', '0'))\n"
            "if os.environ.get('STUB_FAIL_ARG', sys.argv[1]) not in sys.argv[1:]: code = 0\n"
            "sys.exit(code)\n"
        )
        path.chmod(0o755)

    def test_rust_only_cadence(self):
        self.assertIn('cron: "40 8,14,20 * * *"', WORKFLOW)
        self.assertEqual(selected("schedule", {"rust_sweep"}),
                         {"changes", "rust-test", "rust-concurrent", "timing"})
        self.assertNotIn("  push:", (ROOT / ".github/workflows/web-e2e.yml").read_text())

    def test_main_checks_bins_and_leaves_all_target_build_to_full_sweeps(self):
        step = steps("rust-build")["Build all targets, including benchmarks"]
        changed = {"rust", "root_rust"}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root / "commands.jsonl"
            self.stub(root / "cargo", log)
            for event in EVENTS:
                with self.subTest(event=event):
                    jobs = selected(event, changed)
                    self.assertIn("rust-build", jobs)
                    if event == "push":
                        build = steps("rust-build")
                        self.assertEqual(command(build["Check main application"]), "cargo check --locked --bins")
                        for name in ("Build all targets, including benchmarks", "Build application binaries",
                                     "Check independent Rust crates"):
                            self.assertFalse(condition(field(build[name], "if", 8), event, changed))
                        continue
                    if event == "pull_request":
                        self.assertFalse(condition(field(step, "if", 8), event, changed))
                        bins = steps("rust-build")["Build application binaries"]
                        self.assertTrue(condition(field(bins, "if", 8), event, changed))
                        self.assertIn(
                            "cargo build --locked --profile ci-scheduler --bins --features holon-server/embed-assets",
                            command(bins),
                        )
                        continue
                    self.assertTrue(condition(field(step, "if", 8), event, changed))
                    self.assertFalse(condition(
                        field(steps("rust-build")["Build application binaries"], "if", 8),
                        event, changed,
                    ))
                    skip = condition(field(step, "SKIP_RUNTIME_LIBTEST_BUILD", 10), event)
                    log.unlink(missing_ok=True)
                    result = self.run_shell(command(step), ROOT, {
                        "PATH": f"{root}:{os.environ['PATH']}",
                        "SKIP_RUNTIME_LIBTEST_BUILD": skip,
                    })
                    self.assertEqual(result.returncode, 0, result.stderr)
                    expected = [["build", "--lib"]]
                    if "rust-test" not in jobs:
                        expected.append([
                            "test", "--locked", "--manifest-path", RUNTIME_MANIFEST,
                            "--lib", "--no-run",
                        ])
                    expected.append(["build", "--all-targets"])
                    calls = [json.loads(line)[1][1:] for line in log.read_text().splitlines()]
                    self.assertEqual(calls, expected)

    def test_independent_crate_checks_are_push_only(self):
        step = steps("rust-build")["Check independent Rust crates"]
        for event in EVENTS:
            self.assertEqual(condition(field(step, "if", 8), event), event == "push")
        self.assertIn("RUST_CRATE_SELECTION: ${{ matrix.shard == 'crates' && needs.changes.outputs.rust_crates || '' }}",
                      steps("rust-test")["Run test shard"])
        self.assertNotIn("ci_rust_selection.py run test", JOBS["rust-build"])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root / "commands.jsonl"
            self.stub(root / "cargo", log)
            env = {"PATH": f"{root}:{os.environ['PATH']}", "RUST_CRATE_SELECTION": ""}
            result = self.run_shell(command(step), ROOT, env)
            self.assertEqual(result.returncode, 0, result.stderr)
            calls = [json.loads(line)[1][1:] for line in log.read_text().splitlines()]
            expected = {f"crates/{name}/Cargo.toml" for name in crate_manifests().keys() - SKIP_STANDALONE}
            self.assertEqual({call[2] for call in calls}, expected)
            self.assertEqual(len(calls), len(expected))
            for call in calls:
                flags = ["--locked"]
                if call[2] == "crates/holon-domain/Cargo.toml":
                    flags.extend(["--features", "error-sanitization"])
                self.assertEqual(call, ["check", "--manifest-path", call[2], *flags])
            log.unlink()
            result = self.run_shell(command(step), ROOT, {**env, "STUB_EXIT": "42"})
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(len(log.read_text().splitlines()), 1)
            log.unlink()
            result = self.run_shell(command(step), ROOT, {**env, "RUST_CRATE_SELECTION": "[]"})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(log.exists())

    def test_only_full_main_runs_write_test_caches(self):
        cache = steps("rust-test")["Restore test shard build cache"]
        writers = field(cache, "save-if", 10)
        self.assertIn("github.event_name == 'schedule'", writers)
        self.assertIn("github.event_name == 'workflow_dispatch'", writers)
        self.assertIn("github.ref == 'refs/heads/main'", writers)
        self.assertIn('["lib-b","misc","crates"]', writers)
        self.assertNotIn("pull_request", writers)
        self.assertIn("ci-independent", field(cache, "shared-key", 10))
        concurrent = steps("rust-concurrent")["Restore concurrent test build cache"]
        self.assertIn(field(concurrent, "shared-key", 10), field(cache, "shared-key", 10))
        self.assertEqual(field(concurrent, "save-if", 10), "false")

    def test_cold_standalone_restore_uses_the_root_test_cache_read_only(self):
        shard = steps("rust-test")
        check = shard["Check standalone dependency cache"]
        self.assertEqual(field(check, "if", 8),
                         "matrix.shard == 'crates' && steps.rust-cache.outputs.cache-hit != 'true'")
        fallback = shard["Restore root test dependencies on a cold standalone build"]
        self.assertEqual(field(fallback, "if", 8), "steps.standalone-cache.outputs.cold == 'true'")
        self.assertEqual(field(fallback, "save-if", 10), "false")
        root = steps("rust-concurrent")["Restore concurrent test build cache"]
        for key in ("prefix-key", "shared-key", "env-vars", "cache-bin"):
            self.assertEqual(field(fallback, key, 10), field(root, key, 10))
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory, "outputs")
            for restored in (False, True):
                if restored:
                    Path(directory, "target/debug/deps").mkdir(parents=True)
                output.write_text("")
                result = self.run_shell(command(check), directory, {"GITHUB_OUTPUT": str(output)})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(output.read_text(), "" if restored else "cold=true\n")

    def test_pr_builds_only_read_shared_docker_cache(self):
        for job in ("docker", "e2e-scheduler"):
            self.assertIn("cache-from: type=gha,scope=holon-docker", JOBS[job])
            self.assertIn("cache-to: ${{ github.event_name != 'pull_request' && "
                          "'type=gha,mode=max,scope=holon-docker' || '' }}", JOBS[job])

    def test_scheduler_cache_is_warmed_separately_from_push_checks(self):
        cache = "Restore Rust build cache"
        build = steps("rust-build")[cache]
        lint = steps("rust-lint")[cache]
        key = field(build, "shared-key", 10)
        push = condition(key, "push")
        pr = condition(key, "pull_request")
        self.assertNotEqual(push, pr)
        self.assertEqual(pr, condition(key, "schedule"))
        self.assertEqual(push, field(lint, "shared-key", 10))
        self.assertEqual(field(lint, "save-if", 10), "false")
        self.assertFalse(condition(field(lint, "if", 8), "pull_request", {"rust", "crate_tests_only"}))
        self.assertTrue(condition(field(lint, "if", 8), "pull_request", {"rust", "root_rust"}))
        warm = steps("rust-build")["Warm PR scheduler dependency cache"]
        self.assertIn("--profile ci-scheduler", command(warm))
        for event in EVENTS:
            self.assertEqual(condition(field(build, "save-if", 10), event), event in ("push", "schedule"))
            self.assertEqual(condition(field(warm, "if", 8), event), event == "schedule")
        for job in ("rust-build", "rust-lint"):
            self.assertEqual(field(JOBS[job], "runs-on", 4), "ubuntu-22.04")
        for value in (push, pr):
            self.assertIn("ubuntu-22.04", value)

    def test_dev_supervision_probe_does_not_request_full_matrix_reports(self):
        probe = command(steps("rust-build")["Verify PR image child supervision"])
        self.assertIn("--image holon:ci-pr-scheduler", probe)
        self.assertIn("--case scheduler-spawn-agent-supervision", probe)
        self.assertNotIn("--scheduler-matrix", probe)
        full = command(steps("scheduler-e2e-required")["Run deterministic scheduler E2E"])
        self.assertIn("--scheduler-matrix", full)
        self.assertNotIn("--case ", full)

    def test_scheduler_uses_one_same_run_image(self):
        build = steps("rust-build")
        scheduler = steps("scheduler-e2e-required")
        self.assertIn("--profile ci-scheduler", command(build["Build application binaries"]))
        self.assertIn("holon:ci-pr-scheduler", command(build["Export PR scheduler image"]))
        self.assertIn("holon:ci-pr-scheduler", command(scheduler["Load PR scheduler image"]))
        self.assertNotIn("holon:ci-pr-scheduler", JOBS["e2e-scheduler"])
        self.assertIn("      - rust-build", JOBS["scheduler-e2e-required"])
        self.assertNotIn("docker/build-push-action", JOBS["scheduler-e2e-required"])
        for event, changed, docker, prebuilt in (
            ("pull_request", {"root_rust"}, "skipped", True),
            ("pull_request", {"root_rust", "docker"}, "success", False),
            ("pull_request", {"docker"}, "success", False),
            ("schedule", set(), "success", False),
            ("workflow_dispatch", set(), "success", False),
        ):
            with self.subTest(event=event, changed=changed):
                for name in ("Export PR scheduler image", "Upload PR scheduler image"):
                    self.assertEqual(condition(field(build[name], "if", 8), event, changed), prebuilt)
                for name in ("Download PR scheduler image", "Load PR scheduler image"):
                    self.assertEqual(condition(field(scheduler[name], "if", 8), event, changed,
                                               docker=docker), prebuilt)
                self.assertEqual(condition(field(scheduler["Load shared image"], "if", 8),
                                           event, changed, docker=docker), not prebuilt)
        self.assertEqual(field(build["Upload PR scheduler image"], "name", 10),
                         "ci-holon-pr-scheduler-image")
        self.assertEqual(field(build["Upload PR scheduler image"], "name", 10),
                         field(scheduler["Download PR scheduler image"], "name", 10))

    def test_beta_reads_the_library_shard_cache_with_the_same_profile(self):
        release = (ROOT / ".github/workflows/release-e2e.yml").read_text()
        job = release.split("  beta-runtime-full:\n", 1)[1].split("  task-result-recovery-required:", 1)[0]
        self.assertIn("shared-key: ci-rust-rust-test", job)
        self.assertIn("save-if: false", job)
        for setting in ("RUSTFLAGS", "CARGO_BUILD_JOBS", "CARGO_INCREMENTAL",
                        "CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG",
                        "CARGO_PROFILE_DEV_DEBUG_ASSERTIONS", "CARGO_PROFILE_TEST_DEBUG_ASSERTIONS",
                        "CARGO_PROFILE_RELEASE_CODEGEN_UNITS"):
            self.assertEqual(field(job, setting, 6), field(JOBS["rust-test"], setting, 6))
        self.assertEqual(field(job, "CARGO_PROFILE_TEST_CODEGEN_UNITS", 6), '"16"')

    def test_android_build_tasks_and_failure_propagation(self):
        step = steps("android")["Test SDK and build APKs"]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cwd = root / "apps/android"
            cwd.mkdir(parents=True)
            (root / "scripts").mkdir()
            log = root / "commands.jsonl"
            self.stub(cwd / "gradlew", log)
            for name in ["test-android-release-version.sh", "test-android-release-packaging.sh"]:
                (root / "scripts" / name).write_text(f"echo '[\"tooling\", []]' >> '{log}'\n")
            for name in ["test-android-release-channels.py", "verify-android-release-channels.py"]:
                (root / "scripts" / name).write_text(
                    f"with open({str(log)!r}, 'a') as f: f.write('[\"tooling\", []]\\n')\n"
                )
            # Stub wrapper for scripts/gradle_flake_retry.sh: forwards the
            # gradlew invocation so the stub records it, and mirrors the real
            # wrapper's unknown-failure contract (no retry, propagated exit
            # code) that the assertions below depend on.
            (root / "scripts" / "gradle_flake_retry.sh").write_text(
                "#!/usr/bin/env bash\n"
                '"$@"\n'
                "status=$?\n"
                "if [[ $status -ne 0 ]]; then\n"
                '  echo "::error::Gradle build failed without a known flake signature; not retrying"\n'
                "fi\n"
                "exit $status\n"
            )
            for event in EVENTS:
                log.unlink(missing_ok=True)
                run_tests = condition(field(step, "RUN_TESTS", 10), event)
                env = {"RUN_TESTS": str(run_tests).lower(), "RUNNER_TEMP": directory}
                result = self.run_shell(command(step), cwd, env)
                self.assertEqual(result.returncode, 0, result.stderr)
                calls = [json.loads(line) for line in log.read_text().splitlines()]
                gradle = next(args for location, args in calls if location != "tooling")
                self.assertEqual(":sdk:test" in gradle, event != "push")
                self.assertEqual(":app:testDirectDebugUnitTest" in gradle, event != "push")
                self.assertEqual(":app:testPlayDebugUnitTest" in gradle, event != "push")
                self.assertEqual(len(calls), 1 if event == "push" else 5)
                for task in [":app:assembleDirectDebug", ":app:assemblePlayDebug",
                             ":app:assembleDirectRelease", ":app:assemblePlayRelease",
                             ":app:bundlePlayRelease"]:
                    self.assertIn(task, gradle)
                result = self.run_shell(command(step), cwd, {**env, "STUB_EXIT": "42"})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("not retrying", result.stdout)

    def test_web_and_rust_build_call_chains(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root / "commands.jsonl"
            for tool in ["npm", "cargo"]:
                self.stub(root / tool, log)
            env = {"PATH": f"{root}:{os.environ['PATH']}", "HOME": directory}
            for target in ["web", "build"]:
                log.unlink(missing_ok=True)
                result = self.run_shell(f"make {target}", ROOT, env)
                self.assertEqual(result.returncode, 0, result.stderr)
                calls = [json.loads(line)[1][1:] for line in log.read_text().splitlines()]
                self.assertTrue(calls)
                for args in calls:
                    if "test" in args:
                        self.assertEqual(target, "build")
                        self.assertIn("--no-run", args)
                if target == "build":
                    self.assertIn(["build", "--all-targets"], calls)
                result = self.run_shell(
                    f"make {target}", ROOT,
                    {**env, "STUB_EXIT": "42", "STUB_FAIL_ARG": "build"},
                )
                self.assertNotEqual(result.returncode, 0)

    def test_npm_build_and_lifecycle_scripts_do_not_run_tests(self):
        for package in ["api-sdk", "app-sdk", "conversation-sdk", "../web-gui/app"]:
            path = ROOT / "packages" / package / "package.json"
            scripts = json.loads(path.read_text())["scripts"]
            for name in ["build", "build:sdk", "typecheck", "prebuild", "postbuild",
                         "preinstall", "install", "postinstall", "prepare"]:
                with self.subTest(package=package, script=name):
                    self.assertNotRegex(
                        scripts.get(name, ""),
                        r"\b(test|vitest|playwright|pytest|unittest)\b",
                    )

    def test_build_jobs_do_not_suppress_failures(self):
        for name in ["web", "conversation-sdk", "android", "rust-build", "docker"]:
            self.assertNotIn("continue-on-error:", JOBS[name])
        self.assertIn("always()", field(JOBS["timing"], "if", 4))
        self.assertIn("rust-build", JOBS["timing"])


if __name__ == "__main__":
    unittest.main()
