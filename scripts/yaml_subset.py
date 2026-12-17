#!/usr/bin/env python3
"""Parse the restricted YAML subset used by connector catalog files.

Connector manifests and checked-in API schemas must stay machine-checkable
without third-party dependencies. This module accepts only:

- block mappings (``key: value`` and nested indented mappings)
- block sequences (``- item`` with scalar or nested mapping items)
- plain, single-quoted, and double-quoted scalars
- comments starting with ``#`` at line start or after whitespace

It rejects flow collections, anchors, aliases, tags, block scalars, and
multi-document streams. All scalars are returned as strings; callers apply
their own type rules. Files that need richer YAML must not enter the catalog.
"""

from __future__ import annotations


class YamlError(ValueError):
    pass


def _strip_comment(line: str) -> str:
    quoted = None
    for index, character in enumerate(line):
        if quoted:
            if character == quoted:
                quoted = None
        elif character in "'\"":
            quoted = character
        elif character == "#" and (index == 0 or line[index - 1] in " \t"):
            return line[:index]
    return line


def _parse_scalar(raw: str) -> str:
    text = raw.strip()
    if not text:
        return ""
    if text in ("[]", "{}"):
        # Empty flow collections carry no data; allow them for natural YAML.
        return text
    if len(text) >= 2 and text[0] == text[-1] and text[0] in "'\"":
        body = text[1:-1]
        if text[0] == '"':
            out = []
            idx = 0
            while idx < len(body):
                ch = body[idx]
                if ch == "\\":
                    if idx + 1 >= len(body):
                        raise YamlError(f"dangling escape in double-quoted scalar: {raw}")
                    nxt = body[idx + 1]
                    if nxt in ('"', "\\"):
                        out.append(nxt)
                        idx += 2
                        continue
                    raise YamlError(f"unsupported escape sequence in double-quoted scalar: {raw}")
                if ch == '"':
                    raise YamlError(f"unescaped quote in double-quoted scalar: {raw}")
                out.append(ch)
                idx += 1
            return "".join(out)
        if "'" in body.replace("''", ""):
            raise YamlError(f"unescaped quote in single-quoted scalar: {raw}")
        return body.replace("''", "'")
    if text[0] in "'\"":
        raise YamlError(f"unterminated quoted scalar: {raw}")
    if any(ord(character) < 32 for character in text):
        raise YamlError(f"control character in scalar: {raw}")
    if ": " in text or text.endswith(":"):
        raise YamlError(f"unquoted scalar must not contain a mapping colon: {raw}")
    if ("[" in text or "{" in text) and text not in ("[]", "{}"):
        raise YamlError(f"flow collections are not supported: {raw}")
    return text


def _split_key(line: str, path: str):
    for index, character in enumerate(line):
        if character == ":" and (index + 1 == len(line) or line[index + 1] in " \t"):
            return line[:index].strip(), line[index + 1 :].strip()
    raise YamlError(f"{path}: expected 'key: value' mapping line, got: {line}")


def _looks_like_mapping(text: str) -> bool:
    if text and text[0] in "'\"":
        return False
    for index, character in enumerate(text):
        if character == ":" and (index + 1 == len(text) or text[index + 1] in " \t"):
            return True
    return False


def _has_unquoted_anchor(text: str) -> bool:
    for line in text.splitlines():
        content = _strip_comment(line)
        quoted = None
        escape = False
        for character in content:
            if quoted == '"':
                if escape:
                    escape = False
                elif character == "\\":
                    escape = True
                elif character == '"':
                    quoted = None
            elif quoted == "'":
                if character == "'":
                    quoted = None
            elif character in "'\"":
                quoted = character
            elif character == "&":
                return True
    return False


class _Parser:
    def __init__(self, lines):
        self.lines = lines
        self.index = 0

    def next_content(self):
        while self.index < len(self.lines):
            line = self.lines[self.index]
            content = _strip_comment(line).rstrip()
            if content.strip():
                return line, content
            self.index += 1
        return None, None

    def indent(self, content: str) -> int:
        return len(content) - len(content.lstrip(" "))

    def parse_block(self, minimum: int, path: str):
        line, content = self.next_content()
        if line is None:
            return None
        indent = self.indent(content)
        if indent < minimum:
            return None
        if content.lstrip().startswith("- "):
            return self.parse_sequence(indent, path)
        return self.parse_mapping(indent, path)

    def parse_sequence(self, indent: int, path: str):
        items = []
        while True:
            line, content = self.next_content()
            if line is None:
                return items
            current = self.indent(content)
            if current != indent or not content.lstrip().startswith("- "):
                if current >= indent:
                    raise YamlError(f"{path}: inconsistent sequence indentation at {line!r}")
                return items
            rest = content.lstrip()[1:].strip()
            self.index += 1
            if not rest:
                nested = self.parse_block(indent + 1, f"{path}[]")
                items.append(nested if nested is not None else "")
            elif _looks_like_mapping(rest):
                items.append(self.parse_inline_mapping(rest, indent, f"{path}[]"))
            else:
                items.append(_parse_scalar(rest))

    def parse_inline_mapping(self, first: str, indent: int, path: str):
        mapping = {}
        key, value = _split_key(first, path)
        # A `- key: ...` item's next key lines up with the first key,
        # not with the sequence marker.
        indent += 2
        mapping[key] = _parse_scalar(value) if value else (self.parse_block(indent + 1, f"{path}.{key}") or "")
        while True:
            line, content = self.next_content()
            if line is None:
                return mapping
            current = self.indent(content)
            if current != indent:
                if current > indent:
                    raise YamlError(f"{path}: unexpected indentation at {line!r}")
                return mapping
            if content.lstrip().startswith("- "):
                return mapping
            self.index += 1
            key, value = _split_key(content.strip(), f"{path}.?")
            if key in mapping:
                raise YamlError(f"{path}: duplicate mapping key")
            mapping[key] = _parse_scalar(value) if value else (self.parse_block(indent + 1, f"{path}.{key}") or "")
        return mapping

    def parse_mapping(self, indent: int, path: str):
        mapping = {}
        while True:
            line, content = self.next_content()
            if line is None:
                return mapping
            current = self.indent(content)
            if current != indent:
                if current > indent:
                    raise YamlError(f"{path}: unexpected indentation at {line!r}")
                return mapping
            if content.lstrip().startswith("- "):
                raise YamlError(f"{path}: mixed sequence and mapping at {line!r}")
            self.index += 1
            key, value = _split_key(content.strip(), f"{path}.?")
            if key in mapping:
                raise YamlError(f"{path}: duplicate mapping key")
            if value:
                mapping[key] = _parse_scalar(value)
            else:
                nested = self.parse_block(indent + 1, f"{path}.{key}")
                mapping[key] = nested if nested is not None else ""
        return mapping


def parse(text: str, source: str = "<yaml>") -> object:
    if "\t" in text:
        raise YamlError(f"{source}: tabs are not allowed in connector YAML")
    stripped = text.strip()
    if stripped.startswith("---"):
        raise YamlError(f"{source}: multi-document streams are not supported")
    if _has_unquoted_anchor(text):
        raise YamlError(f"{source}: anchors and aliases are not supported")
    parser = _Parser(text.splitlines())
    line, content = parser.next_content()
    if line is None:
        return None
    indent = parser.indent(content)
    return parser.parse_block(indent, source)


def parse_file(path) -> object:
    return parse(path.read_text(encoding="utf-8"), str(path))


def dump(value, indent: int = 0) -> str:
    """Render a value back into the same subset (for tests and diagnostics)."""
    prefix = " " * indent
    if isinstance(value, dict):
        lines = []
        for key, item in value.items():
            if isinstance(item, (dict, list)) and item:
                lines.append(f"{prefix}{key}:\n{dump(item, indent + 2)}")
            elif isinstance(item, (dict, list)):
                lines.append(f"{prefix}{key}:")
            else:
                lines.append(f'{prefix}{key}: {item if item != "" else chr(34) * 2}')
        return "\n".join(lines)
    if isinstance(value, list):
        lines = []
        for item in value:
            if isinstance(item, (dict, list)) and item:
                lines.append(f"{prefix}-\n{dump(item, indent + 2)}")
            elif isinstance(item, (dict, list)):
                lines.append(f"{prefix}-")
            else:
                lines.append(f"{prefix}- {item}")
        return "\n".join(lines)
    return f"{prefix}{value}"
