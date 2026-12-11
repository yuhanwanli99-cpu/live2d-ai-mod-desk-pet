//! 可选会话历史。只保存已完成的消息，写入合并在一个后台线程。
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once};

use super::transcript::{restore, snapshot};

const LIMIT: u64 = 2 * 1024 * 1024;
static INIT: Once = Once::new();
static WRITES: AtomicU64 = AtomicU64::new(0);
static WORK: Mutex<Writer> = Mutex::new(Writer {
    active: false,
    pending: None,
});

enum Update {
    Save(Vec<(String, String)>),
    Clear,
}
struct Writer {
    active: bool,
    pending: Option<Update>,
}

fn file() -> io::Result<PathBuf> {
    Ok(std::env::current_dir()?.join("desk-pet-history.json"))
}

pub(in crate::pet) fn init() {
    if !crate::pet::state::history_enabled() {
        return;
    }
    INIT.call_once(|| {
        let result = (|| -> io::Result<()> {
            let file = std::fs::File::open(file()?)?;
            let mut data = Vec::new();
            file.take(LIMIT + 1).read_to_end(&mut data)?;
            if data.len() as u64 > LIMIT {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "历史超过容量上限",
                ));
            }
            let lines: Vec<(String, String)> = serde_json::from_slice(&data)?;
            restore(lines);
            Ok(())
        })();
        if let Err(error) = result
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(target:"desk_pet","历史无法读取：{error}");
        }
    });
}

pub(super) fn save() {
    if crate::pet::state::history_enabled() {
        enqueue(Update::Save(snapshot()));
    }
}

pub(super) fn clear() {
    enqueue(Update::Clear);
}

fn enqueue(update: Update) {
    let mut work = WORK.lock().unwrap_or_else(|e| e.into_inner());
    work.pending = Some(update);
    if !work.active {
        work.active = true;
        if let Err(err) = std::thread::Builder::new()
            .name("desk-pet-history".into())
            .spawn(write_pending)
        {
            work.active = false;
            tracing::warn!(target:"desk_pet","历史写入线程启动失败：{err}");
        }
    }
}

fn write_pending() {
    loop {
        let update = {
            let mut work = WORK.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(update) = work.pending.take() {
                update
            } else {
                work.active = false;
                return;
            }
        };
        if let Err(error) = write(update) {
            tracing::warn!(target:"desk_pet","历史文件操作失败：{error}");
        }
    }
}

fn write(update: Update) -> io::Result<()> {
    let dest = file()?;
    let Update::Save(lines) = update else {
        match std::fs::remove_file(dest) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => return result,
        }
    };
    let data = serde_json::to_vec(&lines)?;
    if data.len() as u64 > LIMIT {
        return Err(io::Error::other("历史超过容量上限"));
    }
    let temp = dest.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        output.write_all(&data)?;
        output.sync_all()?;
        drop(output);
        std::fs::rename(&temp, &dest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}
