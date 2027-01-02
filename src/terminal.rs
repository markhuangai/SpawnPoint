use super::*;
use nix::{
    libc,
    pty::{Winsize, openpty},
    sys::signal::{Signal, killpg},
    unistd::{Pid, setsid},
};
use std::{
    fs::File,
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Command},
    sync::mpsc,
};

#[derive(Default)]
pub struct Sessions(Arc<Mutex<HashMap<String, Arc<Session>>>>);
struct Session {
    master: File,
    pid: Pid,
    output: Arc<Mutex<Vec<u8>>>,
}
impl Sessions {
    pub fn call(&self, op: &str, a: &V) -> Result<V> {
        if op == "terminal_open" {
            let pty = openpty(None, None)?;
            // Duplicate with close-on-exec before invoking the interactive shell.
            let master = File::from(pty.master).try_clone()?;
            let slave = File::from(pty.slave).try_clone()?;
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-i")
                .stdin(slave.try_clone()?)
                .stdout(slave.try_clone()?)
                .stderr(slave);
            // SAFETY: only async-signal-safe syscalls between fork and exec.
            unsafe {
                cmd.pre_exec(|| {
                    setsid()?;
                    if libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut reader = master.try_clone()?;
            use nix::fcntl::{FcntlArg, OFlag, fcntl};
            fcntl(&master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
            let key = id();
            let sessions = self.0.clone();
            let handle = key.clone();
            let output = Arc::new(Mutex::new(Vec::new()));

            // Reserve both helpers before starting the shell. On setup failure
            // dropping the sender and output releases any reserved helpers.
            let (started, pending) = mpsc::channel::<Child>();
            thread::Builder::new().spawn(move || {
                if let Ok(mut child) = pending.recv() {
                    let _ = child.wait();
                    sessions.lock().unwrap().remove(&handle);
                }
            })?;
            let live = Arc::downgrade(&output);
            thread::Builder::new().spawn(move || {
                let mut buf = [0; 8192];
                while let Some(output) = live.upgrade() {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => output.lock().unwrap().extend_from_slice(&buf[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(std::time::Duration::from_millis(10))
                        }
                        Err(_) => break,
                    }
                }
            })?;

            let child = cmd.spawn()?;
            let pid = Pid::from_raw(child.id() as i32);
            self.0.lock().unwrap().insert(
                key.clone(),
                Arc::new(Session {
                    master,
                    pid,
                    output,
                }),
            );
            if let Err(mpsc::SendError(mut child)) = started.send(child) {
                self.0.lock().unwrap().remove(&key);
                let _ = child.kill();
                let _ = child.wait();
                bail!("terminal monitor unavailable");
            }
            return Ok(json!({"id":key}));
        }
        let key = field(a, "id")?;
        let s = self
            .0
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("terminal unavailable"))?;
        match op {
            "terminal_write" => {
                let decoded;
                let bytes = match (a.get("text"), a.get("data")) {
                    (Some(V::String(text)), None) => text.as_bytes(),
                    (None, Some(V::String(data))) => {
                        decoded = B64.decode(data)?;
                        decoded.as_slice()
                    }
                    _ => bail!("provide exactly one of text or base64 data"),
                };
                let accepted = match (&s.master).write(bytes) {
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 0,
                    Err(e) => return Err(e.into()),
                };
                return Ok(json!({"accepted":accepted,"remaining":bytes.len()-accepted}));
            }
            "terminal_resize" => {
                let size = Winsize {
                    ws_row: number(a, "rows")?.try_into()?,
                    ws_col: number(a, "cols")?.try_into()?,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                };
                // SAFETY: the descriptor is live and the kernel reads one winsize.
                if unsafe { libc::ioctl(s.master.as_raw_fd(), libc::TIOCSWINSZ, &size) } < 0 {
                    bail!("resize failed")
                }
            }
            "terminal_read" | "terminal_reattach" => {
                let buf = s.output.lock().unwrap();
                let start = usize::try_from(number(a, "cursor")?)?;
                ensure!(start <= buf.len());
                let end = buf.len().min(start + 32768);
                return Ok(
                    json!({"text":String::from_utf8_lossy(&buf[start..end]),"data":B64.encode(&buf[start..end]),"next":end}),
                );
            }
            "terminal_close" => {
                let _ = killpg(s.pid, Signal::SIGKILL);
                self.0.lock().unwrap().remove(key);
            }
            _ => bail!("unknown terminal operation"),
        }
        Ok(json!({"ok":true}))
    }
}
