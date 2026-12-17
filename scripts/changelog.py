#!/usr/bin/env python3
"""Keep CHANGELOG.md in sync with the workspace version and extract release notes.

Commands:
    check       verify the changelog has an entry for the Cargo.toml version
    notes TAG   print the changelog section for TAG (vX.Y.Z); it must match Cargo.toml
"""

from __future__ import annotations

import argparse
import datetime
import re
import sys
from pathlib import Path
from typing import NoReturn

ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = ROOT / "Cargo.toml"
CHANGELOG = ROOT / "CHANGELOG.md"

HEADING_RE = re.compile(r"^## \[(?P<label>[^\]\r\n]+)\](?: - (?P<date>[^\r\n]+?))?[ \t]*$")
ANY_H2_RE = re.compile(r"^##\s")
LINK_REF_RE = re.compile(r"^\[[^\]]+\]:\s*\S+")
VERSION_RE = re.compile(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$")


def fail(message: str) -> NoReturn:
    print(f"changelog: {message}", file=sys.stderr)
    raise SystemExit(1)


def workspace_version() -> str:
    """Read [workspace.package].version from Cargo.toml without a TOML parser."""
    in_section = False
    for raw in CARGO_TOML.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if line.startswith("["):
            in_section = line == "[workspace.package]"
            continue
        if in_section:
            match = re.match(r'version\s*=\s*"([^"]+)"', line)
            if match:
                return match.group(1)
    fail(f"no [workspace.package] version found in {CARGO_TOML}")


def parse_entries(text: str) -> list[tuple[str, str | None, str]]:
    entries: list[tuple[str, str | None, str]] = []
    label: str | None = None
    date: str | None = None
    body: list[str] = []

    def flush() -> None:
        nonlocal label, date, body
        if label is not None:
            entries.append((label, date, "\n".join(body).strip()))
        label, date, body = None, None, []

    for raw in text.splitlines():
        line = raw.rstrip("\r")
        if ANY_H2_RE.match(line):
            flush()
            heading = HEADING_RE.match(line)
            if heading:
                label = heading.group("label").strip()
                date = (heading.group("date") or "").strip() or None
            continue
        if label is None:
            continue
        if LINK_REF_RE.match(line):
            flush()
            continue
        body.append(line)
    flush()
    return entries


def load_entries() -> list[tuple[str, str | None, str]]:
    if not CHANGELOG.is_file():
        fail(f"{CHANGELOG} does not exist")
    return parse_entries(CHANGELOG.read_text(encoding="utf-8"))


def date_errors(label: str, date: str | None) -> list[str]:
    if not date:
        return [f"section [{label}] needs a ' - YYYY-MM-DD' date"]
    try:
        datetime.date.fromisoformat(date)
    except ValueError:
        return [f"section [{label}] has an invalid date {date!r}"]
    return []


def cmd_check(_args: argparse.Namespace) -> int:
    version = workspace_version()
    entries = load_entries()
    errors: list[str] = []
    seen: set[str] = set()
    for label, date, _body in entries:
        if label in seen:
            errors.append(f"section [{label}] appears more than once")
        seen.add(label)
        if label == "Unreleased":
            if date:
                errors.append("section [Unreleased] must not have a date")
            continue
        if not VERSION_RE.match(label):
            errors.append(f"section [{label}] is not a semantic version")
        errors.extend(date_errors(label, date))

    if "Unreleased" not in seen:
        errors.append("missing the '## [Unreleased]' section")

    current = next((entry for entry in entries if entry[0] == version), None)
    if current is None:
        errors.append(
            f"missing '## [{version}] - YYYY-MM-DD' for the [workspace.package] version in Cargo.toml"
        )
    else:
        errors.extend(date_errors(version, current[1]))
        if not current[2]:
            errors.append(f"section [{version}] is empty")

    if errors:
        for error in errors:
            print(f"changelog: {error}", file=sys.stderr)
        return 1
    print(f"CHANGELOG.md has a non-empty entry for {version}")
    return 0


def cmd_notes(args: argparse.Namespace) -> int:
    raw = args.tag
    version = raw[1:] if raw.startswith("v") else raw
    expected = workspace_version()
    if version != expected:
        fail(f"tag {raw!r} does not match workspace version {expected!r} in Cargo.toml")
    if not VERSION_RE.match(version):
        fail(f"{raw!r} is not a semantic version tag (expected vX.Y.Z)")

    entry = next((entry for entry in load_entries() if entry[0] == version), None)
    if entry is None:
        fail(f"CHANGELOG.md has no section for {raw!r}")
    _label, date, body = entry
    errors = date_errors(version, date)
    if errors:
        fail(errors[0])
    if not body:
        fail(f"section [{version}] is empty")
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stdout.write(body + "\n")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate and extract sections from CHANGELOG.md.")
    subparsers = parser.add_subparsers(dest="command", required=True)

    check_parser = subparsers.add_parser("check", help="verify CHANGELOG.md covers the workspace version")
    check_parser.set_defaults(func=cmd_check)

    notes_parser = subparsers.add_parser("notes", help="print the release notes for a release tag")
    notes_parser.add_argument("tag", help="release tag, e.g. v0.1.0 (must equal v<workspace version>)")
    notes_parser.set_defaults(func=cmd_notes)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
