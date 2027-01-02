use super::*;
use anyhow::Context;
use nix::{sys::prctl, unistd::*};
use serde::Deserialize;
use std::os::unix::fs::PermissionsExt;

const CONTROL: u32 = 60000;
const CONFIG: &str = "/etc/spawnpoint/config.json";
const STATE: &str = "/var/lib/spawnpoint";
pub const HOME: &str = "/home/agent";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub hosts: Vec<String>,
    pub auth: Auth,
    #[serde(default)]
    pub grants: HashMap<String, String>,
}
#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub enum Auth {
    Header { name: String, value: String },
    None,
}
impl Config {
    pub fn validate(&self) -> Result<()> {
        use axum::http::{HeaderName, HeaderValue};
        ensure!(
            !self.hosts.is_empty()
                && self
                    .hosts
                    .iter()
                    .all(|h| h.parse::<axum::http::uri::Authority>().is_ok()
                        && !h.contains(['*', '@']))
        );
        if let Auth::Header { name, value } = &self.auth {
            let key = name.parse::<HeaderName>()?;
            ensure!(key == "authorization" || key.as_str().starts_with("x-"));
            ensure!(!value.trim().is_empty() && HeaderValue::from_str(value).is_ok());
            ensure!(!self.grants.values().any(|v| v == value));
        }
        for key in self.grants.keys() {
            ensure!(
                !key.is_empty()
                    && !key.starts_with(|c: char| c.is_ascii_digit())
                    && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            );
            ensure!(!key.starts_with("SPAWNPOINT_") && std::env::var_os(key).is_none());
        }
        Ok(())
    }
}

pub(crate) fn identity(uid: u32, gid: u32) -> Result<()> {
    for n in [uid, gid] {
        ensure!(![0, CONTROL, u32::MAX].contains(&n));
    }
    Ok(())
}
fn drop_to(uid: u32, gid: u32) -> Result<()> {
    setgroups(&[])?;
    setgid(Gid::from_raw(gid))?;
    setuid(Uid::from_raw(uid))?;
    prctl::set_no_new_privs()?;
    Ok(())
}
pub(crate) fn check_worker(config: &Path, exe: &Path) -> Result<()> {
    let start = std::time::Instant::now();
    // The controller may terminate the container on EOF. Report denial while
    // the worker still owns its end of the startup socket.
    worker_permissions(config, exe).inspect_err(|_| {
        let line = format!(
            "stage=startup build={} run={} elapsed_ms={} code=worker_permissions",
            env!("CARGO_PKG_VERSION"),
            std::process::id(),
            start.elapsed().as_millis()
        );
        eprintln!("{line}");
    })
}

fn worker_permissions(config: &Path, exe: &Path) -> Result<()> {
    ensure!(
        matches!(fs::File::open(config),Err(e) if e.kind()==std::io::ErrorKind::PermissionDenied)
    );
    for p in exe.ancestors() {
        ensure!(access(p, AccessFlags::W_OK).is_err());
    }
    Ok(())
}

pub fn start() -> Result<()> {
    let parse = |k| {
        std::env::var(k)
            .unwrap_or_else(|_| "1000".into())
            .parse::<u32>()
    };
    let (uid, gid) = (parse("SPAWNPOINT_UID")?, parse("SPAWNPOINT_GID")?);
    identity(uid, gid)?;
    ensure!(Uid::current().is_root());
    account(Path::new("/etc"), uid, gid)?;
    prepare(Path::new(HOME), uid, gid)?;
    prepare(Path::new(STATE), CONTROL, CONTROL)?;
    fs::set_permissions(STATE, fs::Permissions::from_mode(0o700))?;
    let (parent, child) = UnixStream::pair()?;
    // SAFETY: startup is single threaded. Fork before loading private config or starting Tokio.
    match unsafe { fork() }? {
        ForkResult::Child => {
            drop(parent);
            drop_to(uid, gid)?;
            check_worker(Path::new(CONFIG), &std::env::current_exe()?)
                .context("worker_permissions")?;
            std::env::set_current_dir(HOME)?;
            worker::serve(child)
        }
        ForkResult::Parent { .. } => {
            drop(child);
            drop_to(CONTROL, CONTROL)?;
            let config: Config = serde_json::from_slice(&fs::read(CONFIG).context("config_read")?)
                .context("config_invalid")?;
            config.validate().context("config_invalid")?;
            let ipc = worker::Client::connect(parent)?;
            let state = jobs::Store::open(Path::new(STATE)).context("state_unavailable")?;
            server::listen(config, ipc, state)
        }
    }
}

pub(crate) fn account(etc: &Path, uid: u32, gid: u32) -> Result<()> {
    let user = User::from_uid(Uid::from_raw(uid))?;
    let group = Group::from_gid(Gid::from_raw(gid))?;
    if user.is_none()
        && group.is_none()
        && User::from_name("agent")?.is_none()
        && Group::from_name("agent")?.is_none()
    {
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .open(etc.join("passwd"))?,
            "agent:x:{uid}:{gid}:Agent:{HOME}:/bin/sh"
        )?;
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .open(etc.join("group"))?,
            "agent:x:{gid}:"
        )?;
    } else {
        ensure!(
            user.is_some_and(|u| u.name == "agent" && u.gid.as_raw() == gid)
                && group.is_some_and(|g| g.name == "agent")
        );
    }

    Ok(())
}
pub(crate) fn prepare(path: &Path, user: u32, group: u32) -> Result<()> {
    ensure!(path.symlink_metadata()?.is_dir());
    chown(path, Some(Uid::from_raw(user)), Some(Gid::from_raw(group)))?;
    Ok(())
}
