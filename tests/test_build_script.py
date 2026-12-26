"""Exercise the real build script through Cargo, including linked worktrees."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


BUILD_SCRIPT = Path(__file__).resolve().parent.parent / "build.rs"


class BuildScriptTests(unittest.TestCase):
    def test_full_build_stages_large_targets_and_keeps_all_targets(self):
        makefile = (BUILD_SCRIPT.parent / "Makefile").read_text()
        recipe = makefile.split("\nbuild:", 1)[1].split("\n\n", 1)[0]
        self.assertEqual(
            [line.strip() for line in recipe.splitlines() if line.startswith("\t")],
            [
                "cargo build --lib",
                'CARGO_TARGET_DIR="$(abspath $(or $(CARGO_TARGET_DIR),target))" '
                "cargo test --locked --manifest-path crates/holon-runtime/Cargo.toml --lib --no-run",
                "cargo build --all-targets",
            ],
        )

    def command(self, directory, *args, env=None):
        return subprocess.run(
            args, cwd=directory, env=env, check=True, text=True,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        ).stdout

    def fixture(self, directory):
        (directory / "src").mkdir()
        (directory / "Cargo.toml").write_text(
            '[package]\nname = "holon-build-script-fixture"\n'
            'version = "0.1.0"\nedition = "2021"\n'
        )
        (directory / "src/lib.rs").write_text("pub fn fixture() {}\n")
        shutil.copyfile(BUILD_SCRIPT, directory / "build.rs")

    def git(self, directory, *args):
        return self.command(
            directory, "git", "-c", "user.name=Fixture",
            "-c", "user.email=fixture@example.invalid", *args,
        )

    def fixture_env(self, directory, **extra):
        env = dict(os.environ)
        env["CARGO_TARGET_DIR"] = str(directory / "target")
        env.pop("HOLON_LIB_TEST_SHARD", None)
        env.pop("HOLON_PKG_VERSION_OVERRIDE", None)
        env.update(extra)
        return env

    def build_script_output(self, directory, env):
        """Build the fixture and return its build script output file and lines."""
        built = self.command(
            directory, "cargo", "build", "--offline", "--lib",
            "--message-format=json", env=env,
        )
        messages = [json.loads(line) for line in built.splitlines() if line.startswith("{")]
        scripts = [message for message in messages if message["reason"] == "build-script-executed"]
        self.assertEqual(len(scripts), 1, built)
        build_directory = Path(scripts[0]["out_dir"]).parent
        # Cargo 1.100 moved the captured directives from output to run/stdout.
        outputs = [
            path for path in (build_directory / "output", build_directory / "run/stdout")
            if path.is_file()
        ]
        self.assertEqual(len(outputs), 1, f"Build script output in {build_directory}: {built}")
        return outputs[0], outputs[0].read_text().splitlines()

    def assert_cached(self, directory, has_git):
        env = self.fixture_env(directory)
        output, lines = self.build_script_output(directory, env)
        watched = [
            line.split("=", 1)[1] for line in lines
            if line.startswith("cargo:rerun-if-changed=")
        ]
        self.assertIn("build.rs", watched)
        self.assertTrue(all((directory / path).exists() for path in watched))
        if has_git:
            head_path = self.git(directory, "rev-parse", "--git-path", "HEAD").strip()
            expected_watched = ["build.rs", head_path]
            reference = self.git(directory, "rev-parse", "--symbolic-full-name", "HEAD").strip()
            if reference != "HEAD":
                path = self.git(directory, "rev-parse", "--git-path", reference).strip()
                if not (directory / path).exists():
                    packed = self.git(directory, "rev-parse", "--git-path", "packed-refs").strip()
                    expected_watched.append(packed)
                    parent = Path(path).parent
                    while not (directory / parent).is_dir():
                        parent = parent.parent
                    expected_watched.append(str(parent))
                else:
                    expected_watched.append(path)
            self.assertEqual(watched, expected_watched)
            self.assertIn(
                f"cargo:rustc-env=HOLON_VERSION=0.1.0 "
                f"({self.git(directory, 'rev-parse', '--short', 'HEAD').strip()})",
                lines,
            )
        else:
            self.assertEqual(watched, ["build.rs"])
        timestamp = output.stat().st_mtime_ns
        repeated = self.command(
            directory, "cargo", "build", "--offline", "--lib", "-vv", env=env,
        )
        self.assertEqual(output.stat().st_mtime_ns, timestamp, repeated)
        self.command(
            directory, "cargo", "test", "--offline", "--lib", "--no-run", env=env,
        )
        repeated = self.command(
            directory, "cargo", "test", "--offline", "--lib", "--", "--list", env=env,
        )
        self.assertNotIn("Compiling holon-build-script-fixture", repeated)
        if has_git:
            self.git(
                directory, "update-ref", "refs/remotes/origin/unrelated",
                self.git(directory, "rev-parse", "HEAD").strip(),
            )
            repeated = self.command(
                directory, "cargo", "test", "--offline", "--lib",
                "--", "--list", env=env,
            )
            self.assertEqual(output.stat().st_mtime_ns, timestamp, repeated)
            self.assertNotIn("Compiling holon-build-script-fixture", repeated)
            self.git(directory, "commit", "--allow-empty", "-m", "advance HEAD")
            self.command(directory, "cargo", "build", "--offline", "--lib", env=env)
            self.assertIn(
                f"cargo:rustc-env=HOLON_VERSION=0.1.0 "
                f"({self.git(directory, 'rev-parse', '--short', 'HEAD').strip()})",
                output.read_text().splitlines(),
            )

    def test_canonical_and_linked_worktree_cache_and_head_changes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            repository = root / "repository"
            repository.mkdir()
            self.fixture(repository)
            (repository / ".gitignore").write_text("/target/\n/Cargo.lock\n")
            self.git(repository, "init")
            self.git(repository, "add", ".")
            self.git(repository, "commit", "-m", "fixture")
            self.git(repository, "pack-refs", "--all")
            self.assert_cached(repository, has_git=True)
            worktree = root / "linked"
            self.git(repository, "worktree", "add", "-b", "linked-fixture", str(worktree))
            self.assert_cached(worktree, has_git=True)
            self.git(worktree, "checkout", "--detach")
            self.assert_cached(worktree, has_git=True)

    def test_source_archive_without_git_is_cached(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            self.fixture(directory)
            self.assert_cached(directory, has_git=False)

    def test_pkg_version_override_sets_reported_version(self):
        # Every row rebuilds the same fixture in the same build directory, so a
        # row also proves that the previous override left no stale value behind.
        # None leaves HOLON_PKG_VERSION_OVERRIDE unset.
        cases = [
            (None, "0.1.0"),
            ("0.2.0-beta.20261226", "0.2.0-beta.20261226"),
            ("v0.2.0-beta.20261226", "0.2.0-beta.20261226"),
            ("  v0.2.0-beta.20261226\n", "0.2.0-beta.20261226"),
            ("", "0.1.0"),
            ("   ", "0.1.0"),
            ("v0.3.0-beta.20270101", "0.3.0-beta.20270101"),
            (None, "0.1.0"),
        ]
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            self.fixture(directory)
            for override, expected in cases:
                with self.subTest(override=override):
                    env = self.fixture_env(directory)
                    if override is not None:
                        env["HOLON_PKG_VERSION_OVERRIDE"] = override
                    _, lines = self.build_script_output(directory, env)
                    # Drop the git build suffix so the check holds with or without git.
                    reported = [
                        line.split(" (", 1)[0]
                        for line in lines
                        if line.startswith("cargo:rustc-env=HOLON_VERSION=")
                    ]
                    self.assertEqual(
                        reported, [f"cargo:rustc-env=HOLON_VERSION={expected}"], lines
                    )
