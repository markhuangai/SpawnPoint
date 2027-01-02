use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde_json::{Value as V, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
};
use uuid::Uuid;

mod boot;
mod files;
mod jobs;
mod server;
mod terminal;
mod worker;

pub use boot::start;

fn id() -> String {
    Uuid::new_v4().to_string()
}
fn field<'a>(a: &'a V, key: &str) -> Result<&'a str> {
    a[key]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("expected string {key}"))
}
fn number(a: &V, key: &str) -> Result<u64> {
    a[key]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("expected unsigned integer {key}"))
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests;
