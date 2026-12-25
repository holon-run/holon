"""Rust test file conventions and conservative runtime module ownership."""

import re
import subprocess
from collections import Counter, defaultdict
from pathlib import PurePosixPath


def test_file(path):
    if path.parts[0] == "tests":
        return True
    if path.parts[0] != "src":
        return False
    return any(part == "tests" or part.endswith("_tests") for part in path.parts[:-1]) or (
        path.suffix == ".rs" and (path.stem == "tests" or path.stem.endswith("_tests"))
    )


# Ignore examples in strings, comments and doc comments. Keep offsets intact for diagnostics.
LITERALS = re.compile(
    r'//[^\n]*|/\*.*?\*/|(?:b|c)?r(?P<hashes>#*)".*?"(?P=hashes)|'
    r"'(?:\\.|[^'\n\\])'" r'|"(?:\\.|[^"\\])*"', re.S,
)
TEST = re.compile(
    r'\bmod\s+(?P<module>tests|\w+_tests)\s*\{|'
    r'#\s*\[\s*(?:tokio\s*::\s*)?test\s*(?:\([^\]]*\))?\s*\]\s*'
    r'(?:#\s*\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(?P<function>\w+)'
)


def mask_literals(source):
    return LITERALS.sub(lambda m: " " * len(m[0]), source)


def inline_tests(source):
    stripped = mask_literals(source)
    for match in TEST.finditer(stripped):
        name = (f"module {match['module']}" if match['module']
                else f"test {match['function']}")
        yield name, source.count("\n", 0, match.start()) + 1


def check_layout(root, base):
    """Compare names with multiplicity so existing inline tests can be edited in place."""
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=root).decode()

    diff = git("diff", "--no-renames", "--name-status", "-z", "--diff-filter=AM",
               base, "HEAD", "--", "src", "crates")
    fields = iter(diff.split("\0")[:-1])
    errors = []
    for status, filename in zip(fields, fields):
        path = PurePosixPath(filename)
        if path.parts[0] == "crates":
            path = PurePosixPath(*path.parts[2:])
        if path.suffix != ".rs" or path.parts[0] != "src" or test_file(path):
            continue
        tests = list(inline_tests(git("show", f"HEAD:{filename}")))
        if not tests:
            continue
        old = git("show", f"{base}:{filename}") if status == "M" else ""
        remaining = Counter(name for name, _ in inline_tests(old))
        for name, line in tests:
            if remaining[name]:
                remaining[name] -= 1
            else:
                errors.append(f"{filename}:{line}: move new {name} to tests.rs or *_tests.rs")
    if errors:
        raise SystemExit("\n".join(errors) + "\nSee docs/testing/README.md#rust-test-files")


# Only follow ordinary external modules and literal local #[path] overrides.
MODULE = re.compile(
    r'(?m)^(?P<attrs>(?:#\[[^\]]+\]\s*)*)'
    r'(?:pub(?:\([^)]*\))? )?mod (?P<name>\w+);[ \t]*$'
)


def module_parents(src):
    """Follow external modules from lib.rs. An alias need not resemble its filename."""
    parents = defaultdict(list)
    pending = [(src / "lib.rs", src)]
    visited = set()
    while pending:
        parent, directory = pending.pop()
        if parent in visited or not parent.is_file() or parent.resolve() != parent:
            continue
        visited.add(parent)
        body = parent.read_text(encoding="utf-8")
        if "mod " not in body and "include!" not in body:
            continue
        code = mask_literals(body)
        for match in MODULE.finditer(body):
            if code[match.start("name")] == " ":
                continue
            attrs = match["attrs"]
            override = re.search(r'#\[path\s*=\s*"([^"]+)"\]', attrs)
            if override:
                target = (parent.parent / override[1]).resolve()
                if not target.is_relative_to(src):
                    continue
                # A path-loaded file resolves its own children beside that file.
                child_dir = target.parent
            elif "path" in attrs:
                continue
            else:
                child_dir = directory / match["name"]
                target = child_dir.with_suffix(".rs")
                if not target.is_file():
                    target = child_dir / "mod.rs"
            parents[target].append((parent, attrs))
            pending.append((target, child_dir))
        # A file spliced into another scope cannot be attributed by a mod declaration.
        for match in re.finditer(r'\binclude!\s*\(\s*"([^"]+)"', body):
            if code[match.start()] != " ":
                parents[(parent.parent / match[1]).resolve()].append(None)
    return parents


def runtime_group(source, src, core_by_group, parents):
    """Require both a test gate and a single shard along one module chain."""
    if not source.is_file() or source.name == "mod.rs":
        return None
    gates = {}
    for group, core in core_by_group.items():
        full = f'holon_lib_test_shard="{group}"'
        for gate in (full, f'any({full},holon_lib_test_shard="{core}")'):
            gates[f"cfg({gate})"] = (group, False)
            gates[f"cfg(all(test,{gate}))"] = (group, True)

    owner = None
    test = False
    seen = set()
    while source != src / "lib.rs":
        edges = parents.get(source, ())
        if len(edges) != 1 or edges[0] is None or source in seen:
            return None
        seen.add(source)
        source, attrs = edges[0]
        for attr in re.findall(r'#\[([^\]]+)\]', attrs):
            cfg = re.sub(r'\s+', '', attr)
            if cfg == "cfg(test)":
                test = True
            elif re.fullmatch(r'cfg\(any\(test,feature="[^"]+"\)\)', cfg):
                # Active for every test build, but cannot establish test-only ownership.
                continue
            elif cfg in gates:
                group, gated = gates[cfg]
                if owner and group != owner:
                    return None
                owner = group
                test |= gated
            elif cfg.startswith("cfg"):
                return None
    return owner if test else None
