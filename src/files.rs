use super::*;
use std::io::{Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use tempfile::NamedTempFile;

pub const CHUNK: usize = 256 * 1024;
#[derive(Default)]
pub struct Transfers(Mutex<HashMap<String, Arc<Mutex<Transfer>>>>);
#[derive(PartialEq)]
struct Revision(u64, u64, u64, i64, i64);
fn stamp(m: &fs::Metadata) -> Revision {
    use std::os::unix::fs::MetadataExt;
    Revision(m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec())
}
enum Transfer {
    Upload {
        tmp: NamedTempFile,
        target: Destination,
        replace_existing: bool,
        size: u64,
        digest: String,
    },
    Download {
        source: PathBuf,
        revision: Revision,
        file: fs::File,
        blocks: Vec<[u8; 32]>,
    },
    Done(V),
    Aborted,
}
fn revision(path: &Path) -> Result<(u64, String)> {
    digest(&mut fs::File::open(path)?)
}
fn digest(src: &mut fs::File) -> Result<(u64, String)> {
    let mut hash = Sha256::new();
    let size = std::io::copy(src, &mut hash)?;
    Ok((size, format!("{:x}", hash.finalize())))
}
// Hash the whole file and index fixed blocks in one pass. Each later page
// comes from the exact bytes verified, even when timestamps collide.
fn index(file: &mut fs::File, size: u64) -> Result<(String, Vec<[u8; 32]>)> {
    let mut remaining = size;
    let mut whole = Sha256::new();
    let mut blocks = Vec::new();
    let mut buf = vec![0; CHUNK];
    while remaining > 0 {
        let n = remaining.min(CHUNK as u64) as usize;
        file.read_exact(&mut buf[..n])?;
        whole.update(&buf[..n]);
        blocks.push(Sha256::digest(&buf[..n]).into());
        remaining -= n as u64;
    }
    Ok((format!("{:x}", whole.finalize()), blocks))
}

pub(crate) fn verified_page(
    file: &mut fs::File,
    blocks: &[[u8; 32]],
    size: u64,
    offset: u64,
) -> Result<Vec<u8>> {
    ensure!(offset <= size, "invalid offset");
    let mut pos = offset as usize;
    let end = pos.saturating_add(CHUNK).min(size as usize);
    let mut result = Vec::with_capacity(end - pos);
    while pos < end {
        let block = pos / CHUNK;
        let start = block * CHUNK;
        let mut buf = vec![0; CHUNK.min(size as usize - start)];
        file.seek(SeekFrom::Start(start as u64))?;
        file.read_exact(&mut buf)?;
        let actual: [u8; 32] = Sha256::digest(&buf).into();
        ensure!(actual == blocks[block], "source changed");
        let next = end.min(start + buf.len());
        result.extend_from_slice(&buf[pos - start..next - start]);
        pos = next;
    }
    Ok(result)
}

fn limited(path: &Path) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    fs::File::open(path)?
        .take(CHUNK as u64 + 1)
        .read_to_end(&mut buf)?;
    ensure!(buf.len() <= CHUNK, "use download_start and download_chunk");
    Ok(buf)
}
// A rename replaces its final path component, so resolve the leaf *before*
// staging. canonicalize alone cannot resolve a link to a not-yet-created file.
struct Destination {
    requested: PathBuf,
    resolved: PathBuf,
}
impl Destination {
    fn new(path: &Path) -> Result<Self> {
        Ok(Self {
            requested: path.to_owned(),
            resolved: Self::resolve(path)?,
        })
    }
    fn resolve(path: &Path) -> Result<PathBuf> {
        let mut current = std::env::current_dir()?.join(path);
        for _ in 0..=40 {
            let name = current
                .file_name()
                .ok_or_else(|| anyhow::anyhow!("expected a file path"))?;
            ensure!(
                current
                    .as_os_str()
                    .as_encoded_bytes()
                    .ends_with(name.as_encoded_bytes()),
                "expected a file path"
            );
            let parent = current.parent().unwrap().canonicalize()?;
            let candidate = parent.join(name);
            match fs::symlink_metadata(&candidate) {
                Ok(meta) if meta.is_symlink() => current = parent.join(fs::read_link(&candidate)?),
                Ok(_) => return Ok(candidate),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
                Err(e) => return Err(e.into()),
            }
        }
        bail!("too many symbolic links")
    }
    fn stage(&self) -> Result<NamedTempFile> {
        Ok(NamedTempFile::new_in(self.resolved.parent().unwrap())?)
    }
    fn check(&self) -> Result<()> {
        ensure!(
            Self::resolve(&self.requested)? == self.resolved,
            "destination link changed, reread before retrying"
        );
        Ok(())
    }
    fn upload_mode(&self) -> Result<u32> {
        match self.resolved.symlink_metadata() {
            Ok(meta) if meta.is_file() => Ok(meta.permissions().mode() & 0o777),
            Ok(_) => bail!("upload destination is not a regular file"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0o600),
            Err(e) => Err(e.into()),
        }
    }
    fn replace(&self, bytes: &[u8]) -> Result<()> {
        let mut tmp = self.stage()?;
        if let Ok(meta) = self.resolved.metadata() {
            tmp.as_file().set_permissions(meta.permissions())?;
        }
        tmp.write_all(bytes)?;
        self.check()?;
        tmp.persist(&self.resolved)?;
        Ok(())
    }
}
// A page also travels as escaped JSON in the MCP compatibility text copy.
// Bound entry counts for Linux names (255 bytes) and line numbers (<= 262144).
fn page<T: serde::Serialize>(a: &V, key: &str, items: &[T], limit: usize) -> Result<V> {
    let start = a.get("cursor").map_or(Ok(0), |_| number(a, "cursor"))? as usize;
    ensure!(start <= items.len(), "invalid cursor");
    let end = items.len().min(start + limit);
    Ok(json!({(key):&items[start..end],"next":(end<items.len()).then_some(end)}))
}

impl Transfers {
    pub fn call(&self, op: &str, a: &V) -> Result<V> {
        if op.starts_with("upload_") || op.starts_with("download_") || op == "transfer_abort" {
            return self.transfer(op, a);
        }
        let path = Path::new(field(a, "path")?);
        match op {
            "list" => {
                let mut names = fs::read_dir(path)?
                    .map(|e| e.map(|v| v.file_name().to_string_lossy().into_owned()))
                    .collect::<std::io::Result<Vec<_>>>()?;
                names.sort_unstable();
                page(a, "entries", &names, 128)
            }
            "read" => {
                let text = String::from_utf8(limited(path)?)?;
                ensure!(
                    serde_json::to_vec(&text)?.len() <= 320 * 1024,
                    "use download_start and download_chunk"
                );
                Ok(json!({"text":text}))
            }
            "resource" => {
                let bytes = limited(path)?;
                Ok(match std::str::from_utf8(&bytes) {
                    Ok(s) if !s.contains('\0') && serde_json::to_vec(s)?.len() <= 512 * 1024 => {
                        json!({"text":s,"mimeType":"text/plain"})
                    }
                    _ => json!({"blob":B64.encode(bytes),"mimeType":"application/octet-stream"}),
                })
            }
            "search" => {
                let needle = field(a, "query")?;
                let text = String::from_utf8(limited(path)?)?;
                let lines = text
                    .lines()
                    .enumerate()
                    .filter_map(|(i, line)| line.contains(needle).then_some(i + 1))
                    .collect::<Vec<_>>();
                page(a, "lines", &lines, 16384)
            }
            "write" => {
                let text = field(a, "text")?;
                Destination::new(path)?.replace(text.as_bytes())?;
                Ok(json!({"bytes":text.len()}))
            }
            "edit" => {
                let old = field(a, "old")?;
                let new = field(a, "new")?;
                ensure!(!old.is_empty(), "empty match, reread file");
                let target = Destination::new(path)?;
                let text = fs::read_to_string(&target.resolved)?;
                let count = text
                    .as_bytes()
                    .windows(old.len())
                    .filter(|s| *s == old.as_bytes())
                    .count();
                ensure!(count == 1, "matches={count}, reread file before editing");
                target.replace(text.replacen(old, new, 1).as_bytes())?;
                Ok(
                    json!({"replacements":1,"added":new.lines().count(),"removed":old.lines().count()}),
                )
            }
            _ => bail!("unknown operation"),
        }
    }
    fn transfer(&self, op: &str, a: &V) -> Result<V> {
        use Transfer::*;

        if matches!(op, "upload_start" | "download_start") {
            let target = PathBuf::from(field(a, "path")?);
            let key = id();
            let (size, digest, entry) = if op == "upload_start" {
                let size = number(a, "size")?;
                let digest = field(a, "sha256")?.to_owned();
                let target = Destination::new(&target)?;
                let replace_existing = match a.get("replace_existing") {
                    None => false,
                    Some(V::Bool(value)) => *value,
                    _ => bail!("replace_existing must be boolean"),
                };
                ensure!(
                    replace_existing || !target.resolved.try_exists()?,
                    "destination exists, set replace_existing=true to overwrite"
                );
                let tmp = target.stage()?;
                (
                    size,
                    digest.clone(),
                    Upload {
                        tmp,
                        target,
                        replace_existing,
                        size,
                        digest,
                    },
                )
            } else {
                let mut file = fs::File::open(&target)?;
                let revision = stamp(&file.metadata()?);
                let size = revision.2;
                let (digest, blocks) = index(&mut file, size)?;
                ensure!(stamp(&target.metadata()?) == revision, "source changed");
                (
                    size,
                    digest.clone(),
                    Download {
                        source: target,
                        revision,
                        file,
                        blocks,
                    },
                )
            };
            self.0
                .lock()
                .unwrap()
                .insert(key.clone(), Arc::new(Mutex::new(entry)));
            return Ok(json!({"id":key,"size":size,"sha256":digest,"chunk_size":CHUNK}));
        }
        let key = field(a, "id")?;
        let handle = self
            .0
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unknown transfer"))?;
        let mut entry = handle.lock().unwrap();
        match (op, &mut *entry) {
            ("transfer_abort", _) => {
                self.0.lock().unwrap().remove(key);
                *entry = Aborted;
                Ok(json!({"aborted":true}))
            }
            ("upload_chunk", Upload { tmp, size, .. }) => {
                let bytes = B64.decode(field(a, "data")?)?;
                let offset = number(a, "offset")?;
                let end = offset
                    .checked_add(bytes.len() as u64)
                    .ok_or_else(|| anyhow::anyhow!("invalid offset"))?;
                let len = tmp.as_file().metadata()?.len();
                ensure!(
                    offset <= len && bytes.len() <= CHUNK && end <= *size,
                    "invalid chunk"
                );
                tmp.seek(SeekFrom::Start(offset))?;
                if offset < len {
                    let mut old = vec![0; bytes.len()];
                    tmp.read_exact(&mut old)?;
                    ensure!(bytes == old, "changed chunk");
                } else if let Err(write) = tmp.write_all(&bytes) {
                    // write_all can append a prefix before failing. Keep the
                    // last acknowledged offset valid for an identical retry.
                    if let Err(rollback) = tmp.as_file().set_len(len) {
                        bail!("chunk write failed: {write}, rollback failed: {rollback}");
                    }
                    return Err(write.into());
                }
                Ok(json!({"next":end.max(len)}))
            }
            ("upload_finish", Done(v)) => Ok(v.clone()),
            (
                "upload_finish",
                Upload {
                    tmp,
                    target,
                    size,
                    digest,
                    replace_existing,
                },
            ) => {
                ensure!(
                    revision(tmp.path())? == (*size, digest.clone()),
                    "size or digest mismatch"
                );
                target.check()?;
                let mode = if *replace_existing {
                    target.upload_mode()?
                } else {
                    0o600
                };
                tmp.as_file()
                    .set_permissions(fs::Permissions::from_mode(mode))?;
                let reply = json!({"bytes":size,"sha256":digest});
                let Upload {
                    tmp,
                    target,
                    replace_existing,
                    size,
                    digest,
                } = std::mem::replace(&mut *entry, Aborted)
                else {
                    unreachable!()
                };
                // Recheck atomically even if the destination was absent at start.
                let published = if replace_existing {
                    tmp.persist(&target.resolved)
                } else {
                    tmp.persist_noclobber(&target.resolved)
                };
                if let Err(failure) = published {
                    // Keep staged data private for a later finish retry.
                    let reset = failure
                        .file
                        .as_file()
                        .set_permissions(fs::Permissions::from_mode(0o600));
                    *entry = Upload {
                        tmp: failure.file,
                        target,
                        replace_existing,
                        size,
                        digest,
                    };
                    reset?;
                    return Err(failure.error.into());
                }
                *entry = Done(reply.clone());
                Ok(reply)
            }
            (
                "download_chunk",
                Download {
                    source,
                    revision: expected,
                    file: f,
                    blocks,
                },
            ) => {
                let offset = number(a, "offset")?;
                ensure!(stamp(&source.metadata()?) == *expected, "source changed");
                let bytes = verified_page(f, blocks, expected.2, offset)?;
                ensure!(
                    stamp(&f.metadata()?) == *expected && stamp(&source.metadata()?) == *expected,
                    "source changed"
                );
                Ok(json!({"next":offset+bytes.len() as u64,"data":B64.encode(bytes)}))
            }
            _ => bail!("wrong transfer operation"),
        }
    }
}
