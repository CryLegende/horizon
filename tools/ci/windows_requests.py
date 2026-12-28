#!/usr/bin/env python3
"""Finds the SignPath request windows-release.yml looks at, and the ones to give up.

windows-signing.yml leaves an artifact named `signing-request.<version>.<request id>` in each run that asked for a
release, and the tag launcher@<version> without a release. Only the newest run counts. Writes to $GITHUB_OUTPUT:
request, version, tag and head of the request to look at (nothing when there is none), and drop, the tags to delete: of
a request a newer one replaced, and of one that waited longer than MAX_WAIT.
"""
import datetime as dt
import json
import os
import re
import subprocess

REPO = os.environ.get("GITHUB_REPOSITORY", "horizon-rust/horizon")
NAME = re.compile(r"signing-request\.(\d+\.\d+\.\d+)\.([0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12})")
MAX_WAIT = dt.timedelta(days=3)
# Older requests were looked at, and dropped, by the runs before.
RUNS = 10


def gh(path):
    """The answer to a GitHub API call, or None for a 404."""
    done = subprocess.run(["gh", "api", path], capture_output=True, text=True)
    if done.returncode == 0:
        return json.loads(done.stdout)
    if "(HTTP 404)" in done.stderr:
        return None
    raise SystemExit(f"gh api {path}: {done.stderr.strip()}")


def requests(get=gh):
    """The requests of main's newest runs of windows-signing.yml, newest first."""
    runs = get(f"repos/{REPO}/actions/workflows/windows-signing.yml/runs?branch=main&status=success&per_page={RUNS}")
    for run in runs["workflow_runs"]:
        # `branch=main` matches a fork's main too.
        if run["head_branch"] != "main" or run["head_repository"]["full_name"] != REPO:
            continue
        for artifact in get(f"repos/{REPO}/actions/runs/{run['id']}/artifacts?per_page=100")["artifacts"]:
            if match := NAME.fullmatch(artifact["name"]):
                yield {"version": match[1], "request": match[2], "tag": f"launcher@{match[1]}",
                       "at": dt.datetime.fromisoformat(run["created_at"].replace("Z", "+00:00"))}


def choose(found, open_tag, now):
    """(the request to look at or None, the tags to drop). open_tag(tag): the commit of a tag without a release."""
    current, drop = None, []
    for index, request in enumerate(found):
        head = open_tag(request["tag"])
        if head is None:
            continue
        if index == 0 and now - request["at"] <= MAX_WAIT:
            current = {**request, "head": head}
        else:
            drop.append(request["tag"])
    return current, drop


def tag_without_release(tag, get=gh):
    ref = get(f"repos/{REPO}/git/ref/tags/{tag}")
    return ref["object"]["sha"] if ref and get(f"repos/{REPO}/releases/tags/{tag}") is None else None


def main():
    current, drop = choose(list(requests()), tag_without_release, dt.datetime.now(dt.timezone.utc))
    lines = [f"{key}={(current or {}).get(key, '')}" for key in ("request", "version", "tag", "head")]
    lines.append(f"drop={' '.join(drop)}")
    print("\n".join(lines))
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        output.write("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
