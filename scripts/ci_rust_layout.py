"""Rust test file conventions and conservative runtime module ownership."""

import re
import subprocess
from collections import Counter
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


def parent_module(source, src):
    """Find one unambiguous edge in the Rust module tree."""
    module = source.parent if source.name == "mod.rs" else source.with_suffix("")
    directory = module.parent
    parents = [directory / "mod.rs", directory.with_suffix(".rs")]
    if directory == src:
        parents = [src / "lib.rs"]
    if module.name.endswith("_tests") and module.name != "_tests":
        parents.append(directory / (module.name.removesuffix("_tests") + ".rs"))
    found = []
    for parent in parents:
        if not parent.is_file():
            continue
        body = parent.read_text(encoding="utf-8")
        code = mask_literals(body)
        for match in MODULE.finditer(body):
            if code[match.start("name")] == " ":
                continue
            attrs = match["attrs"]
            override = re.search(r'#\[path\s*=\s*"([^"]+)"\]', attrs)
            if override:
                target = parent.parent / override[1]
            elif "path" in attrs:
                continue
            else:
                if match["name"] != module.name:
                    continue
                target = source
                if parent.parent == directory and parent.name not in ("mod.rs", "lib.rs"):
                    continue
            if target == source:
                found.append((parent, attrs))
    return found[0] if len(found) == 1 else None


def runtime_group(source, src, core_by_group):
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
    while source != src / "lib.rs":
        edge = parent_module(source, src)
        if not edge:
            return None
        source, attrs = edge
        for attr in re.findall(r'#\[([^\]]+)\]', attrs):
            cfg = re.sub(r'\s+', '', attr)
            if cfg == "cfg(test)":
                test = True
            elif cfg in gates:
                group, gated = gates[cfg]
                if owner and group != owner:
                    return None
                owner = group
                test |= gated
            elif cfg.startswith("cfg"):
                return None
        if test and owner:
            return owner
    return None
