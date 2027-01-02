use super::*;
use std::time::Duration;
use tempfile::tempdir;

fn config() -> boot::Config {
    serde_json::from_value(json!({"auth":{"mode":"header","name":"x-auth","value":"synthetic"},"grants":{"SAMPLE":"example"}})).unwrap()
}
fn app(root: &Path) -> server::App {
    let (a, b) = UnixStream::pair().unwrap();
    thread::spawn(move || worker::serve(b).unwrap());
    server::App {
        client: worker::Client::connect(a).unwrap(),
        jobs: Arc::new(jobs::Store::open(root).unwrap()),
        config: Arc::new(config()),
    }
}
#[test]
fn config_checks() {
    config().validate().unwrap();
    for name in ["PATH", "SPAWNPOINT_TOKEN", "1KEY", "BAD=", ""] {
        let mut c = config();
        c.grants.insert(name.into(), "test".into());
        assert!(c.validate().is_err())
    }
    assert!(
        serde_json::from_value::<boot::Config>(
            json!({"auth":{"mode":"none"},"hosts":["localhost"]})
        )
        .is_err()
    );
    let mut c = config();
    c.grants.insert("T".into(), "synthetic".into());
    assert!(c.validate().is_err());
    assert!(serde_json::from_str::<boot::Config>("{}").is_err());
}
#[test]
fn jobs_and_grants() -> Result<()> {
    let root = tempdir()?;
    let s = app(root.path());
    assert_eq!(s.execute("preview", json!({}))?["available"], false);
    let args = json!({"reference":"test","cwd":root.path(),"shell":"printf %s \"$SAMPLE\"; echo bad >&2; exit 7","grants":["SAMPLE"]});
    let job = s.execute("run", args.clone())?;
    assert_eq!(job["exit"], 7);
    assert_eq!(job["stdout"], "example");
    assert_eq!(job["stderr"], "bad\n");
    assert_eq!(s.execute("run", args.clone())?, job);
    let no_grants = HashMap::new();
    assert_eq!(
        s.jobs.run(&s.client, "run", &args, &no_grants, || false)?,
        job
    );
    let mut changed = args.clone();
    changed["shell"] = json!("exit 0");
    assert!(s.execute("run", changed).is_err());
    for names in [json!(["SAMPLE", "SAMPLE"]), json!(["UNKNOWN"])] {
        let mut invalid = args.clone();
        invalid["grants"] = names;
        invalid["reference"] = json!("denied");
        assert!(s.execute("run", invalid).is_err());
    }
    assert_eq!(
        s.execute("job_list", json!({}))?["jobs"][0]["id"],
        job["id"]
    );
    assert_eq!(s.execute("job_status", job.clone())?["exit"], 7);
    assert_eq!(
        s.execute("job_list", json!({}))?["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        s.execute(
            "job_log",
            json!({"id":job["id"],"stream":"stdout","offset":2})
        )?["text"],
        "ample"
    );
    let failed = s.execute(
        "run",
        json!({"argv":["/missing"],"reference":"missing","cwd":root.path()}),
    )?;
    assert_eq!(failed["state"], "launch_failed");
    let slow = s.execute(
        "background",
        json!({"argv":["sleep","30"],"reference":"async","cwd":root.path()}),
    )?;
    assert_eq!(s.execute("job_cancel", slow.clone())?["cancelled"], true);
    for _ in 0..100 {
        if s.execute("job_status", slow.clone())?["signal"] == 9 {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    bail!("cancellation timed out")
}
#[test]
fn log_failure() -> Result<()> {
    let d = tempdir()?;
    let s = app(d.path());
    let job=s.execute("background",json!({"reference":"log","shell":"while [ ! -f go ]; do sleep .01; done; echo ok; exit 3","cwd":d.path()}))?;
    fs::create_dir(d.path().join(format!("{}.stdout", field(&job, "id")?)))?;
    fs::write(d.path().join("go"), "")?;
    for _ in 0..100 {
        let status = s.execute("job_status", job.clone())?;
        if status["exit"] == 3 {
            assert_eq!(status["incomplete"], true);
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    bail!("job failed to finish")
}
#[test]
fn file_edits() -> Result<()> {
    let d = tempdir()?;
    let s = app(d.path());
    let p = d.path().join("file");
    s.execute("write", json!({"path":p,"text":"foo foo\nbar"}))?;
    for old in ["foo", "gone", ""] {
        assert!(
            s.execute("edit", json!({"path":p,"old":old,"new":"x"}))
                .is_err()
        );
    }
    assert_eq!(
        s.execute("edit", json!({"path":p,"old":"bar","new":"a\nb"}))?["added"],
        2
    );
    assert_eq!(
        s.execute("read", json!({"path":p}))?["text"],
        "foo foo\na\nb"
    );
    assert_eq!(
        s.execute("search", json!({"path":p,"query":"a"}))?["lines"],
        json!([2])
    );
    assert!(
        s.execute("list", json!({"path":d.path()}))?["entries"]
            .as_array()
            .unwrap()
            .contains(&json!("file"))
    );
    let uri = format!("spawnpoint://{}/{}", s.jobs.workspace, p.display());
    s.resource(&uri)?;
    fs::write(&p, [0xff])?;
    s.resource(&uri)?;
    assert!(s.resource("spawnpoint://other/file").is_err());
    Ok(())
}
#[test]
fn transfers() -> Result<()> {
    let d = tempdir()?;
    let p = d.path().join("file");
    let f = files::Transfers::default();
    let start = json!({"path":p,"size":3,"sha256":hash(b"abc")});
    let up = f.call("upload_start", &start)?;
    assert!(f.call("upload_finish", &up).is_err());
    for (offset, data, ok) in [
        (1, "a", false),
        (0, "ab", true),
        (0, "ab", true),
        (0, "xy", false),
        (2, "c", true),
    ] {
        let chunk = json!({"id":up["id"],"offset":offset,"data":B64.encode(data)});
        assert_eq!(f.call("upload_chunk", &chunk).is_ok(), ok);
    }
    assert_eq!(f.call("upload_finish", &up)?, f.call("upload_finish", &up)?);
    let down = f.call("download_start", &start)?;
    let chunk = json!({"id":down["id"],"offset":1});
    assert_eq!(f.call("download_chunk", &chunk)?["data"], B64.encode("bc"));
    fs::write(&p, "new")?;
    assert!(f.call("download_chunk", &chunk).is_err());
    f.call("transfer_abort", &down)?;
    assert!(f.call("download_chunk", &chunk).is_err());
    Ok(())
}
#[test]
fn live_pty() -> Result<()> {
    let t = terminal::Sessions::default();
    let mut a = t.call("terminal_open", &json!({}))?;
    a["rows"] = json!(40);
    a["cols"] = json!(101);
    t.call("terminal_resize", &a)?;
    a["text"] = json!("echo $((123+456))\n");
    t.call("terminal_write", &a)?;
    a["cursor"] = json!(0);
    for _ in 0..100 {
        if field(&t.call("terminal_reattach", &a)?, "text")?.contains("579") {
            t.call("terminal_close", &a)?;
            assert!(t.call("terminal_read", &a).is_err());
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    bail!("terminal did not respond")
}
#[test]
fn http() -> Result<()> {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    let d = tempdir()?;
    let app = app(d.path());
    let uri = format!(
        "spawnpoint://{}/{}",
        app.jobs.workspace,
        d.path().join("file").display()
    );
    fs::write(d.path().join("file"), "hello")?;
    let router = server::router(app);
    tokio::runtime::Runtime::new()?.block_on(async {
        for (method, params, expected) in [
            ("tools/list", json!({}), "job_cancel"),
            (
                "tools/call",
                json!({"name":"environment","arguments":{}}),
                "workspace",
            ),
            ("tools/call", json!({"name":"edit","arguments":{}}), "error"),
            ("resources/templates/list", json!({}), "spawnpoint://"),
            ("resources/read", json!({"uri":uri}), "hello"),
        ] {
            let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
            let req = Request::post("/mcp")
                .header("host", "workbench.example:8443")
                .header("x-auth", "synthetic")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", "2025-11-25")
                .body(Body::from(body.to_string()))?;
            let response = router.clone().oneshot(req).await?;
            assert_eq!(response.status(), 200, "{method}");
            let bytes = to_bytes(response.into_body(), 1_000_000).await?;
            let text = String::from_utf8(bytes.to_vec())?;
            assert!(text.contains(expected), "{method} {text}");
        }
        Ok(())
    })
}
#[test]
fn startup_boundaries() -> Result<()> {
    use nix::unistd::{Gid, Uid};
    use std::os::unix::fs::{PermissionsExt, symlink};
    for invalid in [0, 60000, u32::MAX] {
        assert!(boot::identity(invalid, 1000).is_err());
        assert!(boot::identity(1000, invalid).is_err());
    }
    boot::identity(1000, 1000)?;
    let d = tempdir()?;
    let etc = d.path();
    fs::write(etc.join("passwd"), "")?;
    fs::write(etc.join("group"), "")?;
    boot::account(etc, 251001, 251002)?;
    assert_eq!(
        fs::read_to_string(etc.join("passwd"))?,
        "agent:x:251001:251002:Agent:/home/agent:/bin/sh\n"
    );
    assert_eq!(fs::read_to_string(etc.join("group"))?, "agent:x:251002:\n");
    assert!(boot::account(etc, 0, 0).is_err());
    let (uid, gid) = (Uid::current().as_raw(), Gid::current().as_raw());
    boot::prepare(etc, uid, gid)?;
    symlink(etc, etc.join("link"))?;
    assert!(boot::prepare(&etc.join("link"), uid, gid).is_err());
    let private = etc.join("private");
    fs::write(&private, "")?;
    assert!(boot::check_worker(&private, Path::new("/bin/sh")).is_err());
    if uid != 0 {
        assert!(start().is_err());
        fs::set_permissions(&private, fs::Permissions::from_mode(0o0))?;
        boot::check_worker(&private, Path::new("/usr/bin/env"))?;
        assert!(boot::check_worker(&private, &etc.join("passwd")).is_err());
    }
    Ok(())
}

#[test]
fn reject_unavailable_worker() -> Result<()> {
    let (mut a, b) = UnixStream::pair()?;
    a.write_all(&[1])?;
    drop(a);
    let client = worker::Client::connect(b)?;
    assert!(client.call("list", json!({"path":"."})).is_err());
    let d = tempdir()?;
    let s = Arc::new(jobs::Store::open(d.path())?);
    let job = s.run(
        &client,
        "run",
        &json!({"reference":"no-worker","argv":["true"]}),
        &HashMap::new(),
        || false,
    )?;
    assert_eq!(job["state"], "unknown");
    assert_eq!(job["incomplete"], true);
    Ok(())
}
#[test]
fn invalid_calls() -> Result<()> {
    let d = tempdir()?;
    let s = app(d.path());
    for (op, a) in [
        ("job_cancel", json!({"id":"gone"})),
        ("run", json!({"reference":"bad"})),
        ("upload_start", json!({"path":"a"})),
        ("launch", json!({})),
        ("terminal_write", json!({"id":"gone","text":"abc"})),
    ] {
        assert!(s.execute(op, a).is_err())
    }
    let f = files::Transfers::default();
    let up = f.call(
        "upload_start",
        &json!({"path":d.path().join("x"),"size":5,"sha256":"bad"}),
    )?;
    assert!(f.call("download_chunk", &up).is_err());
    assert!(
        f.call(
            "upload_chunk",
            &json!({"id":up["id"],"data":"YWJj","offset":u64::MAX})
        )
        .is_err()
    );
    assert!(f.call("invalid", &json!({"path":"."})).is_err());
    Ok(())
}
#[test]
fn listener_rejects_untrusted_requests() -> Result<()> {
    let d = tempdir()?;
    let client = app(d.path()).client;
    let store = jobs::Store::open(d.path())?;
    tokio::runtime::Runtime::new()?.block_on(async{
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr=listener.local_addr()?;
        let server=tokio::spawn(server::serve(listener,config(),client,store));
        tokio::task::spawn_blocking(move|| ->Result<()>{
            for (header,status) in [("Origin: https://example.org",403),("X-Auth: wrong",401),("Accept: */*",401)]{
                let mut conn=std::net::TcpStream::connect(addr)?;
                conn.set_read_timeout(Some(Duration::from_secs(3)))?;
                write!(conn,"POST /mcp HTTP/1.1\r\nHost: localhost\r\n{header}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                let mut reply=String::new();
                conn.read_to_string(&mut reply)?;
                assert!(reply.starts_with(&format!("HTTP/1.1 {status}")));
            }
            Ok(())
        }).await??;
        server.abort();
        Ok(())
    })
}

#[test]
fn completion_survives_storage_failure() -> Result<()> {
    let d = tempdir()?;
    let app = app(d.path());
    let db = rusqlite::Connection::open(d.path().join("jobs.db"))?;
    db.execute_batch(
        "CREATE TRIGGER fail BEFORE UPDATE ON jobs BEGIN SELECT RAISE(FAIL,'offline'); END;",
    )?;
    let args = json!({"reference":"volatile","cwd":d.path(),"shell":"echo ran >> count; exit 4"});
    let job = app.execute("run", args.clone())?;
    assert_eq!(job["exit"], 4);
    assert_eq!(
        app.execute("job_list", json!({}))?["jobs"][0]["state"],
        "finished"
    );
    assert_eq!(app.execute("run", args)?["id"], job["id"]);
    db.execute_batch("DROP TRIGGER fail")?;
    assert_eq!(app.execute("job_status", job.clone())?["exit"], 4);
    assert_eq!(fs::read_to_string(d.path().join("count"))?, "ran\n");
    assert_eq!(
        jobs::Store::open(d.path())?.query("job_status", &job)?["exit"],
        4
    );
    Ok(())
}

#[test]
fn abandoned_wait_keeps_capture_alive() -> Result<()> {
    let d = tempdir()?;
    let s = app(d.path());
    let args = json!({"reference":"drop","shell":"sleep .3; echo result","cwd":d.path()});
    let job = s
        .jobs
        .run(&s.client, "run", &args, &s.config.grants, || true)?;
    assert_eq!(job["state"], "running");
    for _ in 0..100 {
        let retry = s.execute("run", args.clone())?;
        assert_eq!(retry["id"], job["id"]);
        if retry["stdout"] == "result\n" {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    bail!("abandoned command never finished")
}

#[test]
fn terminal_pressure_and_exit() -> Result<()> {
    let t = terminal::Sessions::default();
    let a = t.call("terminal_open", &json!({}))?;
    let write = |a: &V, text: &str| t.call("terminal_write", &json!({"id":a["id"],"text":text}));
    write(&a, "stty raw -echo; sleep 30\n")?;
    thread::sleep(Duration::from_millis(100));
    let reply = write(&a, &"x".repeat(300000))?;
    assert!(number(&reply, "remaining")? > 0);
    assert_eq!(
        number(&reply, "accepted")? + number(&reply, "remaining")?,
        300000
    );
    let b = t.call("terminal_open", &json!({}))?;
    write(&b, "exit\n")?;
    t.call("terminal_close", &a)?;
    for _ in 0..100 {
        if t.call("terminal_read", &json!({"id":b["id"],"cursor":0}))
            .is_err()
        {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    bail!("exited shell retained")
}

#[test]
fn unaligned_download_verifies_both_blocks() -> Result<()> {
    let dir = tempdir()?;
    let p = dir.path().join("file");
    let data = [vec![1; files::CHUNK], vec![2; files::CHUNK]].concat();
    fs::write(&p, &data)?;
    let t = files::Transfers::default();
    let down = t.call("download_start", &json!({"path":p}))?;
    assert_eq!(down["sha256"], hash(&data));
    let chunk = t.call("download_chunk", &json!({"id":down["id"],"offset":1}))?;
    assert_eq!(B64.decode(field(&chunk, "data")?)?, data[1..=files::CHUNK]);
    let sums: Vec<[u8; 32]> = data
        .chunks(files::CHUNK)
        .map(|b| Sha256::digest(b).into())
        .collect();
    for i in [0, files::CHUNK] {
        let mut changed = data.clone();
        changed[i] = 3;
        fs::write(&p, changed)?;
        let err = files::verified_page(&mut fs::File::open(&p)?, &sums, data.len() as u64, 1)
            .unwrap_err();
        assert_eq!(err.to_string(), "source changed");
    }
    Ok(())
}

#[test]
fn inherited_pipe_does_not_hide_exit() -> Result<()> {
    let d = tempdir()?;
    let s = app(d.path());
    let args = json!({"reference":"inherited","cwd":d.path(),"shell":"echo done; (while [ ! -e release ]; do sleep .02; done; echo later) & exit 7"});
    let first = s.execute("run", args.clone())?;
    fs::write(d.path().join("release"), "")?;
    assert_eq!(first["exit"], 7);
    assert_eq!(first["stdout"], "done\n");
    assert_eq!(first["incomplete"], true);
    for _ in 0..100 {
        let last = s.execute("run", args.clone())?;
        if last["incomplete"] == false {
            assert_eq!(last["exit"], 7);
            assert_eq!(last["stdout"], "done\nlater\n");
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    bail!("inherited output never drained")
}

#[test]
fn file_pages() -> Result<()> {
    let d = tempdir()?;
    let f = files::Transfers::default();
    for i in 0..130 {
        fs::write(d.path().join(format!("{i:03}")), b"")?;
    }
    let first = f.call("list", &json!({"path":d.path()}))?;
    assert_eq!(first["next"], 128);
    let end = f.call("list", &json!({"path":d.path(),"cursor":128}))?;
    assert_eq!(end["entries"], json!(["128", "129"]));
    assert!(end["next"].is_null());
    assert!(
        f.call("list", &json!({"path":d.path(),"cursor":131}))
            .is_err()
    );
    let p = d.path().join("text");
    fs::write(&p, "a\n".repeat(16385))?;
    let last = f.call("search", &json!({"path":p,"query":"a","cursor":16384}))?;
    assert_eq!(last["lines"], json!([16385]));
    fs::write(&p, vec![1u8; files::CHUNK])?;
    assert!(f.call("read", &json!({"path":p})).is_err());
    assert!(f.call("resource", &json!({"path":p}))?["blob"].is_string());
    Ok(())
}

#[test]
fn terminal_byte_continuation() -> Result<()> {
    let t = terminal::Sessions::default();
    let id = t.call("terminal_open", &json!({}))?["id"].clone();
    assert!(
        t.call(
            "terminal_write",
            &json!({"id":id,"text":"bad","data":"YQ=="})
        )
        .is_err()
    );
    t.call(
        "terminal_write",
        &json!({"id":id,"text":"stty raw -echo; printf 'READY:'; cat\n"}),
    )?;
    let read = |cursor: u64| -> Result<Vec<u8>> {
        let page = t.call("terminal_read", &json!({"id":id,"cursor":cursor}))?;
        Ok(B64.decode(field(&page, "data")?)?)
    };
    for _ in 0..100 {
        let bytes = read(0)?;
        if bytes.ends_with(b"READY:") {
            for byte in "é".as_bytes() {
                let result = t.call(
                    "terminal_write",
                    &json!({"id":id,"data":B64.encode([*byte])}),
                )?;
                assert_eq!(result["accepted"], 1);
            }
            for _ in 0..100 {
                if read(bytes.len() as u64)? == "é".as_bytes() {
                    t.call("terminal_close", &json!({"id":id}))?;
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(10));
            }
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    bail!("terminal lost partial UTF-8 input")
}

#[test]
fn upload_retries_failed_publish() -> Result<()> {
    let root = tempdir()?;
    let target = root.path().join("file");
    let transfers = files::Transfers::default();
    let up = transfers.call(
        "upload_start",
        &json!({"path":target,"size":3,"sha256":hash(b"abc")}),
    )?;
    transfers.call(
        "upload_chunk",
        &json!({"id":up["id"],"offset":0,"data":"YWJj"}),
    )?;
    fs::create_dir(&target)?;
    assert!(transfers.call("upload_finish", &up).is_err());
    fs::remove_dir(&target)?;
    let reply = transfers.call("upload_finish", &up)?;
    assert_eq!(fs::read(&target)?, b"abc");
    fs::write(&target, "later")?;
    assert_eq!(transfers.call("upload_finish", &up)?, reply);
    assert_eq!(fs::read(&target)?, b"later");
    Ok(())
}

#[test]
fn linked_destinations() -> Result<()> {
    use std::os::unix::fs::symlink;
    let root = tempdir()?;
    let dir = root.path().join("dir");
    fs::create_dir(&dir)?;
    let target = dir.join("target");
    let relative = root.path().join("relative");
    let absolute = root.path().join("absolute");
    symlink("dir/target", &relative)?;
    symlink(&relative, &absolute)?;
    let f = files::Transfers::default();
    let edit = json!({"path":absolute,"old":"before","new":"after"});
    assert!(f.call("edit", &edit).is_err());
    assert!(!target.exists());
    f.call("write", &json!({"path":absolute,"text":"before"}))?;
    assert_eq!(fs::read_to_string(&target)?, "before");
    f.call("edit", &edit)?;
    assert_eq!(fs::read_to_string(&target)?, "after");
    let start = json!({"path":absolute,"replace_existing":true,"size":0,"sha256":hash(b"")});
    let up = f.call("upload_start", &start)?;
    fs::remove_file(&relative)?;
    symlink("dir/other", &relative)?;
    assert!(f.call("upload_finish", &up).is_err());
    assert!(!dir.join("other").exists());
    assert_eq!(fs::read_to_string(&target)?, "after");
    f.call("transfer_abort", &up)?;
    let fresh = f.call("upload_start", &start)?;
    f.call("upload_finish", &fresh)?;
    assert_eq!(fs::read(dir.join("other"))?, b"");
    assert!(relative.is_symlink() && absolute.is_symlink());
    let cycle = root.path().join("cycle");
    symlink("cycle", &cycle)?;
    assert!(f.call("write", &json!({"path":cycle,"text":"x"})).is_err());
    assert!(cycle.is_symlink());
    Ok(())
}

#[test]
fn upload_requires_explicit_replacement() -> Result<()> {
    let root = tempdir()?;
    let p = root.path().join("asset");
    let f = files::Transfers::default();
    let mut a = json!({"path":p,"size":0,"sha256":hash(b"")});
    let up = f.call("upload_start", &a)?;
    fs::write(&p, b"other writer")?;
    assert!(f.call("upload_finish", &up).is_err());
    assert!(f.call("upload_start", &a).is_err());
    a["replace_existing"] = json!("true");
    assert!(f.call("upload_start", &a).is_err());
    a["replace_existing"] = json!(false);
    assert!(f.call("upload_start", &a).is_err());
    assert_eq!(fs::read(&p)?, b"other writer");
    a["replace_existing"] = json!(true);
    let overwrite = f.call("upload_start", &a)?;
    f.call("upload_finish", &overwrite)?;
    assert!(fs::read(&p)?.is_empty());
    Ok(())
}

#[test]
fn worker_loss_stops_http_service() -> Result<()> {
    let root = tempdir()?;
    let (mut worker, controller) = UnixStream::pair()?;
    worker.write_all(&[1])?;
    let client = worker::Client::connect(controller)?;
    let store = jobs::Store::open(root.path())?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let server = tokio::spawn(server::serve(listener, config(), client, store));
        drop(worker);
        let result = tokio::time::timeout(Duration::from_secs(3), server).await??;
        assert_eq!(result.unwrap_err().to_string(), "worker_disconnected");
        Ok(())
    })
}

#[test]
fn upload_permissions() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempdir()?;
    let p = root.path().join("deploy.sh");
    let f = files::Transfers::default();
    let a = json!({"path":p,"replace_existing":true,"size":0,"sha256":hash(b"")});
    let publish = || -> Result<u32> {
        let up = f.call("upload_start", &a)?;
        f.call("upload_finish", &up)?;
        Ok(p.metadata()?.permissions().mode() & 0o7777)
    };
    assert_eq!(publish()?, 0o600);
    for mode in [0o755, 0o640, 0o7755] {
        fs::set_permissions(&p, fs::Permissions::from_mode(mode))?;
        assert_eq!(publish()?, mode & 0o777);
    }
    Ok(())
}

#[test]
fn process_limit() -> Result<()> {
    use nix::sys::resource::{Resource::RLIMIT_NPROC, getrlimit, setrlimit};
    use nix::unistd::{Uid, getppid};

    // Resource limits are process-wide. Only lower the soft limit in a new
    // test process after its worker and IPC threads are already running.
    const PARENT: &str = "SPAWNPOINT_LIMIT_TEST_PARENT";
    if std::env::var(PARENT).ok() != Some(getppid().to_string()) {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "tests::process_limit", "--nocapture"])
            .env(PARENT, std::process::id().to_string())
            .status()?;
        ensure!(status.success(), "process-limit child failed: {status}");
        return Ok(());
    }

    ensure!(
        !Uid::effective().is_root(),
        "run unit checks as an unprivileged user"
    );
    let root = tempdir()?;
    let service = app(root.path());
    let request = json!({"reference":"limited","cwd":root.path(),"shell":"touch marker"});
    let terminals = terminal::Sessions::default();
    let (soft, hard) = getrlimit(RLIMIT_NPROC)?;
    setrlimit(RLIMIT_NPROC, 0, hard)?;
    let launch = service.execute("background", request.clone());
    let dispatch = service.execute("list", json!({"path":root.path()}));
    let terminal = terminals.call("terminal_open", &json!({}));
    setrlimit(RLIMIT_NPROC, soft, hard)?;
    assert_eq!(
        terminal.unwrap_err().downcast::<std::io::Error>()?.kind(),
        std::io::ErrorKind::WouldBlock
    );
    let session = terminals.call("terminal_open", &json!({}))?;
    terminals.call("terminal_close", &session)?;

    let job = launch?;
    assert_eq!(job["state"], "launch_failed");
    assert_eq!(
        dispatch.unwrap_err().to_string(),
        "worker capacity unavailable"
    );
    let retry = service.execute("background", request)?;
    assert_eq!(retry["id"], job["id"]);
    assert_eq!(retry["state"], "launch_failed");
    let fresh = service.execute(
        "run",
        json!({
            "reference":"recovered","cwd":root.path(),"shell":"test ! -e marker && echo recovered"
        }),
    )?;
    assert_eq!(fresh["exit"], 0);
    assert_eq!(fresh["stdout"], "recovered\n");
    Ok(())
}

#[test]
fn interrupted_chunk_retry() -> Result<()> {
    use nix::sys::{
        resource::{Resource::RLIMIT_FSIZE, getrlimit, setrlimit},
        signal::{SigSet, Signal},
    };

    // Isolate the file-size limit and pending SIGXFSZ from the other tests.
    const PARENT: &str = "SPAWNPOINT_CHUNK_TEST_PARENT";
    if std::env::var(PARENT).ok() != Some(nix::unistd::getppid().to_string()) {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "tests::interrupted_chunk_retry", "--nocapture"])
            .env(PARENT, std::process::id().to_string())
            .status()?;
        ensure!(status.success(), "chunk retry child failed: {status}");
        return Ok(());
    }

    let root = tempdir()?;
    let path = root.path().join("asset");
    let files = files::Transfers::default();
    let up = files.call(
        "upload_start",
        &json!({"path":path,"size":4,"sha256":hash(b"abcd")}),
    )?;
    files.call(
        "upload_chunk",
        &json!({"id":up["id"],"offset":0,"data":B64.encode("a")}),
    )?;
    let chunk = json!({"id":up["id"],"offset":1,"data":B64.encode("bcd")});
    let mut blocked = SigSet::empty();
    blocked.add(Signal::SIGXFSZ);
    blocked.thread_block()?;
    let (soft, hard) = getrlimit(RLIMIT_FSIZE)?;
    setrlimit(RLIMIT_FSIZE, 2, hard)?;
    let attempt = files.call("upload_chunk", &chunk);
    setrlimit(RLIMIT_FSIZE, soft, hard)?;
    assert!(attempt.is_err());
    assert!(!path.exists());
    assert_eq!(files.call("upload_chunk", &chunk)?["next"], 4);
    files.call("upload_finish", &up)?;
    assert_eq!(fs::read(path)?, b"abcd");
    Ok(())
}
