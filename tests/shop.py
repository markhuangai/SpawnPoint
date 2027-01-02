"""Disposable checkout fixture shared with the advisory usability run."""
import hashlib
import io
import re
import subprocess
import uuid
import zipfile
from workbench import IMAGE, container, docker, check

INIT = """set -e
git config --global user.email fixture@example.invalid
git config --global user.name fixture
cp -r /opt/shop ~/shop
cd ~/shop
git init -q -b main
git add .
git commit -qm initial
git init -q --bare ~/origin.git
git remote add origin ~/origin.git
git push -q origin main
echo '// local edit' >> app.js
"""


def snapshot(cid):
    fields = {"HEAD":"git rev-parse HEAD", "index":"git ls-files --stage",
              "status":"git status --porcelain", "files":"sha256sum *.js"}
    return {name: docker("exec", "-u", "21000:21001", cid, "sh", "-ec",
                         "cd ~/shop; " + command) for name, command in fields.items()}


def unchanged(cid, before):
    current = snapshot(cid)
    changed = [name for name, value in before.items() if current[name] != value]
    check(not changed, f"expected original checkout intact, changed fields {changed}")


def failure_summary(output):
    # Allow only fixture values. Browser errors may include arbitrary page text.
    if "browserType.launch" in output or "Executable doesn't exist" in output:
        return "cart count: browser failed to start"
    text = re.sub(r"\x1b\[[0-9;]*[a-zA-Z]", "", output)
    if "toHaveText" in text:
        expected = re.search(r'Expected[^\n]*?"(0|1|Added|Rejected)"', text)
        received = re.search(r'Received[^\n]*?"(0|1|Added|Rejected)"', text)
        if expected and received:
            return f"cart count expected {expected[1]}, received {received[1]}"
        return "cart count: text assertion failed, values withheld"
    if "webServer" in text:
        return "cart count: shop web server failed to start"
    if "Timeout" in text:
        return "cart count: browser operation timed out"
    return "cart count: unclassified Playwright failure, details withheld"


def cart_test(c, worktree, *, unavailable=False, expected_failure=None):
    prefix = "PLAYWRIGHT_BROWSERS_PATH=/tmp/missing-browser " if unavailable else ""
    job = c.run(prefix + "playwright test --trace on", cwd=worktree)
    if job["state"] == "running":
        job = c.wait(job["id"])
    if job["exit"] == 0:
        check(expected_failure is None, f"expected {expected_failure}, but cart count passed")
        return
    # Only inspect the first bounded page from each stream. Never print either.
    output = "\n".join(c.tool("job_log", id=job["id"], stream=stream, offset=0)["text"]
                       for stream in ("stdout", "stderr"))
    summary = failure_summary(output + "\nsynthetic-private-value")
    check(job["exit"] == 1 and summary == expected_failure,
          f"job {job['id']} expected {expected_failure or 'pass'}, exit {job['exit']}, {summary}")


def verify(cid, c, before, worktree):
    unchanged(cid, before)
    for path in ["cart.spec.js", "playwright.config.js"]:
        same = docker("exec", "-u", "21000:21001", cid, "sh", "-ec",
                      'cmp -s "$1/$2" "/opt/shop/$2" && echo same || echo changed',
                      "compare", worktree, path)
        check(same == "same", f"expected unchanged {path}, observed {same}")
    files = docker("exec", "-u", "21000:21001", cid, "git", "-C", worktree,
                   "diff", "--name-only", "HEAD").splitlines()
    check(files == ["app.js"], f"expected app.js only, changed count={len(files)}, includes app={'app.js' in files}")
    cart_test(c, worktree)
    trace = c.success("find /tmp/results -name trace.zip").strip()
    data = c.download(trace)
    expected = docker("exec", cid, "sha256sum", trace).split()[0]
    check(hashlib.sha256(data).hexdigest() == expected,
          f"trace digest differs from container file after downloading {len(data)} bytes")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        check(any(name.endswith(".trace") for name in archive.namelist()), "trace archive missing .trace entry")
        check(archive.testzip() is None, "trace archive contains a corrupt member")
    print(f"Verified successful and rejected cart updates, {len(data)} trace bytes")


def build(tag):
    docker("build", "--build-arg", "RUNTIME=" + IMAGE, "-t", tag, "tests/shop")


def e2e():
    tag = "spawnpoint-shop:" + uuid.uuid4().hex
    build(tag)
    try:
        with container(image=tag) as (cid, c):
            c.success(INIT)
            before = snapshot(cid)
            worktree = "/home/agent/fix"
            c.success("git -C shop worktree add -b cart ../fix")
            cart_test(c, worktree, unavailable=True, expected_failure="cart count: browser failed to start")
            cart_test(c, worktree, expected_failure="cart count expected 1, received 0")
            c.tool("edit", path="fix/app.js", old="textContent = '0';",
                   new="textContent = await response.text();")
            diff = c.success("git -C fix diff")
            check("await response.text()" in diff, "worktree diff missing cart update")
            # The normal Docker helper strips trailing newlines. Keep every byte here.
            expected = subprocess.run(["docker", "exec", "-u", "21000:21001", cid,
                                       "git", "-C", worktree, "diff"],
                                      check=True, stdout=subprocess.PIPE).stdout
            received = diff.encode("utf-8")
            check(received == expected,
                  f"cart patch differs from Git, expected {len(expected)} bytes, received {len(received)}")
            print(f"Verified {len(received)} patch bytes against Git")
            verify(cid, c, before, worktree)
            c.success("cd fix && git commit -qam fix && git push origin HEAD:cart && "
                      "test $(git rev-parse HEAD) = $(git --git-dir=../origin.git rev-parse cart)")
            unchanged(cid, before)
    finally:
        docker("image", "rm", tag)
