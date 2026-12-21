#!/usr/bin/env python3
"""Validate a release tag and prepare its GitHub Release draft."""

import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path


def run(*args: str) -> str:
    return subprocess.check_output(args, text=True).strip()


def main() -> None:
    tag = os.environ["GITHUB_REF_NAME"]
    if not re.fullmatch(r"v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", tag):
        raise SystemExit(f"Invalid stable release tag: {tag}")

    version = tomllib.loads(Path("Cargo.toml").read_text())["package"]["version"]
    if tag != f"v{version}":
        raise SystemExit(f"Tag {tag} does not match Cargo.toml version {version}")

    sha = os.environ["GITHUB_SHA"]
    subprocess.run(["git", "fetch", "origin", "main"], check=True)
    if subprocess.run(["git", "merge-base", "--is-ancestor", sha, "FETCH_HEAD"]).returncode != 0:
        raise SystemExit(f"Tagged commit {sha} is not on main")

    runs = json.loads(run("gh", "api", f"repos/{{owner}}/{{repo}}/actions/workflows/ci.yml/runs?head_sha={sha}&branch=main&event=push&per_page=1"))["workflow_runs"]
    if not runs or runs[0]["status"] != "completed" or runs[0]["conclusion"] != "success":
        raise SystemExit(f"Latest main CI run is not successful for {sha}")

    changelog = Path("CHANGELOG.md").read_text()
    heading = re.compile(rf"^## \[{re.escape(version)}\](?:[^\S\n][^\n]*)?$", re.M)
    match = heading.search(changelog)
    if not match:
        raise SystemExit(f"No CHANGELOG.md section for {version}")
    next_heading = re.search(r"^## \[", changelog[match.end():], re.M)
    notes = changelog[match.end():match.end() + next_heading.start()] if next_heading else changelog[match.end():]
    notes = notes.strip()
    if not notes:
        raise SystemExit(f"CHANGELOG.md section for {version} is empty")

    if os.environ.get("VALIDATE_ONLY") == "1":
        return

    releases = json.loads(run("gh", "api", "--paginate", "--slurp", "repos/{owner}/{repo}/releases?per_page=100"))
    matching = [release for page in releases for release in page if release["tag_name"] == tag]
    if len(matching) > 1:
        raise SystemExit(f"Multiple releases already exist for {tag}; refusing to modify them")
    if matching:
        existing = matching[0]
        if not existing["draft"]:
            raise SystemExit(f"Release {tag} is already published; refusing to modify it")
        subprocess.run(
            ["gh", "api", f"repos/{{owner}}/{{repo}}/releases/{existing['id']}", "-X", "PATCH", "-f", f"tag_name={tag}", "-f", f"name=osdoctor {version}", "-f", f"body={notes}", "-F", "draft=true"],
            check=True,
        )
    else:
        subprocess.run(
            ["gh", "api", "repos/{owner}/{repo}/releases", "-X", "POST", "-f", f"tag_name={tag}", "-f", f"name=osdoctor {version}", "-f", f"body={notes}", "-F", "draft=true"],
            check=True,
        )



if __name__ == "__main__":
    main()
