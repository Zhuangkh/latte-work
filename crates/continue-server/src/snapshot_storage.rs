//! Private immutable snapshot objects. Large contents never enter SQLite JSON.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::io::{Seek, SeekFrom};
use std::{
    collections::HashSet,
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};
#[cfg(test)]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWriteExt};

struct StartupGcGuard {
    active: AtomicBool,
    lock: RwLock<()>,
    referenced: Mutex<HashSet<String>>,
}

fn startup_gc_guard() -> &'static StartupGcGuard {
    static GUARD: OnceLock<StartupGcGuard> = OnceLock::new();
    GUARD.get_or_init(|| StartupGcGuard {
        active: AtomicBool::new(false),
        lock: RwLock::new(()),
        referenced: Mutex::new(HashSet::new()),
    })
}

/// Begin tracking all snapshot objects created or reused while background startup GC runs.
pub fn begin_startup_gc_window() {
    let guard = startup_gc_guard();
    let _exclusive = guard.lock.write().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut set) = guard.referenced.lock() {
        set.clear();
    }
    guard.active.store(true, Ordering::Release);
}

/// End the startup GC tracking window and release its transient hash set.
pub fn finish_startup_gc_window() {
    let guard = startup_gc_guard();
    let _exclusive = guard.lock.write().unwrap_or_else(|e| e.into_inner());
    guard.active.store(false, Ordering::Release);
    if let Ok(mut set) = guard.referenced.lock() {
        set.clear();
        set.shrink_to_fit();
    }
}

/// Remove an unreferenced orphan object during deferred background GC only if no
/// concurrent snapshot capture has created or reused that digest since startup.
pub fn remove_unreferenced_if_unused(path: &Path, key: &str) -> bool {
    let guard = startup_gc_guard();
    let _exclusive = guard.lock.write().unwrap_or_else(|e| e.into_inner());
    if guard.active.load(Ordering::Acquire)
        && guard
            .referenced
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    {
        return false;
    }
    std::fs::remove_file(path).is_ok()
}

pub const RECORD_LIMIT: usize = 256 * 1024;
#[derive(Clone, Serialize, Deserialize)]
pub struct Object {
    key: String,
    size: u64,
    #[serde(skip)]
    root: PathBuf,
}
impl Object {
    pub fn key(&self) -> &str {
        &self.key
    }
    pub fn attach(&mut self, root: &Path) {
        self.root = root.to_owned();
    }
    pub fn path(&self) -> Result<PathBuf> {
        ensure!(
            self.key.len() == 64 && self.key.bytes().all(|c| c.is_ascii_hexdigit()),
            "快照引用无效"
        );
        ensure!(!self.root.as_os_str().is_empty(), "快照存储目录缺失");
        let path = self.root.join(&self.key);
        let metadata = path.symlink_metadata().context("快照对象缺失")?;
        ensure!(
            metadata.is_file()
                && !latte_work_platform::fs::is_link(&metadata)
                && metadata.len() == self.size,
            "快照对象已改变"
        );
        Ok(path)
    }
    pub fn read<T: DeserializeOwned>(&self) -> Result<T> {
        let mut input = CheckedReader::new(self)?;
        let value = serde_json::from_reader(&mut input)?;
        input.finish()?;
        Ok(value)
    }
    pub fn copy_to(&self, path: &Path) -> Result<()> {
        let mut input = CheckedReader::new(self)?;
        std::io::copy(&mut input, &mut std::io::sink())?;
        input.finish()?;
        // Git reads immutable private objects through temporary hard links on
        // the same filesystem; avoid copying an entire changed tree again.
        if std::fs::hard_link(self.path()?, path).is_ok() {
            return Ok(());
        }
        let mut input = CheckedReader::new(self)?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        std::io::copy(&mut input, &mut output)?;
        input.finish()
    }
}
struct CheckedReader {
    _directory: latte_work_platform::fs::PrivateDir,
    input: BufReader<std::fs::File>,
    digest: Sha256,
    expected: String,
}
impl CheckedReader {
    fn new(object: &Object) -> Result<Self> {
        let directory = latte_work_platform::fs::PrivateDir::prepare(&object.root)?;
        let file = latte_work_platform::fs::open_regular_file(&object.path()?)?;
        directory.protect_file(object.key())?;
        Ok(Self {
            _directory: directory,
            input: BufReader::new(file),
            digest: Sha256::new(),
            expected: object.key.clone(),
        })
    }
    fn finish(self) -> Result<()> {
        ensure!(
            format!("{:x}", self.digest.finalize()) == self.expected,
            "快照对象校验失败"
        );
        Ok(())
    }
}
impl Read for CheckedReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = self.input.read(out)?;
        self.digest.update(&out[..n]);
        Ok(n)
    }
}
struct HashedWriter<W> {
    output: W,
    digest: Sha256,
    size: u64,
}
impl<W: Write> Write for HashedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let n = self.output.write(bytes)?;
        self.digest.update(&bytes[..n]);
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.output.flush()
    }
}
pub fn existing_object(root: &Path, key: &str, size: u64) -> Option<Object> {
    let guard = startup_gc_guard();
    if guard.active.load(Ordering::Acquire) {
        let _shared = guard.lock.read().unwrap_or_else(|e| e.into_inner());
        let candidate = Object {
            key: key.to_owned(),
            size,
            root: root.to_owned(),
        };
        let found = candidate.path().ok().map(|_| candidate);
        if found.is_some()
            && guard.active.load(Ordering::Acquire)
            && let Ok(mut set) = guard.referenced.lock()
        {
            set.insert(key.to_owned());
        }
        return found;
    }
    let candidate = Object {
        key: key.to_owned(),
        size,
        root: root.to_owned(),
    };
    candidate.path().ok().map(|_| candidate)
}

pub fn sync_dir(root: &Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::File::open(root)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = root;
    Ok(())
}

fn publish_inner(
    temp: tempfile::NamedTempFile,
    root: &Path,
    key: String,
    size: u64,
    sync_parent_dir: bool,
) -> Result<(Object, bool)> {
    let guard = startup_gc_guard();
    let _shared = guard
        .active
        .load(Ordering::Acquire)
        .then(|| guard.lock.read().unwrap_or_else(|e| e.into_inner()));
    if guard.active.load(Ordering::Acquire)
        && let Ok(mut set) = guard.referenced.lock()
    {
        set.insert(key.clone());
    }
    let candidate = Object {
        key: key.clone(),
        size,
        root: root.to_owned(),
    };
    if candidate.path().is_ok() {
        return Ok((candidate, false));
    }
    temp.as_file().sync_all()?;
    let mut inserted = false;
    match temp.persist_noclobber(root.join(&key)) {
        Ok(_) => {
            inserted = true;
            if sync_parent_dir {
                sync_dir(root)?;
            }
        }
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.error.into()),
    }
    let object = Object {
        key,
        size,
        root: root.to_owned(),
    };
    object.path()?;
    Ok((object, inserted))
}

fn publish(temp: tempfile::NamedTempFile, root: &Path, key: String, size: u64) -> Result<Object> {
    Ok(publish_inner(temp, root, key, size, true)?.0)
}
pub fn prepare(root: &Path) -> Result<PathBuf> {
    Ok(latte_work_platform::fs::PrivateDir::prepare(root)?
        .path()
        .to_owned())
}
/// Stream source files into immutable storage without retaining their contents in memory.
#[cfg(windows)]
pub fn capture_reader(
    storage: Option<&latte_work_platform::fs::PrivateDir>,
    mut source: impl Read + std::io::Seek,
) -> Result<Contents> {
    let mut chunk = [0; 64 * 1024];
    if let Some(directory) = storage {
        let root = directory.path();
        let mut digest = Sha256::new();
        let size = std::io::copy(&mut source, &mut digest)?;
        let key = format!("{:x}", digest.finalize());
        if let Some(object) = existing_object(root, &key, size) {
            return Ok(Contents::Object(object));
        }
        source.rewind()?;
        let mut temp = directory.tempfile(".snapshot-", "")?;
        let mut writer = HashedWriter {
            output: BufWriter::new(temp.as_file_mut()),
            digest: Sha256::new(),
            size: 0,
        };
        loop {
            let count = source.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            writer.write_all(&chunk[..count])?;
        }
        writer.flush()?;
        ensure!(
            writer.size == size && format!("{:x}", writer.digest.clone().finalize()) == key,
            "文件在快照采集时发生变化"
        );
        drop(writer);
        Ok(Contents::Object(publish(temp, root, key, size)?))
    } else {
        let mut bytes = Vec::new();
        loop {
            let count = source.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            bytes.try_reserve(count).context("无法分配文件快照内存")?;
            bytes.extend_from_slice(&chunk[..count]);
        }
        Ok(Contents::Legacy(bytes))
    }
}
pub fn save_json(root: &Path, value: &impl Serialize) -> Result<Object> {
    let directory = latte_work_platform::fs::PrivateDir::prepare(root)?;
    let mut temp = directory.tempfile(".snapshot-", "")?;
    let mut writer = HashedWriter {
        output: BufWriter::new(temp.as_file_mut()),
        digest: Sha256::new(),
        size: 0,
    };
    serde_json::to_writer(&mut writer, value)?;
    writer.flush()?;
    let key = format!("{:x}", writer.digest.clone().finalize());
    let size = writer.size;
    drop(writer);
    publish(temp, root, key, size)
}
pub fn save_bytes_batched(root: &Path, bytes: &[u8]) -> Result<(Object, bool)> {
    let key = format!("{:x}", Sha256::digest(bytes));
    let size = bytes.len() as u64;
    if let Some(existing) = existing_object(root, &key, size) {
        return Ok((existing, false));
    }
    let directory = latte_work_platform::fs::PrivateDir::prepare(root)?;
    let mut temp = directory.tempfile(".snapshot-", "")?;
    temp.as_file_mut().write_all(bytes)?;
    temp.as_file_mut().flush()?;
    publish_inner(temp, root, key, size, false)
}

pub fn save_bytes(root: &Path, bytes: &[u8]) -> Result<Object> {
    let (object, inserted) = save_bytes_batched(root, bytes)?;
    if inserted {
        sync_dir(root)?;
    }
    Ok(object)
}

/// Typed error emitted when a snapshot scan is aborted via cancel/stall/budget guard.
#[derive(Debug)]
pub struct SnapshotCancelled;
impl std::fmt::Display for SnapshotCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("快照采集已取消")
    }
}
impl std::error::Error for SnapshotCancelled {}

/// Synchronous single-blocking-unit content-addressed storage for a regular workspace file.
/// Designed to run inside a bounded parallel `spawn_blocking` worker pool with cooperative
/// cancellation and periodic chunk progress heartbeats (so hashing large files never false-triggers
/// stall detection and unmodified >256 KiB files incur zero tempfile writes).
#[cfg(unix)]
pub fn save_std_file_batched_cancelable(
    root: &Path,
    mut source: std::fs::File,
    cancel: &AtomicBool,
    on_progress: &impl Fn(),
) -> Result<(Object, bool)> {
    const INLINE_DEDUP_LIMIT: usize = 256 * 1024;
    const PROGRESS_CHUNK_STRIDE: usize = 16; // 1 MiB per heartbeat
    let mut digest = Sha256::new();
    let mut size = 0u64;
    let mut chunk = [0u8; 64 * 1024];
    let mut small_buf: Option<Vec<u8>> = Some(Vec::new());
    let mut chunks_read = 0usize;

    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(SnapshotCancelled.into());
        }
        let n = source.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        digest.update(&chunk[..n]);
        size += n as u64;
        if let Some(buf) = small_buf.as_mut() {
            if buf.len().saturating_add(n) <= INLINE_DEDUP_LIMIT {
                buf.extend_from_slice(&chunk[..n]);
            } else {
                small_buf = None;
            }
        }
        chunks_read += 1;
        if chunks_read.is_multiple_of(PROGRESS_CHUNK_STRIDE) {
            on_progress();
        }
    }

    if cancel.load(Ordering::Acquire) {
        return Err(SnapshotCancelled.into());
    }

    let key = format!("{:x}", digest.finalize());
    if let Some(buf) = small_buf {
        if let Some(existing) = existing_object(root, &key, size) {
            return Ok((existing, false));
        }
        let mut temp = tempfile::NamedTempFile::new_in(root)?;
        temp.as_file_mut().write_all(&buf)?;
        temp.as_file_mut().flush()?;
        return publish_inner(temp, root, key, size, false);
    }

    if let Some(existing) = existing_object(root, &key, size) {
        return Ok((existing, false));
    }

    // Genuine cache miss for a >256 KiB file: rewind the already-opened descriptor
    // (avoiding path re-open TOCTOU) and re-hash the exact bytes copied into the
    // temporary file so concurrent mutations never publish a mismatched digest.
    source.seek(SeekFrom::Start(0))?;
    let mut temp = tempfile::NamedTempFile::new_in(root)?;
    let mut pass2_digest = Sha256::new();
    let mut pass2_size = 0u64;
    chunks_read = 0;
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(SnapshotCancelled.into());
            }
            let n = source.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            pass2_digest.update(&chunk[..n]);
            pass2_size += n as u64;
            writer.write_all(&chunk[..n])?;
            chunks_read += 1;
            if chunks_read.is_multiple_of(PROGRESS_CHUNK_STRIDE) {
                on_progress();
            }
        }
        writer.flush()?;
    }
    let pass2_key = format!("{:x}", pass2_digest.finalize());
    publish_inner(temp, root, pass2_key, pass2_size, false)
}

/// Content-addressed storage for seekable workspace files (`tokio::fs::File`).
/// Files <= 256 KiB deduplicate in memory in a single read pass. Larger files
/// hash read-only first and check `existing_object` before touching disk, so
/// unmodified >256 KiB files never allocate or write a temporary snapshot file.
#[cfg(test)]
pub async fn save_seekable_file_batched(
    root: &Path,
    mut source: impl AsyncRead + AsyncSeek + Unpin,
) -> Result<(Object, bool)> {
    const INLINE_DEDUP_LIMIT: usize = 256 * 1024;
    let mut digest = Sha256::new();
    let mut size = 0u64;
    let mut chunk = vec![0u8; 64 * 1024];
    let mut small_buf: Option<Vec<u8>> = Some(Vec::new());

    loop {
        let n = source.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        digest.update(&chunk[..n]);
        size += n as u64;
        if let Some(buf) = small_buf.as_mut() {
            if buf.len().saturating_add(n) <= INLINE_DEDUP_LIMIT {
                buf.extend_from_slice(&chunk[..n]);
            } else {
                // Exceeded inline limit: stay strictly read-only until the full
                // digest is checked against existing_object() so unmodified large
                // files incur zero tempfile writes on disk.
                small_buf = None;
            }
        }
        tokio::task::yield_now().await;
    }

    let key = format!("{:x}", digest.finalize());
    let root_owned = root.to_owned();
    if let Some(buf) = small_buf {
        return tokio::task::spawn_blocking(move || {
            if let Some(existing) = existing_object(&root_owned, &key, size) {
                return Ok((existing, false));
            }
            let directory = latte_work_platform::fs::PrivateDir::prepare(&root_owned)?;
            let mut temp = directory.tempfile(".snapshot-", "")?;
            temp.as_file_mut().write_all(&buf)?;
            temp.as_file_mut().flush()?;
            publish_inner(temp, &root_owned, key, size, false)
        })
        .await?;
    }

    let root_check = root_owned.clone();
    let key_check = key.clone();
    if let Some(existing) =
        tokio::task::spawn_blocking(move || existing_object(&root_check, &key_check, size)).await?
    {
        return Ok((existing, false));
    }

    // Genuine cache miss for a >256 KiB file: rewind the already-opened descriptor
    // (avoiding path re-open TOCTOU) and re-hash the exact bytes copied into the
    // temporary file so concurrent mutations never publish a mismatched digest.
    source.seek(std::io::SeekFrom::Start(0)).await?;
    let root_create = root_owned.clone();
    let created = tokio::task::spawn_blocking(
        move || -> Result<(tempfile::NamedTempFile, std::fs::File)> {
            let directory = latte_work_platform::fs::PrivateDir::prepare(&root_create)?;
            let temp = directory.tempfile(".snapshot-", "")?;
            let reopened = temp.reopen()?;
            Ok((temp, reopened))
        },
    )
    .await??;
    let mut async_file = tokio::fs::File::from_std(created.1);
    let mut pass2_digest = Sha256::new();
    let mut pass2_size = 0u64;
    loop {
        let n = source.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        pass2_digest.update(&chunk[..n]);
        pass2_size += n as u64;
        async_file.write_all(&chunk[..n]).await?;
        tokio::task::yield_now().await;
    }
    async_file.flush().await?;
    drop(async_file);
    let pass2_key = format!("{:x}", pass2_digest.finalize());
    let temp = created.0;
    tokio::task::spawn_blocking(move || {
        publish_inner(temp, &root_owned, pass2_key, pass2_size, false)
    })
    .await?
}

#[cfg(test)]
pub async fn save_file_batched(
    root: &Path,
    mut source: impl AsyncRead + Unpin,
) -> Result<(Object, bool)> {
    const INLINE_DEDUP_LIMIT: usize = 256 * 1024;
    let mut digest = Sha256::new();
    let mut size = 0u64;
    let mut chunk = vec![0u8; 64 * 1024];
    let mut small_buf: Option<Vec<u8>> = Some(Vec::new());
    let mut temp_writer: Option<(tempfile::NamedTempFile, tokio::fs::File)> = None;

    loop {
        let n = source.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        digest.update(&chunk[..n]);
        size += n as u64;
        if let Some(buf) = small_buf.as_mut() {
            if buf.len().saturating_add(n) <= INLINE_DEDUP_LIMIT {
                buf.extend_from_slice(&chunk[..n]);
            } else {
                let spilled = small_buf.take().unwrap_or_default();
                let root_buf = root.to_owned();
                let created = tokio::task::spawn_blocking(
                    move || -> Result<(tempfile::NamedTempFile, std::fs::File)> {
                        let temp = tempfile::NamedTempFile::new_in(&root_buf)?;
                        let reopened = temp.reopen()?;
                        Ok((temp, reopened))
                    },
                )
                .await??;
                let mut async_file = tokio::fs::File::from_std(created.1);
                if !spilled.is_empty() {
                    async_file.write_all(&spilled).await?;
                }
                async_file.write_all(&chunk[..n]).await?;
                temp_writer = Some((created.0, async_file));
            }
        } else if let Some((_, async_file)) = temp_writer.as_mut() {
            async_file.write_all(&chunk[..n]).await?;
        }
        tokio::task::yield_now().await;
    }

    let key = format!("{:x}", digest.finalize());
    let root_owned = root.to_owned();
    if let Some(buf) = small_buf {
        return tokio::task::spawn_blocking(move || {
            if let Some(existing) = existing_object(&root_owned, &key, size) {
                return Ok((existing, false));
            }
            let directory = latte_work_platform::fs::PrivateDir::prepare(&root_owned)?;
            let mut temp = directory.tempfile(".snapshot-", "")?;
            temp.as_file_mut().write_all(&buf)?;
            temp.as_file_mut().flush()?;
            publish_inner(temp, &root_owned, key, size, false)
        })
        .await?;
    }

    let (temp, mut output) = temp_writer.context("临时快照写入器缺失")?;
    output.flush().await?;
    drop(output);
    tokio::task::spawn_blocking(move || publish_inner(temp, &root_owned, key, size, false)).await?
}

#[cfg(test)]
pub async fn save_file(root: &Path, source: impl AsyncRead + Unpin) -> Result<Object> {
    let (object, inserted) = save_file_batched(root, source).await?;
    if inserted {
        let root_owned = root.to_owned();
        tokio::task::spawn_blocking(move || sync_dir(&root_owned)).await??;
    }
    Ok(object)
}
#[derive(Clone, Serialize)]
#[serde(untagged)]
pub enum Contents {
    Legacy(Vec<u8>),
    Object(Object),
}
impl<'de> Deserialize<'de> for Contents {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Contents;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("snapshot bytes or an object reference")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Contents, A::Error> {
                let mut bytes = Vec::new();
                while let Some(byte) = seq.next_element::<u8>()? {
                    bytes.try_reserve(1).map_err(serde::de::Error::custom)?;
                    bytes.push(byte);
                }
                Ok(Contents::Legacy(bytes))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Contents, A::Error> {
                Object::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(Contents::Object)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}
impl PartialEq for Contents {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Legacy(a), Self::Legacy(b)) => a == b,
            _ => self.digest() == other.digest(),
        }
    }
}
impl Contents {
    pub async fn image_chunk(&self, offset: u64) -> Result<continue_protocol::ImagePreviewChunk> {
        let hash = self.digest();
        match self {
            Self::Object(object) => {
                crate::image_preview::file(&object.path()?, offset, Some(hash.clone()), Some(hash))
                    .await
            }
            Self::Legacy(bytes) => {
                ensure!(offset <= bytes.len() as u64, "图片预览偏移无效");
                let start = offset as usize;
                let end = start.saturating_add(65536).min(bytes.len());
                crate::image_preview::chunk(
                    bytes[start..end].to_vec(),
                    &bytes[..bytes.len().min(512)],
                    bytes.len() as u64,
                    offset,
                    hash.clone(),
                    Some(hash),
                )
            }
        }
    }
    pub fn object(&self) -> Option<&Object> {
        if let Self::Object(object) = self {
            Some(object)
        } else {
            None
        }
    }
    pub fn digest(&self) -> String {
        match self {
            Self::Legacy(bytes) => format!("{:x}", Sha256::digest(bytes)),
            Self::Object(o) => o.key.clone(),
        }
    }
    pub fn len(&self) -> usize {
        match self {
            Self::Legacy(bytes) => bytes.len(),
            Self::Object(o) => usize::try_from(o.size).unwrap_or(usize::MAX),
        }
    }
    pub fn attach(&mut self, root: &Path) {
        if let Self::Object(o) = self {
            o.attach(root)
        }
    }
    pub fn write_to(&self, path: &Path) -> Result<()> {
        match self {
            Self::Legacy(bytes) => {
                std::fs::write(path, bytes)?;
                Ok(())
            }
            Self::Object(o) => o.copy_to(path),
        }
    }
    #[cfg(unix)]
    pub fn matches(&self, path: &Path) -> Result<bool> {
        self.matches_reader(std::fs::File::open(path)?)
    }
    pub fn matches_reader(&self, mut input: impl Read) -> Result<bool> {
        let mut digest = Sha256::new();
        let mut chunk = [0; 16 * 1024];
        let mut count = 0;
        loop {
            let n = input.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            count += n;
            digest.update(&chunk[..n]);
        }
        Ok(count == self.len() && format!("{:x}", digest.finalize()) == self.digest())
    }
    pub fn stream_chunks(&self, mut f: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        match self {
            Self::Legacy(bytes) => f(bytes),
            Self::Object(o) => {
                let mut input = CheckedReader::new(o)?;
                let mut buf = [0u8; 64 * 1024];
                loop {
                    let n = input.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    f(&buf[..n])?;
                }
                input.finish()
            }
        }
    }
    pub fn write_to_file(&self, mut file: impl Write) -> Result<()> {
        match self {
            Self::Legacy(bytes) => file.write_all(bytes)?,
            Self::Object(o) => {
                let mut input = CheckedReader::new(o)?;
                std::io::copy(&mut input, &mut file)?;
                input.finish()?;
            }
        }
        Ok(())
    }
}
/// Fallible bounded serialization for the small records stored under the database lock.
pub fn small_json(value: &impl Serialize) -> Result<String> {
    struct Limited(Vec<u8>);
    impl Write for Limited {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > RECORD_LIMIT.saturating_sub(self.0.len()) {
                return Err(std::io::Error::other("快照元数据过大"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut out = Limited(Vec::new());
    serde_json::to_writer(&mut out, value)?;
    String::from_utf8(out.0).context("快照元数据编码失败")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sqlite_record_guard_rejects_before_serializing_an_unbounded_record() {
        assert!(small_json(&vec![0u8; RECORD_LIMIT]).is_err());
        assert!(small_json(&vec![0u8; 1024]).unwrap().len() < RECORD_LIMIT);
    }
    #[tokio::test]
    async fn corrupted_disk_objects_are_never_used_for_restoration() {
        let directory = tempfile::tempdir().unwrap();
        let root = prepare(&directory.path().join("objects")).unwrap();
        let object = save_file(&root, tokio::io::repeat(42).take(1024 * 1024))
            .await
            .unwrap();
        let path = object.path().unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.write_all(b"x").unwrap();
        assert!(object.copy_to(&root.join("copy")).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn windows_capture_reuses_the_object_without_a_tempfile() {
        struct ExistingFile<'a> {
            file: std::fs::File,
            root: &'a Path,
        }
        impl Read for ExistingFile<'_> {
            fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
                assert!(self.root.read_dir()?.all(|entry| {
                    !entry
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".snapshot-")
                }));
                self.file.read(bytes)
            }
        }
        impl std::io::Seek for ExistingFile<'_> {
            fn seek(&mut self, _: std::io::SeekFrom) -> std::io::Result<u64> {
                panic!("a cache hit must not rewind to copy the file")
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let directory =
            latte_work_platform::fs::PrivateDir::prepare(&temp.path().join("objects")).unwrap();
        let path = temp.path().join("source");
        std::fs::write(&path, vec![42; 512 * 1024]).unwrap();
        let first = capture_reader(Some(&directory), std::fs::File::open(&path).unwrap()).unwrap();
        let second = capture_reader(
            Some(&directory),
            ExistingFile {
                file: std::fs::File::open(path).unwrap(),
                root: directory.path(),
            },
        )
        .unwrap();
        assert!(
            matches!((first, second), (Contents::Object(a), Contents::Object(b)) if a.key() == b.key())
        );
    }
    #[tokio::test]
    async fn unmodified_large_file_deduplicates_without_creating_tempfiles() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let root = prepare(&directory.path().join("snapshots")).unwrap();
        let src_path = directory.path().join("large.bin");
        let payload: Vec<u8> = (0..(512 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src_path, &payload).unwrap();

        let (first, inserted_first) =
            save_seekable_file_batched(&root, tokio::fs::File::open(&src_path).await.unwrap())
                .await
                .unwrap();
        assert!(inserted_first);
        assert_eq!(first.size, payload.len() as u64);

        // On Unix, make the snapshot directory read-only so any tempfile creation fails with EACCES.
        #[cfg(unix)]
        {
            let mut perms = std::fs::metadata(&root).unwrap().permissions();
            perms.set_mode(0o500);
            std::fs::set_permissions(&root, perms).unwrap();
        }

        let result =
            save_seekable_file_batched(&root, tokio::fs::File::open(&src_path).await.unwrap())
                .await;

        #[cfg(unix)]
        {
            let mut restore = std::fs::metadata(&root).unwrap().permissions();
            restore.set_mode(0o700);
            std::fs::set_permissions(&root, restore).unwrap();
        }

        let (second, inserted_second) = result
            .expect("deduplicating an existing >256 KiB file must not create or write tempfiles");
        assert!(!inserted_second);
        assert_eq!(second.key(), first.key());
    }
}
