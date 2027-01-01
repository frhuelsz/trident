#!/usr/bin/env python3
"""Mechanical checks for the software factory's outcome-deciding rules.

The prose in factory-protocol states the rules; this script enforces the ones that decide an
outcome, so a violation fails instead of depending on an agent remembering the rule. Rules are
versioned (`--rules 1`) so that an older job can be re-validated without reinterpretation.

Subcommands (rules version 2; version 1 lacks `docs`, `redgreen`, `--item`, `--amendment` and
`--scope-commit`):

  outcome FILE [--spec SPEC] [--repo DIR]
      Validate the last outcome block in FILE: required fields and values, `breaks` on every
      blocking or major finding (an AC id that exists in SPEC, regression, introduced, design or
      convention:<rule>), and a test author's `reference_tests`, `paths` and `base_failures`.
      With --repo, each frozen item must exist exactly once, and a test-only item a frozen item
      uses must itself be frozen. Unknown fields are warnings, not errors.
  reference --reference COMMIT [--item FILE PATH ...] [--paths P ...] [--worktree] [--amendment]
      Fail if any reference test differs from COMMIT: in HEAD's tree, or with --worktree in the
      working tree. Trees are compared, not ancestry, so a rebase alone does not fail it. --paths
      files must match whole. --item names a Rust item by module path (tests::t, impl Foo::new),
      compared as tokens with its attributes and docs, so formatting does not count; a deleted,
      renamed or ambiguous item fails. With --amendment, a changed item passes when its oracle
      (attributes, docs, assertion macros in order, literals) is unchanged. Prints each item's
      hash, and warns about test-only code added to product files since COMMIT.
      --scope-commit C also fails if commit C changes lines outside the frozen items and --paths
      (an amendment commit holds nothing else).
  redgreen --reference COMMIT --item FILE PATH [...] [--paths P ...] --run CMD
      Splice the working tree's versions of the items into a checkout of COMMIT and run CMD
      there (it must fail), then run CMD in the working tree (it must pass). Reports whether
      the base run failed only by a compile error, which shows nothing about what tests check.
  docs --base REF [--lint FILE|-] [--worktree]
      Fail on missing documentation in lines added since the merge base with REF (HEAD, or with
      --worktree the working tree including untracked files). Functions declared on an added
      line need a doc comment (Rust `///`, a Go comment, a Python docstring), test code
      included. With --lint, doc diagnostics in a linter's compiler-style output (for example
      clippy's missing_docs_in_private_items and missing_errors_doc) also fail when they fall
      on an added line; existing undocumented code is not reported.
  ready [--pr N] [--repo OWNER/NAME]
      Fail on conflict markers in tracked files. With --pr, also fail while a required check
      (every non-skipped check when none is required) is pending, failing or cancelled, or while
      a review thread is neither resolved nor answered.
  self-test
      Run the script's own tests.

Exit status: 0 when no rule is violated, 1 on a violation, 2 on a usage or tool error.
Python 3 standard library only.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

RULE_VERSIONS = (1, 2)

ROLES = {
    "supervisor",
    "architect",
    "test-author",
    "coder",
    "quality",
    "tester",
    "analyst",
}
STAGES = {
    "baseline",
    "spec",
    "design",
    "design-review",
    "reference-tests",
    "reference-review",
    "task",
    "task-review",
    "integration-test",
    "acceptance",
    "retrospective",
}
VERDICTS = {"done", "approve", "request_changes", "pass", "fail", "blocked"}
SEVERITIES = {"blocking", "major", "minor"}
KNOWN_FIELDS = {
    "role",
    "stage",
    "task",
    "round",
    "verdict",
    "summary",
    "findings",
    "forwarded",
    "files",
    "unmapped",
    "environment_gaps",
    "friction",
    "evidence",
    "reference_commit",
    "paths",
    "registrations",
    "reference_tests",
    "base_failures",
}
REQUIRED_FIELDS = ("role", "stage", "verdict", "summary")
BREAKS_FIXED = {"regression", "introduced", "design"}
FAILURE_KINDS = {"assertion", "panic", "missing-api"}
CONFLICT_MARKER = r"^(<<<<<<<|>>>>>>>)( |$)"
# `=======` is deliberately not a marker: it is a Markdown and reStructuredText underline.


class ParseError(Exception):
    def __init__(self, line: int, message: str):
        super().__init__(message)
        self.line = line


# ---- Minimal YAML subset -------------------------------------------------------------------
# Outcome blocks use block mappings and lists, flow lists and mappings, plain, quoted and
# block (| or >) scalars, and comments. That subset is parsed here; anything else is an error.


def _quote_step(quote: str | None, text: str, i: int) -> tuple[str | None, bool]:
    """Advance the quote state at text[i]; return (new quote, whether text[i+1] is escaped)."""
    ch = text[i]
    if quote == '"' and ch == "\\":
        return quote, True
    if quote == "'" and ch == "'" and text[i + 1 : i + 2] == "'":
        return quote, True
    if quote and ch == quote:
        return None, False
    if not quote and ch in "'\"" and _opens_quote(text, i):
        return ch, False
    return quote, False


def _opens_quote(text: str, i: int) -> bool:
    """A quote opens a quoted scalar only at the start of a value, never inside a plain one."""
    j = i - 1
    while j >= 0 and text[j] in " \t":
        j -= 1
    return j < 0 or text[j] in ",[{:-?"


def _strip_comment(text: str) -> str:
    quote, skip = None, False
    for i, ch in enumerate(text):
        if skip:
            skip = False
            continue
        if quote:
            quote, skip = _quote_step(quote, text, i)
        elif ch in "'\"" and _opens_quote(text, i):
            quote = ch
        elif ch == "#" and (i == 0 or text[i - 1] in " \t"):
            return text[:i].rstrip()
    return text.rstrip()


def _split_flow(text: str, line: int) -> list[str]:
    parts, depth, quote, cur, skip = [], 0, None, "", False
    for i, ch in enumerate(text):
        if skip:
            cur += ch
            skip = False
            continue
        if quote:
            cur += ch
            quote, skip = _quote_step(quote, text, i)
            continue
        if ch in "'\"" and _opens_quote(text, i):
            quote = ch
        elif ch in "[{":
            depth += 1
        elif ch in "]}":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append(cur.strip())
            cur = ""
        else:
            cur += ch
    if depth or quote:
        raise ParseError(line, f"unbalanced flow value: {text}")
    if cur.strip():
        parts.append(cur.strip())
    return parts


def _split_key(text: str) -> tuple[str, str] | None:
    """Split `key: value` outside quotes and brackets; None if the text is not a mapping entry."""
    quote, depth, skip = None, 0, False
    for i, ch in enumerate(text):
        if skip:
            skip = False
            continue
        if quote:
            quote, skip = _quote_step(quote, text, i)
        elif ch in "'\"" and _opens_quote(text, i):
            quote = ch
        elif ch in "[{":
            depth += 1
        elif ch in "]}":
            depth -= 1
        elif ch == ":" and depth == 0 and (i + 1 == len(text) or text[i + 1] == " "):
            key = text[:i].strip()
            if len(key) >= 2 and key[0] == key[-1] and key[0] in "'\"":
                key = _unquote(key)
            return key, text[i + 1 :].strip()
    return None


_ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", '"': '"', "\\": "\\", "/": "/"}


def _unquote(text: str) -> str:
    """Decode a quoted scalar: '' in single quotes, backslash escapes in double quotes."""
    body = text[1:-1]
    if text[0] == "'":
        return body.replace("''", "'")
    out, i = [], 0
    while i < len(body):
        if body[i] == "\\" and i + 1 < len(body):
            out.append(_ESCAPES.get(body[i + 1], "\\" + body[i + 1]))
            i += 2
        else:
            out.append(body[i])
            i += 1
    return "".join(out)


def _scalar(text: str, line: int):
    text = text.strip()
    if text.startswith("[") and text.endswith("]"):
        return [_scalar(p, line) for p in _split_flow(text[1:-1], line)]
    if text.startswith("{") and text.endswith("}"):
        out = {}
        for part in _split_flow(text[1:-1], line):
            kv = _split_key(part)
            if kv is None:
                raise ParseError(line, f"expected key: value in {text}")
            out[kv[0]] = _scalar(kv[1], line) if kv[1] else None
        return out
    if len(text) >= 2 and text[0] == text[-1] and text[0] in "'\"":
        return _unquote(text)
    if text in ("", "~", "null"):
        return None
    if text in ("true", "false"):
        return text == "true"
    if re.fullmatch(r"-?\d+", text):
        return int(text)
    return text


def parse_yaml(text: str, first_line: int = 1):
    """Parse the outcome-block subset of YAML. Line numbers in errors count from first_line."""
    lines = []
    for n, raw in enumerate(text.splitlines()):
        if "\t" in raw[: len(raw) - len(raw.lstrip())]:
            raise ParseError(first_line + n, "tabs are not allowed in indentation")
        lines.append((first_line + n, raw))
    pos = 0

    def next_content(i):
        while i < len(lines) and not _strip_comment(lines[i][1]).strip():
            i += 1
        return i

    def indent_of(raw):
        return len(raw) - len(raw.lstrip(" "))

    def block_scalar(style, parent_indent):
        nonlocal pos
        body = []
        ind = None
        while pos < len(lines):
            n, raw = lines[pos]
            if raw.strip() and indent_of(raw) <= parent_indent:
                break
            if raw.strip():
                ind = indent_of(raw) if ind is None else ind
                body.append(raw[ind:])
            else:
                body.append("")
            pos += 1
        joined = "\n".join(body).rstrip("\n")
        return joined if style == "|" else re.sub(r"(?<!\n)\n(?!\n)", " ", joined)

    def node(indent):
        nonlocal pos
        pos = next_content(pos)
        if pos >= len(lines):
            return None
        n, raw = lines[pos]
        if indent_of(raw) < indent:
            return None
        content = _strip_comment(raw).strip()
        if content.startswith("- ") or content == "-":
            return seq(indent_of(raw))
        return mapping(indent_of(raw))

    def value_after(rest, line_no, own_indent):
        nonlocal pos
        if rest in ("|", ">", "|-", ">-"):
            return block_scalar(rest[0], own_indent)
        if rest:
            return _scalar(rest, line_no)
        nxt = next_content(pos)
        if nxt < len(lines) and indent_of(lines[nxt][1]) > own_indent:
            return node(indent_of(lines[nxt][1]))
        if nxt < len(lines) and indent_of(lines[nxt][1]) == own_indent:
            c = _strip_comment(lines[nxt][1]).strip()
            if c.startswith("- ") or c == "-":
                return seq(own_indent)
        return None

    def mapping(indent):
        nonlocal pos
        out = {}
        while True:
            pos = next_content(pos)
            if pos >= len(lines):
                return out
            n, raw = lines[pos]
            ind = indent_of(raw)
            content = _strip_comment(raw).strip()
            if ind < indent or (ind == indent and content.startswith("-")):
                return out
            if ind > indent:
                raise ParseError(n, "unexpected indentation")
            kv = _split_key(content)
            if kv is None:
                raise ParseError(n, f"expected 'key: value', got: {content}")
            pos += 1
            out[kv[0]] = value_after(kv[1], n, indent)
            out.setdefault("__lines__", {})[kv[0]] = n

    def seq(indent):
        nonlocal pos
        out = []
        while True:
            pos = next_content(pos)
            if pos >= len(lines):
                return out
            n, raw = lines[pos]
            ind = indent_of(raw)
            content = _strip_comment(raw).strip()
            if ind != indent or not (content.startswith("- ") or content == "-"):
                if ind > indent:
                    raise ParseError(n, "unexpected indentation")
                return out
            item = content[1:].strip()
            if item in ("|", ">", "|-", ">-"):
                pos += 1
                out.append(block_scalar(item[0], indent))
                continue
            if not item:
                pos += 1
                out.append(node(indent + 1))
                continue
            kv = _split_key(item) if not item.startswith(("{", "[", "'", '"')) else None
            if kv is None:
                pos += 1
                out.append(_scalar(item, n))
                continue
            # A mapping that starts on the dash line: rewrite the line as an indented key.
            item_indent = indent + (len(content) - len(item)) + (ind - indent)
            lines[pos] = (n, " " * item_indent + item)
            out.append(mapping(item_indent))

    result = node(0)
    pos = next_content(pos)
    if pos < len(lines):
        raise ParseError(lines[pos][0], "unexpected content")
    return result


def strip_lines(obj):
    if isinstance(obj, dict):
        return {k: strip_lines(v) for k, v in obj.items() if k != "__lines__"}
    if isinstance(obj, list):
        return [strip_lines(v) for v in obj]
    return obj


# ---- Outcome blocks ------------------------------------------------------------------------


def find_outcome_block(text: str) -> tuple[int, str] | None:
    """Return (1-based line of `outcome:`, block text) for the last outcome block in text."""
    lines = text.splitlines()
    starts = [i for i, l in enumerate(lines) if re.match(r"^\s*outcome:\s*(#.*)?$", l)]
    if not starts:
        return None
    start = starts[-1]
    base = len(lines[start]) - len(lines[start].lstrip())
    end = start + 1
    while end < len(lines):
        l = lines[end]
        if l.strip().startswith("```"):
            break
        if l.strip().startswith("#"):
            end += 1
            continue
        if l.strip() and len(l) - len(l.lstrip()) <= base:
            break
        end += 1
    block = "\n".join(l[base:] if len(l) >= base else l for l in lines[start:end])
    return start + 1, block


def spec_ac_ids(spec_text: str) -> set[str]:
    return set(re.findall(r"^\s*(?:[-*]\s*)?\**(AC-\d+)\**\s*[:.]", spec_text, re.M))


def check_outcome(
    outcome: dict, where, spec_ids: set[str] | None, repo: Path | None
) -> tuple[list[str], list[str]]:
    """Return (errors, warnings) for one parsed outcome mapping. `where(path)` locates a field."""
    errors, warnings = [], []
    if not isinstance(outcome, dict):
        return [f"{where('outcome')}: outcome must be a mapping"], warnings
    for f in REQUIRED_FIELDS:
        if outcome.get(f) in (None, ""):
            errors.append(f"{where(f)}: missing required field '{f}'")
    for f in outcome:
        if f != "__lines__" and f not in KNOWN_FIELDS:
            warnings.append(f"{where(f)}: unknown field '{f}'")
    for f, allowed in (("role", ROLES), ("stage", STAGES), ("verdict", VERDICTS)):
        v = outcome.get(f)
        if v not in (None, "") and (not isinstance(v, str) or v not in allowed):
            errors.append(
                f"{where(f)}: '{f}' is '{v}', expected one of {sorted(allowed)}"
            )

    findings = outcome.get("findings")
    findings = [] if findings is None else findings
    if not isinstance(findings, list):
        errors.append(f"{where('findings')}: 'findings' must be a list")
        findings = []
    for i, fd in enumerate(findings):
        loc = where("findings", i)
        if not isinstance(fd, dict):
            errors.append(f"{loc}: finding must be a mapping")
            continue
        sev = fd.get("severity")
        if not isinstance(sev, str) or sev not in SEVERITIES:
            errors.append(
                f"{loc}: severity is '{sev}', expected one of {sorted(SEVERITIES)}"
            )
            continue
        if sev == "minor":
            continue
        brk = fd.get("breaks")
        if brk in (None, ""):
            errors.append(f"{loc}: a {sev} finding needs 'breaks'")
        elif not isinstance(brk, str):
            errors.append(f"{loc}: 'breaks' must be a single value")
        elif re.fullmatch(r"AC-\d+", brk):
            if spec_ids is None:
                warnings.append(f"{loc}: cannot verify {brk} without --spec")
            elif brk not in spec_ids:
                errors.append(
                    f"{loc}: 'breaks: {brk}' names no acceptance criterion in the spec"
                )
        elif brk.startswith("convention:"):
            if not brk[len("convention:") :].strip():
                errors.append(f"{loc}: 'breaks: convention:' must name the rule")
        elif brk not in BREAKS_FIXED:
            errors.append(
                f"{loc}: 'breaks' is '{brk}', expected an AC id, regression, introduced, "
                "design or convention:<rule>"
            )

    negative = {"approve": "request_changes", "pass": "fail"}.get(
        outcome.get("verdict")
    )
    if negative:
        for i, fd in enumerate(findings):
            if isinstance(fd, dict) and fd.get("severity") in ("blocking", "major"):
                errors.append(
                    f"{where('findings', i)}: verdict '{outcome['verdict']}' cannot carry a "
                    f"{fd['severity']} finding; use {negative}"
                )

    if outcome.get("role") == "test-author" and outcome.get("verdict") == "done":
        errors += check_reference_tests(outcome, where, repo)
    return errors, warnings


def check_no_reference_tests(outcome: dict, bf: dict, where) -> list[str]:
    """`change: none`: a job with no behaviour to pin (documentation only, or a refactor that
    must preserve behaviour). It writes no reference tests and must say why and what evidence
    replaces them; the reference review still judges that claim."""
    errors = []
    if outcome.get("paths") or outcome.get("registrations") or bf.get("tests"):
        errors.append(
            f"{where('base_failures')}: 'change: none' writes no reference tests; leave "
            "'paths', 'registrations' and 'base_failures.tests' empty"
        )
    for key, what in (
        ("reason", "why no test can fail on the base revision"),
        ("evidence", "the checks that verify the change instead"),
    ):
        v = bf.get(key)
        if not v or not (isinstance(v, str) or isinstance(v, list)):
            errors.append(
                f"{where('base_failures')}: 'change: none' needs 'base_failures.{key}': {what}"
            )
    return errors


def check_reference_tests(outcome: dict, where, repo: Path | None) -> list[str]:
    bf = outcome.get("base_failures")
    if isinstance(bf, dict) and bf.get("change") == "none":
        return check_no_reference_tests(outcome, bf, where)
    errors = []
    paths = outcome.get("paths")
    items = outcome.get("reference_tests")
    items = [] if items is None else items
    if not isinstance(items, list) or not all(
        isinstance(r, dict)
        and isinstance(r.get("file"), str)
        and r.get("file")
        and isinstance(r.get("items"), list)
        and r.get("items")
        and all(isinstance(x, str) and x for x in r["items"])
        for r in items
    ):
        errors.append(
            f"{where('reference_tests')}: 'reference_tests' must be a list of "
            "{file, items} entries naming each frozen item by module path"
        )
        items = []
    paths = [] if paths is None and items else paths
    if not isinstance(paths, list) or not (paths or items):
        errors.append(
            f"{where('paths')}: a test author must list its tests in 'reference_tests' "
            "(items) or 'paths' (whole files)"
        )
        paths = []
    frozen = [(r["file"], x) for r in items for x in r["items"]]
    if repo is not None and frozen:
        reg_files = {
            r["file"]
            for r in (outcome.get("registrations") or [])
            if isinstance(r, dict) and isinstance(r.get("file"), str)
        }
        sources = crate_sources(
            repo,
            sorted(
                {f for f, _ in frozen}
                | {p for p in paths if isinstance(p, str)}
                | reg_files
            ),
            None,
        )
        for f, x in frozen:
            if f not in sources:
                errors.append(
                    f"{where('reference_tests')}: '{f}' is not a file in the repository"
                )
                continue
            found, why = find_rust_item(sources[f], x)
            if found is None:
                errors.append(
                    f"{where('reference_tests')}: {f}: cannot verify `{x}`: {why}"
                )
        for problem in undeclared_test_dependencies(sources, frozen, list(paths)):
            errors.append(f"{where('reference_tests')}: {problem}")
    for p in paths:
        if not isinstance(p, str) or not p or p.endswith("/"):
            errors.append(f"{where('paths')}: '{p}' is not a file path")
        elif repo is not None and not (repo / p).is_file():
            errors.append(f"{where('paths')}: '{p}' is not a file in the repository")
    regs = outcome.get("registrations")
    regs = [] if regs is None else regs
    if not isinstance(regs, list):
        errors.append(
            f"{where('registrations')}: 'registrations' must be a list of "
            "{file, lines} entries"
        )
        regs = []
    for r in regs:
        f = r.get("file") if isinstance(r, dict) else None
        lines = r.get("lines") if isinstance(r, dict) else None
        if not isinstance(f, str) or not f or f.endswith("/"):
            errors.append(
                f"{where('registrations')}: each registration needs a 'file' path"
            )
        elif f in paths:
            errors.append(
                f"{where('registrations')}: '{f}' is also in 'paths'; a registration file "
                "is not a reference test"
            )
        if (
            not isinstance(lines, list)
            or not lines
            or not all(isinstance(l, str) and l.strip() for l in lines)
        ):
            errors.append(
                f"{where('registrations')}: each registration needs the exact declaration "
                "'lines' it added"
            )
    bf = outcome.get("base_failures")
    if not isinstance(bf, dict):
        errors.append(
            f"{where('base_failures')}: 'base_failures' must give the command, the change "
            "kind and each failing test"
        )
        return errors
    if not isinstance(bf.get("command"), str) or not bf.get("command"):
        errors.append(f"{where('base_failures')}: 'base_failures.command' is required")
    change = bf.get("change")
    if not isinstance(change, str) or change not in ("bug", "feature"):
        errors.append(
            f"{where('base_failures')}: 'base_failures.change' must be bug, feature or none"
        )
    tests = bf.get("tests")
    if not isinstance(tests, list) or not tests:
        errors.append(
            f"{where('base_failures')}: 'base_failures.tests' must list each failing test"
        )
        tests = []
    for t in tests:
        if not isinstance(t, dict) or not t.get("id"):
            errors.append(f"{where('base_failures')}: each failing test needs an 'id'")
            continue
        how = t.get("how")
        if not isinstance(how, str) or how not in FAILURE_KINDS:
            errors.append(
                f"{where('base_failures')}: test '{t['id']}' fails as '{how}', expected one of "
                f"{sorted(FAILURE_KINDS)}"
            )
        elif how == "missing-api" and change != "feature":
            errors.append(
                f"{where('base_failures')}: test '{t['id']}' only fails to compile; a bug fix "
                "needs a test that fails by assertion or panic"
            )
        elif how == "missing-api" and not t.get("detail"):
            errors.append(
                f"{where('base_failures')}: test '{t['id']}' must name the missing API in 'detail'"
            )
    return errors


def run_outcome(args) -> int:
    path = Path(args.file)
    text = path.read_text(encoding="utf-8")
    found = find_outcome_block(text)
    if found is None:
        print(f"{path}: error: no outcome block found")
        return 1
    start, block = found
    try:
        parsed = parse_yaml(block, start)
    except ParseError as e:
        print(f"{path}:{e.line}: error: outcome block does not parse: {e}")
        return 1
    outcome = parsed.get("outcome") if isinstance(parsed, dict) else None
    lines = outcome.get("__lines__", {}) if isinstance(outcome, dict) else {}

    def where(field, index=None):
        suffix = f"[{index}]" if index is not None else ""
        return f"{path}:{lines.get(field, start)}: outcome.{field}{suffix}"

    spec_ids = (
        spec_ac_ids(Path(args.spec).read_text(encoding="utf-8")) if args.spec else None
    )
    errors, warnings = check_outcome(
        outcome, where, spec_ids, Path(args.repo) if args.repo else None
    )
    for w in warnings:
        print(f"warning: {w}")
    for e in errors:
        print(f"error: {e}")
    if not errors:
        print(f"ok: {path} (outcome block at line {start}, rules {args.rules})")
    return 1 if errors else 0


# ---- Rust items ----------------------------------------------------------------------------
#
# A small, dependency-free Rust scanner: enough to find a named item (with its attributes and doc
# comments) and compare it as a token stream. It skips ordinary comments and keeps string, char
# and number literals as single tokens, so braces inside them cannot confuse item boundaries.
# Anything it cannot resolve to exactly one item is reported, never assumed unchanged.


class RustToken(tuple):
    """(kind, text, line): kind is ident, lit, punct, doc or lifetime."""

    @property
    def kind(self) -> str:
        """The token class."""
        return self[0]

    @property
    def text(self) -> str:
        """The token's source text (doc comments with surrounding whitespace removed)."""
        return self[1]

    @property
    def line(self) -> int:
        """The 1-based line the token starts on."""
        return self[2]


class RustScanError(Exception):
    """The source could not be tokenized (for example an unterminated literal)."""


def rust_tokens(src: str) -> list[RustToken]:
    """Tokenize Rust source, dropping whitespace and ordinary comments.

    Doc comments (`///`, `//!`, `/** */`, `/*! */`) are kept as `doc` tokens because they are part
    of an item. Punctuation is one token per character, which is enough for comparison and
    bracket matching.
    """
    toks: list[RustToken] = []
    i, n, line = 0, len(src), 1

    def add(kind: str, start: int, end: int, text: str | None = None) -> None:
        """Append a token for src[start:end] (or `text`) on the current line."""
        toks.append(RustToken((kind, src[start:end] if text is None else text, line)))

    while i < n:
        c = src[i]
        if c == "\n":
            line += 1
            i += 1
        elif c.isspace():
            i += 1
        elif src.startswith("//", i):
            end = src.find("\n", i)
            end = n if end < 0 else end
            body = src[i:end]
            if (
                body.startswith("///") and not body.startswith("////")
            ) or body.startswith("//!"):
                add("doc", i, end, body[:3] + " " + body[3:].strip())
            i = end
        elif src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            if depth:
                raise RustScanError(f"line {line}: unterminated block comment")
            body = src[i:j]
            if (
                body.startswith("/**")
                and not body.startswith("/***")
                and body != "/**/"
            ) or body.startswith("/*!"):
                add("doc", i, j, " ".join(body.split()))
            line += body.count("\n")
            i = j
        elif re.match(r'(?:b|c)?r#*"', src[i : i + 260]) and (
            i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")
        ):
            m = re.match(r'(?:b|c)?r(#*)"', src[i:])
            close = '"' + m.group(1)
            end = src.find(close, i + m.end())
            if end < 0:
                raise RustScanError(f"line {line}: unterminated raw string")
            end += len(close)
            add("lit", i, end)
            line += src.count("\n", i, end)
            i = end
        elif c == '"' or (
            c in "bc"
            and src.startswith('"', i + 1)
            and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_"))
        ):
            j = i + (1 if c == '"' else 2)
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            if j >= n:
                raise RustScanError(f"line {line}: unterminated string")
            add("lit", i, j + 1)
            line += src.count("\n", i, j + 1)
            i = j + 1
        elif c == "'" or (c == "b" and src.startswith("'", i + 1)):
            j = i + (1 if c == "'" else 2)
            if j < n and src[j] == "\\":
                end = src.find("'", j + 2)
                if end < 0:
                    raise RustScanError(f"line {line}: unterminated char literal")
                add("lit", i, end + 1)
                i = end + 1
            elif j + 1 < n and src[j + 1] == "'":
                add("lit", i, j + 2)
                i = j + 2
            else:
                m = re.match(r"'[A-Za-z_]\w*", src[i:])
                if not m:
                    raise RustScanError(f"line {line}: unexpected quote")
                add("lifetime", i, i + m.end())
                i += m.end()
        elif c.isdigit():
            m = re.match(
                r"[0-9][0-9_]*(?:\.(?![.A-Za-z_])[0-9_]*)?(?:[eE][+-]?[0-9_]+)?\w*",
                src[i:],
            )
            add("lit", i, i + m.end())
            i += m.end()
        elif c.isalpha() or c == "_":
            m = re.match(r"(?:r#)?[^\W\d]\w*", src[i:])
            add("ident", i, i + m.end())
            i += m.end()
        else:
            add("punct", i, i + 1)
            i += 1
    return toks


OPEN, CLOSE = "([{", ")]}"


def _matching(toks: list[RustToken], i: int) -> int:
    """Index of the bracket closing the one at `i`."""
    depth = 0
    for j in range(i, len(toks)):
        t = toks[j]
        if t.kind == "punct" and t.text in OPEN:
            depth += 1
        elif t.kind == "punct" and t.text in CLOSE:
            depth -= 1
            if depth == 0:
                return j
    raise RustScanError(f"line {toks[i].line}: unbalanced '{toks[i].text}'")


def _skip_angles(toks: list[RustToken], i: int) -> int:
    """Skip a generic parameter list starting at `i` (a `<`); returns the index after it."""
    depth = 0
    j = i
    while j < len(toks):
        t = toks[j]
        if t.kind == "punct" and t.text == "<":
            depth += 1
        elif (
            t.kind == "punct"
            and t.text == ">"
            and not (j > 0 and toks[j - 1].text in "-=")
        ):
            depth -= 1
            if depth == 0:
                return j + 1
        elif t.kind == "punct" and t.text in OPEN:
            j = _matching(toks, j)
        j += 1
    return j


def _type_name(toks: list[RustToken]) -> str:
    """The type a path names, without generics: `a::Foo<'x>` gives `Foo`."""
    name, j = "", 0
    while j < len(toks):
        t = toks[j]
        if t.kind == "punct" and t.text == "<":
            j = _skip_angles(toks, j)
            continue
        if t.kind == "ident" and t.text not in ("dyn", "mut", "const"):
            name = t.text
        j += 1
    return name


class RustItem(tuple):
    """(path, start, end, test_only): a named item spanning tokens[start:end]."""


ITEM_KEYWORDS = {
    "fn",
    "mod",
    "struct",
    "enum",
    "union",
    "trait",
    "impl",
    "type",
    "const",
    "static",
}


def _mentions_test(toks: list[RustToken]) -> bool:
    """Whether a cfg predicate's tokens enable code only for tests.

    `test`, `all(test, unix)` and `any(test, feature = "functional-test")` count; `not(test)`
    does not, and neither does `any(test, feature = "log")`, which also builds the code into a
    product whenever that feature is on. A feature counts as test-only when its name contains
    `test`.
    """
    stack: list[str] = []
    found = False
    for x, t in enumerate(toks):
        if t.text == "(":
            stack.append(toks[x - 1].text if x else "")
        elif t.text == ")" and stack:
            stack.pop()
        elif t.kind == "ident" and t.text == "test" and "not" not in stack:
            found = True
    if not found:
        return False
    features = [
        toks[x + 2].text.strip('"')
        for x, t in enumerate(toks)
        if t.text == "feature" and x + 2 < len(toks) and toks[x + 1].text == "="
    ]
    return all("test" in f for f in features) or "any" not in {t.text for t in toks}


def _is_cfg_test(attr: list[RustToken]) -> bool:
    """Whether an outer attribute makes its item test-conditional (`#[cfg(...test...)]`)."""
    return len(attr) > 4 and attr[2].text == "cfg" and _mentions_test(attr[3:])


def rust_items(
    toks: list[RustToken],
    start: int = 0,
    end: int | None = None,
    prefix: str = "",
    test_only: bool = False,
) -> list[RustItem]:
    """Every named item in toks[start:end], recursing into inline modules, impls and traits.

    Paths are module-qualified: `tests::helper`, `impl Foo::new`, `impl Drop for Foo::drop`,
    `Bar::method` for a trait's method. An item's span starts at its first outer attribute or doc comment.
    Items produced by macros are not visible, so a reference to one cannot be verified.
    """
    end = len(toks) if end is None else end
    items: list[RustItem] = []
    i = start
    while i < end:
        item_start = i
        cfg_test = False
        # Outer attributes and doc comments belong to the next item.
        while i < end:
            t = toks[i]
            if t.kind == "doc":
                i += 1
            elif t.text == "#" and i + 1 < end and toks[i + 1].text == "[":
                close = _matching(toks, i + 1)
                cfg_test = cfg_test or _is_cfg_test(toks[i : close + 1])
                i = close + 1
            elif t.text == "#" and i + 2 < end and toks[i + 1].text == "!":
                i = _matching(toks, i + 2) + 1
                item_start = i
            else:
                break
        if i >= end:
            break
        j = i
        if toks[j].text == "pub":
            j += 1
            if j < end and toks[j].text == "(":
                j = _matching(toks, j) + 1
        while (
            j < end
            and toks[j].text in ("default", "async", "unsafe", "extern")
            or (
                j < end
                and toks[j].text == "const"
                and j + 1 < end
                and toks[j + 1].text in ("fn", "unsafe", "async", "extern")
            )
        ):
            j += 1
            if j < end and toks[j - 1].text == "extern" and toks[j].kind == "lit":
                j += 1
        kw = toks[j].text if j < end else ""
        only = test_only or cfg_test
        if kw == "macro_rules" and j + 2 < end and toks[j + 1].text == "!":
            name = toks[j + 2].text
            k = j + 3
            k = _matching(toks, k) + 1
            if k < end and toks[k].text == ";":
                k += 1
            items.append(RustItem((prefix + name, item_start, k, only)))
            i = k
            continue
        if kw not in ITEM_KEYWORDS and not (kw == "use" or (kw == "extern")):
            # A macro invocation or something unparsed: skip to the end of this statement.
            k = j
            while k < end and toks[k].text not in (";", "{"):
                if toks[k].text in "([":
                    k = _matching(toks, k)
                k += 1
            if k < end and toks[k].text == "{":
                k = _matching(toks, k)
            # Names a macro invocation declares (`thread_local! { static X ... }`) are items too.
            m = j
            while m + 3 < end and toks[m + 1].text == ":" and toks[m + 2].text == ":":
                m += 3
            if m + 1 < end and toks[m + 1].text == "!":
                for x in range(m + 2, min(k, end - 1)):
                    if (
                        toks[x].text in ("static", "const", "fn")
                        and toks[x + 1].kind == "ident"
                    ):
                        items.append(
                            RustItem(
                                (prefix + toks[x + 1].text, item_start, k + 1, only)
                            )
                        )
            i = k + 1
            continue
        # Find the body (`{`) or terminator (`;`) at bracket depth 0.
        k = j + 1
        while k < end and toks[k].text not in ("{", ";"):
            if toks[k].text in "([":
                k = _matching(toks, k)
            k += 1
        if kw in ("use", "extern") or k >= end:
            i = k + 1
            continue
        if kw == "impl":
            head = toks[j + 1 : k]
            if head and head[0].text == "<":
                head = head[_skip_angles(head, 0) :]
            split = [x for x, t in enumerate(head) if t.text == "for"]
            where = [x for x, t in enumerate(head) if t.text == "where"]
            head = head[: where[0]] if where else head
            if split:
                name = f"impl {_type_name(head[: split[0]])} for {_type_name(head[split[0] + 1 :])}"
            else:
                name = f"impl {_type_name(head)}"
        else:
            name = toks[j + 1].text if j + 1 < end else ""
            if kw == "static" and name == "mut" and j + 2 < end:
                name = toks[j + 2].text
            if kw == "const" and name == "_":
                name = f"_@{toks[j].line}"
        body_end = _matching(toks, k) + 1 if toks[k].text == "{" else k + 1
        if kw in ("struct", "union") and toks[k].text == "{":
            pass
        items.append(RustItem((prefix + name, item_start, body_end, only)))
        if kw in ("mod", "impl", "trait") and toks[k].text == "{":
            items += rust_items(toks, k + 1, body_end - 1, f"{prefix}{name}::", only)
        i = body_end
    return items


def _attrs_end(toks: list[RustToken], s: int) -> int:
    """Index of the first token after the outer attributes and doc comments starting at `s`."""
    i = s
    while i < len(toks):
        if toks[i].kind == "doc":
            i += 1
        elif toks[i].text == "#" and i + 1 < len(toks) and toks[i + 1].text == "[":
            i = _matching(toks, i + 1) + 1
        else:
            break
    return i


def _inner_attrs(toks: list[RustToken], i: int) -> list[RustToken]:
    """The inner attributes and inner doc comments (`#![...]`, `//!`) starting at index `i`."""
    out = []
    while i < len(toks):
        if toks[i].kind == "doc" and toks[i].text.startswith(("//!", "/*!")):
            out.append(toks[i])
            i += 1
        elif toks[i].text == "#" and i + 2 < len(toks) and toks[i + 1].text == "!":
            close = _matching(toks, i + 2)
            out += toks[i : close + 1]
            i = close + 1
        else:
            break
    return out


def find_rust_item_ctx(
    src: str, path: str
) -> tuple[list[RustToken] | None, list[RustToken], str]:
    """(context, item tokens, reason) for the single item named `path` in `src`.

    The context is everything outside the item that decides whether and how it compiles: the
    file's inner attributes, and the outer and inner attributes of every enclosing module, impl
    or trait. Turning off `mod tests` with `#[cfg(any())]` changes the context, not the item.
    The item is None (with the reason) when it cannot be found exactly once.
    """
    try:
        toks = rust_tokens(src)
        items = rust_items(toks)
    except RustScanError as e:
        return None, [], f"cannot scan the file ({e})"
    matches = [it for it in items if it[0] == path]
    if not matches:
        return None, [], "no such item"
    if len(matches) > 1:
        return None, [], f"{len(matches)} items have this path"
    _, s, e, _ = matches[0]
    ctx = list(_inner_attrs(toks, 0))
    parts = path.split("::")
    for n in range(1, len(parts)):
        anc = [
            it for it in items if it[0] == "::".join(parts[:n]) and it[1] <= s < it[2]
        ]
        if len(anc) != 1:
            return None, [], f"cannot resolve the enclosing `{'::'.join(parts[:n])}`"
        _, a_s, a_e, _ = anc[0]
        body = _attrs_end(toks, a_s)
        ctx += toks[a_s:body]
        k = body
        while k < a_e and toks[k].text != "{":
            if toks[k].text in "([":
                k = _matching(toks, k)
            k += 1
        ctx += _inner_attrs(toks, k + 1)
    return toks[s:e], ctx, ""


def module_decl_context(get, f: str) -> list[RustToken]:
    """The attributes on the `mod` declarations that bring file `f` into its crate.

    Walks up through parent files (`a/b.rs` or `a/b/mod.rs` for `a/b/c.rs`, `lib.rs` or
    `main.rs` at the top), honouring `#[path]`, and collects each declaration's outer attributes
    and the parent file's inner attributes. `#[cfg(not(test))] mod foo;` in a parent compiles
    every test in `foo.rs` out, so it must count as a change to those tests. `get(path)` returns
    a file's text or None. Stops quietly where no declaration is found (a crate root, a binary
    or an integration test).
    """
    ctx: list[RustToken] = []
    cur = Path(f)
    for _ in range(32):
        if cur.name in ("lib.rs", "main.rs"):
            break
        is_mod = cur.name == "mod.rs"
        name = cur.parent.name if is_mod else cur.stem
        decl_dir = cur.parent.parent if is_mod else cur.parent
        candidates = [
            decl_dir / "mod.rs",
            decl_dir / "lib.rs",
            decl_dir / "main.rs",
            decl_dir.parent / f"{decl_dir.name}.rs",
        ]
        found = None
        for cand in candidates:
            src = get(cand.as_posix())
            if src is None:
                continue
            try:
                toks = rust_tokens(src)
            except RustScanError:
                continue
            i = 0
            while i < len(toks) and found is None:
                start, where = i, None
                # Attributes and doc comments may come in any order before the `mod`.
                while i < len(toks) and (
                    toks[i].kind == "doc"
                    or (
                        i + 1 < len(toks)
                        and toks[i].text == "#"
                        and toks[i + 1].text == "["
                    )
                ):
                    if toks[i].kind == "doc":
                        i += 1
                        continue
                    close = _matching(toks, i + 1)
                    if [t.text for t in toks[i + 2 : i + 4]] == ["path", "="]:
                        where = toks[i + 4].text.strip('"')
                    i = close + 1
                j = i
                if j < len(toks) and toks[j].text == "pub":
                    j += 1
                    if j < len(toks) and toks[j].text == "(":
                        j = _matching(toks, j) + 1
                if (
                    j + 2 < len(toks)
                    and toks[j].text == "mod"
                    and toks[j + 2].text == ";"
                ):
                    target = (
                        os.path.normpath((cand.parent / where).as_posix())
                        if where
                        else None
                    )
                    if (where and target == cur.as_posix()) or (
                        not where and toks[j + 1].text == name
                    ):
                        found = (cand, _inner_attrs(toks, 0) + toks[start:i])
                    i = j + 3
                elif i == start:
                    i += 1
            if found:
                break
        if not found:
            break
        ctx = found[1] + ctx
        cur = found[0]
    return ctx


def find_rust_item(src: str, path: str) -> tuple[list[RustToken] | None, str]:
    """The tokens of the single item named `path` in `src`, or None and the reason."""
    item, _, why = find_rust_item_ctx(src, path)
    return item, why


def item_digest(toks: list[RustToken]) -> str:
    """A stable hash of an item's tokens: formatting and ordinary comments do not change it."""
    import hashlib

    return hashlib.sha256(
        "\x1f".join(f"{t.kind}:{t.text}" for t in toks).encode()
    ).hexdigest()[:16]


ASSERT_MACRO = re.compile(
    r"^(?:debug_)?assert(?:_\w+)?$|^panic$|^unreachable$|^matches$|^assert_matches$"
)
# Macros that build values or print rather than decide a test's outcome. Every other macro a
# test invokes (including test-local assertion macros) is part of its oracle.
HARNESS_MACROS = {
    "vec",
    "format",
    "print",
    "println",
    "eprint",
    "eprintln",
    "dbg",
    "write",
    "writeln",
    "concat",
    "stringify",
    "include_str",
    "include_bytes",
    "env",
    "indoc",
    "formatdoc",
    "json",
}
CONTROL_FLOW = {
    "return",
    "if",
    "else",
    "match",
    "loop",
    "while",
    "for",
    "break",
    "continue",
}


def item_oracle(toks: list[RustToken]) -> tuple:
    """What a reference test asserts, as opposed to how it calls the code.

    The attributes and doc comments; every macro it invokes except value-building and printing
    ones, in order, with the comparison and logic operators inside each; every literal (with
    `true`/`false`); the control-flow keywords; and the `?`, `unwrap` and `expect` points where a
    failure ends the test. A harness-only amendment must keep all of them; it may rename
    variables, change calls and constructors, and add or remove plain statements.
    """
    attrs, i = [], 0
    while i < len(toks) and (toks[i].kind == "doc" or toks[i].text == "#"):
        if toks[i].kind == "doc":
            attrs.append(toks[i].text)
            i += 1
        else:
            close = _matching(toks, i + 1)
            attrs.append(" ".join(t.text for t in toks[i : close + 1]))
            i = close + 1
    macros, ops = [], []
    for x, t in enumerate(toks):
        if (
            t.kind == "ident"
            and x + 2 < len(toks)
            and toks[x + 1].text == "!"
            and toks[x + 2].text in OPEN
            and t.text not in HARNESS_MACROS
        ):
            macros.append(t.text)
            close = _matching(toks, x + 2)
            ops.append(
                "".join(
                    a.text
                    for a in toks[x + 3 : close]
                    if a.kind == "punct" and a.text in "!=<>&|"
                )
            )
    lits = sorted(
        t.text for t in toks if t.kind == "lit" or t.text in ("true", "false")
    )
    flow = sorted(t.text for t in toks if t.kind == "ident" and t.text in CONTROL_FLOW)
    fallible = sorted(
        "?" if t.text == "?" else t.text
        for x, t in enumerate(toks)
        if t.text == "?"
        or (
            t.text in ("unwrap", "expect", "unwrap_err", "expect_err")
            and x
            and toks[x - 1].text == "."
        )
    )
    return attrs, macros, ops, lits, flow, fallible


def crate_sources(root: Path, files: list[str], rev: str | None) -> dict[str, str]:
    """Every Rust source in the crates holding `files`, at `rev` (None: the working tree).

    A crate is the nearest directory upward with a `Cargo.toml`. Test helpers often live in
    another file of the same crate (`#[cfg(test)] mod test_utils;`), so dependency checks need
    the whole crate, not only the files that hold frozen items.
    """

    def git(*a: str) -> str:
        """Run git in `root` and return its standard output."""
        return subprocess.run(
            ["git", *a], cwd=root, check=True, capture_output=True, text=True
        ).stdout

    crates = set()
    for f in files:
        d = Path(f).parent
        while True:
            if _blob(root, rev, (d / "Cargo.toml").as_posix()) is not None:
                crates.add(d.as_posix())
                break
            if d == d.parent:
                break
            d = d.parent
    # Path dependencies (for example a shared crate exposing test utilities behind a feature).
    for c in list(crates):
        manifest = _blob(root, rev, (Path(c) / "Cargo.toml").as_posix()) or ""
        for dep in re.findall(r'path\s*=\s*"([^"]+)"', manifest):
            dep_dir = os.path.normpath((Path(c) / dep).as_posix())
            if _blob(root, rev, f"{dep_dir}/Cargo.toml") is not None:
                crates.add(dep_dir)
    out: dict[str, str] = {}
    for c in sorted(crates):
        spec = [] if c in ("", ".") else ["--", c]
        if rev is None:
            names = git("ls-files", "-z", "-co", "--exclude-standard", *spec).split(
                "\0"
            )
        else:
            names = git("ls-tree", "-r", "-z", "--name-only", rev, *spec).split("\0")
        for n in names:
            if n.endswith(".rs"):
                text = _blob(root, rev, n)
                if text is not None:
                    out[n] = text
    for f in files:
        if f not in out:
            text = _blob(root, rev, f)
            if text is not None:
                out[f] = text
    return out


def _module_names(f: str) -> set[str]:
    """Names by which other files refer to the module in file `f`."""
    p = Path(f)
    return {p.parent.name} if p.name in ("mod.rs", "lib.rs", "main.rs") else {p.stem}


def _top_level_names(items: list[RustItem]) -> set[str]:
    """Names a file's top-level items are used by: item names, and the type of each impl."""
    out = set()
    for path, *_ in items:
        first = path.split("::")[0]
        out.add(first.split()[-1] if first.startswith("impl ") else first)
    return out


def _reachable(f: str, idents: set[str], parsed: dict) -> set[str]:
    """Files whose items code in `f` can plausibly use.

    A file is reachable when `f` names its module or one of its top-level items (a type is
    usually how a `Default` impl or a helper method is reached), or when it is a crate root
    (through `crate::` or the crate's name) or the parent module (through `super::`).
    """
    out = {f}
    for g, (_, items) in parsed.items():
        p = Path(g)
        if (
            _module_names(g) & idents
            or _top_level_names(items) & idents
            or (p.name in ("lib.rs", "main.rs") and "crate" in idents)
            or (
                p.name == "mod.rs"
                and "super" in idents
                and Path(f).parent in (p.parent, p.parent.parent)
            )
        ):
            out.add(g)
    return out


def test_module_files(sources: dict[str, str]) -> set[str]:
    """Files among `sources` that hold only test code.

    A file is test-only when a file in `sources` declares it with `#[cfg(test)] mod name;`
    (honouring `#[path = "..."]`), when it sits under a `tests/` directory, or when it is named
    `tests.rs`, `*_tests.rs` or `test_*.rs`.
    """
    out = set()
    for f in sources:
        base = Path(f).name
        if (
            "/tests/" in f"/{f}"
            or base == "tests.rs"
            or base.endswith("_tests.rs")
            or base.startswith("test_")
        ):
            out.add(f)
    for f, src in sources.items():
        if not f.endswith(".rs"):
            continue
        try:
            toks = rust_tokens(src)
        except RustScanError:
            continue
        d = Path(f).parent
        own = d if Path(f).name in ("lib.rs", "main.rs", "mod.rs") else d / Path(f).stem
        i = 0
        while i < len(toks):
            if not (
                toks[i].text == "#" and i + 1 < len(toks) and toks[i + 1].text == "["
            ):
                i += 1
                continue
            cfg_test, where = False, None
            while i + 1 < len(toks) and toks[i].text == "#" and toks[i + 1].text == "[":
                close = _matching(toks, i + 1)
                attr = toks[i : close + 1]
                cfg_test = cfg_test or _is_cfg_test(attr)
                if len(attr) > 4 and [t.text for t in attr[2:4]] == ["path", "="]:
                    where = attr[4].text.strip('"')
                i = close + 1
            if i < len(toks) and toks[i].text == "pub":
                i += 1
                if i < len(toks) and toks[i].text == "(":
                    i = _matching(toks, i) + 1
            if (
                cfg_test
                and i + 2 < len(toks)
                and toks[i].text == "mod"
                and toks[i + 2].text == ";"
            ):
                if where:
                    out.add((d / where).as_posix())
                else:
                    name = toks[i + 1].text
                    out.update(
                        {
                            (own / f"{name}.rs").as_posix(),
                            (own / name / "mod.rs").as_posix(),
                        }
                    )
    return out


def undeclared_test_dependencies(
    sources: dict[str, str], frozen: list[tuple[str, str]], whole_files: list[str]
) -> list[str]:
    """Test-only items a frozen item uses without being frozen itself.

    Test-only means under `#[cfg(test)]` (directly or through an enclosing module) or defined in
    a whole reference test file. Matching is by name within the files given, so it can report a
    same-named item a test does not actually use; declare it, or rename one of them.
    """
    frozen_set = set(frozen)
    test_files = set(whole_files) | test_module_files(sources)
    problems = []
    defined: dict[str, list[tuple[str, str]]] = {}
    parsed: dict[str, tuple[list[RustToken], list[RustItem]]] = {}
    for f, src in sources.items():
        if not f.endswith(".rs"):
            continue
        try:
            toks = rust_tokens(src)
            items = rust_items(toks)
        except RustScanError:
            continue
        parsed[f] = (toks, items)
        for path, s_, _, only in items:
            # A module is a namespace, not something a test calls; its items count instead.
            if (only or f in test_files) and _item_keyword(toks, s_) != "mod":
                defined.setdefault(path.rsplit("::", 1)[-1], []).append((f, path))
    for f, path in frozen:
        if f not in parsed:
            continue
        toks, items = parsed[f]
        idents = {t.text for t in toks if t.kind == "ident"}
        reachable = _reachable(f, idents, parsed)
        # Names this file gives its own modules say nothing about another file's modules.
        own_mods = {
            p.split("::")[0]
            for p, s_, _, _ in items
            if _item_keyword(toks, s_) == "mod"
        }
        foreign = idents - own_mods
        own = [it for it in items if it[0] == path]
        if len(own) != 1:
            continue
        _, s, e, _ = own[0]
        inner = {it[0].rsplit("::", 1)[-1] for it in items if it[1] > s and it[2] <= e}
        used = {t.text for t in toks[s:e] if t.kind == "ident"} - inner
        for name in sorted(used):
            for df, dpath in defined.get(name, []):
                if df not in reachable:
                    continue
                if (
                    (df, dpath) == (f, path)
                    or (df, dpath) in frozen_set
                    or df in whole_files
                ):
                    continue
                first = dpath.split("::")[0]
                if first.startswith("impl ") and first.split()[-1] not in idents:
                    continue
                # An item inside another file's module is only reachable through that module.
                if (
                    df != f
                    and "::" in dpath
                    and not first.startswith("impl ")
                    and first not in foreign
                ):
                    continue
                if dpath.endswith("::" + name) or dpath == name:
                    problems.append(
                        f"{f}: {path} uses test-only `{dpath}` ({df}), which is not frozen; "
                        "declare it in reference_tests"
                    )
    return problems


# ---- Reference tests -----------------------------------------------------------------------


def changed_reference_paths(
    root: Path, reference: str, paths: list[str], worktree: bool
) -> list[str]:
    if not paths:
        return []
    cmd = ["git", "diff", "--name-only", reference] + ([] if worktree else ["HEAD"])
    out = subprocess.run(
        cmd + ["--"] + paths, cwd=root, check=True, capture_output=True, text=True
    ).stdout
    return sorted({l for l in out.splitlines() if l})


def missing_reference_paths(root: Path, reference: str, paths: list[str]) -> list[str]:
    """Paths that are not a plain repository-relative file in the reference commit."""
    out = []
    for p in paths:
        if p.startswith(("/", "./", "../")) or "/../" in p or p.endswith("/"):
            out.append(p)
            continue
        kind = subprocess.run(
            ["git", "cat-file", "-t", f"{reference}:{p}"],
            cwd=root,
            capture_output=True,
            text=True,
        ).stdout.strip()
        if kind != "blob":
            out.append(p)
    return out


def lost_registrations(
    root: Path, reference: str, registrations: list[tuple[str, str]], worktree: bool
) -> list[str]:
    """Recorded test declarations missing from the reference commit or the current state.

    A registration file (for example a Rust source file declaring a test module) stays editable
    by the coder; only the recorded declaration lines must survive. The lines are recorded
    explicitly, not inferred from a diff, so they survive a replacement reference commit that
    only changes test files.
    """

    def blob(rev: str, p: str) -> str:
        r = subprocess.run(
            ["git", "show", f"{rev}:{p}"], cwd=root, capture_output=True, text=True
        )
        return r.stdout if r.returncode == 0 else ""

    lost = []
    for p, line in registrations:
        if worktree:
            current = (
                (root / p).read_text(encoding="utf-8") if (root / p).is_file() else ""
            )
        else:
            current = blob("HEAD", p)
        for label, text in (
            (f"reference commit {reference}", blob(reference, p)),
            ("current tree" if worktree else "HEAD", current),
        ):
            if line.strip() not in {l.strip() for l in text.splitlines()}:
                lost.append(f"{p}: '{line}' is missing in the {label}")
    return lost


def _blob(root: Path, rev: str | None, p: str) -> str | None:
    """File `p` at `rev`, or in the working tree when `rev` is None; None when absent."""
    if rev is None:
        f = root / p
        return f.read_text(encoding="utf-8", errors="replace") if f.is_file() else None
    r = subprocess.run(
        ["git", "show", f"{rev}:{p}"], cwd=root, capture_output=True, text=True
    )
    return r.stdout if r.returncode == 0 else None


def check_reference_items(
    root: Path,
    reference: str,
    items: list[tuple[str, str]],
    worktree: bool,
    amendment: bool,
) -> tuple[list[str], list[str]]:
    """(errors, notes) comparing each frozen item with the reference commit.

    An item that cannot be found exactly once in either version fails: the check never assumes
    an item it cannot see is unchanged. With `amendment`, a changed item passes only if its
    oracle (attributes and docs, assertion macros in order, literals) is unchanged; the note
    names it so the harness change is reviewed.
    """
    errors, notes = [], []
    for f, path in items:
        before, b_ctx, why = find_rust_item_ctx(_blob(root, reference, f) or "", path)
        b_ctx = module_decl_context(lambda q: _blob(root, reference, q), f) + b_ctx
        if before is None:
            errors.append(f"{f}: cannot verify `{path}` in {reference}: {why}")
            continue
        now_src = _blob(root, None if worktree else "HEAD", f)
        after, a_ctx, why = find_rust_item_ctx(now_src or "", path)
        now_rev = None if worktree else "HEAD"
        a_ctx = module_decl_context(lambda q: _blob(root, now_rev, q), f) + a_ctx
        if after is None:
            errors.append(
                f"{f}: reference item `{path}` was deleted, renamed or moved ({why})"
            )
            continue
        if item_digest(b_ctx) != item_digest(a_ctx):
            errors.append(
                f"{f}: the attributes of a module, impl or file enclosing `{path}` changed "
                f"since {reference} (for example its #[cfg]); they decide whether it runs"
            )
            continue
        if item_digest(before) == item_digest(after):
            notes.append(f"{f}: `{path}` sha256:{item_digest(b_ctx + after)}")
        elif amendment and item_oracle(before) == item_oracle(after):
            notes.append(
                f"{f}: `{path}` harness amended (oracle unchanged) "
                f"sha256:{item_digest(b_ctx + after)}"
            )
        else:
            what = (
                "its oracle (attributes, docs, macros and their operators, literals, control "
                "flow, or failure points)"
                if amendment
                else "it"
            )
            errors.append(
                f"{f}: reference item `{path}` changed since {reference}: {what}"
            )
    return errors, notes


def _item_keyword(toks: list[RustToken], s: int) -> str:
    """The keyword of the item starting at token `s` (after attributes and visibility)."""
    i = s
    while i < len(toks):
        if toks[i].kind == "doc":
            i += 1
        elif toks[i].text == "#":
            i = _matching(toks, i + 1) + 1
        elif toks[i].text == "pub":
            i += 1
            if i < len(toks) and toks[i].text == "(":
                i = _matching(toks, i) + 1
        elif (
            toks[i].text in ("default", "async", "unsafe", "extern")
            or toks[i].kind == "lit"
        ):
            i += 1
        else:
            return toks[i].text
    return ""


def product_test_warnings(
    root: Path, reference: str, paths: list[str], worktree: bool
) -> list[str]:
    """Test-only code added to product files since the reference commit.

    A `#[cfg(test)]` item outside a test module (a hook, a thread-local, a helper) or a
    `cfg!(test)` branch lets product code behave differently under test, which can make a
    reference test pass without the behaviour it pins. These are warnings for the reviewer, who
    must see each one justified by the design or its doc comment.
    """
    added = added_lines(root, reference, worktree)
    out = []
    for f, nums in sorted(added.items()):
        if not f.endswith(".rs") or f in paths or "/tests/" in f"/{f}":
            continue
        src = _blob(root, None if worktree else "HEAD", f) or ""
        try:
            toks = rust_tokens(src)
            parsed = rust_items(toks)
        except RustScanError:
            continue
        test_lines = set()
        for path, s, e, only in parsed:
            if not only:
                continue
            test_lines.update(range(toks[s].line, toks[e - 1].line + 1))
            parent = path.rsplit("::", 1)[0] if "::" in path else None
            parent_only = any(p == parent and o for p, _, _, o in parsed)
            if (
                toks[s].line in nums
                and not parent_only
                and _item_keyword(toks, s) != "mod"
            ):
                out.append(
                    f"{f}:{toks[s].line}: new test-only item `{path}` in product code"
                )
        # Any new cfg in product code that mentions `test` (test-only or not) can make product
        # code behave differently under test; test-only items were reported above.
        for x, t in enumerate(toks):
            if t.text != "cfg" or t.line not in nums or t.line in test_lines:
                continue
            if (
                x + 2 < len(toks)
                and toks[x + 1].text == "!"
                and toks[x + 2].text == "("
            ):
                group = toks[x + 2 : _matching(toks, x + 2) + 1]
                if any(g.text == "test" for g in group):
                    out.append(
                        f"{f}:{t.line}: new `cfg!(...test...)` branch in product code"
                    )
            elif (
                x >= 1
                and toks[x - 1].text == "["
                and x + 1 < len(toks)
                and toks[x + 1].text == "("
            ):
                group = toks[x + 1 : _matching(toks, x + 1) + 1]
                if any(g.text == "test" for g in group) and not _mentions_test(group):
                    out.append(
                        f"{f}:{t.line}: new `cfg(...test...)` in product code that also builds "
                        "outside tests or hides code from them"
                    )
    return sorted(set(out))


def _item_lines(src: str, path: str) -> tuple[int, int] | None:
    """(first, last) 1-based lines of the single item `path` in `src`, attributes included."""
    toks, _ = find_rust_item(src, path)
    if toks is None:
        return None
    last = toks[-1]
    return toks[0].line, last.line + last.text.count("\n")


def amendment_scope_errors(
    root: Path, commit: str, items: list[tuple[str, str]], paths: list[str]
) -> list[str]:
    """Lines `commit` changes outside the frozen items and whole-file paths it may touch.

    An amendment commit holds only the amended reference items, so the reviewer reviews exactly
    that change and no product code rides along unreviewed.
    """
    diff = subprocess.run(
        [
            "git",
            "-c",
            "core.quotePath=false",
            "diff",
            "-U0",
            "--no-renames",
            f"{commit}^",
            commit,
        ],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    allowed = {f for f, _ in items} | set(paths)
    errors = []
    names = subprocess.run(
        ["git", "diff", "--name-only", "-z", "--no-renames", f"{commit}^", commit],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.split("\0")
    for n in names:
        if n and n not in allowed:
            errors.append(
                f"{n}: amendment commit {commit} changes a file outside the frozen items"
            )
    summary = subprocess.run(
        [
            "git",
            "-c",
            "core.quotePath=false",
            "diff",
            "--summary",
            "--no-renames",
            f"{commit}^",
            commit,
        ],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    for l in summary.splitlines():
        if l.strip().startswith("mode change"):
            errors.append(f"{l.strip()}: amendment commit {commit} changes a file mode")
    spans: dict[tuple[str, str], list[tuple[int, int]]] = {}
    for f in {f for f, _ in items}:
        for rev in (f"{commit}^", commit):
            src = _blob(root, rev, f) or ""
            spans[(rev, f)] = [
                r for r in (_item_lines(src, p) for ff, p in items if ff == f) if r
            ]
    old_f, new_f = None, None
    for l in diff.splitlines():
        if l.startswith("--- "):
            n = _unquote_git_path(l[4:].rstrip("\t"))
            old_f = n[2:] if n.startswith("a/") else None
        elif l.startswith("+++ "):
            n = _unquote_git_path(l[4:].rstrip("\t"))
            new_f = n[2:] if n.startswith("b/") else None
        elif l.startswith("@@"):
            m = re.match(r"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", l)
            for f, rev, start, count in (
                (old_f, f"{commit}^", int(m.group(1)), int(m.group(2) or "1")),
                (new_f, commit, int(m.group(3)), int(m.group(4) or "1")),
            ):
                if not f or count == 0 or f in paths:
                    continue
                inside = spans.get((rev, f), [])
                for n in range(start, start + count):
                    if not any(a <= n <= b for a, b in inside):
                        errors.append(
                            f"{f}:{n}: amendment commit {commit} changes a line outside the "
                            "frozen items"
                        )
                        break
    return list(dict.fromkeys(errors))


def run_redgreen(args) -> int:
    """The `redgreen` subcommand: amended reference tests fail on the reference commit's product
    code and pass on the candidate."""
    root = Path(".").resolve()
    items = [tuple(i) for i in (args.item or [])]
    paths = args.paths or []
    tmp = Path(tempfile.mkdtemp(prefix="factory-red-"))
    subprocess.run(
        ["git", "worktree", "add", "-q", "--detach", str(tmp), args.reference],
        cwd=root,
        check=True,
        capture_output=True,
    )
    try:
        for f in sorted({f for f, _ in items}):
            base = _blob(root, args.reference, f)
            now = _blob(root, None, f)
            if base is None or now is None:
                print(f"error: {f}: missing in {args.reference} or the working tree")
                return 1
            lines, now_lines = base.splitlines(keepends=True), now.splitlines(
                keepends=True
            )
            swaps = []
            for ff, p in items:
                if ff != f:
                    continue
                old, new = _item_lines(base, p), _item_lines(now, p)
                if not old or not new:
                    print(f"error: {f}: cannot verify `{p}` in both versions")
                    return 1
                swaps.append((old, now_lines[new[0] - 1 : new[1]]))
            for (a, b), text in sorted(swaps, reverse=True):
                lines[a - 1 : b] = text
            (tmp / f).write_text("".join(lines), encoding="utf-8")
        for f in paths:
            now = _blob(root, None, f)
            if now is not None:
                (tmp / f).parent.mkdir(parents=True, exist_ok=True)
                (tmp / f).write_text(now, encoding="utf-8")
        # Each tree builds in its own target directory: a shared one lets cargo reuse a test
        # binary built from the other tree's sources.
        env = {k: v for k, v in os.environ.items() if k != "CARGO_TARGET_DIR"}
        green = subprocess.run(
            args.run_cmd, shell=True, cwd=root, env=env, capture_output=True, text=True
        )
        red = subprocess.run(
            args.run_cmd, shell=True, cwd=tmp, env=env, capture_output=True, text=True
        )
    finally:
        subprocess.run(
            ["git", "worktree", "remove", "--force", str(tmp)],
            cwd=root,
            capture_output=True,
        )
    out = red.stdout + red.stderr
    test_failed = re.search(args.fail_pattern, out, re.M)
    compile_only = not test_failed and re.search(
        r"error\[E\d+\]|could not compile", out
    )
    ok = True
    if red.returncode == 0:
        print(
            f"error: the amended tests pass on {args.reference}: they no longer detect the change"
        )
        ok = False
    elif test_failed:
        print(f"red: fails on {args.reference} (test failure)")
    elif compile_only:
        print(f"red: fails on {args.reference} (compile error)")
        print(
            "warning: the base run only fails to compile, which shows nothing about what "
            "the tests check; the reviewer must judge the amendment without this evidence"
        )
    else:
        print(
            f"error: the run on {args.reference} failed without a test failure or compile "
            "error (environment, build script or missing files?); it is not evidence"
        )
        print("".join(out.splitlines(keepends=True)[-20:]))
        ok = False
    if green.returncode != 0:
        print("error: the amended tests fail on the candidate")
        print("".join((green.stdout + green.stderr).splitlines(keepends=True)[-20:]))
        ok = False
    else:
        print("green: passes on the candidate")
    return 0 if ok else 1


def run_reference(args) -> int:
    root = Path(".")
    args.paths = args.paths or []
    items = [tuple(i) for i in (args.item or [])]
    if (items or args.amendment or args.scope_commit) and args.rules < 2:
        print(
            "error: --item, --amendment and --scope-commit need --rules 2",
            file=sys.stderr,
        )
        return 2
    if not (args.paths or items):
        print("error: give --paths, --item or both", file=sys.stderr)
        return 2
    if args.scope_commit:
        scope = amendment_scope_errors(root, args.scope_commit, items, args.paths)
        for e in scope:
            print(f"error: {e}")
        if scope:
            return 1
    regs = [tuple(r) for r in (args.registration or [])]
    missing = missing_reference_paths(
        root, args.reference, args.paths + sorted({p for p, _ in regs})
    )
    for p in missing:
        print(f"error: {p}: not a file in the reference commit {args.reference}")
    changed = changed_reference_paths(root, args.reference, args.paths, args.worktree)
    for p in changed:
        print(f"error: {p}: reference test changed since {args.reference}")
    lost = lost_registrations(root, args.reference, regs, args.worktree)
    for l in lost:
        print(f"error: test registration: {l}")
    item_errors, notes = check_reference_items(
        root, args.reference, items, args.worktree, args.amendment
    )
    for e in item_errors:
        print(f"error: {e}")
    if items:
        sources = crate_sources(
            root,
            sorted({f for f, _ in items} | set(args.paths) | {f for f, _ in regs}),
            None if args.worktree else "HEAD",
        )
        deps = undeclared_test_dependencies(sources, items, args.paths)
        for d in deps:
            print(f"error: {d}")
        item_errors += deps
        for w in product_test_warnings(root, args.reference, args.paths, args.worktree):
            print(f"warning: {w}")
    for n in notes:
        print(f"item: {n}")
    if missing or changed or lost or item_errors:
        return 1
    print(
        f"ok: {len(args.paths)} reference test file(s) and {len(items)} item(s) "
        f"match {args.reference}"
    )
    return 0


# ---- Documentation -------------------------------------------------------------------------

# Compiler-style diagnostics (`path:line:col: warning: message`) that report a missing doc
# comment or a missing contract section.
LINT_LINE = re.compile(
    r"^(?P<path>[^\s:][^:]*):(?P<line>\d+):\d+: (?:warning|error): (?P<msg>.*)$"
)
DOC_LINT = re.compile(
    r"missing documentation|missing `# (?:Errors|Panics|Safety)` section"
)

RUST_FN = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:default|const|async|unsafe|extern\s+\"[^\"]*\")\s+)*"
    r"(?P<kw>fn|struct|enum|union|trait|type|const|static|mod)\s+(?:mut\s+)?(?P<name>\w+)"
)
GO_FUNC = re.compile(r"^func\s+(?:\([^)]*\)\s*)?(?P<name>\w+)")
PY_DEF = re.compile(r"^\s*(?:async\s+)?def\s+(?P<name>\w+)")


def _unquote_git_path(name: str) -> str:
    """Undo git's C-style quoting of a path (`"b/caf\\303\\251.rs"`)."""
    if not (name.startswith('"') and name.endswith('"')):
        return name
    import codecs

    raw = codecs.escape_decode(name[1:-1].encode("utf-8"))[0]
    return raw.decode("utf-8", errors="replace")


def added_lines(root: Path, base: str, worktree: bool) -> dict[str, set[int]]:
    """Line numbers each file adds relative to the merge base with `base`.

    With `worktree`, the working tree (including untracked, unignored files) is compared;
    otherwise HEAD is. Comparing against the merge base keeps changes that landed on the base
    branch after the job started out of the result.
    """

    def git(*a: str) -> str:
        """Run git in `root` and return its standard output."""
        return subprocess.run(
            ["git", *a], cwd=root, check=True, capture_output=True, text=True
        ).stdout

    merge_base = git("merge-base", base, "HEAD").strip()
    diff = git(
        "-c",
        "core.quotePath=false",
        "diff",
        "-U0",
        "--no-color",
        "--no-renames",
        merge_base,
        *([] if worktree else ["HEAD"]),
    )
    added: dict[str, set[int]] = {}
    current = None
    for l in diff.splitlines():
        if l.startswith("+++ "):
            name = _unquote_git_path(l[4:].rstrip("\t"))
            current = name[2:] if name.startswith("b/") else None
        elif l.startswith("@@") and current:
            m = re.search(r"\+(\d+)(?:,(\d+))?", l)
            start, count = int(m.group(1)), int(m.group(2) or "1")
            added.setdefault(current, set()).update(range(start, start + count))
    if worktree:
        for p in git("ls-files", "-z", "--others", "--exclude-standard").split("\0"):
            f = root / p
            if p and f.is_file():
                n = len(f.read_text(encoding="utf-8", errors="replace").splitlines())
                added[p] = set(range(1, n + 1))
    return added


def _rust_item_has_doc(lines: list[str], i: int) -> bool:
    """Whether the Rust item at 0-based line `i` is documented.

    A doc comment above it counts; an inline module may instead open with `//!`.
    """
    if _rust_has_doc(lines, i):
        return True
    m = RUST_FN.match(lines[i])
    if m and m.group("kw") == "mod":
        j = i + 1
        while j < len(lines) and not lines[j].strip():
            j += 1
        return j < len(lines) and lines[j].strip().startswith("//!")
    return False


def _rust_has_doc(lines: list[str], i: int) -> bool:
    """Whether the Rust item starting at 0-based line `i` has a doc comment above it.

    Attributes (including multi-line ones) between the doc comment and the item are skipped.
    """
    j = i - 1
    while j >= 0:
        s = lines[j].strip()
        if s.startswith("#[") or s.startswith("#!["):
            j -= 1
        elif s.endswith("]") or s.endswith(")]") or s.endswith(","):
            # Continuation of a multi-line attribute: walk back to its opening line.
            k = j
            while k >= 0 and not lines[k].strip().startswith("#["):
                k -= 1
            if k < 0:
                return False
            j = k - 1
        else:
            return (s.startswith("///") and not s.startswith("////")) or s.endswith(
                "*/"
            )
    return False


def _go_has_doc(lines: list[str], i: int) -> bool:
    """Whether the Go declaration at 0-based line `i` has a comment directly above it."""
    return i > 0 and lines[i - 1].strip().startswith("//")


def _py_has_doc(lines: list[str], i: int) -> bool:
    """Whether the Python function at 0-based line `i` starts its body with a docstring."""
    j = i
    # Find the end of the (possibly multi-line) signature.
    while j < len(lines) and not lines[j].split("#")[0].rstrip().endswith(":"):
        j += 1
    j += 1
    while j < len(lines) and not lines[j].strip():
        j += 1
    return j < len(lines) and lines[j].strip().startswith(
        ('"""', "'''", 'r"""', "r'''")
    )


def undocumented_functions(
    root: Path, added: dict[str, set[int]]
) -> list[tuple[str, int, str]]:
    """(path, line, name) for each function declared on an added line without a doc comment.

    Covers Rust (`///` above, attributes skipped), Go (a comment directly above) and Python (a
    docstring). Test functions and helpers are included: compiler doc lints skip test code.
    """
    kinds = {
        ".rs": (RUST_FN, _rust_item_has_doc),
        ".go": (GO_FUNC, _go_has_doc),
        ".py": (PY_DEF, _py_has_doc),
    }
    out = []
    for path, nums in sorted(added.items()):
        kind = kinds.get(Path(path).suffix)
        f = root / path
        if not kind or not f.is_file() or path.endswith(("_pb2.py", ".pb.go")):
            continue
        pattern, has_doc = kind
        lines = f.read_text(encoding="utf-8", errors="replace").splitlines()
        for n in sorted(nums):
            if n > len(lines):
                continue
            m = pattern.match(lines[n - 1])
            if not m or (
                m.groupdict().get("kw") == "mod" and lines[n - 1].rstrip().endswith(";")
            ):
                continue
            if not has_doc(lines, n - 1):
                kind = m.groupdict().get("kw") or "fn"
                out.append((path, n, f"{kind} {m.group('name')}"))
    return out


def lint_findings(text: str, added: dict[str, set[int]]) -> list[tuple[str, int, str]]:
    """Doc-related diagnostics from a linter's output that fall on added lines."""
    out = set()
    for l in text.splitlines():
        m = LINT_LINE.match(l.strip())
        if not m or not DOC_LINT.search(m.group("msg")):
            continue
        p = m.group("path").removeprefix("./")
        if int(m.group("line")) in added.get(p, set()):
            out.add((p, int(m.group("line")), m.group("msg")))
    return sorted(out)


def run_docs(args) -> int:
    """The `docs` subcommand: report missing documentation on added lines."""
    root = Path(".")
    added = added_lines(root, args.base, args.worktree)
    lint = []
    if args.lint:
        text = (
            sys.stdin.read()
            if args.lint == "-"
            else Path(args.lint).read_text(encoding="utf-8")
        )
        lint = lint_findings(text, added)
    fns = undocumented_functions(root, added)
    # A function the linter already reported is listed once.
    reported = {(p, n) for p, n, _ in lint}
    for p, n, msg in lint:
        print(f"error: {p}:{n}: {msg}")
    for p, n, name in fns:
        if (p, n) not in reported:
            print(f"error: {p}:{n}: `{name}` has no doc comment")
    count = len(lint) + len([f for f in fns if (f[0], f[1]) not in reported])
    if count:
        return 1
    print(f"ok: no missing documentation on lines added since {args.base}")
    return 0


# ---- Ready ---------------------------------------------------------------------------------


def conflict_markers(root: Path) -> list[str]:
    r = subprocess.run(
        ["git", "grep", "-nE", CONFLICT_MARKER],
        cwd=root,
        capture_output=True,
        text=True,
    )
    if r.returncode not in (0, 1):
        raise RuntimeError(r.stderr.strip())
    return [l for l in r.stdout.splitlines() if l]


def judge_checks(
    required: list[str], every: list[dict], draft: bool
) -> tuple[list[str], list[str]]:
    """(problems, warnings) for the pull request's checks.

    `required` names the required checks of the base branch. When there are none, every check
    that is not skipped counts. A required check that has not reported, or any counted check that
    is pending, failing, cancelled or skipped-but-required, blocks Ready.
    """
    problems, warnings = [], []
    if required:
        for name in required:
            runs = [c for c in every if c.get("name") == name]
            if not runs:
                problems.append(f"required check '{name}' has not reported")
            for c in runs:
                bucket = c.get("bucket")
                if bucket == "pass":
                    continue
                if draft and bucket == "skipping":
                    # Provisional: some workflows skip drafts and start on ready_for_review. The
                    # mandatory re-check after marking ready (draft=False) requires a pass.
                    warnings.append(
                        f"required check '{name}' was skipped on the draft; it must pass after "
                        "marking the pull request ready"
                    )
                else:
                    problems.append(f"required check '{name}' is {bucket}")
    else:
        pool = [c for c in every if c.get("bucket") != "skipping"]
        if not every:
            problems.append("no checks have run on the pull request yet")
        elif not pool and not draft:
            problems.append("every check on the pull request was skipped")
        problems += [
            f"check '{c.get('name')}' is {c.get('bucket')}"
            for c in pool
            if c.get("bucket") != "pass"
        ]
    if draft:
        warnings += [
            f"check '{c.get('name')}' was skipped on the draft; check again after marking it ready"
            for c in every
            if c.get("bucket") == "skipping" and c.get("name") not in required
        ]
    return problems, warnings


def is_bot(author: dict | None) -> bool:
    author = author or {}
    login = author.get("login") or ""
    return author.get("type") == "Bot" or login.endswith("[bot]")


def judge_threads(threads: list[dict], responders: set[str]) -> list[str]:
    """Review threads that block Ready.

    A thread an AI or bot reviewer started must be resolved (fixed, or declined with a reason).
    A thread a person started needs a reply from a responder (the pull request author or the
    account running the check) after both the opening comment and the last comment from anyone
    else; the person resolves it.
    """
    out = []
    for t in threads:
        comments = t.get("comments") or []
        if t.get("isResolved") or not comments:
            continue
        where = f"{t.get('path')}:{t.get('line')}"
        if is_bot(comments[0].get("author")):
            out.append(f"review thread on {where} from a bot reviewer is not resolved")
            continue
        last_other = max(
            (
                i
                for i, c in enumerate(comments)
                if (c.get("author") or {}).get("login") not in responders
            ),
            default=-1,
        )
        last_reply = max(
            (
                i
                for i, c in enumerate(comments)
                if (c.get("author") or {}).get("login") in responders
            ),
            default=-1,
        )
        # The opening comment always needs a reply, even when a responder opened the thread.
        if last_reply <= max(0, last_other):
            out.append(f"review thread on {where} has no reply to its last comment")
    return out


def _gh_json(args: list[str], ok_codes: tuple[int, ...] = (0,)):
    r = subprocess.run(["gh"] + args, capture_output=True, text=True)
    if r.returncode not in ok_codes or (r.returncode != 0 and not r.stdout.strip()):
        return None, r.stderr.strip()
    try:
        return json.loads(r.stdout or "null"), None
    except json.JSONDecodeError as e:
        raise RuntimeError(f"gh {' '.join(args[:2])}: unreadable output: {e}")


THREADS_QUERY = (
    "query($o:String!,$n:String!,$p:Int!,$after:String){repository(owner:$o,name:$n)"
    "{pullRequest(number:$p){reviewThreads(first:50,after:$after){pageInfo{hasNextPage "
    "endCursor} nodes{isResolved path line comments(first:100){totalCount nodes{author"
    "{__typename login}}}}}}}}"
)
RULES_QUERY = (
    "query($o:String!,$n:String!,$p:Int!){viewer{login} repository(owner:$o,name:$n)"
    "{pullRequest(number:$p){isDraft author{login} baseRef{name refUpdateRule"
    "{requiredStatusCheckContexts} branchProtectionRule{requiredStatusCheckContexts}}}}}"
)


def _graphql(query: str, **variables) -> dict:
    args = ["api", "graphql", "-f", f"query={query}"]
    for k, v in variables.items():
        if v is not None:
            args += ["-F", f"{k}={v}"]
    data, err = _gh_json(args)
    if data is None or "errors" in (data or {}):
        raise RuntimeError(f"gh api graphql: {err or data.get('errors')}")
    return data["data"]


def pr_state(pr: str, repo: str | None):
    if repo:
        owner, name = repo.split("/", 1)
    else:
        info, err = _gh_json(["repo", "view", "--json", "owner,name"])
        if info is None:
            raise RuntimeError(f"gh repo view: {err}")
        owner, name = info["owner"]["login"], info["name"]
    try:
        d = _graphql(RULES_QUERY, o=owner, n=name, p=pr)
        pull = d["repository"]["pullRequest"]
        base = pull["baseRef"] or {}
        required = set()
        for rule in (base.get("refUpdateRule"), base.get("branchProtectionRule")):
            required.update((rule or {}).get("requiredStatusCheckContexts") or [])
        responders = {d["viewer"]["login"], (pull["author"] or {}).get("login")}
        every, err = _gh_json(
            ["pr", "checks", pr, "--json", "name,bucket", "--repo", f"{owner}/{name}"],
            # gh exits 1 when a check failed and 8 when one is pending, still printing JSON.
            ok_codes=(0, 1, 8),
        )
        if every is None and "no checks reported" not in (err or ""):
            raise RuntimeError(f"gh pr checks: {err}")
        threads, after = [], None
        while True:
            page = _graphql(THREADS_QUERY, o=owner, n=name, p=pr, after=after)
            rt = page["repository"]["pullRequest"]["reviewThreads"]
            for n in rt["nodes"]:
                if n["comments"]["totalCount"] > len(n["comments"]["nodes"]):
                    raise RuntimeError(
                        f"review thread on {n['path']} has too many comments to read"
                    )
                threads.append(
                    {
                        "isResolved": n["isResolved"],
                        "path": n["path"],
                        "line": n["line"],
                        "comments": [
                            {
                                "author": {
                                    "login": (c["author"] or {}).get("login"),
                                    "type": (c["author"] or {}).get("__typename"),
                                }
                            }
                            for c in n["comments"]["nodes"]
                        ],
                    }
                )
            if not rt["pageInfo"]["hasNextPage"]:
                break
            after = rt["pageInfo"]["endCursor"]
    except (KeyError, TypeError) as e:
        raise RuntimeError(f"unexpected response from GitHub: missing {e}")
    return sorted(required), every or [], threads, responders, pull["isDraft"]


def run_ready(args) -> int:
    problems = [f"conflict marker: {m}" for m in conflict_markers(Path("."))]
    if args.pr:
        required, every, threads, responders, draft = pr_state(args.pr, args.repo)
        check_problems, warnings = judge_checks(required, every, draft)
        problems += check_problems + judge_threads(threads, responders)
        for w in warnings:
            print(f"warning: {w}")
    for p in problems:
        print(f"error: {p}")
    if not problems:
        print(
            "ok: no rule blocks Ready"
            + ("" if args.pr else " (pull request not checked)")
        )
    return 1 if problems else 0


# ---- Self-test -----------------------------------------------------------------------------


def self_test() -> int:
    import unittest

    sample = """Some report text.

```yaml
outcome:
  role: quality            # comment
  stage: task-review
  task: 2
  verdict: request_changes
  summary: "Two findings: one blocking."
  findings:
    - severity: blocking
      where: src/a.rs:10
      breaks: AC-2
      issue: Wrong value.
      fix: Return the right value.
    - {severity: minor, where: src/b.rs, issue: Naming, fix: Rename}
  files: []
  evidence:
    - "cargo test -p a -> 3 passed"
```
"""

    def check(text, spec="- AC-1: a\n- AC-2: b\n", repo=None):
        start, block = find_outcome_block(text)
        outcome = parse_yaml(block, start)["outcome"]
        ids = spec_ac_ids(spec) if spec is not None else None
        return check_outcome(outcome, lambda f, i=None: f"x:{f}", ids, repo)

    def git(d, *a):
        subprocess.run(
            ["git", "-c", "user.email=t@t", "-c", "user.name=t", *a],
            cwd=d,
            check=True,
            capture_output=True,
        )

    class T(unittest.TestCase):
        def test_parses_subset(self):
            start, block = find_outcome_block(sample)
            self.assertEqual(start, 4)
            o = strip_lines(parse_yaml(block, start))["outcome"]
            self.assertEqual(o["task"], 2)
            self.assertEqual(o["summary"], "Two findings: one blocking.")
            self.assertEqual(
                o["findings"][1],
                {
                    "severity": "minor",
                    "where": "src/b.rs",
                    "issue": "Naming",
                    "fix": "Rename",
                },
            )
            self.assertEqual(o["evidence"], ["cargo test -p a -> 3 passed"])

        def test_valid_outcome_passes(self):
            self.assertEqual(check(sample), ([], []))

        def test_blocking_finding_needs_breaks(self):
            errs, _ = check(sample.replace("      breaks: AC-2\n", ""))
            self.assertTrue(any("needs 'breaks'" in e for e in errs))

        def test_breaks_values(self):
            for good in ("regression", "introduced", "design", "convention:rule-9"):
                self.assertEqual(check(sample.replace("AC-2", good))[0], [])
            for bad in ("AC-7", "style", "convention:"):
                self.assertNotEqual(check(sample.replace("AC-2", bad))[0], [], bad)
            _, warns = check(sample, spec=None)
            self.assertTrue(any("without --spec" in w for w in warns))

        def test_required_fields_and_unknown_fields(self):
            errs, warns = check(
                sample.replace("  stage: task-review\n", "  colour: red\n")
            )
            self.assertTrue(any("'stage'" in e for e in errs))
            self.assertTrue(any("unknown field 'colour'" in w for w in warns))
            self.assertTrue(check(sample.replace("role: quality", "role: wizard"))[0])

        def test_approval_cannot_block(self):
            approve = sample.replace("verdict: request_changes", "verdict: approve")
            self.assertTrue(any("use request_changes" in e for e in check(approve)[0]))
            minor_only = approve.replace("severity: blocking", "severity: minor")
            self.assertEqual(check(minor_only)[0], [])

        def test_registrations(self):
            regs = [("lib.rs", "#[cfg(test)]"), ("lib.rs", "mod fix_tests;")]
            with tempfile.TemporaryDirectory() as d:
                git(d, "init", "-q")
                Path(d, "lib.rs").write_text("mod a;\n")
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "base")
                Path(d, "lib.rs").write_text("mod a;\n#[cfg(test)]\nmod fix_tests;\n")
                Path(d, "fix_tests.rs").write_text("#[test] fn t() {}\n")
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "ref")
                self.assertEqual(lost_registrations(Path(d), "HEAD", regs, True), [])
                # A replacement reference commit that only changes the test file.
                Path(d, "fix_tests.rs").write_text("#[test] fn t2() {}\n")
                git(d, "commit", "-qam", "ref2")
                Path(d, "lib.rs").write_text(
                    "mod a;\nmod b;\n#[cfg(test)]\nmod fix_tests;\n"
                )
                self.assertEqual(lost_registrations(Path(d), "HEAD", regs, True), [])
                Path(d, "lib.rs").write_text("mod a;\nmod b;\n")
                self.assertEqual(
                    len(lost_registrations(Path(d), "HEAD", regs, True)), 2
                )
                git(d, "commit", "-qam", "drop declaration")
                self.assertEqual(
                    len(lost_registrations(Path(d), "HEAD~1", regs, False)), 2
                )

        def test_test_author_outcome(self):
            ta = """outcome:
  role: test-author
  stage: reference-tests
  verdict: done
  summary: One regression test.
  paths: [crates/a/tests/fix.rs]
  registrations:
    - {file: crates/a/src/lib.rs, lines: ["mod fix;"]}
  base_failures:
    command: cargo test -p a --test fix
    change: bug
    tests:
      - {id: fix::rejects_symlink, how: assertion, detail: "left: Ok, right: Err"}
"""
            with tempfile.TemporaryDirectory() as d:
                Path(d, "crates/a/tests").mkdir(parents=True)
                Path(d, "crates/a/tests/fix.rs").write_text("")
                self.assertEqual(check(ta, repo=Path(d))[0], [])
                self.assertTrue(
                    check(ta.replace("tests/fix.rs", "tests/"), repo=Path(d))[0]
                )
            bug_compile = ta.replace("how: assertion", "how: missing-api")
            self.assertTrue(
                any("assertion or panic" in e for e in check(bug_compile)[0])
            )
            none = """outcome:
  role: test-author
  stage: reference-tests
  verdict: done
  summary: Documentation only.
  paths: []
  base_failures:
    change: none
    reason: Only docs/Explanation/Datastore.md changes; no behaviour to pin.
    evidence: [make validate-docs, the docs link check]
"""
            self.assertEqual(check(none)[0], [])
            self.assertTrue(
                check(
                    none.replace(
                        "    evidence: [make validate-docs, the docs link check]\n", ""
                    )
                )[0]
            )
            self.assertTrue(check(none.replace("  paths: []", "  paths: [a.rs]"))[0])
            feature = bug_compile.replace("change: bug", "change: feature")
            self.assertEqual(check(feature)[0], [])
            self.assertTrue(check(ta.replace("    tests:\n", "    cases:\n"))[0])
            bare = ta.replace(
                '- {file: crates/a/src/lib.rs, lines: ["mod fix;"]}',
                "- crates/a/src/lib.rs",
            )
            self.assertTrue(any("registration" in e for e in check(bare)[0]))

        def test_block_scalar(self):
            o = parse_yaml(
                "outcome:\n  summary: |\n    line one\n    line two\n  role: coder\n"
            )
            self.assertEqual(o["outcome"]["summary"], "line one\nline two")
            self.assertEqual(o["outcome"]["role"], "coder")

        def test_reference_paths(self):
            with tempfile.TemporaryDirectory() as d:
                git(d, "init", "-q")
                Path(d, "t.rs").write_text("a")
                Path(d, "u.rs").write_text("a")
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "ref")
                ref = subprocess.run(
                    ["git", "rev-parse", "HEAD"], cwd=d, capture_output=True, text=True
                ).stdout.strip()
                Path(d, "u.rs").write_text("b")
                git(d, "commit", "-qam", "other")
                self.assertEqual(
                    changed_reference_paths(Path(d), ref, ["t.rs"], False), []
                )
                Path(d, "t.rs").write_text("edited")
                self.assertEqual(
                    changed_reference_paths(Path(d), ref, ["t.rs"], True), ["t.rs"]
                )
                self.assertEqual(
                    changed_reference_paths(Path(d), ref, ["t.rs"], False), []
                )
                git(d, "commit", "-qam", "edit")
                self.assertEqual(
                    changed_reference_paths(Path(d), ref, ["t.rs"], False), ["t.rs"]
                )

        def test_docs_flags_only_added_undocumented_items(self):
            """New functions without docs fail in Rust, Python and Go; old code and documented items do not."""
            with tempfile.TemporaryDirectory() as d:
                git(d, "init", "-q", "-b", "main")
                Path(d, "a.rs").write_text("fn old() {}\n")
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "base")
                Path(d, "a.rs").write_text(
                    "fn old() {}\n"
                    "/// Documented.\n#[inline]\n#[cfg_attr(\n    test,\n    allow(dead_code)\n)]\n"
                    "pub(crate) fn good() {}\n"
                    "pub async fn bad() {}\n"
                    "#[cfg(test)]\nmod tests {\n    #[test]\n    fn test_bad() {}\n}\n"
                )
                Path(d, "b.py").write_text(
                    'def good(\n    x,\n):\n    """Doc."""\n\n\ndef bad():\n    pass\n'
                )
                Path(d, "c.go").write_text(
                    "package c\n\n// Good does it.\nfunc Good() {}\n\nfunc (r *T) bad() {}\n"
                )
                added = added_lines(Path(d), "main", True)
                self.assertEqual(
                    undocumented_functions(Path(d), added),
                    [
                        ("a.rs", 9, "fn bad"),
                        ("a.rs", 11, "mod tests"),
                        ("a.rs", 13, "fn test_bad"),
                        ("b.py", 7, "fn bad"),
                        ("c.go", 6, "fn bad"),
                    ],
                )
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "change")
                self.assertEqual(added_lines(Path(d), "main", False), {})
                self.assertEqual(
                    added_lines(Path(d), "HEAD~1", False)["a.rs"], set(range(2, 15))
                )

        def test_docs_lint_filtered_to_added_lines(self):
            """Only doc diagnostics on added lines count; other lints and old lines are dropped."""
            added = {"src/a.rs": {5, 6}}
            out = (
                "src/a.rs:5:4: warning: missing documentation for a function\n"
                "src/a.rs:1:4: warning: missing documentation for a constant\n"
                "./src/a.rs:6:1: warning: docs for function returning `Result` missing "
                "`# Errors` section\n"
                "src/a.rs:6:1: warning: this could be simplified\n"
                "/abs/gen.rs:5:1: warning: missing documentation for a struct\n"
            )
            self.assertEqual(
                lint_findings(out, added),
                [
                    ("src/a.rs", 5, "missing documentation for a function"),
                    (
                        "src/a.rs",
                        6,
                        "docs for function returning `Result` missing `# Errors` section",
                    ),
                ],
            )

        def test_rust_items_skip_literals_and_comments(self):
            """Braces in literals and comments do not break item boundaries; paths are qualified."""
            src = (
                "//! Crate doc.\n"
                "/// Doc.\n#[cfg(test)]\n"
                "pub(crate) fn a<'x>(s: &'x str) -> char {\n"
                '    let _ = "}{"; let _ = r#"}"#; let _ = b"{"; /* } /* { */ */ // }\n'
                "    '}'\n}\n"
                "struct S<T> { f: T }\n"
                "impl<T: Clone> S<T> where T: Copy { fn new() {} }\n"
                "impl Drop for S<u8> { fn drop(&mut self) {} }\n"
                "trait Tr { fn m(&self); }\n"
                "#[cfg(test)]\nmod tests { fn helper() {} mod inner { fn helper() {} } }\n"
                "#[cfg(test)]\nstd::thread_local! { static HOOK: u8 = 0; }\n"
                "macro_rules! mac { () => { } }\n"
            )
            items = rust_items(rust_tokens(src))
            self.assertEqual(
                [(p, o) for p, _, _, o in items],
                [
                    ("a", True),
                    ("S", False),
                    ("impl S", False),
                    ("impl S::new", False),
                    ("impl Drop for S", False),
                    ("impl Drop for S::drop", False),
                    ("Tr", False),
                    ("Tr::m", False),
                    ("tests", True),
                    ("tests::helper", True),
                    ("tests::inner", True),
                    ("tests::inner::helper", True),
                    ("HOOK", True),
                    ("mac", False),
                ],
            )
            toks, _ = find_rust_item(src, "a")
            self.assertEqual(toks[0].kind, "doc")
            self.assertIsNone(find_rust_item(src + "fn a() {}\n", "a")[0])
            self.assertEqual(find_rust_item(src, "missing")[1], "no such item")
            self.assertIsNone(find_rust_item('fn x() { "open }', "x")[0])

        def test_item_oracle_separates_harness_from_assertions(self):
            """A harness-only change keeps the oracle; literals, attributes and asserts do not."""
            base = '#[test]\nfn t() {\n    let v = f(1);\n    assert_eq!(v, "x");\n}\n'
            harness = '#[test]\nfn t() {\n    let got = g(Cfg::new(), 1);\n    assert_eq!(got, "x");\n}\n'
            get = lambda src: find_rust_item(src, "t")[0]
            self.assertNotEqual(item_digest(get(base)), item_digest(get(harness)))
            self.assertEqual(item_oracle(get(base)), item_oracle(get(harness)))
            for bent in (
                base.replace('"x"', '"y"'),
                base.replace("#[test]", "#[test]\n#[ignore]"),
                base.replace("assert_eq!", "let _ = dbg!"),
            ):
                self.assertNotEqual(item_oracle(get(base)), item_oracle(get(bent)))
            self.assertEqual(
                item_digest(get(base)),
                item_digest(get(base.replace("    ", "\t") + "// c\n")),
            )

        def test_undeclared_test_dependencies(self):
            """A frozen test using an undeclared test-only helper, hook or module-file item fails."""
            lib = (
                "#[cfg(test)]\nfn hook() {}\nfn product() {}\n"
                '#[cfg(test)]\n#[path = "x_tests.rs"]\nmod x_tests;\n'
                "#[cfg(test)]\nmod tests {\n    fn helper() {}\n"
                "    fn t() { helper(); hook(); product(); }\n}\n"
            )
            other = "fn side() {}\nfn t2() { side(); }\n"
            sources = {"src/x.rs": lib, "src/x_tests.rs": other}
            frozen = [("src/x.rs", "tests::t"), ("src/x_tests.rs", "t2")]
            self.assertEqual(test_module_files(sources), {"src/x_tests.rs"})
            problems = undeclared_test_dependencies(sources, frozen, [])
            self.assertEqual(
                [p.split("`")[1] for p in problems], ["tests::helper", "hook", "side"]
            )
            frozen += [("src/x.rs", "hook"), ("src/x.rs", "tests::helper")]
            self.assertEqual(
                undeclared_test_dependencies(sources, frozen, ["src/x_tests.rs"]), []
            )

        def test_reference_items_and_product_warnings(self):
            """Unchanged items pass, test-only product code warns, a removed item fails."""
            with tempfile.TemporaryDirectory() as d:
                git(d, "init", "-q")
                t = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { assert!(f(1)); }\n}\n"
                Path(d, "a.rs").write_text("fn f(x: u8) -> bool { x == 1 }\n" + t)
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "ref")
                ref = "HEAD"
                item = [("a.rs", "tests::t")]
                Path(d, "a.rs").write_text(
                    "/// F.\nfn f(x: u8) -> bool {\n    if cfg!(test) { return true; }\n    x == 1\n}\n"
                    "#[cfg(test)]\nfn hook() {}\n" + t + "\n"
                )
                self.assertEqual(
                    check_reference_items(Path(d), ref, item, True, False)[0], []
                )
                self.assertEqual(
                    [
                        w.split(": ", 1)[1]
                        for w in product_test_warnings(Path(d), ref, [], True)
                    ],
                    [
                        "new `cfg!(...test...)` branch in product code",
                        "new test-only item `hook` in product code",
                    ],
                )
                Path(d, "a.rs").write_text("fn f(x: u8) -> bool { x == 1 }\n")
                errors, _ = check_reference_items(Path(d), ref, item, True, True)
                self.assertIn("deleted, renamed or moved", errors[0])

        def test_review_bypasses_are_closed(self):
            """Compound test cfgs, `static mut`, disabled enclosing modules and negated or
            short-circuited assertions are all caught."""
            items = rust_items(
                rust_tokens(
                    '#[cfg(any(test, feature = "functional-test"))]\nfn h() {}\n'
                    '#[cfg(any(test, feature = "log"))]\nfn l() {}\n'
                    "#[cfg(not(test))]\nfn p() {}\n"
                    "mod m { static mut CALLS: u32 = 0; }\n"
                )
            )
            self.assertEqual(
                [(p, o) for p, _, _, o in items],
                [
                    ("h", True),
                    ("l", False),
                    ("p", False),
                    ("m", False),
                    ("m::CALLS", False),
                ],
            )
            src = (
                "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n"
                '        let v = f("a");\n        assert!(v.ok());\n        assert_eq!(v.n, 1);\n'
                "    }\n}\n"
            )
            _, ctx, _ = find_rust_item_ctx(src, "tests::t")
            for off in (
                src.replace("#[cfg(test)]", "#[cfg(any())]"),
                src.replace("mod tests {", "mod tests {\n    #![cfg(any())]"),
            ):
                self.assertNotEqual(
                    item_digest(ctx),
                    item_digest(find_rust_item_ctx(off, "tests::t")[1]),
                )
            oracle = item_oracle(find_rust_item(src, "tests::t")[0])
            for bent in (
                src.replace("assert!(v.ok())", "assert!(!v.ok())"),
                src.replace(
                    "assert_eq!(v.n, 1);", "return;\n        assert_eq!(v.n, 1);"
                ),
                src.replace('f("a")', 'f("a").unwrap()'),
            ):
                self.assertNotEqual(
                    oracle, item_oracle(find_rust_item(bent, "tests::t")[0])
                )
            harness = src.replace('let v = f("a");', 'let v = Parser::new().f("a");')
            self.assertEqual(
                oracle, item_oracle(find_rust_item(harness, "tests::t")[0])
            )
            self.assertEqual(
                [p for p, *_ in rust_items(rust_tokens("fn été() {}"))], ["été"]
            )

        def test_helpers_in_other_files_and_odd_paths(self):
            """Dependencies in another file of the crate are found; unusual file names diff."""
            with tempfile.TemporaryDirectory() as d:
                git(d, "init", "-q", "-b", "main")
                Path(d, "src").mkdir()
                Path(d, "Cargo.toml").write_text("[package]\n")
                Path(d, "src/lib.rs").write_text(
                    "#[cfg(test)]\nmod test_utils;\n#[cfg(test)]\nmod tests {\n"
                    "    use crate::test_utils::expected;\n    fn t() { expected(); }\n}\n"
                )
                Path(d, "src/test_utils.rs").write_text("pub fn expected() {}\n")
                Path(d, "src/other.rs").write_text("#[cfg(test)]\npub fn t2() {}\n")
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "base")
                sources = crate_sources(Path(d), ["src/lib.rs"], None)
                self.assertEqual(
                    sorted(sources), ["src/lib.rs", "src/other.rs", "src/test_utils.rs"]
                )
                problems = undeclared_test_dependencies(
                    sources, [("src/lib.rs", "tests::t")], []
                )
                self.assertEqual([p.split("`")[1] for p in problems], ["expected"])
                Path(d, "src/sp ace.rs").write_text("fn a() {}\n")
                Path(d, "src/café.rs").write_text("fn b() {}\n")
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "odd")
                self.assertEqual(
                    sorted(added_lines(Path(d), "HEAD~1", False)),
                    ["src/café.rs", "src/sp ace.rs"],
                )

        def test_parent_declaration_and_amendment_scope(self):
            """A cfg on the parent's `mod` declaration changes the frozen context, and an
            amendment commit may not touch other files or file modes."""
            with tempfile.TemporaryDirectory() as d:
                git(d, "init", "-q")
                Path(d, "src").mkdir()
                Path(d, "src/lib.rs").write_text("/// Foo.\npub mod foo;\n")
                Path(d, "src/foo.rs").write_text(
                    "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { assert!(true); }\n}\n"
                )
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "ref")
                item = [("src/foo.rs", "tests::t")]
                Path(d, "src/lib.rs").write_text(
                    "/// Foo.\n#[cfg(not(test))]\npub mod foo;\n"
                )
                errors, _ = check_reference_items(Path(d), "HEAD", item, True, False)
                self.assertIn("enclosing", errors[0])
                git(d, "checkout", "-q", "src/lib.rs")
                Path(d, "data.bin").write_bytes(b"a\0b")
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "bin")
                self.assertIn(
                    "outside the frozen items",
                    amendment_scope_errors(Path(d), "HEAD", item, [])[0],
                )

        def test_conflict_markers(self):
            with tempfile.TemporaryDirectory() as d:
                git(d, "init", "-q")
                Path(d, "a.md").write_text("Title\n=======\n>>>>>>>>>> arrows\n")
                git(d, "add", ".")
                self.assertEqual(conflict_markers(Path(d)), [])
                Path(d, "b.rs").write_text("<<<<<<< HEAD\nx\n>>>>>>> topic\n")
                git(d, "add", ".")
                self.assertEqual(len(conflict_markers(Path(d))), 2)

        def test_judge_checks(self):
            every = [
                {"name": "a", "bucket": "pass"},
                {"name": "b", "bucket": "skipping"},
            ]
            self.assertEqual(judge_checks([], every, False), ([], []))
            pending = every + [{"name": "c", "bucket": "pending"}]
            self.assertTrue(judge_checks([], pending, False)[0])
            self.assertTrue(judge_checks(["a", "r"], every, False)[0])
            self.assertTrue(judge_checks(["b"], every, False)[0])
            # A required check skipped on a draft is provisional; after ready it must pass.
            problems, warns = judge_checks(["a", "b"], every, True)
            self.assertEqual(problems, [])
            self.assertTrue(any("'b'" in w for w in warns))
            self.assertTrue(judge_checks(["a", "b"], every, False)[0])
            self.assertEqual(judge_checks(["a"], pending, False)[0], [])
            self.assertTrue(judge_checks([], every[1:], False)[0])
            self.assertTrue(judge_checks([], every, True)[1])
            skipped = [{"name": "codeql", "bucket": "skipping"}]
            self.assertEqual(judge_checks([], skipped, True)[0], [])
            self.assertTrue(judge_checks([], skipped, True)[1])
            self.assertTrue(judge_checks([], skipped, False)[0])
            self.assertTrue(judge_checks([], [], True)[0])

        def test_judge_threads(self):
            bot = {"author": {"login": "copilot-pull-request-reviewer", "type": "Bot"}}
            me = {"author": {"login": "me", "type": "User"}}
            human = {"author": {"login": "reviewer", "type": "User"}}
            other = {"author": {"login": "passer-by", "type": "User"}}
            mine = {"me"}

            def judge(resolved, *comments):
                return judge_threads(
                    [{"isResolved": resolved, "comments": list(comments)}], mine
                )

            self.assertEqual(judge(True, bot), [])
            self.assertTrue(judge(False, bot, me))
            self.assertEqual(judge(False, human, me), [])
            self.assertTrue(judge(False, human, me, human))
            self.assertTrue(judge(False, human, other))
            self.assertTrue(judge(False, me))
            self.assertEqual(judge(False, me, human, me), [])

        def test_parser_edge_cases(self):
            text = "outcome:\n  role: coder\n# note\n  stage: task\n  evidence:\n    - |\n      a\n      b\n"
            start, block = find_outcome_block(text)
            o = strip_lines(parse_yaml(block, start))["outcome"]
            self.assertEqual(o["stage"], "task")
            self.assertEqual(o["evidence"], ["a\nb"])
            self.assertTrue(
                check(sample.replace("role: quality", "role: [quality]"))[0]
            )
            self.assertTrue(
                check(
                    sample.replace(
                        "  files: []", "  files: []\n  findings: false"
                    ).replace("  findings:\n    - severity", "  old:\n    - severity")
                )[0]
            )

        def test_quoted_escapes(self):
            o = parse_yaml(
                "outcome:\n"
                '  summary: "Expected \\",\\" delimiter."  # note\n'
                "  files: [\"a \\\"b\\\", c\", 'it''s']\n"
                "  registrations:\n"
                '    - {file: lib.rs, lines: ["#[path = \\"t.rs\\"]", "mod t;"]}\n'
            )["outcome"]
            self.assertEqual(o["summary"], 'Expected "," delimiter.')
            self.assertEqual(o["files"], ['a "b", c', "it's"])
            self.assertEqual(
                o["registrations"][0]["lines"], ['#[path = "t.rs"]', "mod t;"]
            )

        def test_apostrophes_in_plain_scalars(self):
            o = parse_yaml(
                "outcome:\n"
                "  summary: it's done  # note\n"
                "  tests:\n"
                "    - {id: t, how: missing-api, detail: API doesn't exist yet}\n"
                "  files: [the user's notes, 'quoted, ok']\n"
            )["outcome"]
            self.assertEqual(o["summary"], "it's done")
            self.assertEqual(o["tests"][0]["detail"], "API doesn't exist yet")
            self.assertEqual(o["files"], ["the user's notes", "quoted, ok"])

        def test_pass_cannot_carry_blocking(self):
            tester = sample.replace("role: quality", "role: tester").replace(
                "stage: task-review", "stage: integration-test"
            )
            passing = tester.replace("verdict: request_changes", "verdict: pass")
            self.assertTrue(any("use fail" in e for e in check(passing)[0]))
            failing = tester.replace("verdict: request_changes", "verdict: fail")
            self.assertEqual(check(failing)[0], [])

        def test_reference_paths_exist(self):
            with tempfile.TemporaryDirectory() as d:
                git(d, "init", "-q")
                Path(d, "t.rs").write_text("a")
                git(d, "add", ".")
                git(d, "commit", "-q", "-m", "ref")
                self.assertEqual(missing_reference_paths(Path(d), "HEAD", ["t.rs"]), [])
                self.assertEqual(
                    missing_reference_paths(
                        Path(d), "HEAD", ["x.rs", "./t.rs", "/t.rs"]
                    ),
                    ["x.rs", "./t.rs", "/t.rs"],
                )

    suite = unittest.defaultTestLoader.loadTestsFromTestCase(T)
    return 0 if unittest.TextTestRunner(verbosity=1).run(suite).wasSuccessful() else 1


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument(
        "--rules", type=int, help="rule version to apply (required except self-test)"
    )
    sub = ap.add_subparsers(dest="cmd", required=True)
    o = sub.add_parser("outcome")
    o.add_argument("file")
    o.add_argument("--spec")
    o.add_argument("--repo")
    r = sub.add_parser("reference")
    r.add_argument("--reference", required=True)
    r.add_argument("--paths", nargs="+")
    r.add_argument(
        "--item",
        nargs=2,
        action="append",
        metavar=("FILE", "PATH"),
        help="a frozen item by module path, e.g. tests::helper (repeatable; rules 2)",
    )
    r.add_argument(
        "--amendment",
        action="store_true",
        help="accept a changed item whose oracle is unchanged (rules 2)",
    )
    r.add_argument(
        "--registration",
        nargs=2,
        action="append",
        metavar=("FILE", "LINE"),
        help="a recorded test declaration line that must stay in FILE (repeatable)",
    )
    r.add_argument("--worktree", action="store_true")
    r.add_argument(
        "--scope-commit",
        metavar="COMMIT",
        help="also fail if COMMIT changes lines outside the frozen items and paths (rules 2)",
    )
    rg = sub.add_parser("redgreen")
    rg.add_argument("--reference", required=True)
    rg.add_argument(
        "--item", nargs=2, action="append", metavar=("FILE", "PATH"), required=True
    )
    rg.add_argument("--paths", nargs="+")
    rg.add_argument(
        "--fail-pattern",
        default=r"test result: FAILED|^--- FAIL|^FAILED |\b[1-9]\d* failed\b",
        help="regex that marks a real test failure in the base run's output",
    )
    rg.add_argument(
        "--run",
        dest="run_cmd",
        required=True,
        help="shell command that runs the amended tests",
    )
    dc = sub.add_parser("docs")
    dc.add_argument("--base", required=True)
    dc.add_argument("--lint", help="linter output file, or - for standard input")
    dc.add_argument("--worktree", action="store_true")
    rd = sub.add_parser("ready")
    rd.add_argument("--pr")
    rd.add_argument("--repo")
    sub.add_parser("self-test")
    args = ap.parse_args(argv)
    if args.cmd == "self-test":
        return self_test()
    if args.rules not in RULE_VERSIONS:
        print(f"error: --rules must be one of {list(RULE_VERSIONS)}", file=sys.stderr)
        return 2
    if args.cmd in ("docs", "redgreen") and args.rules < 2:
        print(f"error: {args.cmd} needs --rules 2", file=sys.stderr)
        return 2
    try:
        return {
            "outcome": run_outcome,
            "reference": run_reference,
            "docs": run_docs,
            "redgreen": run_redgreen,
            "ready": run_ready,
        }[args.cmd](args)
    except (OSError, RuntimeError, subprocess.CalledProcessError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
