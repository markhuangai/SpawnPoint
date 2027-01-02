use super::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    io::{Seek, SeekFrom},
    sync::mpsc,
    time::Duration,
};

pub struct Store {
    db: Mutex<Connection>,
    pending: Mutex<HashMap<String, V>>,
    root: PathBuf,
    pub workspace: String,
}
impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        let db = Connection::open(root.join("jobs.db"))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS workspace(id TEXT);
        CREATE TABLE IF NOT EXISTS jobs(id TEXT PRIMARY KEY, reference TEXT UNIQUE, fingerprint TEXT,
        state TEXT, exit INTEGER, signal INTEGER, incomplete INTEGER DEFAULT 0);
        UPDATE jobs SET state='interrupted', incomplete=1 WHERE state='running';")?;
        db.execute(
            "INSERT INTO workspace SELECT ? WHERE NOT EXISTS(SELECT 1 FROM workspace)",
            [id()],
        )?;
        let workspace = db.query_row("SELECT id FROM workspace", [], |r| r.get(0))?;
        Ok(Self {
            db: Mutex::new(db),
            pending: Mutex::default(),
            root: root.into(),
            workspace,
        })
    }
    fn admit(
        &self,
        reference: &str,
        fingerprint: &str,
        validate: impl FnOnce() -> Result<()>,
    ) -> Result<(String, bool)> {
        let db = self.db.lock().unwrap();
        let key = id();
        if let Some((old, digest)) = db
            .query_row(
                "SELECT id,fingerprint FROM jobs WHERE reference=?",
                [reference],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            ensure!(digest == fingerprint, "reference conflict");
            return Ok((old, false));
        }
        // Grants authorize a new launch. Reconciliation of a retained reference
        // must still work after the operator rotates or removes a grant.
        validate()?;
        db.execute(
            "INSERT INTO jobs(id,reference,fingerprint,state) VALUES(?,?,?,'running')",
            params![key, reference, fingerprint],
        )?;
        Ok((key, true))
    }
    pub fn run(
        self: &Arc<Self>,
        client: &worker::Client,
        op: &str,
        a: &V,
        grants: &HashMap<String, String>,
        cancelled: impl Fn() -> bool,
    ) -> Result<V> {
        let reference = field(a, "reference")?;
        ensure!(!reference.trim().is_empty(), "reference required");
        let argv: Vec<String> = match (a.get("argv"), a.get("shell")) {
            (Some(v), None) => serde_json::from_value(v.clone())?,
            (None, Some(V::String(s))) => vec!["/bin/sh".into(), "-c".into(), s.clone()],
            _ => bail!("give argv or shell"),
        };
        ensure!(!argv.is_empty() && !argv[0].is_empty());
        let names: Vec<String> =
            serde_json::from_value(a.get("grants").cloned().unwrap_or(json!([])))?;
        let mut env = HashMap::new();
        let cwd = a.get("cwd").map_or(Ok(boot::HOME), |_| field(a, "cwd"))?;
        let fingerprint = hash(&serde_json::to_vec(&(op, a))?);
        let (key, fresh) = self.admit(reference, &fingerprint, || {
            for name in names {
                let value = grants
                    .get(&name)
                    .ok_or_else(|| anyhow::anyhow!("unknown grant"))?;
                ensure!(env.insert(name, value).is_none(), "duplicate grant");
            }
            Ok(())
        })?;
        if fresh {
            let req = json!({"id":key,"argv":argv,"cwd":cwd,"env":env});
            let client = client.clone();
            let store = self.clone();
            let job = key.clone();
            let (tx, wait) = mpsc::channel();
            // Only dispatch once there is a thread to record the result.
            let collector = thread::Builder::new().spawn(move || {
                let rx = client.request("launch", req);
                let result = store.capture(&job, rx, &tx);
                if result.is_err() {
                    eprintln!("stage=job job={job} code=state_unavailable");
                }
                let _ = tx.send(true);
            });
            if collector.is_err() {
                self.record(
                    &key,
                    json!({"id":key,"state":"launch_failed","exit":null,
                    "signal":null,"incomplete":false}),
                );
                eprintln!("stage=job job={key} code=collector_unavailable");
            }
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(5) {
                if cancelled() {
                    eprintln!("stage=wait job={key} code=disconnected");
                    break;
                }
                match wait.recv_timeout(Duration::from_millis(20)) {
                    Ok(false) if op == "run" => continue,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => break,
                }
            }
        }
        self.status(&key, op == "run")
    }
    fn capture(
        &self,
        key: &str,
        rx: Result<mpsc::Receiver<V>>,
        tx: &mpsc::Sender<bool>,
    ) -> Result<()> {
        let mut result = V::Null;
        let mut lost = false;
        if let Ok(rx) = rx {
            for event in rx {
                if event["started"] == true {
                    let _ = tx.send(false);
                } else if event["draining"] == true {
                    self.record(
                        key,
                        json!({"id":key,"state":"finished","exit":event["exit"],
                        "signal":event["signal"],"incomplete":true}),
                    );
                    let _ = tx.send(true);
                    result = event;
                } else if event.get("stream").is_some() || event["incomplete"] == true {
                    if !lost
                        && (event["incomplete"] == true
                            || self.append(key, field(&event, "stream")?, &event).is_err())
                    {
                        lost = true;
                        if result.is_null() {
                            self.record(key,json!({"id":key,"state":"running","exit":null,"signal":null,"incomplete":true}));
                        }
                        eprintln!("stage=capture job={key} code=incomplete");
                    }
                } else {
                    result = event
                }
            }
        }
        lost |= result["draining"] == true;
        let state = if result.is_null() {
            lost = true;
            "unknown"
        } else if result.get("error").is_some() {
            "launch_failed"
        } else {
            "finished"
        };
        let completion = json!({"id":key,"state":state,"exit":result["exit"],"signal":result["signal"],"incomplete":lost});
        self.record(key, completion);
        Ok(())
    }
    fn record(&self, key: &str, value: V) {
        // Serialize fallback with read-side retries so a stale running snapshot
        // can never overwrite a newer completion.
        let mut pending = self.pending.lock().unwrap();
        if self.save(key, &value).is_err() {
            pending.insert(key.to_owned(), value);
            eprintln!("stage=job job={key} code=state_unavailable");
        } else {
            pending.remove(key);
        }
    }
    fn save(&self, key: &str, v: &V) -> Result<()> {
        self.db.lock().unwrap().execute(
            "UPDATE jobs SET state=?,exit=?,signal=?,incomplete=? WHERE id=?",
            params![
                field(v, "state")?,
                v["exit"].as_i64(),
                v["signal"].as_i64(),
                v["incomplete"].as_bool(),
                key
            ],
        )?;
        Ok(())
    }
    // Only retry recording an already known outcome. Never reissue the command.
    fn completion(&self, key: &str) -> Option<V> {
        let mut pending = self.pending.lock().unwrap();
        let result = pending.get(key)?.clone();
        if self.save(key, &result).is_ok() {
            pending.remove(key);
        }
        Some(result)
    }
    fn append(&self, key: &str, stream: &str, event: &V) -> Result<()> {
        ensure!(matches!(stream, "stdout" | "stderr"));
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join(format!("{key}.{stream}")))?;
        f.write_all(&B64.decode(field(event, "data")?)?)?;
        Ok(())
    }
    fn status(&self, key: &str, output: bool) -> Result<V> {
        let mut v = if let Some(v) = self.completion(key) {
            v
        } else {
            self.db.lock().unwrap().query_row("SELECT state,exit,signal,incomplete FROM jobs WHERE id=?",[key],|r|{
            Ok(json!({"id":key,"state":r.get::<_,String>(0)?,"exit":r.get::<_,Option<i32>>(1)?,"signal":r.get::<_,Option<i32>>(2)?,"incomplete":r.get::<_,bool>(3)?}))
        }).optional()?.ok_or_else(||anyhow::anyhow!("unknown job"))?
        };
        if output && v["state"] != "running" {
            for stream in ["stdout", "stderr"] {
                match self.page(key, stream, 0) {
                    Ok(page) => {
                        v[stream] = page["text"].clone();
                        v[format!("{stream}_next")] = page["next"].clone();
                    }
                    Err(_) => v["incomplete"] = json!(true),
                }
            }
        }
        Ok(v)
    }
    fn page(&self, key: &str, stream: &str, offset: u64) -> Result<V> {
        ensure!(matches!(stream, "stdout" | "stderr"));
        let mut bytes = Vec::new();
        match fs::File::open(self.root.join(format!("{key}.{stream}"))) {
            Ok(mut f) => {
                f.seek(SeekFrom::Start(offset))?;
                f.take(32768).read_to_end(&mut bytes)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(
            json!({"text":String::from_utf8_lossy(&bytes),"data":B64.encode(&bytes),"next":offset+bytes.len() as u64}),
        )
    }
    pub fn query(&self, op: &str, a: &V) -> Result<V> {
        if op == "job_list" {
            let mut list = {
                let db = self.db.lock().unwrap();
                let mut stmt = db.prepare(
                    "SELECT id,state,rowid FROM jobs WHERE rowid>? ORDER BY rowid LIMIT 100",
                )?;
                stmt.query_map([a["cursor"].as_u64().unwrap_or(0)],|r|Ok(json!({"id":r.get::<_,String>(0)?,"state":r.get::<_,String>(1)?,"cursor":r.get::<_,i64>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for row in &mut list {
                if let Some(value) = self.completion(field(row, "id")?) {
                    row["state"] = value["state"].clone();
                }
            }
            return Ok(json!({"jobs":list}));
        }
        let key = field(a, "id")?;
        let status = self.status(key, false)?;
        if op == "job_log" {
            let mut page = self.page(key, field(a, "stream")?, number(a, "offset")?)?;
            page["incomplete"] = status["incomplete"].clone();
            Ok(page)
        } else {
            Ok(status)
        }
    }
}
