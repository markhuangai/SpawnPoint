"""Promote tested manifests. Only the release workflows invoke main()."""
import json
import os
import re
import subprocess
import sys
import time

REPO = "markhuangai/SpawnPoint"
IMAGE = "ghcr.io/markhuangai/spawnpoint"
TEST = IMAGE + "-e2e"
VERSION = re.compile(r"v(\d+)\.(\d+)\.(\d+)(?:-rc\.(\d+))?")
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def run(*cmd):
    return subprocess.run(cmd, check=True, stdout=subprocess.PIPE, text=True).stdout.strip()


def api(path, **payload):
    cmd = ["gh", "api", f"repos/{REPO}/{path}"]
    if payload:
        cmd += ["--input", "-"]
    return json.loads(subprocess.run(cmd, input=json.dumps(payload) if payload else None,
                                     text=True, check=True, stdout=subprocess.PIPE).stdout)


def versions():
    return [t for t in run("git", "tag").splitlines() if VERSION.fullmatch(t)]


def key(tag):
    m = VERSION.fullmatch(tag)
    require(m, "Invalid release version")
    return tuple(int(x) if x is not None else float("inf") for x in m.groups())


def next_version(tags):
    if not tags:
        return "v1.0.0-rc.0"
    major, minor, patch, rc = key(max(tags, key=key))
    if rc == float("inf"):
        return f"v{major}.{minor}.{patch + 1}-rc.0"
    return f"v{major}.{minor}.{patch}-rc.{rc + 1}"


def changed(previous, head):
    paths = ["src", "Dockerfile", "Cargo.lock", "Cargo.toml", "rust-toolchain.toml", ".dockerignore"]
    if not previous:
        files = run("git", "ls-tree", "-r", "--name-only", head, "--", *paths)
    else:
        files = run("git", "diff", "--no-renames", "--name-only", previous, head, "--", *paths)
    return any(path != "src/tests.rs" for path in files.splitlines())


def digest(ref):
    value = run("crane", "digest", ref)
    require(DIGEST.fullmatch(value), "Malformed digest")
    return value


def existing(repo, version):
    result = subprocess.run(["crane", "digest", repo + ":" + version],
                            text=True, capture_output=True)
    if result.returncode:
        require(any(s in result.stderr for s in ("MANIFEST_UNKNOWN", "NAME_UNKNOWN")),
                "Registry lookup failed")
        return None
    return result.stdout.strip()


def promote(source, dest, version, expected, previous=None):
    old = existing(dest, version)
    require(old in (None, expected, previous), "Conflicting registry tag")
    target = dest + ":" + version
    if old != expected:
        run("crane", "copy", source + "@" + expected, target)
    require(digest(target) == expected, "Manifest changed during copy")


def eligible(event, branch, sha, head, conclusion):
    return event == "push" and branch == "main" and head == sha and conclusion == "success"


def tested(sha):
    runs = {}
    for workflow in ["ci.yml", "codeql.yml"]:
        path = f"actions/workflows/{workflow}/runs?event=push&branch=main&head_sha={sha}"
        results = api(path)["workflow_runs"]
        if not results:
            return None
        last = max(results, key=lambda r: r["run_number"])
        if not eligible(last["event"], last["head_branch"], last["head_sha"], sha, last["conclusion"]):
            return None
        runs[workflow] = last["id"]
    jobs = api(f"actions/runs/{runs['ci.yml']}/jobs?filter=latest&per_page=100")["jobs"]
    good = {job["name"]: job for job in jobs if job["conclusion"] == "success"}
    refs = []
    for name in ("V1 unit", "V1 checks", "V1 image", "V1 release policy", "V1 integration", "V1 E2E"):
        require(name in good, f"Missing successful {name}")
        if name in ("V1 integration", "V1 E2E"):
            steps = [s["name"] for s in good[name]["steps"]
                     if s["name"].startswith("Pull " + TEST + "@") and s["conclusion"] == "success"]
            require(len(steps) == 1, "Missing tested digest")
            refs.append(steps[0].split("@")[1])
    require(refs[0] == refs[1] and DIGEST.fullmatch(refs[0]), "Tested digests disagree")
    for _ in range(12):
        analyses = api("code-scanning/analyses?ref=refs/heads/main&tool_name=CodeQL&per_page=100")
        categories = {a["category"] for a in analyses if a["commit_sha"] == sha and not a["error"]}
        if {"/language:rust", "/language:actions"} <= categories:
            return refs[0]
        time.sleep(5)
    raise RuntimeError("CodeQL analyses missing")


def binding(tag):
    return (run("git", "rev-list", "-n1", tag),
            run("git", "for-each-ref", "--format=%(contents:subject)", "refs/tags/" + tag))


def reserve(version, sha, expected, tags):
    if version in tags:
        require(binding(version) == (sha, expected), "Conflicting Git tag")
        return
    tag = api("git/tags", tag=version, message=expected, object=sha, type="commit")
    api("git/refs", ref="refs/tags/" + version, sha=tag["sha"])


def published(version):
    lookup = subprocess.run(["gh", "api", f"repos/{REPO}/releases/tags/{version}"],
                            text=True, capture_output=True)
    if lookup.returncode:
        require("HTTP 404" in lookup.stderr, "Release lookup failed")
        return None
    return json.loads(lookup.stdout)


def verify_record(record, sha, expected, prerelease):
    require(record and not record["draft"] and record["prerelease"] == prerelease and
            record["body"] == f"Source {sha}\n\n{IMAGE}@{expected}", "Release metadata mismatch")


def release(version, sha, expected, prerelease):
    if not published(version):
        api("releases", tag_name=version, name=version,
            body=f"Source {sha}\n\n{IMAGE}@{expected}", prerelease=prerelease)
    verify_record(published(version), sha, expected, prerelease)


def reconcile(version):
    # A Git tag reserves a binding. Only completed publication is a baseline.
    sha, expected = binding(version)
    require(DIGEST.fullmatch(expected), "Invalid reserved digest")
    record = published(version)
    candidate = "-rc." in version
    actual = existing(IMAGE, version)
    require(actual in (None, expected), "Conflicting release manifest")
    if record:
        verify_record(record, sha, expected, candidate)
        require(actual == expected, "Published image missing")
        if not candidate:
            require(digest(IMAGE + ":latest") == expected, "Stable latest mismatch")
        return
    require(candidate, "Resume incomplete stable promotion before advancing")
    require(tested(sha) == expected, "Reserved candidate lacks matching test evidence")
    verify_source(TEST, sha, expected)
    promote(TEST, IMAGE, version, expected)
    release(version, sha, expected, True)


def verify_source(source, sha, expected):
    labels = json.loads(run("crane", "config", source + "@" + expected))["config"]["Labels"]
    require(labels["org.opencontainers.image.revision"] == sha and
            labels["org.opencontainers.image.source"] == "https://github.com/" + REPO,
            "Image provenance mismatch")


def main(mode, value):
    tags = versions()
    previous = max(tags, key=key, default=None)
    if mode == "candidate":
        sha = value
        if sha != run("git", "rev-parse", "HEAD") or sha != api("commits/main")["sha"]:
            return
        if previous:
            reconcile(previous)
        if not changed(previous, sha):
            return
        version = next_version(tags)
        expected = tested(sha)
        if expected is None:
            print("Waiting for both successful main workflows")
            return
        source = TEST
        require(api("commits/main")["sha"] == sha, "Superseded main revision")
    else:
        require(mode == "stable" and VERSION.fullmatch(value) and "-rc." in value and value in tags,
                "Select a prerelease")
        version = value.split("-")[0]
        require(previous in (value, version), "Refusing stale promotion")
        sha, expected = binding(value)
        require(DIGEST.fullmatch(expected) and digest(IMAGE + ":" + value) == expected,
                "Inconsistent candidate digest")
        verify_record(published(value), sha, expected, True)
        source = IMAGE
    verify_source(source, sha, expected)
    require(existing(IMAGE, version) in (None, expected), "Version already used")
    record = published(version)
    if record:
        verify_record(record, sha, expected, mode == "candidate")
    if mode == "stable":
        older = [t for t in tags if "-rc." not in t and key(t) < key(version)]
        last = binding(max(older, key=key))[1] if older else None
        require(existing(IMAGE, "latest") in (None, expected, last), "Conflicting latest")
    reserve(version, sha, expected, tags)
    promote(source, IMAGE, version, expected)
    if mode == "stable":
        promote(IMAGE, IMAGE, "latest", expected, last)
    release(version, sha, expected, mode == "candidate")


if __name__ == "__main__":
    require(os.environ.get("GITHUB_REPOSITORY") == REPO, "Unexpected repository")
    main(*sys.argv[1:])
