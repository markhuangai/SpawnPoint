"""Independent MCP client and disposable Docker fixtures. Never forward host credentials."""
import base64
import concurrent.futures
import contextlib
import hashlib
import http.client
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import time
import uuid

IMAGE = os.getenv("IMAGE", "spawnpoint:local")
KEY = "test-only-" + uuid.uuid4().hex
CONFIG = {"auth": {"mode": "header", "name": "X-Test", "value": KEY},
          "grants": {"SAMPLE": "grant-" + uuid.uuid4().hex}}
MODERN = "2026-07-28"
LEGACY = "2025-11-25"
PRIVATE = "/etc/spawnpoint/config.json"


def docker(*args, stdin=None):
    return subprocess.run(["docker", *args], input=stdin, text=True,
                          stdout=subprocess.PIPE, check=True).stdout.strip()


def check(condition, case):
    if not condition:
        raise AssertionError(f"{sys._getframe(1).f_code.co_name}: {case}")


class Client:
    def __init__(self, port):
        self.port = port

    def rpc(self, method, params=None, version=MODERN, headers=None, expected=200, drop=False):
        params = dict(params or {})
        meta = {"protocolVersion": version, "clientInfo": {"name": "fixture", "version": "1"},
                "clientCapabilities": {}}
        h = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
             "MCP-Protocol-Version": version, "X-Test": KEY}
        if version == MODERN:
            params["_meta"] = {"io.modelcontextprotocol/" + k: v for k, v in meta.items()}
            h["Mcp-Method"] = method
            if method == "tools/call":
                h["Mcp-Name"] = params["name"]
            if method == "resources/read":
                h["Mcp-Name"] = params["uri"]
        for k, v in (headers or {}).items():
            if v is None:
                h.pop(k)
            else:
                h[k] = v
        body = json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params))
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        try:
            conn.request("POST", "/mcp", body, h)
            if drop:
                drop()
                return
            r = conn.getresponse()
            data = r.read()
            check(r.status in ([expected] if isinstance(expected, int) else expected),
                  f"{method} expected HTTP {expected}, got {r.status}")
            if r.status == 200:
                check(max(len(body), len(data)) < 2**20, f"{method} exceeded fixture message size")
                return json.loads(data)
        finally:
            conn.close()

    def tool(self, name, fail=False, **args):
        res = self.rpc("tools/call", {"name": name, "arguments": args})
        check("result" in res, f"{name}: RPC error {res.get('error', {}).get('code')}")
        result = res["result"]
        check(bool(result.get("isError")) == fail, f"{name}: expected error={fail}, got {result.get('isError')}")
        return result["structuredContent"]

    def run(self, shell, **kw):
        kw.setdefault("reference", uuid.uuid4().hex)
        return self.tool("run", shell=shell, **kw)

    def success(self, command, **kw):
        j = self.run(command, **kw)
        if j["state"] == "running":
            j = self.wait(j["id"])
            j["stdout"] = self.tool("job_log", id=j["id"], stream="stdout", offset=0)["text"]
        check(j["exit"] == 0, f"job {j['id']} expected exit 0, got {j['exit']} state={j['state']}")
        return j["stdout"]

    def wait(self, key):
        for _ in range(600):
            j = self.tool("job_status", id=key)
            if j["state"] != "running":
                return j
            time.sleep(.2)
        raise AssertionError("test wait expired for job " + key)

    def download(self, path):
        transfer = self.tool("download_start", path=path)
        data = bytearray()
        while len(data) < transfer["size"]:
            chunk = self.tool("download_chunk", id=transfer["id"], offset=len(data))
            data.extend(base64.b64decode(chunk["data"]))
            check(len(data) == chunk["next"], "download cursor differed from decoded byte count")
        check(hashlib.sha256(data).hexdigest() == transfer["sha256"], "downloaded SHA-256 differed from announced digest")
        return bytes(data)


def ready(cid):
    port = int(docker("port", cid, "8080/tcp").split(":")[-1])
    client = Client(port)
    for _ in range(100):
        try:
            check(client.rpc("server/discover")["result"]["capabilities"]["tools"] is not None, "discovery returned no tools capability")
            return client
        except (ConnectionError, http.client.RemoteDisconnected):
            time.sleep(.1)
    raise AssertionError("authenticated discovery unavailable")


@contextlib.contextmanager
def container(image=IMAGE, config=CONFIG, mounts=(), bad=False, mode="400", extra=()):
    network = docker("network", "create", "workbench-" + uuid.uuid4().hex)
    try:
        with isolated_container(network, image, config, mounts, bad, mode, extra) as fixture:
            yield fixture
    finally:
        docker("network", "rm", network)


@contextlib.contextmanager
def isolated_container(network, image, config, mounts, bad, mode, extra):
    cid = docker("create", "--network", network, "-p", "127.0.0.1::8080", *mounts, *extra,
                 "-e", "SPAWNPOINT_UID=21000", "-e", "SPAWNPOINT_GID=21001",
                 "-e", "SHARED=ok", "--entrypoint", "/bin/sh", image, "-ec",
                 f"chown 60000:60000 {PRIVATE}; chmod {mode} {PRIVATE}; "
                 "exec /usr/bin/tini -- /usr/local/bin/spawnpoint")
    try:
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "fixture"
            path.write_text(json.dumps(config))
            docker("cp", str(path), cid + ":" + PRIVATE)
        docker("start", cid)
        if bad:
            for _ in range(50):
                if docker("inspect", "-f", "{{.State.Running}}", cid) == "false":
                    break
                time.sleep(.1)
            check(docker("inspect", "-f", "{{.State.ExitCode}}", cid) == "1", "refused container did not exit with code 1")
            yield cid, None
        else:
            yield cid, ready(cid)
    finally:
        logs = subprocess.run(["docker", "logs", cid], capture_output=True, text=True).stderr
        docker("rm", "-f", "-v", cid)
        check(KEY not in logs and CONFIG["grants"]["SAMPLE"] not in logs, "synthetic credential detected in diagnostics")
        if bad:
            expected = {"444": "worker_permissions", "000": "config_read"}.get(mode, "config_invalid")
            check("stage=ready" not in logs and "stage=startup" in logs and
                  f"code={expected}" in logs and "elapsed_ms=" in logs,
                  f"startup expected {expected} before readiness, missing diagnostic or server became ready")
        else:
            check("stage=ready build=" in logs and " run=" in logs, "missing build/run identity")


@contextlib.contextmanager
def persistent():
    with contextlib.ExitStack() as stack:
        mounts = []
        for dest in ["/var/lib/spawnpoint", "/home/agent"]:
            volume = docker("volume", "create")
            stack.callback(docker, "volume", "rm", volume)
            mounts.extend(["-v", volume + ":" + dest])
        yield mounts


def image():
    check(docker("image", "inspect", "-f", "{{.Architecture}}", IMAGE) == "amd64", "runtime platform differed from amd64")
    for config, mode in [({}, "400"), (CONFIG, "444"), (CONFIG, "000")]:
        with container(config=config, mode=mode, bad=True):
            pass
    with persistent() as mounts:
        with container(mounts=mounts) as (cid, c):
            identities = docker("exec", cid, "sh", "-ec",
                """for f in /proc/[0-9]*/status; do
                if grep -q '^Name:.*spawnpoint' "$f"; then awk '/^Uid:/{u=$3} /^Gid:/{print u,$3}' "$f"; fi
                done""").splitlines()
            check(sorted(identities) == ["21000 21001", "60000 60000"],
                  f"expected live worker and controller accounts, got {identities}")
            c.success("grep -q '^NoNewPrivs:.*1' /proc/self/status")
            check(c.success("id -u; id -g; pwd; echo $SHARED") == "21000\n21001\n/home/agent\nok\n", "unexpected worker identity, home or ordinary environment")
            c.success("""set -e
for p in / /usr /usr/local /usr/local/bin /usr/local/bin/spawnpoint; do test ! -w "$p"; done
test ! -e /var/run/docker.sock && test ! -e /build/src
for tool in cargo rustc gcc node python3 git; do if command -v "$tool"; then exit 1; fi; done
pixi --version
echo retained > project""")
            c.success("pixi global install -c conda-forge jq")
            check("jq-" in c.success("jq --version"), "Pixi installation unavailable in a new command")
            docker("restart", "-t", "1", cid)
            check(ready(cid).success("cat project") == "retained\n", "project unavailable after restart")
        with container(mounts=mounts) as (_, c):
            check(c.success("cat project") == "retained\n", "project unavailable after replacement")
            check("jq-" in c.success("jq --version"), "installed tool unavailable after replacement")
    with tempfile.TemporaryDirectory() as tmp:
        home = pathlib.Path(tmp) / "home"
        home.mkdir()
        home.chmod(0o755)
        with container(mounts=["-v", str(home) + ":/home/agent"]) as (cid, c):
            try:
                c.success("echo hi > marker")
                if "Docker Desktop" not in docker("info", "--format", "{{.OperatingSystem}}"):
                    info = (home / "marker").stat()
                    check((info.st_uid, info.st_gid) == (21000, 21001),
                          f"marker expected 21000:21001 got {info.st_uid}:{info.st_gid}")
            finally:
                docker("exec", cid, "/bin/chown", f"{os.getuid()}:{os.getgid()}", "/home/agent")


def protocols(c):
    alternate = {"Host": "workbench.example:8443"}
    check(c.rpc("tools/list", headers=alternate)["result"]["tools"], "alternate Host refused discovery")
    c.rpc("tools/list", headers={**alternate, "X-Test": None}, expected=401)
    c.rpc("tools/list", headers={**alternate, "X-Test": "wrong"}, expected=401)
    c.rpc("tools/list", headers={**alternate, "Origin": "https://other.invalid"}, expected=403)
    c.rpc("tools/list", headers={"Host": "invalid host"}, expected=400)
    old = c.rpc("initialize", {"protocolVersion": LEGACY, "capabilities": {},
                               "clientInfo": {"name": "fixture", "version": "1"}}, LEGACY)
    check(old["result"]["protocolVersion"] == LEGACY, "wrong legacy protocol negotiation")
    check(c.rpc("tools/list", version=LEGACY)["result"]["tools"], "legacy discovery returned no tools")
    tools = {t["name"]: t["annotations"] for t in c.rpc("tools/list")["result"]["tools"]}
    readonly = set("environment preview job_list job_status job_log list read search download_chunk terminal_read terminal_reattach".split())
    additive = {"upload_start", "download_start"}
    outside = set("run background job_cancel terminal_open terminal_write terminal_resize terminal_close".split())
    writes = set("write edit upload_chunk upload_finish transfer_abort".split())
    check(set(tools) == readonly | additive | outside | writes, "unexpected discovery set")
    for name, annotations in tools.items():
        expected = dict(readOnlyHint=name in readonly, destructiveHint=name in (outside | writes),
                        idempotentHint=name in readonly, openWorldHint=name in outside)
        for hint, value in expected.items():
            check(annotations.get(hint) == value, f"{name} {hint} expected {value} got {annotations.get(hint)}")
    check(c.tool("preview")["available"] is False, "preview unexpectedly available")
    check(c.tool("environment")["grants"] == ["SAMPLE"], "unexpected grant names")
    c.success("ln -s /etc/spawnpoint/config.json linked")
    for path in [PRIVATE, "linked"]:
        for op in ["read", "download_start"]:
            c.tool(op, path=path, fail=True)
        uri = "spawnpoint://" + c.tool("environment")["workspace"] + "/" + path
        check("error" in c.rpc("resources/read", {"uri": uri}), "private resource read succeeded")
        check(c.run(f"sh -c 'cat {path}'")["exit"] != 0, "child process read private file")
    c.run("touch unexpected", grants=["missing"], fail=True)
    c.run("touch unexpected", grants=["SAMPLE", "SAMPLE"], fail=True)
    c.success("test ! -e unexpected")
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        granted = pool.submit(c.success, 'sleep .2; sh -c \'printf %s "$SAMPLE"\'', grants=["SAMPLE"])
        check(c.success('printf %s "$SAMPLE"') == "", "variable present without grant")
        check(granted.result() == CONFIG["grants"]["SAMPLE"], "grant missing from descendant")


def observe(c, path, expected):
    for _ in range(100):
        if c.tool("read", path=path)["text"] == expected:
            return
        time.sleep(.02)
    raise AssertionError("lost reply: expected fixture write before disconnect, observed no change")


def jobs(c):
    result = c.run("echo out; echo err >&2; exit 9")
    out_ok, err_ok = result["stdout"] == "out\n", result["stderr"] == "err\n"
    check(out_ok and err_ok and result["exit"] == 9,
          f"expected exit 9 and both streams, got exit={result['exit']} stdout_match={out_ok} stderr_match={err_ok}")
    start = time.monotonic()
    inherited = c.run("echo done; sleep 7 & exit 7")
    elapsed = time.monotonic()-start
    check(elapsed<5 and inherited["exit"]==7 and inherited["stdout"]=="done\n" and inherited["incomplete"],
          f"expected early exit 7 with pending drain, got {inherited['exit']} in {elapsed:.2f}s")
    start=time.monotonic()
    slow = c.run("sleep 7")
    elapsed = time.monotonic() - start
    check(4.8 < elapsed < 6.9 and slow["state"] == "running",
          f"expected running near five seconds, got {slow['state']} after {elapsed:.2f}s")
    c.tool("write", path="count", text="")
    args = {"reference": "same", "shell": "echo x >> count; sleep 3"}
    c.rpc("tools/call", {"name": "run", "arguments": args}, drop=lambda: observe(c,"count","x\n"))
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        ids = set(pool.map(lambda _: c.tool("run", **args)["id"], range(4)))
    check(len(ids) == 1, "repeated reference yielded multiple job IDs")
    c.tool("run", reference="same", shell="false", fail=True)
    check(c.wait(ids.pop())["exit"] == 0, "original disconnected job failed")
    check(c.success("cat count") == "x\n", "repeated reference wrote fixture more than once")
    drained=c.tool("job_status", id=inherited["id"])
    check(drained["exit"]==7 and not drained["incomplete"], "inherited pipe closed without retaining exit 7")
    check(c.wait(slow["id"])["exit"] == 0, "long command did not finish")
    for marker in ["child-ready", "other-ready"]:
        c.tool("write", path=marker, text="")
    wait = "while [ ! -f release ]; do sleep .05; done"
    other = c.tool("background", reference="other", shell=f"echo ready >other-ready; {wait}; echo survived")
    start = time.monotonic()
    active = c.tool("background", reference="cancel",
                    shell=f"(echo ready >child-ready; {wait}; touch orphan) & wait")
    elapsed = time.monotonic() - start
    check(elapsed < 1.5, f"background launch expected <1.5s, got {elapsed:.2f}s")
    for marker in ["child-ready", "other-ready"]:
        observe(c, marker, "ready\n")
    c.tool("job_cancel", id=active["id"])
    check(c.wait(active["id"])["signal"] == 9, "cancellation did not yield SIGKILL")
    check(c.tool("job_status", id=other["id"])["state"] == "running", "unrelated job stopped during cancellation")
    c.tool("write", path="release", text="go")
    check(c.wait(other["id"])["exit"] == 0, "unrelated job did not exit normally")
    c.success("sleep .2; test ! -f orphan")
    # A redirected child can outlive the shell and the job's cancellation handle.
    released = c.run("(while [ ! -e continue-child ]; do sleep .05; done; touch late) >/dev/null 2>&1 & exit 0")
    check(released["exit"] == 0, "expected shell exit before redirected child")
    refusal = c.tool("job_cancel", id=released["id"], fail=True)
    check("job not active" in refusal["error"], "expired job ID was still cancellable")
    c.success("touch continue-child; for i in $(seq 1 50); do test ! -e late || exit 0; sleep .05; done; exit 1")
    big = c.run("head -c 1200000 /dev/zero")
    offset = 0
    while offset < 1200000:
        page = c.tool("job_log", id=big["id"], stream="stdout", offset=offset)
        data = base64.b64decode(page["data"])
        check(data and data == bytes(len(data)), "empty or corrupt log page")
        offset += len(data)
    check(offset == 1200000, "reassembled log length differs from 1200000")


def file_pages(c):
    def collect(name, field, **args):
        values = []
        while True:
            page = c.tool(name, cursor=len(values), **args)
            values.extend(page[field])
            if page["next"] is None:
                return values
            check(page["next"] == len(values) and page[field], f"{name} invalid continuation at {len(values)}")
    c.tool("write", path="dense", text="a\n"*131072)
    matches = collect("search", "lines", path="dense", query="a")
    check(matches == list(range(1,131073)), f"expected 131072 ordered line numbers, received {len(matches)}")
    c.success("mkdir many; i=0; while [ $i -lt 3072 ]; do touchfile=$(printf '%04d%0200d' $i 0); "
              ": > many/$touchfile; i=$((i+1)); done")
    names = collect("list", "entries", path="many")
    check(names == [f"{i:04d}" + "0"*200 for i in range(3072)],
          f"expected 3072 ordered filenames with no duplicates, received {len(names)}")


def linked_files(c):
    c.success("mkdir links; ln -s ../actual links/current; ln -s /home/agent/links/current absolute")
    c.tool("edit", path="absolute", old="before", new="after", fail=True)
    c.success("test ! -e actual && test -L absolute && test -L links/current")
    c.tool("write", path="absolute", text="before")
    c.tool("edit", path="links/current", old="before", new="after")
    check(c.download("actual") == b"after", "linked edit did not update target")
    args = dict(path="absolute", replace_existing=True, size=3, sha256=hashlib.sha256(b"abc").hexdigest())
    up = c.tool("upload_start", **args)
    c.tool("upload_chunk", id=up["id"], offset=0, data="YWJj")
    c.success("ln -sfn ../other links/current")
    failure = c.tool("upload_finish", id=up["id"], fail=True)
    check("destination link changed" in failure["error"], "upload did not detect retargeting")
    c.tool("transfer_abort", id=up["id"])
    c.success("test ! -e other && test -L absolute && test -L links/current")
    up = c.tool("upload_start", **args)
    c.tool("upload_chunk", id=up["id"], offset=0, data="YWJj")
    c.tool("upload_finish", id=up["id"])
    check(c.download("other") == b"abc" and c.download("actual") == b"after",
          "linked upload changed the wrong destination")
    c.success("test -L absolute && test -L links/current")
    c.tool("write", path="linked", text="denied", fail=True)


def upload_policy(c):
    args = dict(path="policy", size=3, sha256=hashlib.sha256(b"abc").hexdigest())
    upload = c.tool("upload_start", **args)
    c.tool("upload_chunk", id=upload["id"], offset=0, data="YWJj")
    c.tool("write", path="policy", text="concurrent")
    c.tool("upload_finish", id=upload["id"], fail=True)
    c.tool("upload_start", **args, fail=True)
    c.tool("upload_start", **args, replace_existing=False, fail=True)
    check(c.download("policy") == b"concurrent", "default upload overwrote concurrent change")
    c.success("rm policy")
    c.tool("upload_finish", id=upload["id"])
    check(c.download("policy")==b"abc", "retry lost staged bytes")
    created = c.success("stat -c %a policy").strip()
    check(created=="600", f"new upload expected 600, got {created}")
    upload = c.tool("upload_start", **args, replace_existing=True)
    c.tool("upload_chunk", id=upload["id"], offset=0, data="YWJj")
    c.success("rm policy; mkdir policy")
    c.tool("upload_finish", id=upload["id"], fail=True)
    c.success("rmdir policy; echo old >policy; chmod 755 policy")
    c.tool("upload_finish", id=upload["id"])
    check(c.download("policy")==b"abc", "retry after failed replacement lost staged bytes")
    replaced = c.success("stat -c %a policy").strip()
    check(replaced=="755", f"replaced upload expected 755, got {replaced}")


def files(c, cid):
    path = "text"
    c.tool("write", path=path, text="same\nsame\nold\n")
    for word, count in [("same",2), ("absent",0)]:
        error = c.tool("edit", path=path, old=word, new="new", fail=True)["error"]
        check("reread" in error and f"matches={count}" in error, f"edit mismatch expected {count} matches and reread guidance")
        check(c.download(path) == b"same\nsame\nold\n", "rejected edit changed the file")
    edit = c.tool("edit", path=path, old="old", new="a\nb")
    check(edit["replacements"] == 1, "edit did not replace exactly one section")
    check((edit["added"], edit["removed"]) == (2, 1), "expected two added lines and one removed")
    check(c.tool("read", path=path)["text"] == "same\nsame\na\nb\n", "edited contents differ outside the selected section")
    check(c.tool("search", path=path, query="same")["lines"] == [1, 2], "incorrect matching line numbers")
    template = c.rpc("resources/templates/list")["result"]["resourceTemplates"][0]["uriTemplate"]
    uri = template.replace("{+path}", "newfile")
    c.tool("write", path="newfile", text="hello")
    check(c.rpc("resources/read", {"uri": uri})["result"]["contents"][0]["text"] == "hello", "resource returned different text")
    for text in ["x", ""]:
        c.tool("write", path=path, text=text)
        check(c.tool("read", path=path)["text"] == text, "shorter whole-file write left unexpected data")
    for data in [b"", os.urandom(600000)]:
        start = dict(path=path, replace_existing=True, size=len(data), sha256=hashlib.sha256(data).hexdigest())
        up = c.tool("upload_start", **start)
        for pos in range(0, len(data), up["chunk_size"]):
            chunk = data[pos:pos + up["chunk_size"]]
            encoded = base64.b64encode(chunk).decode()
            for _ in range(2):
                c.tool("upload_chunk", id=up["id"], offset=pos, data=encoded)
            c.tool("upload_chunk", id=up["id"], offset=pos, data="YWJj", fail=True)
        c.tool("write",path=path,text="pending")
        def published():
            for _ in range(100):
                # One open sees either complete inode. A chunked download started
                # before the atomic rename would correctly reject the change.
                digest = docker("exec", "-u", "21000:21001", cid,
                                "sha256sum", "/home/agent/" + path).split()[0]
                if digest == start["sha256"]:
                    return
                time.sleep(.02)
            raise AssertionError("finish reply discarded but expected replacement never appeared")
        c.rpc("tools/call", {"name":"upload_finish","arguments":{"id":up["id"]}},drop=published)
        check(c.download(path) == data, "transferred bytes differ")
        if data:
            error = c.rpc("resources/read", {"uri": template.replace("{+path}", path)})["error"]
            check("download_chunk" in error["message"],"oversized read lacked chunk fallback guidance")
        down = c.tool("download_start", path=path)
        c.tool("write", path=path, text="keep")
        c.tool("upload_finish", id=up["id"])
        c.tool("download_chunk", id=down["id"], offset=0, fail=True)
        check(c.tool("read", path=path)["text"] == "keep", "finish retry replaced intervening edit")
    up = c.tool("upload_start", path=path, replace_existing=True, size=3, sha256="0"*64)
    c.tool("upload_chunk", id=up["id"], offset=1, data="YQ==", fail=True)
    c.tool("upload_chunk", id=up["id"], offset=0, data="YWJj")
    rejected = c.tool("upload_finish", id=up["id"], fail=True)
    c.tool("transfer_abort", id=up["id"])
    check(c.download(path) == b"keep", "invalid upload changed destination")
    valid = c.tool("upload_start", path=path, replace_existing=True, size=3, sha256=hashlib.sha256(b"abc").hexdigest())
    c.tool("upload_chunk", id=valid["id"], offset=0, data="YWJj")
    c.tool("transfer_abort", id=valid["id"])
    c.tool("upload_finish", id=valid["id"], fail=True)
    check(c.download(path) == b"keep", "aborted valid upload replaced the destination")
    return up["id"], rejected["request"]


def terminal_bytes(c):
    key = c.tool("terminal_open")["id"]
    try:
        c.tool("terminal_write", id=key, text="stty raw -echo; printf 'READY:'; cat\n")
        for _ in range(100):
            page = c.tool("terminal_read", id=key, cursor=0)
            if page["text"].endswith("READY:"):
                break
            time.sleep(.02)
        check(page["text"].endswith("READY:"), "raw terminal was not ready")
        start = page["next"]
        payload = b"a"*32767 + "é".encode()
        for remaining in (payload[:-1],payload[-1:]):
            for _ in range(100):
                answer = c.tool("terminal_write",id=key,data=base64.b64encode(remaining).decode())
                remaining = remaining[answer["accepted"]:]
                if not remaining:
                    break
                time.sleep(.02)
            check(not remaining, "terminal did not resume partial byte input")
        for _ in range(100):
            second = c.tool("terminal_reattach",id=key,cursor=start+32768,fail=False) if c.tool(
                "terminal_read",id=key,cursor=start)["next"]==start+32768 else None
            if second and second["data"]:
                break
            time.sleep(.02)
        check(second and second["data"], "terminal output did not cross byte boundary")
        first = c.tool("terminal_read",id=key,cursor=start)
        actual = base64.b64decode(first["data"]) + base64.b64decode(second["data"])
        check(actual == payload, f"terminal split a character, expected {len(payload)} bytes got {len(actual)}")
    finally:
        c.tool("terminal_close", id=key)


def terminal(c):
    key = c.tool("terminal_open")["id"]
    c.tool("terminal_write", id=key, text="cd /tmp; marker=established\n")
    other = Client(c.port)
    other.tool("terminal_resize", id=key, rows=40, cols=101)
    other.tool("terminal_write", id=key, text='echo "$PWD:$marker"; stty size; sleep 30\n')
    time.sleep(.3)
    out = other.tool("terminal_reattach", id=key, cursor=0)
    check("/tmp:established" in out["text"] and "40 101" in out["text"], "reattached shell lost state or size")
    other.tool("terminal_write", id=key, text="\x03")
    time.sleep(.1)
    other.tool("terminal_write", id=key, text="echo $((600+11))\n")
    time.sleep(.3)
    check("611" in other.tool("terminal_read", id=key, cursor=out["next"])["text"], "foreground interrupt did not restore shell")
    other.tool("terminal_close", id=key)
    c.tool("terminal_read", id=key, cursor=0, fail=True)
    stalled = c.tool("terminal_open")["id"]
    c.tool("terminal_write", id=stalled, text="stty raw -echo; sleep 30\n")
    time.sleep(.25)
    reply = c.tool("terminal_write", id=stalled, text="z"*262144)
    check(reply["remaining"] > 0 and reply["accepted"] + reply["remaining"] == 262144,
          "terminal input backpressure did not report accepted and pending bytes")
    for _ in range(3):
        shell = c.tool("terminal_open")["id"]
        c.tool("terminal_write", id=shell, text="exit\n")
        time.sleep(.25)
        c.tool("terminal_reattach", id=shell, cursor=0, fail=True)
    c.tool("terminal_close", id=stalled)
    return key


def worker_loss():
    with persistent() as mounts:
        with container(mounts=mounts) as (cid, c):
            failed = c.run("exit 17")
            check(failed["exit"] == 17, f"expected command exit 17, got {failed['exit']}")
            c.success("true")
            active = c.tool("background", reference="worker-loss", shell="echo once >> worker-runs; sleep 30")
            c.success("for i in $(seq 1 50); do test ! -s worker-runs || exit 0; sleep .05; done; exit 1")
            # Select only the long-lived worker in this disposable container.
            worker = docker("exec", cid, "sh", "-ec", """
                for f in /proc/[0-9]*/status; do
                    awk '/^Name:/ {sp=($2=="spawnpoint")} /^Pid:/ {p=$2} /^Uid:/ && sp && $3==21000 {print p}' "$f"
                done""")
            check(worker.isdecimal() and int(worker)>1, "expected one live worker PID")
            docker("exec", "-d", cid, "sh", "-ec", 'kill -KILL "$1"', "terminate-worker", worker)
            for _ in range(50):
                if docker("inspect", "-f", "{{.State.Running}}", cid) == "false":
                    break
                time.sleep(.1)
            exit_code = docker("inspect", "-f", "{{.State.ExitCode}}", cid)
            check(exit_code == "1", f"worker loss expected container exit 1, got {exit_code}")
            logs = subprocess.run(["docker", "logs", cid], capture_output=True, text=True, check=True).stderr
            check("stage=runtime code=worker_disconnected" in logs, "worker loss missing from diagnostics")
        with container(mounts=mounts) as (_, c):
            check(c.tool("job_status", id=failed["id"])["exit"] == 17, "completed command history lost")
            status = c.tool("job_status", id=active["id"])
            check(status["state"] in ("interrupted", "unknown"),
                  f"worker loss expected interrupted or unknown, got {status['state']}")
            check(c.success("cat worker-runs") == "once\n", "interrupted job was replayed")


def pid_capacity():
    with container(extra=["--pids-limit", "128", "-e", "TOKIO_WORKER_THREADS=2"]) as (cid, c):
        c.success("true")
        # Warm up the HTTP blocking pool. Do not count the inspecting cat process.
        time.sleep(.1)
        baseline = int(docker("exec", cid, "cat", "/sys/fs/cgroup/pids.current")) - 1
        for slots in (4, 3, 1, 0):
            request = dict(reference=f"capacity-{slots}", shell="echo unexpected > marker; exec sleep .5")
            docker("update", "--pids-limit", str(baseline + slots), cid)
            try:
                failed = c.tool("background", **request)
            finally:
                docker("update", "--pids-limit", "128", cid)
            check(failed["state"] == "launch_failed",
                  f"expected launch_failed with {slots} PID slots, got {failed['state']}")
            retry = c.tool("background", **request)
            check(retry["id"] == failed["id"] and retry["state"] == "launch_failed",
                  "capacity failure replayed after limits were restored")
            c.success("test ! -e marker")

        def check_released():
            for _ in range(30):
                current = int(docker("exec", cid, "cat", "/sys/fs/cgroup/pids.current")) - 1
                if current == baseline:
                    return
                time.sleep(.05)
            raise AssertionError(f"terminal cleanup expected {baseline} tasks, observed {current}")

        for slots in (2, 3):
            check_released()
            docker("update", "--pids-limit", str(baseline + slots), cid)
            try:
                start = time.monotonic()
                reply = c.tool("terminal_open", fail=True)
                elapsed = time.monotonic() - start
                check(elapsed < 3 and "id" not in reply,
                      f"terminal_open with {slots} free slots expected prompt refusal, took {elapsed:.2f}s")
            finally:
                docker("update", "--pids-limit", "128", cid)
            check_released()

        key = c.tool("terminal_open")["id"]
        c.tool("terminal_write", id=key, text="echo $((123+456))\n")
        for _ in range(100):
            if "579" in c.tool("terminal_read", id=key, cursor=0)["text"]:
                break
            time.sleep(.02)
        else:
            raise AssertionError("terminal did not respond after restoring process capacity")
        c.tool("terminal_close", id=key)
        check_released()


def partial_chunk():
    # The worker has space for only part of the second chunk until filler is removed.
    with container(extra=["--tmpfs", "/scratch:size=65536,uid=21000,gid=21001,mode=0700"]) as (_, c):
        path = "/scratch/item"
        c.tool("write", path=path, text="original")
        c.success("head -c 32768 /dev/zero > /scratch/filler")
        prefix, tail = b"a" * 4096, b"b" * 49152
        data = prefix + tail
        upload = c.tool("upload_start", path=path, size=len(data), replace_existing=True,
                        sha256=hashlib.sha256(data).hexdigest())
        c.tool("upload_chunk", id=upload["id"], offset=0, data=base64.b64encode(prefix).decode())
        chunk = dict(id=upload["id"], offset=len(prefix), data=base64.b64encode(tail).decode())
        failure = c.tool("upload_chunk", **chunk, fail=True)
        check("os error 28" in failure["error"], "partial write did not report ENOSPC")
        check(c.download(path) == b"original", "failed chunk changed destination")
        staged = c.success("stat -c %s /scratch/.tmp*").strip()
        check(staged == str(len(prefix)), f"expected {len(prefix)} staged bytes, got {staged}")
        c.success("rm /scratch/filler")
        retry = c.tool("upload_chunk", **chunk)
        check(retry["next"] == len(data), f"retry expected offset {len(data)}, got {retry['next']}")
        c.tool("upload_finish", id=upload["id"])
        check(c.download(path) == data, "recovered upload lost prefix or changed chunk bytes")


def integration():
    partial_chunk()
    pid_capacity()
    worker_loss()
    with persistent() as mounts:
        with container(mounts=mounts) as (cid, c):
            for case in [protocols, jobs, files, upload_policy, linked_files, file_pages, terminal, terminal_bytes]:
                print(case.__name__, flush=True)
                outcome = files(c, cid) if case == files else case(c)
                if case == jobs:
                    logs = subprocess.run(["docker","logs",cid], capture_output=True, text=True, check=True).stderr
                    check("code=disconnected" in logs, "regular command kept its reply wait after disconnect")
                if case == files:
                    handle, request = outcome
                    logs = subprocess.run(["docker", "logs", cid], text=True, capture_output=True, check=True).stderr
                    correlated = any(f"handle={handle}" in line and f"request={request}" in line
                               and "operation=upload_finish" in line and "code=integrity_mismatch" in line
                               for line in logs.splitlines())
                    check(correlated, f"missing integrity_mismatch diagnostic for transfer {handle} request {request}")
            request = dict(reference="retained-grant", grants=["SAMPLE"],
                           shell='test -n "$SAMPLE" && echo once >> granted-count')
            granted = c.tool("run", **request)
            check(granted["exit"] == 0, "initial granted command failed")
            pending = c.tool("background", shell="sleep 90", reference="interrupted")
            finished = c.run("echo saved", reference="finished")
            handle = c.tool("download_start", path="text")
            upload = c.tool("upload_start", path="text", replace_existing=True, size=6, sha256=hashlib.sha256(b"abcdef").hexdigest())
            c.tool("upload_chunk", id=upload["id"], data="YWJj", offset=0)
            broken = c.tool("background", reference="loss",
                            shell="echo prefix; while [ ! -e go ]; do sleep .05; done; echo missing; "
                                  "while [ ! -e end ]; do sleep .05; done; exit 8")
            def page():
                return c.tool("job_log",id=broken["id"],stream="stdout",offset=0)
            for _ in range(100):
                if page()["text"] == "prefix\n":
                    break
                time.sleep(.02)
            log = "/var/lib/spawnpoint/" + broken["id"] + ".stdout"
            docker("exec", cid, "chmod", "400", log)
            docker("exec", cid, "chmod", "500", "/var/lib/spawnpoint")
            docker("exec", cid, "touch", "/home/agent/go")
            for _ in range(100):
                if page()["incomplete"]:
                    break
                time.sleep(.02)
            live = c.tool("job_status", id=broken["id"])
            prefix = page()
            check(live["state"]=="running" and live["incomplete"] and prefix["incomplete"] and
                  prefix["text"]=="prefix\n", f"expected retained prefix and live loss flags, got {live['state']} "
                  f"status={live['incomplete']} log={prefix['incomplete']} bytes={prefix['next']}")
            docker("exec", cid, "touch", "/home/agent/end")
            result = c.wait(broken["id"])
            check(result["exit"] == 8 and result["incomplete"],f"storage failure expected exit 8 and incomplete, got {result['exit']} / {result['incomplete']}")
            check(c.tool("job_list")["jobs"][-1]["state"] == "finished", "job list lost volatile completion")
            c.run("touch should-not-exist", fail=True)
            docker("exec", cid, "chmod", "700", "/var/lib/spawnpoint")
            check(c.tool("job_status", id=broken["id"])["exit"] == 8, "storage recovery lost known status")
            c.success("test ! -e should-not-exist")
        with container(mounts=mounts, config={**CONFIG, "grants": {}}) as (_, c):
            retained = c.tool("run", **request)
            check(retained["id"] == granted["id"], "removed grant prevented reference reconciliation")
            c.tool("run", fail=True, **{**request, "reference":"fresh-grant"})
            check(c.success("cat granted-count") == "once\n", "grant recovery repeated execution")
            check(c.tool("job_status", id=broken["id"])["exit"] == 8, "recovered exit was not persisted")
            check(c.download("text") == b"keep", "interrupted upload changed destination")
            c.tool("upload_finish", id=upload["id"], fail=True)
            check(c.tool("job_status", id=pending["id"])["state"] == "interrupted", "interrupted job was not marked interrupted")
            recovered = c.run("echo saved", reference="finished")
            check(recovered["id"] == finished["id"] and recovered["stdout"] == "saved\n", "replacement lost retained job ID or output")
    with container(config={"auth": {"mode": "none"}}) as (_, c):
        headers = {"Host": "spawnpoint:8080", "X-Test": None}
        check(c.rpc("tools/list", headers=headers)["result"]["tools"], "explicitly isolated mode refused discovery")
        c.rpc("tools/list", headers={**headers, "Origin": "https://other.invalid"}, expected=403)
        c.tool("job_status", id=pending["id"], fail=True)
        c.tool("download_chunk", id=handle["id"], offset=0, fail=True)


if __name__ == "__main__":
    if sys.argv[1] == "e2e":
        from shop import e2e
        e2e()
    else:
        {"image": image, "integration": integration}[sys.argv[1]]()
    print(sys.argv[1], "passed")
