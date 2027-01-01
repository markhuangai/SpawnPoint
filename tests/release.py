"""Exercise release rules using only local repositories and a loopback registry."""
import os
import uuid
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import release as policy

run = policy.run


def triggers():
    assert policy.eligible("push", "main", "a", "a", "success"), "passing main push unexpectedly rejected"
    for args in [("pull_request", "main", "a", "a", "success"),
                 ("push", "dev", "a", "a", "success"),
                 ("push", "main", "a", "b", "success"),
                 ("push", "main", "a", "a", "failure")]:
        assert not policy.eligible(*args), f"unauthorized release trigger accepted for {args}"
    actual = policy.next_version([])
    assert actual == "v1.0.0-rc.0", f"expected v1.0.0-rc.0, got {actual}"
    actual = policy.next_version(["v1.0.0-rc.9"])
    assert actual == "v1.0.0-rc.10", f"expected v1.0.0-rc.10, got {actual}"
    actual = policy.next_version(["v1.0.0", "v1.0.0-rc.2"])
    assert actual == "v1.0.1-rc.0", f"expected v1.0.1-rc.0, got {actual}"
    workflow = Path(".github/workflows/ci.yml").read_text()
    event = workflow.split("pull_request:", 1)[1].split("  push:", 1)[0]
    assert "branches" not in event and "paths" not in event, "PR event unexpectedly filters branches or paths"
    for job in ["image", "local"]:
        assert "needs: unit" in workflow.split(f"\n  {job}:\n")[1].split("runs-on:")[0], f"{job} missing unit dependency"
    assert "pull_request_target" not in workflow, "found privileged PR trigger"


def git_policy():
    root = Path.cwd()
    original = os.environ.copy()
    with TemporaryDirectory() as tmp:
        try:
            os.chdir(tmp)
            run("git", "init", "-q", "-b", "main")
            # Keep host identity and hooks intact. Hosted runners may lack an identity.
            for role in ("AUTHOR", "COMMITTER"):
                if subprocess.run(["git", "var", f"GIT_{role}_IDENT"], capture_output=True).returncode:
                    os.environ[f"GIT_{role}_NAME"] = "fixture"
                    os.environ[f"GIT_{role}_EMAIL"] = "fixture@example.invalid"
            def commit(path):
                Path(path).parent.mkdir(parents=True, exist_ok=True)
                Path(path).write_text("fixture")
                run("git", "add", path)
                run("git", "commit", "-qm", "fixture")
            commit("src/main.rs")
            tag = "v1.0.0-rc.0"
            run("git", "tag", "-a", tag, "-m", "digest")
            assert policy.changed(None, "HEAD"), "initial production source failed eligibility"
            commit("README.md")
            commit(".github/workflows/ci.yml")
            assert not policy.changed(tag, "HEAD"), "documentation or workflow edit triggered release"
            commit("src/tests.rs")
            assert not policy.changed(tag, "HEAD"), "unit tests alone incorrectly qualify for an RC"
            commit("src/worker.rs")
            assert policy.changed(tag, "HEAD"), "production Rust change failed to qualify for an RC"
            commit("Cargo.lock")
            commit("notes.md")
            assert policy.changed(tag, "HEAD"), "later documentation change hid a product edit"
            sha, digest = policy.binding(tag)
            policy.reserve(tag, sha, digest, [tag])
            try:
                policy.reserve(tag, sha, "conflict", [tag])
                raise AssertionError("accepted conflicting Git tag")
            except RuntimeError as e:
                assert "Conflicting Git tag" in str(e), f"expected Git tag conflict, got {e}"
        finally:
            os.chdir(root)
            for name in set(os.environ) - set(original):
                del os.environ[name]


def orchestration(src, dest):
    """Supply GitHub events locally while using real Git tags and registry copies."""
    from unittest.mock import patch
    from contextlib import chdir

    with TemporaryDirectory() as tmp, chdir(tmp), patch.dict(os.environ):
        run("git", "init", "-q", "-b", "main")
        for role in ("AUTHOR", "COMMITTER"):
            if subprocess.run(["git", "var", f"GIT_{role}_IDENT"], capture_output=True).returncode:
                os.environ[f"GIT_{role}_NAME"] = "fixture"
                os.environ[f"GIT_{role}_EMAIL"] = "fixture@example.invalid"
        Path("Cargo.toml").write_text("first")
        run("git", "add", "Cargo.toml")
        run("git", "commit", "-qm", "first")
        sha = run("git", "rev-parse", "HEAD")
        run("crane", "mutate", src + ":main", "-t", src + ":tested",
            "--label", "org.opencontainers.image.source=https://github.com/" + policy.REPO,
            "--label", "org.opencontainers.image.revision=" + sha)
        digest = policy.digest(src + ":tested")
        records = {}
        state = {"unit": "failure", "interrupt": "tag"}

        def github(path, **data):
            if path == "commits/main":
                return {"sha": run("git", "rev-parse", "HEAD")}
            if path.startswith("actions/workflows/"):
                return {"workflow_runs": [dict(event="push", conclusion="success",
                    head_branch="main", head_sha=sha, run_number=1, id=1)]}
            if path.startswith("actions/runs/"):
                step = dict(name="Pull " + src + "@" + digest, conclusion="success")
                return {"jobs":[dict(name="V1 " + job, steps=[step],
                    conclusion=state["unit"] if job == "unit" else "success")
                    for job in ["unit","image","checks","integration","E2E","release policy"]]}
            if path.startswith("code-scanning/"):
                return [dict(category="/language:" + lang, commit_sha=sha, error="")
                        for lang in ("rust", "actions")]
            if path == "git/tags":
                run("git", "tag", "-a", data["tag"], data["object"], "-m", data["message"])
                return {"sha": run("git","rev-parse",data["tag"])}
            if path == "git/refs":
                if state["interrupt"] == "tag":
                    raise RuntimeError("after reservation")
                return {}
            if path == "releases":
                if state["interrupt"] == "manifest":
                    raise RuntimeError("after copy")
                records[data["tag_name"]] = dict(data, draft=False)
                return records[data["tag_name"]]
            raise AssertionError("unexpected API operation " + path)

        def blocked(mode, value, reason):
            try:
                policy.main(mode, value)
                raise AssertionError("expected refusal " + reason)
            except RuntimeError as e:
                assert reason in str(e), f"expected {reason}, got {e}"

        with patch.multiple(policy, TEST=src, IMAGE=dest, api=github, published=records.get):
            policy.main("candidate", "stale")
            assert not policy.versions(), f"expected no reservations, got {policy.versions()}"
            blocked("candidate", sha, "Missing successful V1 unit")
            assert not policy.versions(), f"expected no reservations, got {policy.versions()}"
            state["unit"] = "success"
            blocked("candidate", sha, "after reservation")
            rc = "v1.0.0-rc.0"
            assert policy.binding(rc) == (sha, digest), "RC reservation differs from tested source or digest"
            Path("README.md").write_text("docs only")
            run("git","add","README.md")
            run("git","commit","-qm","docs")
            head = run("git","rev-parse","HEAD")
            state["interrupt"] = "manifest"
            blocked("candidate", head, "after copy")
            assert policy.digest(dest + ":" + rc) == digest, "RC manifest changed during interrupted copy"
            state["interrupt"] = None
            policy.main("candidate", head)
            assert policy.versions() == [rc] and records[rc]["prerelease"], f"expected single restored prerelease, got tags {policy.versions()}"
            stable = "v1.0.0"
            records[stable] = dict(body="conflict", draft=False, prerelease=False)
            blocked("stable", rc, "Release metadata mismatch")
            assert policy.versions() == [rc] and policy.existing(dest,stable) is None, "metadata conflict reserved stable"
            assert policy.existing(dest, "latest") is None, "metadata conflict moved latest"
            del records[stable]
            run("crane","copy",src+":main",dest+":latest")
            blocked("stable", rc, "Conflicting latest")
            assert policy.versions() == [rc] and policy.existing(dest,stable) is None, "latest conflict reserved stable"
            assert policy.digest(dest+":latest") == policy.digest(src+":main"), "conflicting latest was overwritten"
            run("crane","copy",src+":tested",dest+":latest")
            state["interrupt"] = "tag"
            blocked("stable", rc, "after reservation")
            blocked("candidate", head, "Resume incomplete stable")
            state["interrupt"] = "manifest"
            blocked("stable", rc, "after copy")
            state["interrupt"] = None
            policy.main("stable", rc)
            policy.main("stable", rc)
            assert not records["v1.0.0"]["prerelease"], "stable promotion left prerelease flag set"
            assert policy.digest(dest + ":latest") == digest, "latest digest differs from promoted candidate"


def documentation():
    import re
    for name in ("AGENTS.md", "README.md"):
        html = run("npx", "--yes", "marked@17.0.1", "-i", name)
        assert "<h2" in html, f"{name} has no rendered sections"
        for href in re.findall(r'href="([^"]+)"', html):
            if href.startswith("#"):
                title = href[1:].replace("-", " ")
                assert f">{title}</h2>" in html.lower(), f"unresolved anchor {href}"
            elif not href.startswith("https://"):
                assert Path(href).is_file(), f"missing link {href}"
        if name == "README.md":
            assert 'class="language-mermaid">flowchart' in html and "Agent worker" in html, "missing rendered workbench diagram"


def registry():
    network = run("docker", "network", "create", "registry-" + uuid.uuid4().hex)
    try:
        isolated_registry(network)
    finally:
        run("docker", "network", "rm", network)


def isolated_registry(network):
    cid = run("docker", "run", "-d", "--network", network, "-p", "127.0.0.1::5000", "registry:3")
    try:
        host = run("docker", "port", cid, "5000/tcp")
        src, dest = host + "/test", host + "/runtime"
        for _ in range(50):
            if subprocess.run(["crane", "catalog", host], capture_output=True).returncode == 0:
                break
            time.sleep(.1)
        with TemporaryDirectory() as tmp:
            layer = tmp + "/layer.tar"
            run("tar", "-cf", layer, "--files-from", "/dev/null")
            run("crane", "append", "-f", layer, "-t", src + ":main")
        orchestration(src, host + "/workbench")
        expected = policy.digest(src + ":main")
        for tag in ["v1.0.0-rc.0", "v1.0.0", "latest"]:
            policy.promote(src, dest, tag, expected)
            policy.promote(src, dest, tag, expected)
            assert policy.digest(dest + ":" + tag) == expected, f"registry digest changed during retry of {tag}"
            try:
                policy.promote(src, dest, tag, "sha256:" + "0" * 64)
                raise AssertionError("accepted registry conflict")
            except RuntimeError as e:
                assert "Conflicting registry tag" in str(e), f"expected registry conflict, got {e}"
    finally:
        run("docker", "rm", "-fv", cid)


if __name__ == "__main__":
    documentation()
    triggers()
    git_policy()
    registry()
    run("actionlint", *map(str, Path(".github/workflows").glob("*.yml")))
    os.environ["SPAWNPOINT_CONFIG"] = "/tmp/synthetic-config.json"
    run("docker", "compose", "config", "--quiet")
    run("git", "diff", "--check")
    print("Release checks passed")
