"""Validate release metadata and extract the dated changelog entry."""

import datetime
import os
from pathlib import Path
import re
import sys
import tomllib

version = os.environ["VERSION"]
sha = os.environ["REVIEWED_SHA"]
actual_sha = os.environ["GITHUB_SHA"]
match = re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(alpha|beta|rc)\.([1-9]\d*))?", version)
if not match or (match.group(5) and int(match.group(5)) > 255):
    sys.exit("Version must be SemVer with an optional alpha.N, beta.N, or rc.N prerelease (N 1–255)")
if not re.fullmatch(r"[0-9a-f]{40}", sha) or sha != actual_sha:
    sys.exit("The reviewed SHA must exactly match the selected workflow ref")
workspace = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
packager = tomllib.loads(Path("Packager.toml").read_text(encoding="utf-8"))["version"]
if version != workspace or version != packager:
    sys.exit("Input, workspace, and packager versions must match")
changelog = Path("CHANGELOG.md").read_text(encoding="utf-8")
heading = re.compile(r"^## \[" + re.escape(version) + r"\] - (\d{4}-\d{2}-\d{2})\s*$", re.MULTILINE)
if os.environ["DRAFT_RELEASE"] != "true":
    sys.exit(0)
entries = list(heading.finditer(changelog))
if len(entries) != 1:
    sys.exit("CHANGELOG.md must contain exactly one dated heading for the version")
try:
    datetime.date.fromisoformat(entries[0].group(1))
except ValueError:
    sys.exit("Changelog release date is invalid")
start = entries[0].end()
next_heading = re.search(r"^## ", changelog[start:], re.MULTILINE)
notes = changelog[start:start + next_heading.start()] if next_heading else changelog[start:]
notes = re.sub(r"(?m)^\[[^\]]+\]:\s*\S+.*$", "", notes).strip()
if not notes:
    sys.exit("The changelog release entry must not be empty")
Path(os.environ["RUNNER_TEMP"], "release-notes.md").write_text(notes + "\n", encoding="utf-8")
