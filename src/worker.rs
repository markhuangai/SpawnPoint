// The only cross-account channel is a socket pair inherited at startup.
// Multiplex requests so a blocked filesystem or job never owns the channel.
use super::*;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::mpsc,
};

type Wire = Arc<Mutex<UnixStream>>;
type Routes = Arc<Mutex<HashMap<String, mpsc::Sender<V>>>>;
fn send(wire: &Wire, key: &str, body: V, last: bool) -> Result<()> {
    let mut bytes = serde_json::to_vec(&(key, body, last))?;
    bytes.push(b'\n');
    wire.lock().unwrap().write_all(&bytes)?;
    Ok(())
}
#[derive(Clone)]
pub struct Client {
    wire: Wire,
    routes: Routes,
    pub(crate) disconnected: tokio::sync::watch::Receiver<()>,
}
impl Client {
    pub fn connect(mut socket: UnixStream) -> Result<Self> {
        let mut ready = [0];
        socket.read_exact(&mut ready)?;
        ensure!(ready == [1]);
        let routes = Routes::default();
        let readers = routes.clone();
        let (lifetime, disconnected) = tokio::sync::watch::channel(());
        let wire = Arc::new(Mutex::new(socket.try_clone()?));
        thread::spawn(move || {
            for line in BufReader::new(socket).lines().map_while(Result::ok) {
                let Ok((key, data, last)) = serde_json::from_str::<(String, V, bool)>(&line) else {
                    break;
                };
                let mut map = readers.lock().unwrap();
                if let Some(tx) = map.get(&key) {
                    let _ = tx.send(data);
                }
                if last {
                    map.remove(&key);
                }
            }
            drop(lifetime);
            readers.lock().unwrap().clear();
        });
        Ok(Self {
            wire,
            routes,
            disconnected,
        })
    }
    pub fn request(&self, op: &str, args: V) -> Result<mpsc::Receiver<V>> {
        let key = id();
        let (tx, rx) = mpsc::channel();
        self.routes.lock().unwrap().insert(key.clone(), tx);
        if let Err(e) = send(&self.wire, &key, json!([op, args]), true) {
            self.routes.lock().unwrap().remove(&key);
            return Err(e);
        }
        Ok(rx)
    }
    pub fn call(&self, op: &str, args: V) -> Result<V> {
        let v = self.request(op, args)?.recv()?;
        if let Some(error) = v["error"].as_str() {
            bail!("{error}")
        }
        Ok(v)
    }
}

#[derive(Default)]
struct Worker {
    jobs: Mutex<HashMap<String, Pid>>,
    files: files::Transfers,
    terminals: terminal::Sessions,
}

pub fn serve(mut socket: UnixStream) -> Result<()> {
    let worker = Arc::new(Worker::default());
    socket.write_all(&[1])?;
    let wire = Arc::new(Mutex::new(socket.try_clone()?));
    for line in BufReader::new(socket).lines() {
        let (key, (op, args), _): (String, (String, V), bool) = serde_json::from_str(&line?)?;
        let worker = worker.clone();
        let channel = wire.clone();
        let route = key.clone();
        let dispatch = thread::Builder::new().spawn(move || {
            let result = worker.dispatch(&op, &args, &|data| send(&channel, &route, data, false));
            let value = result.unwrap_or_else(|e| json!({"error":e.to_string()}));
            let _ = send(&channel, &route, value, true);
        });
        if dispatch.is_err() {
            send(
                &wire,
                &key,
                json!({"error":"worker capacity unavailable"}),
                true,
            )?;
        }
    }
    Ok(())
}
impl Worker {
    fn dispatch(&self, op: &str, a: &V, emit: &(impl Fn(V) -> Result<()> + Sync)) -> Result<V> {
        match op {
            "launch" => self.launch(a, emit),
            "job_cancel" => {
                let jobs = self.jobs.lock().unwrap();
                let pid = jobs
                    .get(field(a, "id")?)
                    .ok_or_else(|| anyhow::anyhow!("job not active"))?;
                killpg(*pid, Signal::SIGKILL)?;
                Ok(json!({"cancelled":true}))
            }
            _ if op.starts_with("terminal_") => self.terminals.call(op, a),
            _ => self.files.call(op, a),
        }
    }
    fn launch(&self, a: &V, emit: &(impl Fn(V) -> Result<()> + Sync)) -> Result<V> {
        let key = field(a, "id")?;
        let args: Vec<String> = serde_json::from_value(a["argv"].clone())?;
        let env: HashMap<String, String> = serde_json::from_value(a["env"].clone())?;
        let (closed, eof) = mpsc::channel();
        let drain = |mut input: std::io::PipeReader, stream: &str| {
            let mut buf = [0; 16384];
            loop {
                match input.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let _ = emit(json!({"stream":stream,"data":B64.encode(&buf[..n])}));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        let _ = emit(json!({"incomplete":true}));
                        break;
                    }
                }
            }
            let _ = closed.send(());
        };
        // A child may inherit a pipe beyond the leader's lifetime. Observe exit
        // separately, retaining the PID until group cancellation is unregistered.
        let mut child = thread::scope(|scope| -> Result<_> {
            use nix::sys::wait::{Id, WaitPidFlag, WaitStatus, waitid};
            // Reserve the drains before any side effects. On setup failure the
            // local writers drop before scope joins the readers.
            let (out, stdout) = std::io::pipe()?;
            let (err, stderr) = std::io::pipe()?;
            thread::Builder::new().spawn_scoped(scope, || drain(out, "stdout"))?;
            thread::Builder::new().spawn_scoped(scope, || drain(err, "stderr"))?;
            let child = Command::new(&args[0])
                .args(&args[1..])
                .envs(env)
                .current_dir(field(a, "cwd")?)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(stdout)
                .stderr(stderr)
                .spawn()?;
            self.jobs
                .lock()
                .unwrap()
                .insert(key.into(), Pid::from_raw(child.id() as i32));
            let _ = emit(json!({"started":true}));

            let pid = Id::Pid(Pid::from_raw(child.id() as i32));
            let status = waitid(pid, WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT);
            // Give readers a chance to deliver ordinary final output first.
            let grace = std::time::Duration::from_millis(40);
            if eof.recv_timeout(grace).is_err() || eof.recv_timeout(grace).is_err() {
                let early = match status {
                    Ok(WaitStatus::Exited(_, code)) => json!({"draining":true,"exit":code}),
                    Ok(WaitStatus::Signaled(_, signal, _)) => {
                        json!({"draining":true,"signal":signal as i32})
                    }
                    _ => return Ok(child),
                };
                let _ = emit(early);
            }
            Ok(child)
        })?;
        self.jobs.lock().unwrap().remove(key);
        let status = child.wait();
        use std::os::unix::process::ExitStatusExt;
        let status = status?;
        Ok(json!({"exit":status.code(),"signal":status.signal()}))
    }
}
