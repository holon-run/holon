import io
import json
import re
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from unittest import mock

from scripts import ci_test_shards


MAKEFILE = Path(__file__).resolve().parent.parent / "Makefile"

FAKE_TARGETS = [
    "cli_exit_codes",
    "cli_json_contract",
    "daemon_serve_profile",
    "http_callback",
    "http_control",
    "http_operator_transport",
    "http_workspace",
    "live_openai",
    "misc_new_binary",
    "run_once",
    "runtime_tasks",
    "wt204_parallel_worktree_workflow",
]


def makefile_variable(text: str, name: str) -> list[str]:
    """Return the tokens of a Makefile := definition, joining continuations."""
    tokens: list[str] = []
    collecting = False
    for line in text.splitlines():
        if collecting:
            stripped = line.rstrip()
            if stripped.endswith("\\"):
                tokens.extend(stripped[:-1].split())
                continue
            tokens.extend(stripped.split())
            return tokens
        match = re.match(rf"^{name} := (.*)$", line)
        if not match:
            continue
        rest = match.group(1).rstrip()
        if rest.endswith("\\"):
            tokens.extend(rest[:-1].split())
            collecting = True
        else:
            tokens.extend(rest.split())
            return tokens
    return tokens


class CiTestShardsTests(unittest.TestCase):
    def test_makefile_concurrent_tests_match_script(self):
        text = MAKEFILE.read_text()
        concurrent = makefile_variable(text, "CONCURRENT_TESTS")
        lifecycle = makefile_variable(text, "CONCURRENT_LIFECYCLE_TESTS")
        self.assertTrue(concurrent, "CONCURRENT_TESTS missing from Makefile")
        self.assertTrue(
            lifecycle, "CONCURRENT_LIFECYCLE_TESTS missing from Makefile"
        )
        makefile_names = [
            name
            for name in concurrent
            if name != "$(CONCURRENT_LIFECYCLE_TESTS)"
        ] + lifecycle
        self.assertEqual(
            set(makefile_names), set(ci_test_shards.CONCURRENT_TEST_TARGETS),
            "Makefile CONCURRENT_TESTS and scripts/ci_test_shards.py "
            "CONCURRENT_TEST_TARGETS must stay in sync",
        )

    def test_unassigned_targets_fall_through_to_misc(self):
        misc = ci_test_shards.suite_members("misc", FAKE_TARGETS)
        self.assertIn("live_openai", misc)
        self.assertIn("misc_new_binary", misc)
        for name in ci_test_shards.EXPLICIT_TARGETS:
            self.assertNotIn(name, misc)

    def test_serial_suite_excludes_only_concurrent_binaries(self):
        serial = ci_test_shards.suite_members("serial", FAKE_TARGETS)
        self.assertEqual(
            set(serial),
            set(FAKE_TARGETS) - ci_test_shards.CONCURRENT_TEST_TARGETS,
        )

    def test_validation_rejects_unknown_explicit_members(self):
        problems = ci_test_shards.validation_problems(["http_control"])
        self.assertTrue(problems)
        self.assertIn(
            "non-existent test targets", " ".join(problems)
        )

    def test_validation_accepts_disjoint_real_shards(self):
        targets = sorted(
            ci_test_shards.EXPLICIT_TARGETS
            | {"live_openai", "misc_new_binary"}
        )
        self.assertEqual(ci_test_shards.validation_problems(targets), [])

    def test_lib_suite_uses_two_threads_and_integration_shards_stay_serial(self):
        with mock.patch.object(
            ci_test_shards, "cargo_test_targets", return_value=FAKE_TARGETS
        ):
            lib = ci_test_shards.suite_command("lib", FAKE_TARGETS, None)
            control = ci_test_shards.suite_command("control", FAKE_TARGETS, None)
            serial = ci_test_shards.suite_command("serial", FAKE_TARGETS, None)
        self.assertEqual(
            lib, ["cargo", "test", "--lib", "--bins", "--", "--test-threads=2"]
        )
        self.assertIn("--test", control)
        self.assertIn("http_control", control)
        self.assertTrue(
            control[-2:] == ["--", "--test-threads=1"],
            "integration shards stay serial inside each binary",
        )
        self.assertTrue(serial[-2:] == ["--", "--test-threads=1"])
        self.assertNotIn("--test", lib)


    def test_lib_test_names_are_read_from_the_libtest_list(self):
        completed = mock.Mock()
        completed.stdout = (
            "running 0 tests\n"
            "alpha::tests::one: test\n"
            "alpha::tests::two: test\n"
            "beta::solo: test\n"
            "gamma::bench: benchmark\n"
            "4 tests, 1 benchmark\n"
        )
        with mock.patch.object(
            ci_test_shards.subprocess, "run", return_value=completed
        ) as run:
            names = ci_test_shards.lib_test_names("a")
        self.assertEqual(
            names,
            ["alpha::tests::one", "alpha::tests::two", "beta::solo"],
        )
        self.assertEqual(
            run.call_args.args[0],
            [*ci_test_shards.RUNTIME_LIB, "--", "--list"],
        )

    def test_core_contracts_match_module_boundaries_and_exact_tests(self):
        names = ["runtime::queue::one", "runtime::queue::inner::two", "runtime::single",
                 "runtime::queue::extended_tests::scale", "runtime::queue_other::three",
                 "runtime::single_extra", "runtime::other::queue::four"]
        contracts = {"a": ("runtime::queue", "runtime::queue::one", "runtime::single")}
        with mock.patch.object(ci_test_shards, "CORE_CONTRACTS", contracts):
            self.assertEqual(ci_test_shards.core_test_names("a", names), sorted(names[:3]))
            with mock.patch.dict(ci_test_shards.os.environ, CI_RUNTIME_CHANGED_TESTS='{"a":["scale"]}'):
                self.assertEqual(ci_test_shards.pr_selection("a", names), sorted(names[:4]))
                with mock.patch.dict(ci_test_shards.os.environ, CI_RUNTIME_TESTS_ONLY="true"):
                    self.assertEqual(ci_test_shards.pr_selection("a", names), [names[3]])
            for actual in ([], names[1:], names * 2, names + ["host::wrong"]):
                with self.subTest(actual=actual), self.assertRaises(ValueError):
                    ci_test_shards.core_test_names("a", actual)

    def test_each_group_has_owned_core_contracts(self):
        self.assertEqual(set(ci_test_shards.CORE_CONTRACTS), set(ci_test_shards.LIB_GROUPS))
        for group, paths in ci_test_shards.CORE_CONTRACTS.items():
            self.assertTrue(paths)
            for path in paths:
                self.assertEqual(ci_test_shards.lib_compile_group(path), group)

    def test_tier_audit_uses_one_inventory_and_rejects_missing_contracts(self):
        args = ci_test_shards.build_parser().parse_args(["verify-tiers", "a"])
        with mock.patch.object(ci_test_shards, "lib_test_names", return_value=["runtime::one"]) as listing:
            with self.assertRaisesRegex(ValueError, "missing core contract"):
                args.func(args)
            listing.assert_called_once_with("a")

    def test_compile_groups_cover_each_group_once(self):
        groups = [g for job in ci_test_shards.LIB_SHARDS
                  for g in ci_test_shards.LIB_COMPILE_GROUPS[job]]
        self.assertEqual(sorted(groups), list("abcde"))

    def test_ownership_keeps_subsystems_and_new_tests_together(self):
        for owner, expected in (("runtime", "a"), ("runtime_db", "b"),
                                ("model_catalog", "c"), ("host", "d"),
                                ("new_subsystem", "d")):
            for name in (f"{owner}::tests::one", f"{owner}::nested::new_test"):
                self.assertEqual(ci_test_shards.lib_compile_group(name), expected)

    def test_transaction_and_fixture_tests_belong_to_group_e(self):
        for module in ("transitions", "control_transition", "task_result_settlement", "test_support"):
            name = f"runtime_db::{module}::tests::one"
            ci_test_shards.validate_lib_group([name], "e")
            with self.assertRaisesRegex(ValueError, "another group"):
                ci_test_shards.validate_lib_group([name], "b")

    def test_missing_cfg_duplicate_and_empty_groups_are_rejected(self):
        for names, group in (([], "a"), (["runtime::test"] * 2, "a"),
                             (["host::ungated_test"], "a")):
            with self.subTest(names=names), self.assertRaises(ValueError):
                ci_test_shards.validate_lib_group(names, group)
        ci_test_shards.validate_lib_group(["runtime::tests::new_test"], "a")

    def test_group_env_overrides_stale_selector_without_changing_rustflags(self):
        with mock.patch.dict(ci_test_shards.os.environ,
                             {"HOLON_LIB_TEST_SHARD": "b", "RUSTFLAGS": "-D warnings"}):
            env = ci_test_shards.lib_group_environment("a")
            self.assertEqual(env["HOLON_LIB_TEST_SHARD"], "a")
            self.assertEqual(env["RUSTFLAGS"], "-D warnings")
            self.assertEqual(ci_test_shards.os.environ["HOLON_LIB_TEST_SHARD"], "b")
        with self.assertRaises(ValueError):
            ci_test_shards.lib_group_environment("typo")

    def test_core_execution_uses_exact_names_and_keeps_complete_inventory(self):
        for selected, expected in (("", "full"), ('["b"]', "full"), ('["a"]', "core")):
            with self.subTest(selected=selected), tempfile.TemporaryDirectory() as target:
                env = {"CARGO_TARGET_DIR": target, "CI_RUNTIME_TEST_GROUPS": '["a"]',
                       "CI_RUNTIME_CORE_GROUPS": selected, "HOLON_TEST_TIER": "core"}
                with mock.patch.dict(ci_test_shards.os.environ, env), \
                     mock.patch.object(ci_test_shards, "CORE_CONTRACTS", {"a": ("runtime::one",)}), \
                     mock.patch.object(ci_test_shards.subprocess, "run") as run:
                    run.return_value.stdout = "runtime::one: test\nruntime::one_extra: test\n"
                    run.return_value.returncode = 0
                    ci_test_shards.run_lib_shard("lib-a")
                    self.assertEqual(run.call_count, 2)
                    filters = ["--exact", "runtime::one"] if expected == "core" else []
                    self.assertEqual(run.call_args.args[0], [
                        *ci_test_shards.RUNTIME_LIB, "--", "--test-threads=2", *filters])
                    output = Path(target) / "ci-timing"
                    full = ["runtime::one", "runtime::one_extra"]
                    self.assertEqual(json.loads((output / "lib-test-names-a.json").read_text()), full)
                    self.assertEqual(json.loads((output / "lib-test-selected-a.json").read_text()),
                                     full[:1] if expected == "core" else full)

    def test_compact_plan_keeps_expanded_and_full_groups_on_original_binaries(self):
        env = {"CI_RUNTIME_CORE_GROUPS": '["a","b","c","d","e"]'}
        cases = [
            ("lib-a", {}, {"core-a": ["a", "c", "e"]}),
            ("lib-b", {}, {"core-b": ["b", "d"]}),
            ("lib-a", {"a": ["queue"]}, {"core-a": ["c", "e"], "a": ["a"]}),
            ("lib-a", {"e": ["transition"]}, {"core-a": ["a", "c"], "e": ["e"]}),
            ("lib-a", {"b": ["db"], "e": ["transaction"]}, {"core-a": ["a", "c"], "e": ["e"]}),
            ("lib-b", {"b": ["db"], "e": ["transaction"]}, {"core-b": ["d"], "b": ["b"]}),
            ("lib-b", {"d": ["host"]}, {"core-b": ["b"], "d": ["d"]}),
        ]
        for job, changed, expected in cases:
            env["CI_RUNTIME_CHANGED_TESTS"] = json.dumps(changed)
            with self.subTest(job=job, changed=changed), mock.patch.dict(ci_test_shards.os.environ, env):
                groups = list(ci_test_shards.LIB_COMPILE_GROUPS[job])
                self.assertEqual(ci_test_shards.lib_build_plan(job, groups), expected)
        with mock.patch.dict(ci_test_shards.os.environ, CI_RUNTIME_CORE_GROUPS='["a","e"]'):
            self.assertEqual(ci_test_shards.lib_build_plan("lib-a", ["a", "c", "e"]),
                             {"core-a": ["a", "e"], "c": ["c"]})

    def test_compact_build_runs_exact_contracts_once_and_preserves_application(self):
        names = ["host::boot", "runtime_db::open", "host::extra"]
        contracts = {"b": ("runtime_db::open",), "d": ("host::boot",)}
        with tempfile.TemporaryDirectory() as target, \
             mock.patch.dict(ci_test_shards.os.environ, CARGO_TARGET_DIR=target,
                             CI_RUNTIME_CORE_GROUPS='["b","d"]'), \
             mock.patch.object(ci_test_shards, "CORE_CONTRACTS", contracts), \
             mock.patch.object(ci_test_shards, "lib_test_names", return_value=names) as listing, \
             mock.patch.object(ci_test_shards.subprocess, "run") as run:
            run.return_value.returncode = 0
            ci_test_shards.run_lib_shard("lib-b")
            listing.assert_called_once_with("core-b")
            runtime, app = run.call_args_list
            self.assertEqual(runtime.kwargs["env"]["HOLON_LIB_TEST_SHARD"], "core-b")
            self.assertEqual(runtime.args[0][-3:], ["--exact", *names[:2]])
            self.assertNotIn("HOLON_LIB_TEST_SHARD", app.kwargs["env"])

    def test_full_ci_detects_partial_core_module_loss(self):
        contracts = {"b": ("runtime_db::open",), "d": ("host::boot",)}
        db = ["runtime_db::open::first", "runtime_db::open::second"]
        host = ["host::boot"]
        with tempfile.TemporaryDirectory() as target, \
             mock.patch.dict(ci_test_shards.os.environ, CARGO_TARGET_DIR=target,
                             CI_RUNTIME_CORE_GROUPS="[]"), \
             mock.patch.object(ci_test_shards, "CORE_CONTRACTS", contracts), \
             mock.patch.object(ci_test_shards, "lib_test_names",
                               side_effect=[db, host, db[:1] + host]), \
             mock.patch.object(ci_test_shards.subprocess, "run") as run:
            run.return_value.returncode = 0
            with self.assertRaisesRegex(ValueError, "missing=.*open::second"):
                ci_test_shards.run_lib_shard("lib-b")

    def test_changed_function_runs_extended_case_and_propagates_failures(self):
        names = ["runtime::one", "runtime::queue::extended_tests::case", "runtime::queues::other"]
        with tempfile.TemporaryDirectory() as target:
            env = {"CARGO_TARGET_DIR": target, "CI_RUNTIME_TEST_GROUPS": '["a"]',
                   "CI_RUNTIME_CORE_GROUPS": '["a"]', "CI_RUNTIME_CHANGED_TESTS": '{"a":["case"]}'}
            with mock.patch.dict(ci_test_shards.os.environ, env), \
                 mock.patch.object(ci_test_shards, "CORE_CONTRACTS", {"a": ("runtime::one",)}), \
                 mock.patch.object(ci_test_shards, "lib_test_names", return_value=names), \
                 mock.patch.object(ci_test_shards.subprocess, "run") as run:
                run.return_value.returncode = 101
                with self.assertRaises(ci_test_shards.subprocess.CalledProcessError):
                    ci_test_shards.run_lib_shard("lib-a")
                self.assertEqual(run.call_args.args[0][-3:], ["--exact", *names[:2]])

    def test_edited_tests_resolve_collisions_and_never_execute_an_empty_filter(self):
        names = ["host::boot", "host::a::retry", "host::b::retry", "host::retry_other"]
        with mock.patch.object(ci_test_shards, "CORE_CONTRACTS", {"d": ("host::boot",)}), \
             mock.patch.dict(ci_test_shards.os.environ, CI_RUNTIME_TESTS_ONLY="true",
                             CI_RUNTIME_CHANGED_TESTS='{"d":["retry"]}'):
            self.assertEqual(ci_test_shards.pr_selection("d", names), names[1:3])
            with mock.patch.dict(ci_test_shards.os.environ, CI_RUNTIME_CHANGED_TESTS='{"d":["absent"]}'):
                with self.assertRaisesRegex(ValueError, "group d: .*absent"):
                    ci_test_shards.pr_selection("d", names)
            with mock.patch.dict(ci_test_shards.os.environ, CI_RUNTIME_CHANGED_TESTS='{"d":["--ignored"]}'):
                with self.assertRaises(ValueError):
                    ci_test_shards.pr_selection("d", names)

    def test_full_ci_detects_removed_core_contracts(self):
        with mock.patch.dict(ci_test_shards.os.environ, CI_RUNTIME_CORE_GROUPS="[]"), \
             mock.patch.object(ci_test_shards, "lib_test_names", return_value=["runtime::other"]), \
             self.assertRaisesRegex(ValueError, "missing core contract"):
            ci_test_shards.run_lib_shard("lib-a")

    def test_invalid_core_plan_does_not_silently_reduce_coverage(self):
        for selected in ('"a"', '["x"]', 'not-json'):
            with mock.patch.dict(ci_test_shards.os.environ, CI_RUNTIME_CORE_GROUPS=selected), \
                 self.assertRaises(ValueError):
                ci_test_shards.lib_group_environment("a")

    def test_group_enumeration_selects_cfg_before_compilation(self):
        with mock.patch.object(ci_test_shards.subprocess, "run") as run:
            run.return_value.stdout = "runtime::tests::one: test\n"
            self.assertEqual(ci_test_shards.lib_test_names("a"), ["runtime::tests::one"])
        self.assertEqual(run.call_args.kwargs["env"]["HOLON_LIB_TEST_SHARD"], "a")
        self.assertNotIn("capture_output", run.call_args.kwargs)

    def test_ci_listing_reports_runtime_group_peak(self):
        with mock.patch.dict(ci_test_shards.os.environ, {"CI_LIB_COMPILE_TIMING": "true"}), \
             mock.patch.object(ci_test_shards.subprocess, "run") as run:
            run.return_value.stdout = "host::tests::one: test\n"
            ci_test_shards.lib_test_names("d")
        self.assertEqual(
            run.call_args.args[0],
            [
                "/usr/bin/time", "-f",
                "libtest listing d (runtime): %e s elapsed, %M KiB peak RSS",
                *ci_test_shards.RUNTIME_LIB, "--", "--list",
            ],
        )

    def test_ci_jobs_never_request_full_libtest(self):
        for job in ci_test_shards.LIB_SHARDS:
            with self.assertRaises(ValueError):
                ci_test_shards.suite_command(job, FAKE_TARGETS, None)

    def test_crates_suite_globs_every_manifest_except_the_runtime(self):
        # Independent crates are not workspace members, so the glob is what
        # makes the shard coverage-complete: a new crate cannot be skipped.
        with tempfile.TemporaryDirectory() as directory, \
             mock.patch.object(ci_test_shards, "REPO_ROOT", Path(directory)):
            for name in (
                "decision-core",
                "holon-config",
                "holon-new-crate",
                "holon-runtime",
            ):
                manifest = Path(directory, "crates", name, "Cargo.toml")
                manifest.parent.mkdir(parents=True)
                manifest.write_text("[package]\n")
            manifests = ci_test_shards.crate_lib_manifests()
        self.assertEqual(
            [name for name, _ in manifests],
            ["decision-core", "holon-config", "holon-new-crate"],
        )

    def test_crates_selection_covers_all_targets_once(self):
        env = {"RUST_CRATE_SELECTION": '["holon-domain","decision-local-onnx","holon-domain"]'}
        with mock.patch.dict(ci_test_shards.os.environ, env):
            commands = ci_test_shards.suite_commands("crates", FAKE_TARGETS, None)
        self.assertEqual(commands, [
            ["cargo", "test", "--manifest-path", "crates/holon-domain/Cargo.toml",
             "--locked", "--no-fail-fast", "--features", "error-sanitization",
             "--", "--test-threads=2"],
            ["cargo", "test", "--manifest-path", "crates/decision-local-onnx/Cargo.toml",
             "--locked", "--no-fail-fast", "--", "--test-threads=2"],
        ])

    def test_crates_empty_full_and_invalid_selection(self):
        for value in ("", "null"):
            with mock.patch.dict(ci_test_shards.os.environ, RUST_CRATE_SELECTION=value):
                self.assertEqual(ci_test_shards.selected_crates(), ci_test_shards.crate_lib_manifests())
        with mock.patch.dict(ci_test_shards.os.environ, RUST_CRATE_SELECTION="[]"):
            self.assertEqual(ci_test_shards.selected_crates(), [])
        for value in ('["holon-runtime"]', '["missing"]', '"holon-domain"', 'malformed'):
            with mock.patch.dict(ci_test_shards.os.environ, RUST_CRATE_SELECTION=value), \
                 self.assertRaises(ValueError):
                ci_test_shards.selected_crates()

    def test_crates_commands_run_all_tests_per_manifest(self):
        root = ci_test_shards.REPO_ROOT
        manifests = [
            ("holon-config", root / "crates/holon-config/Cargo.toml"),
            ("holon-domain", root / "crates/holon-domain/Cargo.toml"),
        ]
        with mock.patch.object(
            ci_test_shards, "crate_lib_manifests", return_value=manifests
        ):
            commands = ci_test_shards.crate_test_commands(None)
            wired = ci_test_shards.suite_commands("crates", FAKE_TARGETS, None)
        self.assertEqual(
            commands,
            [
                [
                    "cargo",
                    "test",
                    "--manifest-path",
                    "crates/holon-config/Cargo.toml",
                    "--locked",
                    "--no-fail-fast",
                    "--",
                    "--test-threads=2",
                ],
                [
                    "cargo",
                    "test",
                    "--manifest-path",
                    "crates/holon-domain/Cargo.toml",
                    "--locked",
                    "--no-fail-fast",
                    "--features",
                    "error-sanitization",
                    "--",
                    "--test-threads=2",
                ],
            ],
        )
        self.assertEqual(wired, commands)

    def test_crates_suite_never_requests_one_full_libtest_invocation(self):
        with self.assertRaises(ValueError):
            ci_test_shards.suite_command("crates", FAKE_TARGETS, None)

    def test_crates_runner_runs_each_manifest_with_the_shared_target_dir(self):
        root = ci_test_shards.REPO_ROOT
        manifests = [
            ("holon-config", root / "crates/holon-config/Cargo.toml"),
            ("holon-storage", root / "crates/holon-storage/Cargo.toml"),
        ]
        with mock.patch.object(
            ci_test_shards, "crate_lib_manifests", return_value=manifests
        ), mock.patch.object(ci_test_shards.subprocess, "run") as run:
            run.return_value.returncode = 0
            ci_test_shards.run_crate_tests()
        self.assertEqual(run.call_count, 2)
        self.assertEqual(
            run.call_args.args[0],
            [
                "cargo",
                "test",
                "--manifest-path",
                "crates/holon-storage/Cargo.toml",
                "--locked",
                "--no-fail-fast",
                "--",
                "--test-threads=2",
            ],
        )
        env = run.call_args.kwargs["env"]
        self.assertEqual(env.get("CARGO_TARGET_DIR"), str(root / "target"))
        self.assertNotIn("HOLON_LIB_TEST_SHARD", env)

    def test_crates_runner_reports_failure_after_every_manifest_ran(self):
        root = ci_test_shards.REPO_ROOT
        manifests = [
            ("holon-config", root / "crates/holon-config/Cargo.toml"),
            ("holon-storage", root / "crates/holon-storage/Cargo.toml"),
        ]
        with mock.patch.object(
            ci_test_shards, "crate_lib_manifests", return_value=manifests
        ), mock.patch.object(ci_test_shards.subprocess, "run") as run:
            run.return_value.returncode = 1
            with self.assertRaises(ci_test_shards.subprocess.CalledProcessError):
                ci_test_shards.run_crate_tests()
        self.assertEqual(run.call_count, 2)

    def test_validation_pins_crate_lib_exclusions_to_the_runtime(self):
        with mock.patch.object(
            ci_test_shards, "LIB_TEST_EXCLUDED_CRATES", frozenset()
        ):
            problems = ci_test_shards.validation_problems(FAKE_TARGETS)
        self.assertTrue(
            any("lib-a/lib-b" in problem for problem in problems), problems
        )

    def test_validation_rejects_unknown_crate_lib_exclusions(self):
        with mock.patch.object(
            ci_test_shards,
            "LIB_TEST_EXCLUDED_CRATES",
            frozenset({"holon-runtime", "holon-ghost"}),
        ):
            problems = ci_test_shards.validation_problems(FAKE_TARGETS)
        self.assertTrue(
            any("holon-ghost" in problem for problem in problems), problems
        )

    def test_validation_rejects_crates_without_a_lib_target(self):
        with tempfile.TemporaryDirectory() as directory, \
             mock.patch.object(ci_test_shards, "REPO_ROOT", Path(directory)), \
             mock.patch.object(
                 ci_test_shards,
                 "LIB_TEST_EXCLUDED_CRATES",
                 frozenset({"holon-runtime"}),
             ):
            bin_only = Path(directory, "crates", "holon-bin-only")
            (bin_only / "src").mkdir(parents=True)
            (bin_only / "src" / "main.rs").touch()
            (bin_only / "Cargo.toml").write_text("[package]\n[[bin]]\n")
            runtime = Path(directory, "crates", "holon-runtime")
            runtime.mkdir(parents=True)
            (runtime / "Cargo.toml").write_text("[package]\n")
            problems = ci_test_shards.validation_problems([])
        self.assertTrue(
            any("holon-bin-only" in problem for problem in problems), problems
        )

    def test_runner_executes_compile_groups_serially_and_application_once(self):
        import json
        import tempfile
        for job, names, application in (
            ("lib-a", [["runtime::one"], ["model_catalog::one"],
                       ["runtime_db::transitions::one"]], False),
            ("lib-b", [["runtime_db::one"], ["host::one"]], True),
        ):
            with self.subTest(job=job), tempfile.TemporaryDirectory() as target:
                env = {"CARGO_TARGET_DIR": target, "HOLON_LIB_TEST_SHARD": "a"}
                with mock.patch.dict(ci_test_shards.os.environ, env), \
                     mock.patch.object(ci_test_shards, "lib_test_names", side_effect=names) as listing, \
                     mock.patch.object(ci_test_shards.subprocess, "run") as run:
                    run.return_value.returncode = 0
                    ci_test_shards.run_lib_shard(job)
                groups = ci_test_shards.LIB_COMPILE_GROUPS[job]
                self.assertEqual(
                    listing.call_args_list,
                    [mock.call(g) for g in groups],
                )
                self.assertEqual(run.call_count, len(groups) + application)
                for call, group in zip(run.call_args_list, groups):
                    self.assertEqual(call.kwargs["env"]["HOLON_LIB_TEST_SHARD"], group)
                    self.assertEqual(call.args[0],
                                     [*ci_test_shards.RUNTIME_LIB, "--", "--test-threads=2"])
                    self.assertNotIn("check", call.kwargs)
                for group, expected in zip(groups, names):
                    path = Path(target) / "ci-timing" / f"lib-test-names-{group}.json"
                    self.assertEqual(json.loads(path.read_text()), expected)
                if application:
                    self.assertEqual(
                        run.call_args_list[-1].args[0],
                        ["cargo", "test", "--locked", "--lib", "--bins", "--no-fail-fast",
                         "--", "--test-threads=2"],
                    )
                    self.assertNotIn("HOLON_LIB_TEST_SHARD", run.call_args_list[-1].kwargs["env"])
                    self.assertEqual(run.call_args_list[-1].kwargs["env"]["CARGO_TARGET_DIR"], target)

    def test_focused_library_jobs_only_use_the_selected_test_targets(self):
        import tempfile
        runtime = ci_test_shards.RUNTIME_LIB
        cli = {"CI_RUNTIME_TEST_GROUPS": "[]", "CI_RUNTIME_TESTS_ONLY": "false", "CI_CLI_ONLY": "true"}
        db = {"CI_RUNTIME_TEST_GROUPS": '["b"]', "CI_RUNTIME_TESTS_ONLY": "true"}
        transactions = {"CI_RUNTIME_TEST_GROUPS": '["e"]', "CI_RUNTIME_TESTS_ONLY": "true"}
        for job, scope, group, names, commands in (
            ("lib-b", cli, None, [], [ci_test_shards.APPLICATION_UNIT_TESTS]),
            ("lib-b", db, "b", ["runtime_db::tests::one"], [runtime]),
            ("lib-a", transactions, "e", ["runtime_db::transitions::one"], [runtime]),
        ):
            with self.subTest(job=job, scope=scope), tempfile.TemporaryDirectory() as target:
                with mock.patch.dict(ci_test_shards.os.environ, {**scope, "CARGO_TARGET_DIR": target}), \
                     mock.patch.object(ci_test_shards, "lib_test_names", return_value=names) as listing, \
                     mock.patch.object(ci_test_shards.subprocess, "run") as run:
                    run.return_value.returncode = 0
                    ci_test_shards.run_lib_shard(job)
                if group:
                    listing.assert_called_once_with(group)
                else:
                    listing.assert_not_called()
                self.assertEqual(
                    [call.args[0] for call in run.call_args_list],
                    [command + ["--", "--test-threads=2"] for command in commands],
                )

    def test_ci_reports_combined_application_unit_test_timing(self):
        env = {"CI_RUNTIME_TEST_GROUPS": "[]", "CI_LIB_COMPILE_TIMING": "true"}
        with mock.patch.dict(ci_test_shards.os.environ, env), \
             mock.patch.object(ci_test_shards.subprocess, "run") as run:
            run.return_value.returncode = 0
            ci_test_shards.run_lib_shard("lib-b")
        self.assertEqual(run.call_count, 1)
        self.assertEqual(
            run.call_args.args[0],
            [
                "/usr/bin/time", "-f",
                "application unit tests: %e s elapsed, %M KiB peak RSS",
                *ci_test_shards.APPLICATION_UNIT_TESTS, "--", "--test-threads=2",
            ],
        )

    def test_cli_focus_preserves_application_checks_without_full_matrix_targets(self):
        targets = sorted(ci_test_shards.EXPLICIT_TARGETS)
        with mock.patch.dict(ci_test_shards.os.environ, {"CI_CLI_ONLY": "true"}):
            command = ci_test_shards.suite_command("cli", targets, None)
        self.assertCountEqual(command[3:-2:2], [
            "cli_json_contract", "daemon_serve_profile", "run_once", "cli_snapshot",
            "openapi_snapshot", "http_route_snapshot", "runtime_status_inventory_snapshot",
            "prompt_topology_snapshot", "tool_schema_inventory_snapshot", "cli_exit_codes",
            "release_version_contract", "agent_relation_backfill_cli", "daemon_provider_recovery",
            "tail_observation", "tui_startup",
        ])

    def test_integration_commands_partition_cargo_targets_and_keep_fixture_owners(self):
        targets = ci_test_shards.cargo_test_targets()
        with mock.patch.dict(ci_test_shards.os.environ, {"CI_CLI_ONLY": "false"}):
            jobs = {
                job: ci_test_shards.suite_command(job, targets, None)[3:-2:2]
                for job in ("control", "cli", "misc")
            }
        self.assertCountEqual(
            [target for job in jobs.values() for target in job],
            set(targets) - ci_test_shards.CONCURRENT_TEST_TARGETS,
        )
        self.assertIn("peer_control", jobs["control"])
        self.assertIn("remote_profile_cli", jobs["cli"])
        self.assertIn("http_apps", jobs["misc"])
        self.assertIn("mcp_event_plugin", jobs["misc"])

    def test_mismatched_runtime_group_fails_rather_than_running_no_tests(self):
        with mock.patch.dict(ci_test_shards.os.environ, {
            "CI_RUNTIME_TEST_GROUPS": '["a"]', "CI_RUNTIME_TESTS_ONLY": "true",
        }), self.assertRaisesRegex(ValueError, "no library or binary targets"):
            ci_test_shards.run_lib_shard("lib-b")

    def test_missing_source_cfg_fails_before_running_tests(self):
        with mock.patch.object(ci_test_shards, "lib_test_names", return_value=["host::one"]), \
             mock.patch.object(ci_test_shards.subprocess, "run") as run:
            with self.assertRaises(ValueError):
                ci_test_shards.run_lib_shard("lib-a")
            run.assert_not_called()

    def test_coverage_compares_the_name_multiset_not_only_counts(self):
        names = ["runtime::one", "runtime_db::one", "model_catalog::one",
                 "host::one", "runtime_db::transitions::one"]
        groups = [[name] for name in names]
        ci_test_shards.verify_lib_lists(names, groups)
        for broken in (groups[:-1], groups[:-1] + [["host::other"]],
                       groups[:-1] + [["runtime::one"]], groups[:-1] + [[]]):
            with self.subTest(groups=broken), self.assertRaises(ValueError):
                ci_test_shards.verify_lib_lists(names, broken)

    def test_test_failures_do_not_skip_the_remaining_groups(self):
        import tempfile
        with tempfile.TemporaryDirectory() as target:
            with mock.patch.dict(ci_test_shards.os.environ, {"CARGO_TARGET_DIR": target}), \
                 mock.patch.object(ci_test_shards, "lib_test_names",
                                   side_effect=[["runtime_db::one"], ["host::one"]]), \
                 mock.patch.object(ci_test_shards.subprocess, "run") as run:
                run.return_value.returncode = 1
                with self.assertRaises(ci_test_shards.subprocess.CalledProcessError):
                    ci_test_shards.run_lib_shard("lib-b")
                self.assertEqual(run.call_count, 3)

    def test_task_fixture_modules_are_explicit_and_not_full_ci_shards(self):
        self.assertEqual(ci_test_shards.TASK_FIXTURE_MODULES, (
            "runtime_db::test_support::task_fixture_tests",
            "runtime_db::control_transition::tests::task_write_tests",
            "runtime_db::control_transition::tests::status_metadata_actor_tests",
        ))
        self.assertNotIn("task-fixtures", ci_test_shards.SUITES)
        self.assertEqual(ci_test_shards.LIB_COMPILE_GROUPS,
                         {"lib-a": ("a", "c", "e"), "lib-b": ("b", "d")})
        text = MAKEFILE.read_text()
        self.assertRegex(text, r"(?m)^\.PHONY:.*\btest-task-fixtures\b")
        self.assertRegex(
            text,
            r"(?m)^test-task-fixtures:.*\n\tpython3 scripts/ci_test_shards.py task-fixtures$",
        )

    def test_task_fixture_command_selects_group_e_and_reports_real_commands(self):
        modules = ci_test_shards.TASK_FIXTURE_MODULES
        names = [f"{module}::one" for module in modules]
        names += [f"{modules[0]}::two", f"{modules[0]}_unrelated::one"]
        output = io.StringIO()
        with mock.patch.object(ci_test_shards, "lib_test_names", return_value=names) as listing, \
             mock.patch.object(ci_test_shards.subprocess, "run") as run, \
             redirect_stderr(output):
            run.return_value.returncode = 0
            args = ci_test_shards.build_parser().parse_args(["task-fixtures"])
            args.func(args)
        listing.assert_called_once_with("e")
        self.assertEqual(run.call_count, 3)
        for module, count, call in zip(modules, (2, 1, 1), run.call_args_list):
            command = [
                *ci_test_shards.RUNTIME_LIB, f"{module}::",
                "--", "--test-threads=2",
            ]
            self.assertEqual(call.args[0], command)
            self.assertEqual(call.kwargs["cwd"], ci_test_shards.REPO_ROOT)
            self.assertEqual(call.kwargs["env"]["HOLON_LIB_TEST_SHARD"], "e")
            self.assertIn(f"module {module}: {count} tests", output.getvalue())
            self.assertIn(
                f"$ HOLON_LIB_TEST_SHARD=e {' '.join(command)}", output.getvalue()
            )

    def test_task_fixture_zero_matches_fail_before_any_test_runs(self):
        modules = ci_test_shards.TASK_FIXTURE_MODULES
        for missing in modules:
            names = [f"{module}::one" for module in modules if module != missing]
            names.append(f"{missing}_unrelated::one")
            with self.subTest(missing=missing), \
                 mock.patch.object(ci_test_shards, "lib_test_names", return_value=names), \
                 mock.patch.object(ci_test_shards.subprocess, "run") as run:
                with self.assertRaisesRegex(ValueError, f"{missing} has no tests"):
                    ci_test_shards.command_task_fixtures(None)
                run.assert_not_called()

    def test_task_fixture_duplicate_enumeration_fails_before_any_test_runs(self):
        names = [f"{module}::one" for module in ci_test_shards.TASK_FIXTURE_MODULES]
        with mock.patch.object(ci_test_shards, "lib_test_names", return_value=names + names[:1]), \
             mock.patch.object(ci_test_shards.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "duplicate tests"):
                ci_test_shards.command_task_fixtures(None)
            run.assert_not_called()

    def test_task_fixture_overlapping_modules_are_rejected(self):
        module = ci_test_shards.TASK_FIXTURE_MODULES[0]
        with mock.patch.object(ci_test_shards, "TASK_FIXTURE_MODULES",
                               (module, f"{module}::nested")), \
             mock.patch.object(ci_test_shards, "lib_test_names",
                               return_value=[f"{module}::nested::one"]), \
             mock.patch.object(ci_test_shards.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "duplicate tests"):
                ci_test_shards.command_task_fixtures(None)
            run.assert_not_called()

    def test_task_fixture_enumeration_failure_is_propagated(self):
        failure = ci_test_shards.subprocess.CalledProcessError(7, ["cargo", "test"])
        with mock.patch.object(ci_test_shards, "lib_test_names", side_effect=failure), \
             mock.patch.object(ci_test_shards.subprocess, "run") as run:
            with self.assertRaises(ci_test_shards.subprocess.CalledProcessError) as raised:
                ci_test_shards.command_task_fixtures(None)
            self.assertEqual(raised.exception.returncode, 7)
            run.assert_not_called()

    def test_task_fixture_failure_is_propagated_after_all_modules_run(self):
        names = [f"{module}::one" for module in ci_test_shards.TASK_FIXTURE_MODULES]
        for failed in range(3):
            completed = [
                ci_test_shards.subprocess.CompletedProcess(
                    [*ci_test_shards.RUNTIME_LIB, f"{module}::",
                     "--", "--test-threads=2"],
                    7 if index == failed else 0,
                )
                for index, module in enumerate(ci_test_shards.TASK_FIXTURE_MODULES)
            ]
            with self.subTest(failed=failed), \
                 mock.patch.object(ci_test_shards, "lib_test_names", return_value=names), \
                 mock.patch.object(ci_test_shards.subprocess, "run", side_effect=completed) as run, \
                 redirect_stderr(io.StringIO()):
                with self.assertRaises(ci_test_shards.subprocess.CalledProcessError) as raised:
                    ci_test_shards.command_task_fixtures(None)
                self.assertEqual(raised.exception.returncode, 7)
                self.assertEqual(raised.exception.cmd, completed[failed].args)
                self.assertEqual(run.call_count, 3)


if __name__ == "__main__":
    unittest.main()
