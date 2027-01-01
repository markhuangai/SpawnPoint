use super::*;
use std::io::{Seek, SeekFrom};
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
        target: PathBuf,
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
fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    if let Ok(meta) = path.metadata() {
        tmp.as_file().set_permissions(meta.permissions())?;
    }
    tmp.write_all(bytes)?;
    tmp.persist(path)?;
    Ok(())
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
                replace(path, text.as_bytes())?;
                Ok(json!({"bytes":text.len()}))
            }
            "edit" => {
                let old = field(a, "old")?;
                let new = field(a, "new")?;
                ensure!(!old.is_empty(), "empty match, reread file");
                let text = fs::read_to_string(path)?;
                let count = text
                    .as_bytes()
                    .windows(old.len())
                    .filter(|s| *s == old.as_bytes())
                    .count();
                ensure!(count == 1, "matches={count}, reread file before editing");
                replace(path, text.replacen(old, new, 1).as_bytes())?;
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
                let tmp = NamedTempFile::new_in(target.parent().unwrap_or(Path::new(".")))?;
                (
                    size,
                    digest.clone(),
                    Upload {
                        tmp,
                        target,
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
                } else {
                    tmp.write_all(&bytes)?;
                }
                Ok(json!({"next":end.max(len)}))
            }
            ("upload_finish", Done(v)) => Ok(v.clone()),
            (
                "upload_finish",
                Upload {
                    tmp, size, digest, ..
                },
            ) => {
                ensure!(
                    revision(tmp.path())? == (*size, digest.clone()),
                    "size or digest mismatch"
                );
                let reply = json!({"bytes":size,"sha256":digest});
                let Upload { tmp, target, .. } = std::mem::replace(&mut *entry, Aborted) else {
                    unreachable!()
                };
                tmp.persist(target)?;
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
