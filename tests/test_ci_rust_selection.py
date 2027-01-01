"""Regression cases for path ownership, Cargo dependency direction, and fallback."""

import io
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from subprocess import run
from unittest.mock import patch

from scripts import ci_rust_selection as selection


class MainImageTests(unittest.TestCase):
    def test_skip_only_when_every_change_is_outside_image(self):
        paths = [
            ".github/workflows/ci.yml", "docs/testing/core-test-tiers.md",
            "scripts/ci_rust_selection.py", "tests/test_ci_event_matrix.py",
            "tests/support/start.rs", "crates/holon-runtime/src/runtime/tests/acp.rs",
            "web-gui/app/e2e/sidebar.spec.ts", "web-gui/app/src/sidebar.test.tsx",
        ]
        with patch.object(selection, "changed_paths", return_value=paths):
            self.assertTrue(selection.skip_main_image("base"))
        for path in (
            "tests/fixtures/client-wire/task-result-inputs.json",
            "tests/fixtures/agent-status-display.json", "Cargo.lock", "Dockerfile",
            "web-gui/app/src/sidebar.tsx", "crates/holon-config/src/schema/acp.rs",
            "crates/holon-runtime/src/test_support.rs", "unknown",
        ):
            with self.subTest(path=path), patch.object(
                selection, "changed_paths", return_value=paths + [path]
            ):
                self.assertFalse(selection.skip_main_image("base"))

    def test_main_image_cli_appends_only_the_decision(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            output = root / "outputs"
            output.write_text("existing=true\n")
            env = dict(os.environ, GIT_DIR=str(root / ".git"), GIT_WORK_TREE=directory,
                       GITHUB_OUTPUT=str(output))

            def git(*args):
                run(["git", "-c", "user.name=CI", "-c", "user.email=ci@example.org",
                     "-c", "commit.gpgsign=false", *args], cwd=root, env=env,
                    capture_output=True, check=True)

            git("init")
            git("commit", "--allow-empty", "-m", "base")
            (root / "scripts").mkdir()
            (root / "scripts/ci_rust_selection.py").touch()
            git("add", "scripts")
            git("commit", "-m", "CI update")
            for base in ("HEAD^", "0" * 40):
                result = run([sys.executable, selection.__file__, "main-image", base],
                             env=env, capture_output=True, text=True, check=True)
            self.assertIn("::warning::", result.stdout)
            self.assertEqual(output.read_text(), "existing=true\nskip=true\nskip=false\n")

    def test_uncertain_push_keeps_image(self):
        self.assertFalse(selection.skip_main_image("0" * 40))
        with patch.object(selection, "changed_paths", return_value=[]):
            self.assertFalse(selection.skip_main_image("base"))


class RustTestLayoutTests(unittest.TestCase):
    def test_layout_cli_checks_new_names_in_the_whole_pr(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            env = dict(os.environ, GIT_DIR=str(root / ".git"), GIT_WORK_TREE=directory)

            def git(*args):
                run(["git", "-c", "user.name=CI", "-c", "user.email=ci@example.org",
                     "-c", "commit.gpgsign=false", *args], cwd=root, env=env,
                    capture_output=True, check=True)

            def commit(files):
                for name, body in files.items():
                    path = root / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text(body)
                git("add", ".")
                git("commit", "-m", "layout")

            def check(base):
                return run([sys.executable, selection.__file__, "check-layout", base],
                           env=env, capture_output=True, text=True)

            git("init")
            old = "#[test]\nfn existing() {}"
            commit({"src/main.rs": old})
            commit({
                "src/main.rs": "#[cfg(test)] mod tests;\n#[test]\nfn existing() { f(); }",
                "src/main/tests.rs": old,
                "crates/demo/src/foo_tests.rs": old,
                "crates/demo/src/foo/tests/case.rs": old,
                "crates/demo/tests/client.rs": old,
                "crates/demo/src/lib.rs": '/// #[test] fn example() {}\n'
                                          'const SAMPLE: &str = r#"#[test] fn sample() {}"#;',
            })
            result = check("HEAD^")
            self.assertEqual(result.returncode, 0, result.stderr)
            commit({
                "src/main.rs": old + "\nmod more { #[test] fn existing() {} }",
                "crates/demo/src/foo.rs": '#[cfg(test)]\nmod tests {\n'
                                          '    #[tokio::test(flavor = "current_thread")]\n'
                                          '    #[ignore]\n    async fn new_case() {}\n}',
                "src/tail.rs": "#[cfg(test)]\n#[test] fn direct() {}",
            })
            result = check("HEAD~2")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("src/main.rs:3: move new test existing", result.stderr)
            self.assertIn("src/tail.rs:2: move new test direct", result.stderr)
            self.assertIn("crates/demo/src/foo.rs:2: move new module tests", result.stderr)
            self.assertIn("crates/demo/src/foo.rs:3: move new test new_case", result.stderr)
            self.assertNotIn("sample", result.stderr)

    def test_only_unambiguous_test_gates_narrow_scope(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(selection, "ROOT", Path(directory)):
            path = Path("crates/holon-runtime/src/host/tests/example.rs")
            source = selection.ROOT / path
            source.parent.mkdir(parents=True)
            source.touch()
            host = source.parents[2] / "host.rs"
            (host.parent / "lib.rs").write_text("mod host;\n")
            host.write_text("#[cfg(test)]\npub(crate) mod tests;\n")
            parent = source.parent / "mod.rs"
            gate = '#[cfg(holon_lib_test_shard = "d")]\nmod example;\n'
            parent.write_text(gate)
            self.assertEqual(selection.runtime_test_groups([path]).get(path), "d")
            for body in (
                "mod example;\n",
                gate + "mod example;\n",
                gate + gate.replace('"d"', '"b"'),
                '/*\n' + gate + '*/\n',
                '#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-a"))]\n'
                'mod example;\n',
                '#[cfg(holon_lib_test_shard = "d")]\n#[path = "other.rs"]\nmod example;\n',
                'include!("example.rs");\n',
            ):
                with self.subTest(body=body):
                    parent.write_text(body)
                    self.assertIsNone(selection.runtime_test_groups([path]).get(path))
            parent.write_text(gate)
            host.write_text("mod tests;\n")
            self.assertIsNone(selection.runtime_test_groups([path]).get(path))
            host.write_text('#[cfg(any(test, feature = "http-test-support"))]\nmod tests;\n')
            self.assertIsNone(selection.runtime_test_groups([path]).get(path))
            parent.write_text("#[cfg(test)]\n" + gate)
            self.assertEqual(selection.runtime_test_groups([path]).get(path), "d")
            host.write_text('#[cfg(feature = "recovery-acceptance")]\nmod tests;\n')
            self.assertIsNone(selection.runtime_test_groups([path]).get(path))

    def test_literal_aliases_follow_their_actual_parent_and_reject_shared_files(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(selection, "ROOT", Path(directory)):
            root = Path("crates/holon-runtime/src")
            src = selection.ROOT / root
            src.mkdir(parents=True)
            (src / "lib.rs").write_text("mod host;\nmod runtime;\n")
            host = src / "host.rs"
            host.write_text('#[cfg(test)]\n#[path = "actions.rs"]\nmod api;\n')
            (src / "actions.rs").write_text(
                '#[cfg(holon_lib_test_shard = "d")]\n#[path = "remote_tests.rs"]\nmod calls;\n'
            )
            (src / "remote_tests.rs").write_text("mod leaf_tests;\n")
            (src / "leaf_tests.rs").touch()
            paths = [root / "remote_tests.rs", root / "leaf_tests.rs"]
            other = src / "runtime.rs"
            alias = ('#[cfg(all(test, holon_lib_test_shard = "a"))]\n'
                     '#[path = "remote_tests.rs"]\nmod shared;\n')
            other.write_text('const EXAMPLE: &str = r##"\n' + alias + '"##;\n')
            self.assertEqual(selection.runtime_test_groups(paths), dict.fromkeys(paths, "d"))
            for body in (alias, 'include!("remote_tests.rs");\n',
                         '#[path = "actions.rs"]\nmod reused;\n'):
                with self.subTest(body=body):
                    other.write_text(body)
                    self.assertEqual(selection.runtime_test_groups(paths), dict.fromkeys(paths, None))


class RustSelectionTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.manifests = selection.crate_manifests()
        cls.graph = selection.reverse_dependencies(
            {"holon": selection.ROOT / "Cargo.toml", **cls.manifests}
        )

    def select(self, *paths):
        return selection.select(paths, self.manifests, lambda: self.graph)

    def plan(self, *paths):
        return selection.plan_outputs(paths, self.manifests, lambda: self.graph)

    def test_isolated_unit_and_integration_tests(self):
        for path in (
            "crates/holon-tui/src/tui/composer/tests.rs",
            "crates/holon-daemon/src/tests/mod.rs",
            "crates/holon-http-api/src/openapi/tests.rs",
            "crates/holon-storage/src/agent_registry/tests/list.rs",
            "crates/holon-provider/src/provider/transports/openai/oauth_timeout_tests.rs",
            "crates/holon-model-catalog/tests/fixtures/models_dev/sample.json",
        ):
            with self.subTest(path=path):
                self.assertEqual(self.select(path), (False, [path.split("/")[1]], True))

    def test_http_api_tests_are_independent_of_runtime_shards(self):
        for path in (
            "crates/holon-http-api/src/http/runtime_integration_tests/mod.rs",
            "crates/holon-http-api/src/http/runtime_integration_tests/reader_pool_http_tests.rs",
        ):
            with self.subTest(path=path):
                plan = self.plan(path)
                self.assertFalse(plan["root"])
                self.assertFalse(plan["runtime_tests_only"])
                self.assertTrue(plan["crate_tests_only"])
                self.assertEqual(plan["crates"], ["holon-http-api"])

    def test_crate_tests_have_one_shard_even_without_root_jobs(self):
        for path, name in (
            ("crates/holon-http-api/tests/contract.rs", "holon-http-api"),
            ("crates/decision-local-onnx/src/tests.rs", "decision-local-onnx"),
        ):
            plan = self.plan(path)
            self.assertEqual(plan["rust_test_shards"], ["crates"])
            self.assertEqual(plan["crates"], [name])
            self.assertEqual(plan["runtime_test_groups"], [])
            self.assertFalse(plan["root"])
        self.assertNotIn("crates", self.plan("tests/http_control.rs")["rust_test_shards"])
        self.assertIn("crates", self.plan("Cargo.lock")["rust_test_shards"])

    def test_leaf_and_reverse_dependencies(self):
        self.assertEqual(self.select("crates/holon-daemon/src/lifecycle.rs"),
                         (True, ["holon-daemon", "holon-http-api"], False))
        self.assertEqual(self.select("crates/holon-tui/src/lib.rs"),
                         (True, ["holon-http-api", "holon-tui"], False))
        self.assertEqual(self.select("crates/holon-github/src/lib.rs"),
                         (True, ["holon-agent-templates", "holon-github", "holon-http-api"], False))
        self.assertEqual(self.select("crates/holon-runtime/src/runtime.rs"),
                         (True, ["holon-http-api"], False))
        self.assertEqual(self.select("crates/decision-local-onnx/src/lib.rs"),
                         (True, ["decision-local-onnx", "holon-http-api"], False))

    def test_cli_sources_select_application_targets(self):
        plan = self.plan("src/cli.rs", "src/tail/stdout.rs", "docs/rfcs/tui-command-surface.md")
        self.assertTrue(plan["root"])
        self.assertTrue(plan["cli_only"])
        self.assertFalse(plan["runtime_tests_only"])
        self.assertEqual(plan["runtime_test_groups"], [])
        self.assertEqual(plan["rust_test_shards"], ["lib-b", "cli"])

    def test_runtime_unit_files_follow_explicit_module_gates(self):
        for paths, groups, jobs in (
            (["runtime/tests/turns/wait_for_last_brief_at.rs"], ["a"], ["lib-a"]),
            (["runtime/mutation_owner_tests/input_recovery.rs"], ["a"], ["lib-a"]),
            (["host/tests/listen_first_tests.rs"], ["d"], ["lib-b"]),
            (["runtime_db/input_evidence_snapshot_tests.rs"], ["b"], ["lib-b"]),
            (["runtime/tests/scheduler.rs"], ["a"], ["lib-a"]),
            (["runtime/tests/input_consumption_p1.rs"], ["a"], ["lib-a"]),
            (["runtime/current_audit_tests.rs"], ["a"], ["lib-a"]),
            (["runtime_db/dispatch_memory_binding_tests.rs"], ["b"], ["lib-b"]),
            (["runtime_db/control_transition/task_write_tests.rs"], ["e"], ["lib-a"]),
            (["memory/index_workspace_tests.rs"], ["c"], ["lib-a"]),
            (["runtime_db/reader_pool_tests.rs"], ["b"], ["lib-b"]),
            (["worktree_tests.rs"], ["d"], ["lib-b"]),
            (["runtime_db/transitions/provider_queue_tests.rs"], ["e"], ["lib-a"]),
            (
                ["runtime/tests/scheduler.rs", "runtime_db/reader_pool_tests.rs"],
                ["a", "b"], ["lib-a", "lib-b"],
            ),
        ):
            with self.subTest(paths=paths):
                plan = self.plan(*(f"crates/holon-runtime/src/{path}" for path in paths))
                self.assertFalse(plan["root"])
                self.assertTrue(plan["runtime_tests_only"])
                self.assertTrue(plan["crate_tests_only"])
                self.assertEqual(plan["runtime_test_groups"], groups)
                self.assertEqual(plan["rust_test_shards"], jobs)

    def test_shared_or_unclassified_changes_keep_the_full_runtime_scope(self):
        for path in (
            "src/main.rs",
            "crates/holon-runtime/src/runtime/tests/support.rs",
            "crates/holon-runtime/src/runtime/tests/runtime_state.rs",
            "crates/holon-runtime/src/runtime/command_task/producer_tests.rs",
            "crates/holon-runtime/src/runtime/task_result_recovery/acceptance_control_tests.rs",
            "crates/holon-runtime/src/host/tests/startup_owner_discovery_tests.rs",
            "crates/holon-runtime/src/host/tests/mod.rs",
            "crates/holon-runtime/src/runtime_db/test_support/task_fixture_tests.rs",
            "crates/holon-runtime/src/runtime_db/tests.rs",
            "crates/holon-runtime/src/runtime_db/missing_tests.rs",
            "crates/holon-runtime/Cargo.lock",
            "crates/holon-storage/src/lib.rs",
        ):
            with self.subTest(path=path):
                plan = self.plan(path)
                self.assertTrue(plan["root"])
                self.assertFalse(plan["cli_only"])
                self.assertFalse(plan["runtime_tests_only"])
                self.assertEqual(plan["runtime_test_groups"], list("abcde"))
                expected = list(selection.RUST_TEST_SHARDS)
                if path in ("src/main.rs", "tests/golden_db_recovery.rs"):
                    expected.remove("crates")
                self.assertEqual(plan["rust_test_shards"], expected)
        self.assertFalse(self.plan("src/cli.rs", "crates/holon-runtime/src/runtime/tests/scheduler.rs")["cli_only"])

    def tiers(self, *paths):
        preview = selection.runtime_tiers(paths, self.plan(*paths))
        return {group: tier for group, (tier, _) in preview.items()}

    def test_tier_selection_respects_existing_narrow_plans(self):
        self.assertEqual(self.tiers("src/cli.rs"), {})
        self.assertEqual(self.tiers("crates/holon-daemon/src/tests/mod.rs"), {})
        self.assertEqual(self.tiers("crates/holon-runtime/src/runtime/tests/scheduler.rs"),
                         {"a": "core"})
        self.assertEqual(self.tiers("tests/cli_json_contract.rs"), dict.fromkeys("abcde", "core"))

    def test_production_and_shared_changes_do_not_expand_runtime(self):
        reader = "crates/holon-runtime/src/runtime/agent_summary_read.rs"
        for path in ("crates/holon-runtime/src/runtime_db/transitions.rs",
                     "crates/holon-runtime/src/runtime_db/migrations.rs",
                     "crates/holon-runtime/src/mcp/schema.rs",
                     "crates/holon-runtime/src/runtime/tests/support.rs",
                     "crates/holon-runtime/src/runtime/missing_tests.rs",
                     "crates/holon-storage/src/lib.rs", "tests/support/http_control.rs",
                     "Cargo.lock", "scripts/ci_test_shards.py"):
            with self.subTest(path=path):
                self.assertEqual(self.tiers(reader, path), dict.fromkeys("abcde", "core"))
        self.assertEqual(self.tiers(), dict.fromkeys("abcde", "full"))
        with patch.dict(os.environ, CI_FORCE_FULL="true"):
            self.assertEqual(self.tiers(reader), dict.fromkeys("abcde", "full"))

    def test_root_support_only_targets_integrations(self):
        plan = self.plan("tests/support/http_control.rs")
        self.assertEqual(plan["runtime_test_groups"], [])
        self.assertEqual(plan["rust_test_shards"], ["control", "cli", "misc"])
        self.assertEqual(plan["crates"], [])

    def test_changed_tests_from_real_diff(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(selection, "ROOT", Path(directory)):
            def git(*args):
                run(["git", *args], cwd=directory, check=True, capture_output=True)
            git("init", "-q")
            git("config", "commit.gpgsign", "false")
            path = "crates/holon-runtime/src/runtime_db/alias_tests.rs"
            file = Path(directory, path)
            file.parent.mkdir(parents=True)
            # A filename-only guess would send these transaction tests to group b.
            (file.parents[1] / "lib.rs").write_text("mod runtime_db;\n")
            (file.parent / "mod.rs").write_text("mod transitions;\n")
            (file.parent / "transitions.rs").write_text(
                '#[cfg(all(test, holon_lib_test_shard = "e"))]\n'
                '#[path = "alias_tests.rs"]\nmod cases;\n'
            )
            file.write_text("""#[test]
fn unchanged() {
    assert!(true);
}
#[tokio::test]
async fn edited() {
    old();
    keep();
}
""")
            def commit():
                git("add", ".")
                git("-c", "user.name=CI", "-c", "user.email=ci@example.test", "commit", "-qm", "test")
            commit()
            file.write_text(file.read_text().replace("    old();\n", "") + """#[test]
fn added() {
    check();
}
""")
            commit()
            output = io.StringIO()
            with patch.dict(os.environ, GITHUB_EVENT_NAME="pull_request", CI_FORCE_FULL="false",
                            GITHUB_OUTPUT="", GITHUB_STEP_SUMMARY=""), redirect_stdout(output):
                selection.plan("HEAD^")
            plan = dict(line.split("=", 1) for line in output.getvalue().splitlines())
            self.assertEqual(json.loads(plan["runtime_test_groups"]), ["e"])
            self.assertEqual(json.loads(plan["rust_test_shards"]), ["lib-a"])
            self.assertEqual(json.loads(plan["runtime_changed_tests"]), {"e": ["added", "edited"]})

    def test_function_gate_routes_an_edited_test_and_schedules_its_group(self):
        # deletion.rs gates its tests with the real `#[cfg(test)]` and the path owner of
        # deletion/tests.rs is d. A test there gated `c` runs in group c, and the job owning
        # c must be scheduled; otherwise the PR passes without running it (#6152).
        with tempfile.TemporaryDirectory() as directory, patch.object(selection, "ROOT", Path(directory)):
            def git(*args):
                run(["git", *args], cwd=directory, check=True, capture_output=True)
            git("init", "-q")
            git("config", "commit.gpgsign", "false")
            path = "crates/holon-runtime/src/deletion/tests.rs"
            file = Path(directory, path)
            file.parent.mkdir(parents=True)
            (file.parents[1] / "lib.rs").write_text("mod deletion;\n")
            (file.parents[1] / "deletion.rs").write_text("#[cfg(test)]\nmod tests;\n")
            file.write_text("#[test]\nfn unchanged() {}\n")
            def commit():
                git("add", ".")
                git("-c", "user.name=CI", "-c", "user.email=ci@example.test", "commit", "-qm", "test")
            commit()
            file.write_text(file.read_text() + """#[cfg(holon_lib_test_shard = "c")]
#[tokio::test]
async fn gated_by_function() {
    check();
}
#[tokio::test]
async fn by_path_owner() {
    check();
}
""")
            commit()
            self.assertEqual(selection.runtime_changed_tests("HEAD^", [path]),
                             {"c": ["gated_by_function"], "d": ["by_path_owner"]})
            output = io.StringIO()
            with patch.dict(os.environ, GITHUB_EVENT_NAME="pull_request", CI_FORCE_FULL="false",
                            GITHUB_OUTPUT="", GITHUB_STEP_SUMMARY=""), redirect_stdout(output):
                selection.plan("HEAD^")
            plan = dict(line.split("=", 1) for line in output.getvalue().splitlines())
            # deletion.rs carries no shard gate of its own, so the plan keeps the whole Rust
            # scope; each edited test is still selected into the group that compiles it.
            self.assertEqual(json.loads(plan["runtime_changed_tests"]),
                             {"c": ["gated_by_function"], "d": ["by_path_owner"]})
            for group, shard in (("c", "lib-a"), ("d", "lib-b")):
                self.assertIn(group, json.loads(plan["runtime_test_groups"]))
                self.assertIn(shard, json.loads(plan["rust_test_shards"]))

    def test_module_and_function_gates_intersect_before_a_test_is_selected(self):
        # Rust applies the module gate and the test's own gate together. With a module that
        # only shard d compiles, a test allowing c or d runs in d alone: selecting c would
        # fail the inventory check there. A test allowing only c compiles in no shard.
        with tempfile.TemporaryDirectory() as directory, patch.object(selection, "ROOT", Path(directory)):
            def git(*args):
                run(["git", *args], cwd=directory, check=True, capture_output=True)
            git("init", "-q")
            git("config", "commit.gpgsign", "false")
            path = "crates/holon-runtime/src/deletion/tests.rs"
            file = Path(directory, path)
            file.parent.mkdir(parents=True)
            (file.parents[1] / "lib.rs").write_text("mod deletion;\n")
            (file.parents[1] / "deletion.rs").write_text(
                '#[cfg(all(test, holon_lib_test_shard = "d"))]\nmod tests;\n'
            )
            file.write_text("#[test]\nfn unchanged() {}\n")
            def commit():
                git("add", ".")
                git("-c", "user.name=CI", "-c", "user.email=ci@example.test", "commit", "-qm", "test")
            commit()
            file.write_text(file.read_text() + """#[cfg(any(holon_lib_test_shard = "c", holon_lib_test_shard = "d"))]
#[tokio::test]
async fn partial_overlap() {
    check();
}
#[cfg(holon_lib_test_shard = "c")]
#[tokio::test]
async fn disjoint() {
    check();
}
#[tokio::test]
async fn by_module() {
    check();
}
""")
            commit()
            self.assertEqual(selection.changed_runtime_tests("HEAD^", [path]),
                             ({"d": ["by_module", "partial_overlap"]}, ["disjoint"]))
            output = io.StringIO()
            with patch.dict(os.environ, GITHUB_EVENT_NAME="pull_request", CI_FORCE_FULL="false",
                            GITHUB_OUTPUT="", GITHUB_STEP_SUMMARY=""), redirect_stdout(output):
                selection.plan("HEAD^")
            lines = output.getvalue().splitlines()
            self.assertIn("::notice::Edited tests that no Linux lib shard compiles by cfg (feature, "
                          "platform or unknown gate) are not selected: disjoint", lines)
            plan = dict(line.split("=", 1) for line in lines if not line.startswith("::"))
            self.assertEqual(json.loads(plan["runtime_changed_tests"]),
                             {"d": ["by_module", "partial_overlap"]})
            self.assertEqual(json.loads(plan["runtime_test_groups"]), ["d"])
            self.assertEqual(json.loads(plan["rust_test_shards"]), ["lib-b"])
            self.assertEqual(json.loads(plan["runtime_core_groups"]), ["d"])

    def test_edited_tests_outside_the_shard_matrix_are_reported_not_selected(self):
        # A feature-gated module and a function no Linux lib shard compiles would fail every
        # PR that edits them; Linux gates and a file without a module chain keep the path owner.
        paths = [f"crates/holon-runtime/src/{path}" for path in
                 ("gated/tests.rs", "plain/tests.rs", "orphan_tests.rs")]
        with tempfile.TemporaryDirectory() as directory, patch.object(selection, "ROOT", Path(directory)):
            def git(*args):
                run(["git", *args], cwd=directory, check=True, capture_output=True)
            git("init", "-q")
            git("config", "commit.gpgsign", "false")
            src = Path(directory, "crates/holon-runtime/src")

            def write(relative, text):
                target = src / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(text)
            write("lib.rs", '#[cfg(feature = "recovery-acceptance")]\nmod gated;\nmod plain;\n')
            write("gated.rs", "#[cfg(test)]\nmod tests;\n")
            write("gated/tests.rs", "#[test]\nfn feature_gated() {\n    step(1);\n}\n")
            write("plain.rs", "#[cfg(test)]\nmod tests;\n")
            write("plain/tests.rs", '#[cfg(windows)]\n#[test]\nfn windows_only() {\n    step(1);\n}\n'
                                   '#[cfg(all(test, unix))]\n#[test]\nfn unix_only() {\n    step(1);\n}\n'
                                   "#[test]\nfn plain() {\n    step(1);\n}\n")
            write("orphan_tests.rs", "#[test]\nfn orphan() {\n    step(1);\n}\n")

            def commit():
                git("add", ".")
                git("-c", "user.name=CI", "-c", "user.email=ci@example.test", "commit", "-qm", "test")
            commit()
            for path in paths:
                file = Path(directory, path)
                file.write_text(file.read_text().replace("step(1)", "step(2)"))
            commit()
            changed, outside = selection.changed_runtime_tests("HEAD^", paths)
            selected = sorted(name for names in changed.values() for name in names)
            self.assertEqual(selected, ["orphan", "plain", "unix_only"])
            self.assertEqual(outside, ["feature_gated", "windows_only"])
            self.assertEqual(selection.runtime_changed_tests("HEAD^", paths), changed)
            output = io.StringIO()
            with patch.dict(os.environ, GITHUB_EVENT_NAME="pull_request", CI_FORCE_FULL="false",
                            GITHUB_OUTPUT="", GITHUB_STEP_SUMMARY=""), redirect_stdout(output):
                selection.plan("HEAD^")
            lines = output.getvalue().splitlines()
            self.assertIn("::notice::Edited tests that no Linux lib shard compiles by cfg (feature, "
                          "platform or unknown gate) are not selected: feature_gated, windows_only",
                          lines)
            plan = dict(line.split("=", 1) for line in lines if not line.startswith("::"))
            self.assertEqual({name for names in json.loads(plan["runtime_changed_tests"]).values()
                              for name in names}, {"orphan", "plain", "unix_only"})

    def test_scheduled_coverage_requires_all_rust_jobs_on_same_sha(self):
        runs = {"workflow_runs": [{"id": 3, "head_sha": "other"},
                                  {"id": 2, "head_sha": "head"}, {"id": 1, "head_sha": "head"}]}
        jobs = [{"name": f"Rust Test ({name})", "conclusion": "success"}
                for name in selection.RUST_TEST_SHARDS]
        jobs.append({"name": "Rust Concurrent", "conclusion": "success"})
        for conclusion in ("success", "failure", "skipped"):
            jobs[-1]["conclusion"] = conclusion
            payloads = [runs, {"jobs": []}, {"jobs": jobs}]
            with patch.dict(os.environ, GITHUB_REPOSITORY="org/repo", GITHUB_SHA="head"), \
                 patch.object(selection.subprocess, "check_output", side_effect=list(map(json.dumps, payloads))):
                self.assertEqual(selection.scheduled_coverage(), conclusion == "success")

    def test_explicit_full_overrides_an_isolated_test_plan(self):
        paths = ["crates/holon-runtime/src/runtime/tests/scheduler.rs"]
        output = io.StringIO()
        with patch.dict(os.environ, GITHUB_EVENT_NAME="pull_request", CI_FORCE_FULL="true",
                        GITHUB_OUTPUT="", GITHUB_STEP_SUMMARY=""), \
             patch.object(selection, "changed_paths", return_value=paths), redirect_stdout(output):
            selection.plan("HEAD")
        plan = dict(line.split("=", 1) for line in output.getvalue().splitlines())
        self.assertEqual(json.loads(plan["runtime_core_groups"]), [])
        self.assertEqual(json.loads(plan["runtime_test_groups"]), list("abcde"))
        self.assertEqual(json.loads(plan["rust_test_shards"]), list(selection.RUST_TEST_SHARDS))
        self.assertNotIn("runtime_changed_tests", plan)

    def test_schedule_lookup_failure_runs_full(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory, "outputs")
            with patch.dict(os.environ, GITHUB_OUTPUT=str(output)), \
                 patch.object(selection, "scheduled_coverage", side_effect=OSError), \
                 redirect_stdout(io.StringIO()):
                selection.scheduled()
            self.assertEqual(output.read_text(), "rust_sweep=true\n")

    def test_production_edits_do_not_pick_adjacent_tests(self):
        source = """fn production() {}
#[test]
fn first() {}
fn helper() {}
#[tokio::test(flavor = "current_thread")]
async fn second() {
    check();
}
"""
        diff = "@@ -1 +1 @@\n@@ -4 +4 @@"
        self.assertEqual(list(selection.changed_test_functions(source, diff)), [])
        self.assertEqual(list(selection.changed_test_functions(source, "@@ -7 +7 @@")),
                         [("second", [])])

    def test_function_gates_name_the_groups_an_edited_test_compiles_into(self):
        source = """#[cfg(holon_lib_test_shard = "d")]
/// A doc comment may sit between the gate and the test attribute.
#[tokio::test]
async fn before() {}
#[test]
#[cfg(all(test, holon_lib_test_shard = "e", unix))]
fn after() {}
// A gate may follow an ordinary comment.
#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
#[test]
fn compact_same_letter() {}
#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[test]
fn compact_other_letter() {}
#[cfg(not(holon_lib_test_shard = "d"))]
#[test]
fn elsewhere() {}
#[cfg(holon_lib_test_shard = "x")]
#[test]
fn unknown_group() {}
#[test]
fn ungated() {}
#[cfg(unix)]
#[test]
fn unix_only() {}
#[allow(unused)]
fn helper() {}
#[cfg(all(holon_lib_test_shard = "d", feature = "recovery-acceptance"))]
#[test]
fn feature_gated() {}
#[cfg(windows)]
#[test]
fn windows_only() {}
"""
        rest, every = selection.ALL_GROUPS - {"d"}, selection.ALL_GROUPS
        self.assertEqual(list(selection.changed_test_functions(source, "@@ -1,33 +1,33 @@")), [
            ("before", [{"d"}]), ("after", [{"e"}]),
            ("compact_same_letter", [{"a"}]), ("compact_other_letter", [{"d"}]), ("elsewhere", [rest]),
            ("unknown_group", [set()]), ("ungated", []), ("unix_only", [every]),
            ("feature_gated", [set()]), ("windows_only", [None]),
        ])
        for cfg, groups in (("all(test, holon_lib_test_shard = \"e\", unix)", {"e"}),
                            ("any(holon_lib_test_shard = \"a\", feature = \"x\")", {"a"}),
                            ("holon_lib_test_shard = \"core-b\"", set()),
                            ("all(unix, miri)", None), ("all(test,)", None), ("test)", None)):
            with self.subTest(cfg=cfg):
                self.assertEqual(selection.cfg_groups(cfg), groups)

    def test_feature_check_scope(self):
        for paths in ([], ["Cargo.lock"], ["crates/holon-runtime/Cargo.toml"],
                      ["scripts/ci_rust_selection.py"], [".github/workflows/ci.yml"]):
            self.assertTrue(all(selection.build_checks(paths).values()))
        with patch.dict(os.environ, CI_FORCE_FULL="true"):
            self.assertTrue(all(selection.build_checks(["src/cli.rs"]).values()))
        self.assertFalse(any(selection.build_checks(["crates/holon-runtime/src/runtime/acp.rs"]).values()))
        for path, key in (
            ("crates/decision-core/src/lib.rs", "check_onnx"),
            ("crates/decision-local-onnx/src/lib.rs", "check_onnx"),
            ("crates/holon-runtime/src/runtime/recovery_acceptance.rs", "check_recovery"),
            ("crates/holon-runtime/src/runtime_db/task_result_settlement.rs", "check_recovery"),
        ):
            flags = selection.build_checks([path])
            self.assertEqual([name for name, enabled in flags.items() if enabled], [key])

    def test_every_feature_gate_in_the_runtime_is_covered(self):
        for file in (selection.ROOT / "crates/holon-runtime/src").rglob("*.rs"):
            source = file.read_text(encoding="utf-8")
            for feature, key in (("local-onnx", "check_onnx"), ("recovery-acceptance", "check_recovery")):
                if f'feature = "{feature}"' in source:
                    path = file.relative_to(selection.ROOT).as_posix()
                    self.assertTrue(selection.build_checks([path])[key], path)

    def test_only_pr_plan_exports_core_groups(self):
        paths = ["crates/holon-runtime/src/runtime/agent_summary_read.rs"]
        for event in ("pull_request", "push", "schedule", "workflow_dispatch"):
            with self.subTest(event=event), tempfile.TemporaryDirectory() as directory:
                output = Path(directory, "outputs")
                summary = Path(directory, "summary")
                with patch.dict(os.environ, GITHUB_EVENT_NAME=event, GITHUB_OUTPUT=str(output),
                                GITHUB_STEP_SUMMARY=str(summary)), \
                        patch.object(selection, "changed_paths", return_value=paths), \
                        patch.object(selection, "reverse_dependencies", return_value=self.graph), \
                        redirect_stdout(io.StringIO()):
                    selection.plan("HEAD")
                actual = dict(line.split("=", 1) for line in output.read_text().splitlines())
                if event == "pull_request":
                    self.assertEqual(json.loads(actual.pop("runtime_core_groups")), list("abcde"))
                    self.assertEqual(json.loads(actual.pop("runtime_changed_tests")), {})
                self.assertEqual({key: json.loads(value) for key, value in actual.items()},
                                 self.plan(*paths))
                if event == "pull_request":
                    self.assertIn("| lib-b | b | core |", summary.read_text())
                    self.assertIn("| lib-a | a | core |", summary.read_text())
                else:
                    self.assertFalse(summary.exists())

    def test_golden_db_gate_paths_run_the_full_test_shard_set(self):
        # #4716: PRs touching the migration chain, the runtime_db, or the
        # host startup-recovery surface must run the golden-db replay gate,
        # which lives in the root integration-test misc shard.
        for path in (
            "crates/holon-storage/src/migrations.rs",
            "crates/holon-runtime/src/runtime_db/mod.rs",
            "crates/holon-runtime/src/runtime_db/transitions.rs",
            "crates/holon-runtime/src/host.rs",
            "crates/holon-runtime/src/host/quarantine.rs",
            "tests/golden_db_recovery.rs",
            "tests/fixtures/golden_db/manifest.json",
        ):
            with self.subTest(path=path):
                plan = self.plan(path)
                self.assertTrue(plan["root"])
                self.assertFalse(plan["cli_only"])
                self.assertFalse(plan["runtime_tests_only"])
                self.assertIn("misc", plan["rust_test_shards"])
                expected = list(selection.RUST_TEST_SHARDS)
                if path in ("src/main.rs", "tests/golden_db_recovery.rs"):
                    expected.remove("crates")
                self.assertEqual(plan["rust_test_shards"], expected)

    def test_dev_only_consumer_is_a_terminal_edge(self):
        graph = (
            {"holon-client": {"holon-tui"}, "holon-tui": {"holon"}},
            {"holon-provider": {"holon-client"}},
        )
        plan = selection.select(
            ["crates/holon-provider/src/lib.rs"], self.manifests, lambda: graph
        )
        self.assertEqual(plan, (False, ["holon-client", "holon-provider"], False))

    def test_mixed_changes_and_exported_test_support(self):
        self.assertEqual(
            self.select(
                "crates/holon-tui/src/tui/composer/tests.rs",
                "crates/holon-github/src/lib.rs",
            ),
            (True, ["holon-agent-templates", "holon-github", "holon-http-api", "holon-tui"], False),
        )
        provider = "crates/holon-provider/src/provider/"
        self.assertEqual(self.select(provider + "test_support.rs"),
                         self.select(provider + "mod.rs"))

    def test_root_integration_test_does_not_select_standalone_crates(self):
        self.assertEqual(self.select("tests/scripted_agent_provider.rs"), (True, [], False))

    def test_mixed_runtime_pr_selects_the_changed_crate_and_consumers(self):
        # Changed path list from PR #4321.
        self.assertEqual(
            self.select(
                "crates/holon-memory-index/src/projection.rs",
                "docs/rfcs/runtime-ref-resolution-and-memory-get.md",
                "src/memory/index.rs",
                "src/memory/mod.rs",
                "src/runtime/lifecycle.rs",
                "src/runtime/tests/input_consumption_budget.rs",
                "src/storage/mod.rs",
                "src/tool/host/memory_get.rs",
                "tests/scripted_agent_provider.rs",
            ),
            (True, ["holon-http-api", "holon-memory-index"], False),
        )

    def test_website_markdown_preserves_acp_dependency_selection(self):
        # PR #5295 includes both language versions of the configuration guide.
        rust = ("crates/holon-config/src/file.rs", "crates/holon-config/src/schema/acp.rs",
                "crates/holon-runtime/src/runtime/acp.rs")
        plan = self.plan(*rust)
        self.assertIn("holon-config", plan["crates"])
        self.assertNotEqual(plan["crates"], sorted(self.manifests))
        self.assertEqual(self.plan(*rust, "docs/website/reference/configuration.md",
                                   "docs/website/zh-CN/reference/configuration.md"), plan)

    def test_web_sources_preserve_web_checks_and_narrow_rust_owners(self):
        web = "web-gui/app/src/app/App.tsx"
        isolated = "crates/holon-tui/src/tui/composer/tests.rs"
        runtime = "crates/holon-runtime/src/runtime/tests/scheduler.rs"
        mixed = self.plan(isolated, web)
        self.assertEqual(mixed["crates"], ["holon-tui"])
        self.assertFalse(mixed["crate_tests_only"])
        self.assertFalse(self.plan(runtime, web)["crate_tests_only"])
        self.assertEqual(self.plan(runtime, web)["runtime_test_groups"], ["a"])
        self.assertEqual(self.plan("src/cli.rs", web, "docs/testing/README.md"),
                         self.plan("src/cli.rs"))

    def test_embedded_event_contract_keeps_its_rust_test(self):
        path = "web-gui/app/src/runtime/session-events.ts"
        plan = self.plan(path)
        self.assertEqual(plan["runtime_test_groups"], ["c"])
        self.assertEqual(plan["rust_test_shards"], ["lib-a"])
        self.assertFalse(plan["crate_tests_only"])
        self.assertEqual(selection.runtime_changed_tests("HEAD", [path]),
                         {"c": ["web_gui_supports_current_runtime_event_contract"]})
        self.assertIn("c", self.plan(path, "src/cli.rs")["runtime_test_groups"])

    def test_rfc_does_not_change_isolated_test_selection(self):
        rfc = "docs/rfcs/tui-command-surface.md"
        tui_test = "crates/holon-tui/src/tui/composer/tests.rs"
        self.assertEqual(self.select(rfc), (False, [], False))
        self.assertEqual(self.select(rfc, tui_test), (False, ["holon-tui"], True))
        self.assertEqual(
            self.select(rfc, tui_test, "tests/scripted_agent_provider.rs"),
            (True, ["holon-tui"], False),
        )

    def test_root_snapshot_changes_preserve_affected_crate_selection(self):
        for path in selection.ROOT_SNAPSHOTS:
            with self.subTest(path=path):
                self.assertEqual(self.select(path), (True, [], False))
                self.assertIn("cli", self.plan(path)["rust_test_shards"])
                self.assertNotIn("crates", self.plan(path)["rust_test_shards"])
        self.assertEqual(self.select(
            "crates/holon-runtime/src/runtime.rs", "docs/website/reference/openapi.json",
            "tests/snapshots/http_route_inventory.json", "web-gui/app/src/runtime/generated/openapi.ts",
        ), (True, ["holon-http-api"], False))
        self.assertEqual(self.select(
            "tests/snapshots/cli_command_tree.json", "crates/holon-tui/src/tests.rs",
        ), (True, ["holon-tui"], False))
        self.assertEqual(self.select(
            "docs/website/reference/openapi.json", "tests/fixtures/client-wire/status.json",
        ), (True, None, False))

    def test_unclassified_paths_and_package_metadata_run_the_full_suite(self):
        for paths in (
            (),
            ("Cargo.lock",),
            ("crates/holon-tui/Cargo.toml",),
            ("tests/fixtures/client-wire/status.json",),
            ("tests/common/mod.rs",),
            ("tests/test_ci_rust_selection.py",),
            ("docs/website/reference/unknown.json",),
            ("tests/snapshots/unknown.json",),
            ("docs/website/assets/logo.png",),
            ("web-gui/app/dist/index.html",),
            ("web-gui/app/src/runtime/fixture.json",),
            ("crates/deleted-crate/src/lib.rs",),
            (".github/workflows/ci.yml", "crates/holon-tui/src/tui/composer/tests.rs"),
        ):
            with self.subTest(paths=paths):
                self.assertEqual(self.select(*paths), (True, None, False))

    def test_git_move_includes_both_owners(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(selection, "ROOT", Path(directory)):
            def git(*args):
                return run(["git", *args], cwd=directory, check=True, capture_output=True, text=True)

            git("init", "-q")
            git("config", "commit.gpgsign", "false")
            file = Path(directory, "crates/holon-provider/src/lib.rs")
            file.parent.mkdir(parents=True)
            file.write_text("pub const VALUE: u64 = 1;")
            git("add", ".")
            git("-c", "user.name=CI", "-c", "user.email=ci@example.test", "commit", "-qm", "base")
            dest = Path(directory, "crates/holon-tui/tests/moved.rs")
            dest.parent.mkdir(parents=True)
            file.rename(dest)
            git("add", "--all")
            git("-c", "user.name=CI", "-c", "user.email=ci@example.test", "commit", "-qm", "move")
            self.assertEqual(
                set(selection.changed_paths("HEAD^1")),
                {"crates/holon-provider/src/lib.rs", "crates/holon-tui/tests/moved.rs"},
            )

    def test_missing_diff_and_graph_failure_fall_back(self):
        for patched, opts in (
            ("changed_paths", {"side_effect": OSError}),
            ("reverse_dependencies", {"side_effect": KeyError}),
        ):
            with self.subTest(patched=patched), tempfile.TemporaryDirectory() as directory:
                output = Path(directory, "outputs")
                with patch.dict("os.environ", GITHUB_OUTPUT=str(output)):
                    with patch.object(
                        selection, "changed_paths", return_value=["crates/holon-tui/src/lib.rs"]
                    ), patch.object(selection, patched, **opts), redirect_stdout(io.StringIO()):
                        selection.plan("HEAD")
                plan = {key: json.loads(value) for key, value in (
                    line.split("=", 1) for line in output.read_text().splitlines()
                )}
                self.assertEqual(plan.pop("runtime_core_groups", []), [])
                self.assertEqual(plan, self.plan())
                self.assertTrue(plan["root"])
                self.assertIsNone(plan["crates"])
                self.assertEqual(plan["runtime_test_groups"], list("abcde"))


class CrateRunnerTests(unittest.TestCase):
    def test_local_default_covers_all_manifests_and_ignores_ci_selection(self):
        names = sorted(path.parent.name for path in selection.ROOT.glob("crates/*/Cargo.toml"))
        with patch.dict(
            os.environ, RUST_CRATE_SELECTION='["holon-inbox"]',
            CI_RUNTIME_TEST_GROUPS='["a"]', CI_RUNTIME_TESTS_ONLY="false",
        ), patch.object(selection.subprocess, "run") as cargo, redirect_stdout(io.StringIO()):
            selection.run_local_crates(None)

        calls = iter(cargo.call_args_list)
        for name in names:
            if name == "holon-runtime":
                for shard in ("lib-a", "lib-b"):
                    call = next(calls)
                    self.assertEqual(call.args[0], [sys.executable, "scripts/ci_test_shards.py", "run", shard])
                    self.assertEqual(call.kwargs["env"]["CI_RUNTIME_TESTS_ONLY"], "true")
                    self.assertNotIn("CI_RUNTIME_TEST_GROUPS", call.kwargs["env"])
                    self.assertEqual(call.kwargs["env"]["CARGO_BUILD_JOBS"], "2")
                    self.assertTrue(call.kwargs["check"])
                continue
            expected = ["cargo", "test", "--manifest-path", f"crates/{name}/Cargo.toml", "--locked"]
            if name == "holon-domain":
                expected += ["--features", "error-sanitization"]
            call = next(calls)
            self.assertEqual(call.args[0], expected)
            self.assertTrue(call.kwargs["check"])
        self.assertIn("holon-runtime", names)
        self.assertIn("decision-local-onnx", names)
        self.assertIsNone(next(calls, None))

    def test_new_manifest_is_picked_up_without_registration(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = root / "crates/new-crate/Cargo.toml"
            manifest.parent.mkdir(parents=True)
            manifest.touch()
            with patch.object(selection, "ROOT", root), patch.object(
                selection.subprocess, "run"
            ) as cargo, redirect_stdout(io.StringIO()):
                selection.run_local_crates(None)
            cargo.assert_called_once_with(
                ["cargo", "test", "--manifest-path", "crates/new-crate/Cargo.toml", "--locked"],
                check=True, cwd=root,
            )

    def test_github_runner_retains_modes_selection_and_default_exceptions(self):
        for mode, value, names in (
            ("check", "", sorted(set(selection.crate_manifests()) - {"holon-runtime"})),
            ("test", '["holon-inbox", "holon-domain"]', ["holon-inbox", "holon-domain"]),
            ("test", "[]", []),
        ):
            with self.subTest(mode=mode, selection=value), patch.dict(
                os.environ, RUST_CRATE_SELECTION=value
            ), patch.object(selection.subprocess, "run") as cargo:
                selection.run_crates(mode)
                self.assertEqual(cargo.call_count, len(names))
                for call, name in zip(cargo.call_args_list, names):
                    expected = ["cargo", mode, "--manifest-path", f"crates/{name}/Cargo.toml", "--locked"]
                    if name == "holon-domain":
                        expected += ["--features", "error-sanitization"]
                    self.assertEqual(call.args[0], expected)

    def test_make_filter_and_failure_propagation(self):
        with tempfile.TemporaryDirectory() as directory:
            cargo = Path(directory, "cargo")
            cargo.write_text('#!/bin/sh\nprintf "stub cargo: %s\\n" "$3"\nexit "${STUB_CARGO_STATUS:-0}"\n')
            cargo.chmod(0o755)
            cases = (
                ("holon-inbox", ["holon-inbox"], 0, None),
                ("holon-http-api holon-inbox holon-http-api", ["holon-http-api", "holon-inbox"], 0, None),
                ("", [], 0, "CRATES is empty"),
                ("   ", [], 0, "CRATES is empty"),
                ("holon-inbox holon-http", [], 0, "unknown crate(s) in CRATES: holon-http"),
                ("holon-inbox", ["holon-inbox"], 7, "holon-inbox (cargo test):"),
            )
            for value, names, status, error in cases:
                with self.subTest(crates=value, status=status):
                    result = run(
                        ["make", "test-crates", f"CRATES={value}"], cwd=selection.ROOT,
                        env={**os.environ, "PATH": f"{directory}{os.pathsep}{os.environ['PATH']}",
                             "STUB_CARGO_STATUS": str(status)},
                        capture_output=True, text=True, check=False,
                    )
                    self.assertEqual(
                        [line for line in result.stdout.splitlines() if line.startswith("stub cargo:")],
                        [f"stub cargo: crates/{name}/Cargo.toml" for name in names],
                    )
                    if error:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn(error, result.stderr)
                    else:
                        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
