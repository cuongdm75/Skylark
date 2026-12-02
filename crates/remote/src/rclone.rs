//! Cloud storage backend (`cloud://<account-id>/...`) talking to Skylark's single shared
//! `rclone rcd` daemon.
//!
//! Uses `rclone rcd --rc-serve` on loopback (`127.0.0.1`) with Basic authentication so:
//! - Metadata and server-side file operations go through JSON-RPC (`POST /operations/*`).
//! - Previews and downloads stream directly via HTTP `GET /[<account>:]/<path>` with `Range`
//!   support over Arke's existing [`Transport`] (WinHTTP on Windows).
//! - Directory listings are cached in a bounded LRU (128 folders, 30s TTL) invalidated on
//!   mutations, `rclone rcd` restarts, and `drivecraft-core` sync events.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use arke_core::{Entry, EntryKind};
use drivecraft_core::{RcloneEndpoint, SharedRcloneEndpoint};
use parking_lot::Mutex;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};

use crate::dav::{Body, Request, Transport};
use crate::error::{RemoteError, RemoteResult};
use crate::hub::TransferSink;

/// Largest cloud file buffered or cached for a preview (16 MiB).
pub const CLOUD_PREVIEW_MAX: u64 = 16 * 1024 * 1024;

/// Maximum number of directory listings kept in the metadata LRU cache.
const CACHE_CAPACITY: usize = 128;

/// How long a cached directory listing stays fresh before re-fetching.
const CACHE_TTL: Duration = Duration::from_secs(30);

/// Characters left unencoded in a path segment (RFC 3986 unreserved).
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Validates a cloud account ID before it is interpolated into any rclone `fs` or `--rc-serve`
/// URL. Rejects `:`, `,`, `/`, `\`, `[`, `]`, `..`, whitespace, control chars, and leading `-`
/// so a crafted `cloud://` URL cannot inject rclone connection-string options or target `:local:`.
pub fn validate_account_id(account: &str) -> RemoteResult<()> {
    let ok = !account.is_empty()
        && !account.starts_with('-')
        && account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(RemoteError::Server(format!(
            "invalid cloud account id: {account}"
        )))
    }
}

/// Strips leading/trailing `/` and validates a cloud-relative path with
/// [`drivecraft_core::settings::is_safe_relative`]. Empty string represents the account root.
fn normalize_rel(path: &str) -> RemoteResult<String> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if !drivecraft_core::settings::is_safe_relative(trimmed) {
        return Err(RemoteError::Server(format!("invalid cloud path: {path}")));
    }
    Ok(trimmed.to_owned())
}

/// Splits a validated non-empty relative path into `(parent_dir, file_name)`.
fn split_parent_name(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

/// Builds the `--rc-serve` HTTP URL for downloading a file from `account`.
fn serve_url(base_url: &str, account: &str, rel: &str) -> String {
    let mut out = format!("{base_url}/[{account}:]");
    for segment in rel.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        out.extend(utf8_percent_encode(segment, SEGMENT));
    }
    out
}

/// Builds a query-encoded `operations/uploadfile` URL.
fn upload_url(base_url: &str, account: &str, parent: &str) -> String {
    let fs_raw = format!("{account}:");
    let fs_enc = utf8_percent_encode(&fs_raw, SEGMENT);
    let remote_enc = utf8_percent_encode(parent, SEGMENT);
    format!("{base_url}/operations/uploadfile?fs={fs_enc}&remote={remote_enc}")
}

/// Cloud storage operations behind [`crate::Remotes`]; real implementation is [`RcloneClient`],
/// tests can inject a mock or [`NoCloud`].
pub trait CloudBackend: Send + Sync + 'static {
    /// Lists a folder (`path` is `/`-separated; `/` is the account root).
    fn list(&self, account: &str, path: &str) -> RemoteResult<Vec<Entry>>;
    /// Stats a single item.
    fn stat(&self, account: &str, path: &str) -> RemoteResult<Entry>;
    /// Reads up to `len` bytes from the start of a file (capped at [`CLOUD_PREVIEW_MAX`]).
    fn read_head(&self, account: &str, path: &str, len: u64) -> RemoteResult<Vec<u8>>;
    /// Streams a file directly into `out`, reporting progress and cancellation to `sink`.
    fn download_to(
        &self,
        account: &str,
        path: &str,
        out: &mut dyn Write,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()>;
    /// Uploads `len` bytes from `reader` (or fast-paths from `source` when on local disk).
    fn upload(
        &self,
        account: &str,
        path: &str,
        source: Option<&Path>,
        reader: &mut dyn Read,
        len: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()>;
    /// Creates a folder.
    fn mkdir(&self, account: &str, path: &str) -> RemoteResult<()>;
    /// Server-side copy on the same account.
    fn copy(&self, account: &str, from: &str, to: &str, is_dir: bool) -> RemoteResult<()>;
    /// Server-side rename or move on the same account; fails if `to` exists.
    fn rename(&self, account: &str, from: &str, to: &str, is_dir: bool) -> RemoteResult<()>;
    /// Permanently deletes a file or folder.
    fn delete(&self, account: &str, path: &str, is_dir: bool) -> RemoteResult<()>;
    /// Evicts cached metadata for `account` (all folders if `path` is `None`).
    fn invalidate(&self, account: &str, path: Option<&str>);
}

/// Stub [`CloudBackend`] for tests or builds without an active `rclone rcd` daemon.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoCloud;

impl CloudBackend for NoCloud {
    fn list(&self, _: &str, _: &str) -> RemoteResult<Vec<Entry>> {
        Err(RemoteError::Lost)
    }
    fn stat(&self, _: &str, _: &str) -> RemoteResult<Entry> {
        Err(RemoteError::Lost)
    }
    fn read_head(&self, _: &str, _: &str, _: u64) -> RemoteResult<Vec<u8>> {
        Err(RemoteError::Lost)
    }
    fn download_to(&self, _: &str, _: &str, _: &mut dyn Write, _: &dyn TransferSink) -> RemoteResult<()> {
        Err(RemoteError::Lost)
    }
    fn upload(
        &self,
        _: &str,
        _: &str,
        _: Option<&Path>,
        _: &mut dyn Read,
        _: u64,
        _: &dyn TransferSink,
    ) -> RemoteResult<()> {
        Err(RemoteError::Lost)
    }
    fn mkdir(&self, _: &str, _: &str) -> RemoteResult<()> {
        Err(RemoteError::Lost)
    }
    fn copy(&self, _: &str, _: &str, _: &str, _: bool) -> RemoteResult<()> {
        Err(RemoteError::Lost)
    }
    fn rename(&self, _: &str, _: &str, _: &str, _: bool) -> RemoteResult<()> {
        Err(RemoteError::Lost)
    }
    fn delete(&self, _: &str, _: &str, _: bool) -> RemoteResult<()> {
        Err(RemoteError::Lost)
    }
    fn invalidate(&self, _: &str, _: Option<&str>) {}
}

struct CachedDir {
    entries: Arc<[Entry]>,
    inserted_at: Instant,
    last_used: u64,
}

#[derive(Default)]
struct DirLru {
    generation: u64,
    clock: u64,
    map: HashMap<(String, String), CachedDir>,
}

impl DirLru {
    fn sync_generation(&mut self, generation: u64) {
        if self.generation != generation {
            self.map.clear();
            self.generation = generation;
        }
    }

    fn get(&mut self, account: &str, dir: &str) -> Option<Arc<[Entry]>> {
        let key = (account.to_owned(), dir.to_owned());
        let expired = self
            .map
            .get(&key)
            .is_some_and(|c| c.inserted_at.elapsed() >= CACHE_TTL);
        if expired {
            self.map.remove(&key);
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;
        self.map.get_mut(&key).map(|c| {
            c.last_used = tick;
            Arc::clone(&c.entries)
        })
    }

    fn insert(&mut self, account: &str, dir: &str, entries: Arc<[Entry]>) {
        if self.map.len() >= CACHE_CAPACITY
            && let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
        {
            self.map.remove(&oldest);
        }
        self.clock = self.clock.wrapping_add(1);
        self.map.insert(
            (account.to_owned(), dir.to_owned()),
            CachedDir {
                entries,
                inserted_at: Instant::now(),
                last_used: self.clock,
            },
        );
    }

    fn invalidate(&mut self, account: &str, path: Option<&str>) {
        match path {
            None => self.map.retain(|(acc, _), _| acc != account),
            Some(p) => {
                let rel = p.trim_matches('/');
                let parent = split_parent_name(rel).0;
                self.map.retain(|(acc, dir), _| {
                    if acc != account {
                        return true;
                    }
                    // Evict the path itself, its parent, and any cached descendants.
                    if dir == rel || dir == parent {
                        return false;
                    }
                    if !rel.is_empty()
                        && dir.starts_with(rel)
                        && dir.as_bytes().get(rel.len()) == Some(&b'/')
                    {
                        return false;
                    }
                    true
                });
            }
        }
    }
}

/// Writes at most `left` bytes and stops the transport via `WriteZero`.
struct Limited<'a> {
    out: &'a mut Vec<u8>,
    left: usize,
}

impl Write for Limited<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(self.left);
        self.out.extend_from_slice(&buf[..n]);
        self.left -= n;
        if self.left == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "limit reached"));
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Streams a `multipart/form-data` body (`prefix` + `reader` + `suffix`) without buffering the
/// payload in RAM.
struct MultipartReader<'a> {
    prefix: io::Cursor<Vec<u8>>,
    reader: &'a mut dyn Read,
    suffix: io::Cursor<Vec<u8>>,
    stage: u8,
}

impl<'a> MultipartReader<'a> {
    fn new(prefix: Vec<u8>, reader: &'a mut dyn Read, suffix: Vec<u8>) -> Self {
        Self {
            prefix: io::Cursor::new(prefix),
            reader,
            suffix: io::Cursor::new(suffix),
            stage: 0,
        }
    }
}

impl Read for MultipartReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = match self.stage {
                0 => self.prefix.read(buf)?,
                1 => self.reader.read(buf)?,
                2 => self.suffix.read(buf)?,
                _ => return Ok(0),
            };
            if n > 0 {
                return Ok(n);
            }
            self.stage += 1;
        }
    }
}

/// [`CloudBackend`] backed by Skylark's shared `rclone rcd --rc-serve` daemon.
pub struct RcloneClient {
    endpoint: SharedRcloneEndpoint,
    transport: Arc<dyn Transport>,
    cache: Mutex<DirLru>,
}

impl RcloneClient {
    /// Creates a client sharing `endpoint` and sending loopback HTTP through `transport`.
    pub fn new(endpoint: SharedRcloneEndpoint, transport: Arc<dyn Transport>) -> Self {
        Self {
            endpoint,
            transport,
            cache: Mutex::default(),
        }
    }

    fn active_endpoint(&self) -> RemoteResult<RcloneEndpoint> {
        let ep = self.endpoint.read().clone().ok_or(RemoteError::Lost)?;
        self.cache.lock().sync_generation(ep.generation);
        Ok(ep)
    }

    fn map_error(status: u16, body: &[u8]) -> RemoteError {
        let parsed = serde_json::from_slice::<Value>(body).ok();
        let msg = parsed
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(Value::as_str)
            .map_or_else(|| format!("HTTP {status}"), str::to_owned);
        if drivecraft_core::signin::expired(&msg) {
            return RemoteError::NeedsLogin;
        }
        let lower = msg.to_ascii_lowercase();
        match status {
            401 => RemoteError::NeedsLogin,
            403 => RemoteError::Denied,
            404 | 410 => RemoteError::NotFound,
            409 | 412 => RemoteError::Exists,
            _ if lower.contains("not found") || lower.contains("does not exist") => {
                RemoteError::NotFound
            }
            _ if lower.contains("already exists") => RemoteError::Exists,
            _ => RemoteError::Server(msg),
        }
    }

    fn rc_post(&self, method: &str, params: &Value) -> RemoteResult<Value> {
        let ep = self.active_endpoint()?;
        let payload = serde_json::to_vec(params)
            .map_err(|e| RemoteError::Server(format!("json encode: {e}")))?;
        let mut out = Vec::new();
        let status = self.transport.send(
            Request {
                method: "POST",
                url: format!("{}/{method}", ep.base_url),
                headers: vec![
                    ("Authorization", ep.basic_auth),
                    ("Content-Type", "application/json".to_owned()),
                ],
                body: Body::Bytes(&payload),
            },
            &mut out,
            &mut |_| true,
        )?;
        if !(200..300).contains(&status) {
            return Err(Self::map_error(status, &out));
        }
        if out.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&out)
            .map_err(|e| RemoteError::Server(format!("{method}: invalid JSON: {e}")))
    }
}

fn parse_mod_time(text: Option<&str>) -> Option<SystemTime> {
    let ts = text?.trim().parse::<jiff::Timestamp>().ok()?;
    let secs = u64::try_from(ts.as_second()).ok()?;
    let nanos = u32::try_from(ts.subsec_nanosecond()).unwrap_or(0);
    Some(SystemTime::UNIX_EPOCH + Duration::new(secs, nanos))
}

fn parse_entry(v: &Value) -> Option<Entry> {
    let name = v
        .get("Name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            v.get("Path")
                .and_then(Value::as_str)
                .and_then(|p| p.rsplit('/').next())
                .filter(|s| !s.is_empty())
        })?;
    let is_dir = v.get("IsDir").and_then(Value::as_bool).unwrap_or(false);
    let size = if is_dir {
        0
    } else {
        v.get("Size")
            .and_then(Value::as_i64)
            .and_then(|s| u64::try_from(s).ok())
            .unwrap_or(0)
    };
    let modified = parse_mod_time(v.get("ModTime").and_then(Value::as_str));
    let kind = if is_dir {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    Some(Entry::new(name, kind, size, modified, 0))
}

impl CloudBackend for RcloneClient {
    fn list(&self, account: &str, path: &str) -> RemoteResult<Vec<Entry>> {
        validate_account_id(account)?;
        let rel = normalize_rel(path)?;
        let _ep = self.active_endpoint()?;
        let cached = self.cache.lock().get(account, &rel);
        if let Some(cached) = cached {
            return Ok(cached.to_vec());
        }
        let body = self.rc_post(
            "operations/list",
            &json!({
                "fs": format!("{account}:"),
                "remote": rel,
                "opt": { "noMimeType": true }
            }),
        )?;
        let entries: Vec<Entry> = body
            .get("list")
            .and_then(Value::as_array)
            .map_or_default(|items| items.iter().filter_map(parse_entry).collect());
        self.cache
            .lock()
            .insert(account, &rel, Arc::from(entries.as_slice()));
        Ok(entries)
    }

    fn stat(&self, account: &str, path: &str) -> RemoteResult<Entry> {
        validate_account_id(account)?;
        let rel = normalize_rel(path)?;
        let _ep = self.active_endpoint()?;
        if rel.is_empty() {
            return Ok(Entry::new(account, EntryKind::Dir, 0, None, 0));
        }
        let (parent, name) = split_parent_name(&rel);
        let cached = self.cache.lock().get(account, parent);
        if let Some(cached) = cached
            && let Some(entry) = cached.iter().find(|e| e.name.as_ref() == name)
        {
            return Ok(entry.clone());
        }
        let body = self.rc_post(
            "operations/stat",
            &json!({
                "fs": format!("{account}:"),
                "remote": rel,
                "opt": { "noMimeType": true }
            }),
        )?;
        let item = body.get("item").unwrap_or(&Value::Null);
        if item.is_null() {
            return Err(RemoteError::NotFound);
        }
        parse_entry(item).ok_or(RemoteError::NotFound)
    }

    fn read_head(&self, account: &str, path: &str, len: u64) -> RemoteResult<Vec<u8>> {
        validate_account_id(account)?;
        let rel = normalize_rel(path)?;
        if rel.is_empty() {
            return Err(RemoteError::Server("cannot read a folder".into()));
        }
        let ep = self.active_endpoint()?;
        let capped = len.min(CLOUD_PREVIEW_MAX);
        if capped == 0 {
            return Ok(Vec::new());
        }
        let mut bytes = Vec::new();
        let mut sink = Limited {
            out: &mut bytes,
            left: usize::try_from(capped).unwrap_or(usize::MAX).max(1),
        };
        let range = format!("bytes=0-{}", capped.saturating_sub(1));
        let status = self.transport.send(
            Request {
                method: "GET",
                url: serve_url(&ep.base_url, account, &rel),
                headers: vec![("Authorization", ep.basic_auth), ("Range", range)],
                body: Body::Empty,
            },
            &mut sink,
            &mut |_| true,
        );
        match status {
            Ok(code) if (200..300).contains(&code) => {}
            Ok(code) => return Err(Self::map_error(code, &bytes)),
            Err(RemoteError::Local(e)) if e.kind() == io::ErrorKind::WriteZero => {}
            Err(e) => return Err(e),
        }
        bytes.truncate(usize::try_from(capped).unwrap_or(usize::MAX));
        Ok(bytes)
    }

    fn download_to(
        &self,
        account: &str,
        path: &str,
        out: &mut dyn Write,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        validate_account_id(account)?;
        let rel = normalize_rel(path)?;
        if rel.is_empty() {
            return Err(RemoteError::Server("cannot download a folder".into()));
        }
        let ep = self.active_endpoint()?;
        let mut last = 0u64;
        let status = self.transport.send(
            Request {
                method: "GET",
                url: serve_url(&ep.base_url, account, &rel),
                headers: vec![("Authorization", ep.basic_auth)],
                body: Body::Empty,
            },
            out,
            &mut |got| {
                sink.add_bytes(got.saturating_sub(last));
                last = got;
                !sink.cancelled()
            },
        )?;
        if !(200..300).contains(&status) {
            return Err(Self::map_error(status, &[]));
        }
        Ok(())
    }

    fn upload(
        &self,
        account: &str,
        path: &str,
        source: Option<&Path>,
        reader: &mut dyn Read,
        len: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        validate_account_id(account)?;
        let rel = normalize_rel(path)?;
        if rel.is_empty() {
            return Err(RemoteError::Server("cannot upload to account root".into()));
        }
        // Fast path: when uploading an existing local file, ask rclone to copy it directly
        // without streaming it through an extra HTTP multipart hop.
        if let Some(src) = source
            && src.is_absolute()
            && src.is_file()
            && let (Some(src_dir), Some(src_name)) = (src.parent(), src.file_name())
        {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            let src_dir_str = src_dir.to_string_lossy();
            let clean_dir = src_dir_str.strip_prefix(r"\\?\").unwrap_or(&src_dir_str);
            let _ = self.rc_post(
                "operations/copyfile",
                &json!({
                    "srcFs": clean_dir,
                    "srcRemote": src_name.to_string_lossy(),
                    "dstFs": format!("{account}:"),
                    "dstRemote": rel,
                }),
            )?;
            sink.add_bytes(len);
            self.invalidate(account, Some(&rel));
            return Ok(());
        }

        let ep = self.active_endpoint()?;
        let (parent, name) = split_parent_name(&rel);
        let boundary = "----SkylarkRcloneUploadBoundary7e9a3c1f";
        let safe_name = name.replace(['"', '\r', '\n'], "_");
        let prefix = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{safe_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        let suffix = format!("\r\n--{boundary}--\r\n").into_bytes();
        let total_len = len
            .saturating_add(prefix.len() as u64)
            .saturating_add(suffix.len() as u64);
        let mut body_reader = MultipartReader::new(prefix, reader, suffix);
        let mut resp_body = Vec::new();
        let mut last = 0u64;
        let status = self.transport.send(
            Request {
                method: "POST",
                url: upload_url(&ep.base_url, account, parent),
                headers: vec![
                    ("Authorization", ep.basic_auth),
                    (
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    ),
                ],
                body: Body::Stream {
                    reader: &mut body_reader,
                    len: total_len,
                },
            },
            &mut resp_body,
            &mut |sent| {
                sink.add_bytes(sent.saturating_sub(last));
                last = sent;
                !sink.cancelled()
            },
        )?;
        if !(200..300).contains(&status) {
            return Err(Self::map_error(status, &resp_body));
        }
        self.invalidate(account, Some(&rel));
        Ok(())
    }

    fn mkdir(&self, account: &str, path: &str) -> RemoteResult<()> {
        validate_account_id(account)?;
        let rel = normalize_rel(path)?;
        if rel.is_empty() {
            return Err(RemoteError::Exists);
        }
        let _ = self.rc_post(
            "operations/mkdir",
            &json!({
                "fs": format!("{account}:"),
                "remote": rel,
            }),
        )?;
        self.invalidate(account, Some(&rel));
        Ok(())
    }

    fn copy(&self, account: &str, from: &str, to: &str, is_dir: bool) -> RemoteResult<()> {
        validate_account_id(account)?;
        let src = normalize_rel(from)?;
        let dst = normalize_rel(to)?;
        if src.is_empty() || dst.is_empty() {
            return Err(RemoteError::Server("cannot copy account root".into()));
        }
        if is_dir {
            let _ = self.rc_post(
                "sync/copy",
                &json!({
                    "srcFs": format!("{account}:{src}"),
                    "dstFs": format!("{account}:{dst}"),
                }),
            )?;
        } else {
            let _ = self.rc_post(
                "operations/copyfile",
                &json!({
                    "srcFs": format!("{account}:"),
                    "srcRemote": src,
                    "dstFs": format!("{account}:"),
                    "dstRemote": dst,
                }),
            )?;
        }
        self.invalidate(account, Some(&dst));
        Ok(())
    }

    fn rename(&self, account: &str, from: &str, to: &str, is_dir: bool) -> RemoteResult<()> {
        validate_account_id(account)?;
        let src = normalize_rel(from)?;
        let dst = normalize_rel(to)?;
        if src.is_empty() || dst.is_empty() {
            return Err(RemoteError::Server("cannot rename account root".into()));
        }
        if self.stat(account, &dst).is_ok() {
            return Err(RemoteError::Exists);
        }
        if is_dir {
            let _ = self.rc_post(
                "sync/move",
                &json!({
                    "srcFs": format!("{account}:{src}"),
                    "dstFs": format!("{account}:{dst}"),
                    "deleteEmptySrcDirs": true,
                }),
            )?;
        } else {
            let _ = self.rc_post(
                "operations/movefile",
                &json!({
                    "srcFs": format!("{account}:"),
                    "srcRemote": src,
                    "dstFs": format!("{account}:"),
                    "dstRemote": dst,
                }),
            )?;
        }
        self.invalidate(account, Some(&src));
        self.invalidate(account, Some(&dst));
        Ok(())
    }

    fn delete(&self, account: &str, path: &str, is_dir: bool) -> RemoteResult<()> {
        validate_account_id(account)?;
        let rel = normalize_rel(path)?;
        if rel.is_empty() {
            return Err(RemoteError::Denied);
        }
        if is_dir {
            let _ = self.rc_post(
                "operations/purge",
                &json!({
                    "fs": format!("{account}:"),
                    "remote": rel,
                }),
            )?;
        } else {
            let _ = self.rc_post(
                "operations/deletefile",
                &json!({
                    "fs": format!("{account}:"),
                    "remote": rel,
                }),
            )?;
        }
        self.invalidate(account, Some(&rel));
        Ok(())
    }

    fn invalidate(&self, account: &str, path: Option<&str>) {
        self.cache.lock().invalidate(account, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dav::Progress;
    use crate::hub::NoProgress;
    use parking_lot::RwLock;

    struct SeenReq {
        method: String,
        url: String,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
    }

    struct Script {
        seen: Mutex<Vec<SeenReq>>,
        replies: Mutex<Vec<(u16, Vec<u8>)>>,
    }

    impl Transport for Script {
        fn send(
            &self,
            request: Request<'_>,
            out: &mut dyn Write,
            progress: Progress<'_>,
        ) -> RemoteResult<u16> {
            let mut body = Vec::new();
            match request.body {
                Body::Empty => {}
                Body::Bytes(b) => body.extend_from_slice(b),
                Body::Stream { reader, .. } => {
                    reader.read_to_end(&mut body)?;
                }
            }
            self.seen.lock().push(SeenReq {
                method: request.method.to_owned(),
                url: request.url,
                headers: request.headers,
                body,
            });
            let (status, reply) = self.replies.lock().remove(0);
            if !reply.is_empty() {
                out.write_all(&reply)?;
                let _ = progress(reply.len() as u64);
            }
            Ok(status)
        }
    }

    fn make_client(replies: Vec<(u16, &[u8])>) -> (RcloneClient, Arc<Script>, SharedRcloneEndpoint) {
        let ep: SharedRcloneEndpoint = Arc::new(RwLock::new(Some(RcloneEndpoint {
            base_url: "http://127.0.0.1:55555".into(),
            basic_auth: "Basic dGVzdDp0b2tlbg==".into(),
            generation: 1,
        })));
        let script = Arc::new(Script {
            seen: Mutex::default(),
            replies: Mutex::new(replies.into_iter().map(|(s, b)| (s, b.to_vec())).collect()),
        });
        let client = RcloneClient::new(Arc::clone(&ep), Arc::clone(&script) as Arc<dyn Transport>);
        (client, script, ep)
    }

    #[test]
    fn rejects_crafted_account_ids_and_traversal_paths() {
        let (client, script, _) = make_client(vec![]);
        for bad_account in [
            "",
            ":local:",
            "onedrive:sub",
            "onedrive,shared=true",
            "a/b",
            r"a\b",
            "[onedrive]",
            "..",
            "-onedrive",
            "one drive",
        ] {
            assert!(
                client.list(bad_account, "/").is_err(),
                "must reject {bad_account}"
            );
        }
        for bad_path in ["../secret", "/a/../b", r"a\b", "/C:/Windows", "/a\0b"] {
            assert!(
                client.stat("onedrive", bad_path).is_err(),
                "must reject {bad_path}"
            );
        }
        assert!(
            script.seen.lock().is_empty(),
            "rejected inputs must never hit the transport"
        );
    }

    #[test]
    fn lists_caches_and_stats_from_cache_until_invalidated() {
        let list_json = br#"{"list":[
            {"Name":"Docs","IsDir":true,"Size":-1,"ModTime":"2026-04-01T10:00:00Z"},
            {"Name":"report.pdf","IsDir":false,"Size":4096,"ModTime":"2026-04-02T12:30:00Z"}
        ]}"#;
        let (client, script, ep) = make_client(vec![(200, list_json), (200, list_json)]);

        let entries = client.list("onedrive", "/").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].kind, EntryKind::Dir);
        assert_eq!(entries[1].size, 4096);

        // Second list + stat of child hit LRU cache (still 1 HTTP call).
        let _ = client.list("onedrive", "/").unwrap();
        let st = client.stat("onedrive", "/report.pdf").unwrap();
        assert_eq!(st.name.as_ref(), "report.pdf");
        assert_eq!(st.size, 4096);
        assert_eq!(script.seen.lock().len(), 1);

        // Generation bump (rclone restart) clears cache and re-fetches.
        ep.write().as_mut().unwrap().generation = 2;
        let _ = client.list("onedrive", "/").unwrap();
        assert_eq!(script.seen.lock().len(), 2);
    }

    #[test]
    fn read_head_uses_range_and_bounds_output() {
        let (client, script, _) = make_client(vec![(206, b"0123456789abcdef")]);
        let head = client.read_head("onedrive", "/Docs/My File.txt", 8).unwrap();
        assert_eq!(head, b"01234567");
        let req = &script.seen.lock()[0];
        assert_eq!(req.method, "GET");
        assert_eq!(
            req.url,
            "http://127.0.0.1:55555/[onedrive:]/Docs/My%20File.txt"
        );
        assert!(req.headers.contains(&("Range", "bytes=0-7".to_owned())));
    }

    #[test]
    fn maps_expired_token_error_to_needs_login() {
        let err_json = br#"{"error":"couldn't fetch token: invalid_grant: try refreshing with \"rclone config reconnect onedrive:\""}"#;
        let (client, _, _) = make_client(vec![(500, err_json)]);
        assert!(matches!(
            client.list("onedrive", "/"),
            Err(RemoteError::NeedsLogin)
        ));
    }

    #[test]
    fn upload_streams_multipart_and_copy_uses_server_side_rc() {
        let (client, script, _) = make_client(vec![(200, b"{}"), (200, b"{}")]);
        let mut data: &[u8] = b"hello cloud";
        client
            .upload(
                "onedrive",
                "/Docs/note.txt",
                None,
                &mut data,
                11,
                &NoProgress,
            )
            .unwrap();
        client
            .copy("onedrive", "/Docs/note.txt", "/Docs/copy.txt", false)
            .unwrap();

        let seen = script.seen.lock();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].url.contains("/operations/uploadfile?fs=onedrive%3A&remote=Docs"));
        assert!(String::from_utf8_lossy(&seen[0].body).contains("hello cloud"));
        assert_eq!(seen[1].url, "http://127.0.0.1:55555/operations/copyfile");
    }
}
