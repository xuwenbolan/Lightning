//! Receiving an encrypted archive: download the ciphertext (resumably), authenticate and
//! decrypt it, and only then give the result a name in the destination folder.
//!
//! The ciphertext can come from two places: the receiver's own storage, with its
//! credentials (see [`crate::archive::download_e2ee_archive`]), or the download address
//! inside the share link, without any ([`fetch_e2ee_archive`]). What happens to the bytes
//! afterwards is the same and lives here.
//!
//! Everything about the link is untrusted: the address, the file name, the size. The only
//! thing that decides whether a download was good is the authenticated decryption.

use crate::endpoint::{check_fetch_url, is_forbidden_fetch_host, is_forbidden_fetch_ip};
use crate::parts::{PartsSource, PARTS_AHEAD};
use crate::place::place_file;
use crate::safe_path::{sanitize_leaf_name, temp_sibling};
use crate::zip_stream::{extract_zip_cancellable, ExtractLimits};
use crate::{FetchPolicy, OpenListTimeouts, ProgressFn, RangedGet, StorageError};
use async_trait::async_trait;
use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt};
use lightning_crypto::{
    blake3_hex, decode_key, decrypt_stream, encrypted_len, CipherError, DEFAULT_CHUNK_SIZE,
};
use lightning_netenv::{NetEnv, Purpose};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{header, redirect, Client, RequestBuilder, Response, StatusCode};
use std::collections::HashSet;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use tokio::io::{AsyncWriteExt, BufReader, BufWriter};
use tracing::debug;
use url::Url;
use uuid::Uuid;

/// Redirects followed for one download. OpenList answers a download with a redirect to the
/// storage behind it, which may redirect once more.
const MAX_REDIRECTS: usize = 8;

/// The smallest encryption chunk a sender is assumed to use when the most a link's
/// ciphertext can be is worked out from its plain size. Lightning itself uses 64 KiB;
/// assuming less only makes the ceiling slightly more generous.
const SMALLEST_CHUNK: u32 = 1024;

/// Space to leave free on a disk a download is about to use.
const FREE_SPACE_RESERVE: u64 = 64 * 1024 * 1024;

/// One encrypted archive to receive, as described by its share link.
pub struct E2eeDownload<'a> {
    pub share_id: Uuid,
    pub key_b64: &'a str,
    /// The name the link gives the content. Untrusted: only its sanitised last component
    /// is used, and never to replace an existing file.
    pub file_name: &'a str,
    pub is_zip: bool,
    /// The plain size the link declares. Untrusted: it bounds how much is downloaded.
    pub total_bytes: u64,
    pub dest_dir: &'a Path,
    /// Where the partial ciphertext is kept between attempts.
    pub temp_dir: &'a Path,
    pub limits: ExtractLimits,
    /// Download progress, in ciphertext bytes.
    pub progress: Option<ProgressFn>,
}

/// What a finished receive left in the destination folder.
#[derive(Debug)]
pub struct ReceivedArchive {
    pub paths: Vec<PathBuf>,
    /// Plain bytes written.
    pub bytes: u64,
}

/// How download addresses from share links are fetched.
#[derive(Debug, Clone, Default)]
pub struct FetchAccess {
    pub policy: FetchPolicy,
    /// The network environment: the proxy for the download host comes from its plan
    /// (`Purpose::CloudDownload`, which follows the OpenList override).
    pub net: NetEnv,
    pub timeouts: OpenListTimeouts,
}

/// Download the encrypted archive behind the address a share link carries and unpack it
/// into `req.dest_dir`.
///
/// The request carries no credentials and no cookies. It only goes to http(s) addresses,
/// follows a limited number of redirects and never from https to http, gives up on a
/// server that stops answering, and stops once more has arrived than the link declared.
pub async fn fetch_e2ee_archive(
    fetch_url: &str,
    access: &FetchAccess,
    req: &E2eeDownload<'_>,
) -> Result<ReceivedArchive, StorageError> {
    let url = check_fetch_url(fetch_url, access.policy)?;
    let client = anonymous_client(access)?;
    // The path identifies the object; the query is a signature that changes with every
    // link for the same object.
    let cache_key = format!(
        "fetch\n{}\n{}",
        url.host_str().unwrap_or_default(),
        url.path()
    );
    receive_e2ee(&LinkSource { client, url }, &cache_key, req).await
}

/// [`fetch_e2ee_archive`] for an archive stored in parts: `part_urls` are the download
/// addresses of its parts, in order, and the ciphertext is their concatenation. Every
/// address is checked like a single one, before anything is requested.
pub async fn fetch_e2ee_archive_parts(
    part_urls: &[String],
    access: &FetchAccess,
    req: &E2eeDownload<'_>,
) -> Result<ReceivedArchive, StorageError> {
    let urls = part_urls
        .iter()
        .map(|url| check_fetch_url(url, access.policy))
        .collect::<Result<Vec<_>, _>>()?;
    let Some(first) = urls.first() else {
        return Err(StorageError::UnsafeUrl("the link names no parts".into()));
    };
    let cache_key = format!(
        "fetch-parts\n{}\n{}\n{}",
        first.host_str().unwrap_or_default(),
        first.path(),
        urls.len()
    );
    let client = anonymous_client(access)?;
    let parts = urls
        .into_iter()
        .map(|url| {
            let source: Box<dyn CiphertextSource> = Box::new(LinkSource {
                client: client.clone(),
                url,
            });
            (source, None)
        })
        .collect();
    let source = PartsSource::new(parts).with_read_ahead(
        req.temp_dir,
        PARTS_AHEAD,
        ciphertext_ceiling(req.total_bytes),
    );
    receive_e2ee(&source, &cache_key, req).await
}

/// The ciphertext behind an address from a share link.
struct LinkSource {
    client: Client,
    url: Url,
}

impl LinkSource {
    fn request(&self, range: Option<u64>) -> RequestBuilder {
        let request = self.client.get(self.url.clone());
        match range {
            Some(start) => request.header(header::RANGE, format!("bytes={start}-")),
            None => request,
        }
    }
}

#[async_trait]
impl CiphertextSource for LinkSource {
    async fn open(&self, from: u64) -> Result<Opened<'_>, StorageError> {
        // Nobody's credentials were involved: a refusal means the address is no longer good.
        Ok(ranged_get(
            |range| self.request(range),
            from,
            || StorageError::LinkExpired,
        )
        .await?
        .into())
    }

    /// Asks for the first byte only: the answer says how long the whole object is.
    async fn len(&self) -> Result<Option<u64>, StorageError> {
        let resp = self
            .client
            .get(self.url.clone())
            .header(header::RANGE, "bytes=0-0")
            .send()
            .await?;
        match resp.status() {
            StatusCode::PARTIAL_CONTENT => Ok(content_range(&resp).and_then(|(_, total)| total)),
            StatusCode::OK => Ok(resp.content_length()),
            StatusCode::NOT_FOUND => Err(StorageError::NotFound("the encrypted archive".into())),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::LinkExpired),
            _ => Err(status_error(resp).await),
        }
    }
}

fn anonymous_client(access: &FetchAccess) -> Result<Client, StorageError> {
    let policy = access.policy;
    let mut builder = client_builder(&access.net, Purpose::CloudDownload, &access.timeouts)
        .read_timeout(access.timeouts.read_idle)
        .redirect(download_redirects(policy));
    if !policy.allow_local_hosts {
        builder = builder.dns_resolver(Arc::new(PublicOnlyResolver));
    }
    Ok(builder.build()?)
}

/// What every client this crate builds has in common. The proxy comes from `net`.
pub(crate) fn client_builder(
    net: &NetEnv,
    purpose: Purpose,
    timeouts: &OpenListTimeouts,
) -> reqwest::ClientBuilder {
    net.http_client(purpose)
        .connect_timeout(timeouts.connect)
        // The address a request came from is nobody else's business: it holds the storage
        // path, or a signature.
        .referer(false)
}

/// Redirects a download may follow: a few, to http(s) only, never down from https to http,
/// and (unless `policy` allows local hosts) never to this machine.
pub(crate) fn download_redirects(policy: FetchPolicy) -> redirect::Policy {
    redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        let downgrade = attempt.url().scheme() == "http"
            && attempt.previous().last().map(Url::scheme) == Some("https");
        if downgrade || !matches!(attempt.url().scheme(), "http" | "https") {
            return attempt.error("refused a redirect away from https");
        }
        if !policy.allow_local_hosts && is_forbidden_fetch_host(attempt.url()) {
            return attempt.error("refused a redirect to this computer");
        }
        attempt.follow()
    })
}

/// Name resolution that never hands out this machine or a link-local address, so that a
/// public-looking name in a link (or in a redirect) cannot lead back here.
struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let allowed: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|addr| !is_forbidden_fetch_ip(addr.ip()))
                .collect();
            if allowed.is_empty() {
                return Err("the name resolves to this computer or a link-local address".into());
            }
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

/// Bytes of a download, possibly borrowing from the source they come from.
pub(crate) type PieceStream<'a> = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send + 'a>>;

/// [`RangedGet`], for a stream that may borrow from its source.
pub(crate) enum Opened<'a> {
    Body {
        offset: u64,
        total: Option<u64>,
        stream: PieceStream<'a>,
    },
    Complete,
}

impl From<RangedGet> for Opened<'_> {
    fn from(get: RangedGet) -> Self {
        match get {
            RangedGet::Body {
                offset,
                total,
                stream,
            } => Opened::Body {
                offset,
                total,
                stream,
            },
            RangedGet::Complete => Opened::Complete,
        }
    }
}

/// Where the ciphertext of one archive is downloaded from.
#[async_trait]
pub(crate) trait CiphertextSource: Send + Sync {
    /// The ciphertext from byte `from` on (0: all of it).
    async fn open(&self, from: u64) -> Result<Opened<'_>, StorageError>;

    /// How long the ciphertext is, if the server says, without downloading it.
    async fn len(&self) -> Result<Option<u64>, StorageError>;

    /// Bytes of the stream last opened that are already downloaded but not handed out yet
    /// (later parts fetched ahead, see `PartsSource::with_read_ahead`). They count as
    /// progress: they are not downloaded again.
    fn buffered_ahead(&self) -> u64 {
        0
    }
}

/// How often a download reports progress while its stream has nothing new (the part
/// streaming can be slower than the parts downloading ahead).
const AHEAD_REPORT_EVERY: std::time::Duration = std::time::Duration::from_millis(200);

/// A GET that continues a partial download from `from` (0: the whole object). `request`
/// builds the request, with the range start to ask for. A server that answers with another
/// range than asked for, or says "nothing after that" for an object of a different length,
/// is asked once more for the whole object: appending what it sent would corrupt the file.
/// `denied` is the error for a refusal (401/403).
pub(crate) async fn ranged_get(
    request: impl Fn(Option<u64>) -> RequestBuilder,
    from: u64,
    denied: impl Fn() -> StorageError,
) -> Result<RangedGet, StorageError> {
    let mut from = from;
    loop {
        let resp = request((from > 0).then_some(from)).send().await?;
        match resp.status() {
            StatusCode::OK => {
                let total = resp.content_length();
                return Ok(RangedGet::Body {
                    offset: 0,
                    total,
                    stream: body_stream(resp),
                });
            }
            StatusCode::PARTIAL_CONTENT if from > 0 => match content_range(&resp) {
                Some((start, total)) if start == from => {
                    return Ok(RangedGet::Body {
                        offset: from,
                        total,
                        stream: body_stream(resp),
                    })
                }
                _ => from = 0,
            },
            StatusCode::RANGE_NOT_SATISFIABLE if from > 0 => {
                // "Nothing after what you have" only means the file is complete if the
                // server says the object is exactly that long. Otherwise the partial file
                // belongs to something else, or is longer than the object.
                if unsatisfied_range_total(&resp) == Some(from) {
                    return Ok(RangedGet::Complete);
                }
                from = 0;
            }
            StatusCode::NOT_FOUND => {
                return Err(StorageError::NotFound("the encrypted archive".into()))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(denied()),
            _ => return Err(status_error(resp).await),
        }
    }
}

/// A response body as a [`crate::ByteStream`]. A failure keeps its `reqwest::Error`
/// inside, without the URL, so [`stream_error`] can recover it.
fn body_stream(resp: Response) -> crate::ByteStream {
    Box::pin(
        resp.bytes_stream()
            .map_err(|err| io::Error::other(err.without_url())),
    )
}

/// A failure of a download stream as the error it started as: a network error stays one
/// (and so keeps telling a timeout from a broken connection).
pub(crate) fn stream_error(err: io::Error) -> StorageError {
    let wraps = |inner: &(dyn std::error::Error + Send + Sync + 'static)| {
        inner.is::<reqwest::Error>() || inner.is::<StorageError>()
    };
    if !err.get_ref().is_some_and(wraps) {
        return StorageError::Io(err);
    }
    let Some(inner) = err.into_inner() else {
        return StorageError::Io(io::Error::other("the download failed"));
    };
    match inner.downcast::<reqwest::Error>() {
        Ok(network) => StorageError::Network(*network),
        Err(inner) => match inner.downcast::<StorageError>() {
            Ok(storage) => *storage,
            Err(_) => StorageError::Io(io::Error::other("the download failed")),
        },
    }
}

/// The most ciphertext an archive of `plain_bytes` can have.
pub(crate) fn ciphertext_ceiling(plain_bytes: u64) -> u64 {
    encrypted_len(plain_bytes, SMALLEST_CHUNK)
}

pub(crate) async fn receive_e2ee(
    source: &dyn CiphertextSource,
    cache_key: &str,
    req: &E2eeDownload<'_>,
) -> Result<ReceivedArchive, StorageError> {
    // Before any byte moves: a link with a broken key cannot succeed.
    let key = decode_key(req.key_b64)?;
    tokio::fs::create_dir_all(req.dest_dir).await?;
    tokio::fs::create_dir_all(req.temp_dir).await?;

    let ceiling = ciphertext_ceiling(req.total_bytes);
    let expected = encrypted_len(req.total_bytes, DEFAULT_CHUNK_SIZE);
    let part = PartFile::claim(req.temp_dir, req.share_id, cache_key);
    ensure_space(
        req.temp_dir,
        expected.saturating_sub(part.len()),
        "the download",
    )?;
    ensure_space(req.dest_dir, req.total_bytes, "the received file")?;

    // A partial download left by an earlier attempt is continued, but it is not trusted:
    // if what it leads to does not decrypt, it is thrown away and fetched once more in full.
    let mut may_be_stale = part.len() > 0;
    loop {
        let downloaded =
            download_to_part(source, &part.path, ceiling, expected, req.progress.as_ref()).await;
        if let Err(err) = downloaded {
            // More data than the link declares is not the start of a good download: keeping
            // it would only make the next attempt resume into the same refusal.
            if matches!(err, StorageError::ArchiveRejected(_)) {
                part.remove();
            }
            return Err(err);
        }
        match decrypt_and_place(&part.path, &key, req).await {
            Ok(received) => {
                part.remove();
                return Ok(received);
            }
            Err(err) => {
                // Damaged ciphertext and a refused archive stay bad however often they are
                // read again; anything else (a full disk, say) leaves the download usable.
                let bad_content = match &err {
                    StorageError::Crypto(cipher) => !matches!(cipher, CipherError::Io(_)),
                    StorageError::ArchiveRejected(_) => true,
                    _ => false,
                };
                if bad_content {
                    part.remove();
                }
                if may_be_stale && matches!(err, StorageError::Crypto(_)) && bad_content {
                    debug!("a resumed download did not decrypt; fetching it again in full");
                    may_be_stale = false;
                    continue;
                }
                return Err(err);
            }
        }
    }
}

/// Refuse to start what cannot fit, where the system says how much is free.
fn ensure_space(dir: &Path, needed: u64, what: &str) -> Result<(), StorageError> {
    match fs4::available_space(dir) {
        Ok(free) if free < needed.saturating_add(FREE_SPACE_RESERVE) => {
            Err(StorageError::Io(io::Error::new(
                io::ErrorKind::StorageFull,
                format!("not enough free disk space for {what}"),
            )))
        }
        _ => Ok(()),
    }
}

/// Partial downloads that some receive in this process is working on. Two receives of
/// the same link at once must not append to one file.
static PARTS_IN_USE: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// The file a download's ciphertext is collected in.
struct PartFile {
    path: PathBuf,
    /// The resumable file for this share and source: kept when a download breaks off, so
    /// the next attempt continues it. `false` when another receive already holds that one;
    /// this receive then works in a file of its own that never outlives it.
    resumable: bool,
}

impl PartFile {
    fn claim(temp_dir: &Path, share_id: Uuid, cache_key: &str) -> Self {
        let name = blake3_hex(format!("{share_id}\n{cache_key}").as_bytes());
        let path = temp_dir.join(format!("{name}.part"));
        let free = PARTS_IN_USE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.clone());
        if free {
            Self {
                path,
                resumable: true,
            }
        } else {
            Self {
                path: temp_dir.join(format!("{name}-{}.part", Uuid::new_v4().simple())),
                resumable: false,
            }
        }
    }

    fn len(&self) -> u64 {
        std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }

    fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if self.resumable {
            PARTS_IN_USE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.path);
        } else {
            self.remove();
        }
    }
}

/// Bring `part` up to the complete ciphertext, continuing from what it already holds.
/// Returns its length. Never writes more than `ceiling` bytes.
async fn download_to_part(
    source: &dyn CiphertextSource,
    part: &Path,
    ceiling: u64,
    expected: u64,
    progress: Option<&ProgressFn>,
) -> Result<u64, StorageError> {
    let mut existing = tokio::fs::metadata(part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if existing > ceiling {
        existing = 0;
    }

    let (offset, total, mut stream) = match source.open(existing).await? {
        Opened::Complete => return Ok(existing),
        Opened::Body {
            offset,
            total,
            stream,
        } => (offset, total, stream),
    };
    if total.is_some_and(|total| total > ceiling) {
        return Err(too_much_data());
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.create(true);
    if offset > 0 {
        options.append(true);
    } else {
        options.write(true).truncate(true);
    }
    let mut file = options.open(part).await?;

    let total = total.unwrap_or(expected);
    let mut written = offset;
    // Downloaded = what is in the file plus what later parts already hold. Reported on every
    // chunk, and also while the stream waits (the part streaming can be slower than the ones
    // downloading ahead), so parallel parts show as steady progress instead of a jump when
    // each one's turn comes. Never less than reported before.
    let mut shown = 0u64;
    let mut report = |written: u64| {
        let done = written.saturating_add(source.buffered_ahead()).max(shown);
        if done != shown {
            shown = done;
            if let Some(progress) = progress {
                progress(done, total.max(done));
            }
        }
    };
    let mut tick = tokio::time::interval(AHEAD_REPORT_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let copied: Result<(), StorageError> = async {
        loop {
            let chunk = tokio::select! {
                biased;
                chunk = stream.next() => chunk,
                _ = tick.tick() => {
                    report(written);
                    continue;
                }
            };
            let Some(chunk) = chunk else { break };
            let bytes = chunk.map_err(stream_error)?;
            written += bytes.len() as u64;
            if written > ceiling {
                return Err(too_much_data());
            }
            file.write_all(&bytes).await?;
            report(written);
        }
        Ok(())
    }
    .await;
    // Also when the download broke off: what arrived is what the next attempt resumes.
    let flushed = file.flush().await;
    copied?;
    flushed?;
    Ok(written)
}

pub(crate) fn too_much_data() -> StorageError {
    StorageError::ArchiveRejected("the server sent more data than the link declares".into())
}

/// `(start, total)` of a `Content-Range: bytes START-END/TOTAL` header.
fn content_range(resp: &Response) -> Option<(u64, Option<u64>)> {
    let value = resp.headers().get(header::CONTENT_RANGE)?.to_str().ok()?;
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (start, _end) = range.split_once('-')?;
    Some((start.trim().parse().ok()?, total.trim().parse().ok()))
}

/// The object's length from the `Content-Range: bytes */TOTAL` of a 416 answer.
fn unsatisfied_range_total(resp: &Response) -> Option<u64> {
    let value = resp.headers().get(header::CONTENT_RANGE)?.to_str().ok()?;
    value.trim().strip_prefix("bytes */")?.trim().parse().ok()
}

/// An HTTP error answer as an error value. The body is cut short: it can be a whole page,
/// and from a server named in a link it can be endless, so no more of it is read than the
/// message uses.
pub(crate) async fn status_error(mut resp: Response) -> StorageError {
    const MAX_BODY_BYTES: usize = 4096;
    let status = resp.status().as_u16();
    let mut body = Vec::new();
    while body.len() < MAX_BODY_BYTES {
        match resp.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            _ => break,
        }
    }
    body.truncate(MAX_BODY_BYTES);
    let message: String = String::from_utf8_lossy(&body)
        .trim()
        .chars()
        .take(200)
        .collect();
    StorageError::HttpStatus { status, message }
}

/// Removes a temporary file when dropped, unless it was moved into place first.
pub(crate) struct TempPath {
    path: PathBuf,
    keep: bool,
}

impl TempPath {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, keep: false }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The file is no longer at this path (it was renamed), so there is nothing to remove.
    fn moved(mut self) {
        self.keep = true;
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Sets its flag when dropped: how a blocking job learns that nobody waits for it any more.
pub(crate) struct CancelOnDrop(pub(crate) Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Decrypt the complete ciphertext in `part` and put the result into the destination
/// folder. The plaintext is written under a temporary name inside that folder and only gets
/// a real name once the whole stream has authenticated; if anything fails, it is removed.
async fn decrypt_and_place(
    part: &Path,
    key: &[u8; 32],
    req: &E2eeDownload<'_>,
) -> Result<ReceivedArchive, StorageError> {
    let file_name = sanitize_leaf_name(req.file_name);
    let plain = TempPath::new(temp_sibling(&req.dest_dir.join(&file_name)));

    let encrypted = tokio::fs::File::open(part).await?;
    let out = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(plain.path())
        .await?;
    let bytes = decrypt_stream(BufReader::new(encrypted), BufWriter::new(out), key).await?;

    let dest_dir = req.dest_dir.to_path_buf();
    if req.is_zip {
        let limits = req.limits;
        let zip_path = plain.path().to_path_buf();
        let cancel = Arc::new(AtomicBool::new(false));
        // If this future is dropped while the archive is being unpacked, the job stops and
        // removes what it unpacked instead of finishing a download nobody asked for.
        let _stop_when_dropped = CancelOnDrop(cancel.clone());
        let paths = tokio::task::spawn_blocking(move || {
            extract_zip_cancellable(&zip_path, &dest_dir, &limits, &cancel)
        })
        .await
        .map_err(|err| StorageError::Zip(err.to_string()))??;
        let bytes = paths
            .iter()
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.len())
            .sum();
        Ok(ReceivedArchive { paths, bytes })
    } else {
        let temp = plain.path().to_path_buf();
        let placed = tokio::task::spawn_blocking(move || place_file(&temp, &dest_dir, &file_name))
            .await
            .map_err(|err| StorageError::Zip(err.to_string()))??;
        plain.moved();
        Ok(ReceivedArchive {
            paths: vec![placed],
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    #[test]
    fn the_ceiling_follows_the_declared_size() {
        // An empty file is still a header and one empty chunk.
        assert_eq!(ciphertext_ceiling(0), 46);
        // What Lightning itself produces always fits.
        for plain in [1u64, 65_535, 65_536, 65_537, 10 * 1024 * 1024] {
            assert!(encrypted_len(plain, DEFAULT_CHUNK_SIZE) <= ciphertext_ceiling(plain));
        }
        // And the allowance stays a small fraction of the declared size.
        let plain = 1024 * 1024 * 1024;
        assert!(ciphertext_ceiling(plain) < plain + plain / 40);
    }

    /// A part held back by the server, for the test below: one chunk, then nothing until
    /// `release` is notified, then the rest.
    struct HeldPart {
        bytes: Vec<u8>,
        first: usize,
        release: Arc<tokio::sync::Notify>,
    }

    /// A part that is all there at once.
    struct ReadyPart(Vec<u8>);

    #[async_trait]
    impl CiphertextSource for HeldPart {
        async fn open(&self, from: u64) -> Result<Opened<'_>, StorageError> {
            assert_eq!(from, 0);
            let head = Bytes::copy_from_slice(&self.bytes[..self.first]);
            let tail = Bytes::copy_from_slice(&self.bytes[self.first..]);
            let release = self.release.clone();
            let stream = futures::stream::once(async move { Ok(head) }).chain(
                futures::stream::once(async move {
                    release.notified().await;
                    Ok(tail)
                }),
            );
            Ok(Opened::Body {
                offset: 0,
                total: Some(self.bytes.len() as u64),
                stream: Box::pin(stream),
            })
        }
        async fn len(&self) -> Result<Option<u64>, StorageError> {
            Ok(Some(self.bytes.len() as u64))
        }
    }

    #[async_trait]
    impl CiphertextSource for ReadyPart {
        async fn open(&self, from: u64) -> Result<Opened<'_>, StorageError> {
            let bytes = Bytes::copy_from_slice(&self.0[from as usize..]);
            Ok(Opened::Body {
                offset: from,
                total: Some(self.0.len() as u64),
                stream: Box::pin(futures::stream::once(async move { Ok(bytes) })),
            })
        }
        async fn len(&self) -> Result<Option<u64>, StorageError> {
            Ok(Some(self.0.len() as u64))
        }
    }

    /// Parts downloaded ahead count as progress while the part before them is still
    /// streaming, instead of all at once when their turn comes; the count never goes back.
    #[tokio::test]
    async fn parts_downloaded_ahead_count_as_progress_right_away() {
        let release = Arc::new(tokio::sync::Notify::new());
        let held = HeldPart {
            bytes: vec![1; 4000],
            first: 1000,
            release: release.clone(),
        };
        let parts: Vec<(Box<dyn CiphertextSource>, Option<u64>)> = vec![
            (Box::new(held), Some(4000)),
            (Box::new(ReadyPart(vec![2; 3000])), Some(3000)),
            (Box::new(ReadyPart(vec![3; 2000])), Some(2000)),
            (Box::new(ReadyPart(vec![4; 1000])), Some(1000)),
        ];
        let dir = tempfile::tempdir().unwrap();
        let source = PartsSource::new(parts).with_read_ahead(dir.path(), PARTS_AHEAD, 1 << 20);
        let reports = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
        let seen = reports.clone();
        let progress: ProgressFn = Arc::new(move |done, total| {
            seen.lock().unwrap().push((done, total));
        });
        let part = dir.path().join("archive.part");

        let watch = async {
            // The first chunk of part 0 and all of parts 1 to 3, while part 0 is held back.
            let ahead = 1000 + 3000 + 2000 + 1000;
            tokio::time::timeout(Duration::from_secs(10), async {
                while !reports
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|&(done, _)| done == ahead)
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the parts downloaded ahead were not counted while part 0 was held back");
            release.notify_one();
        };
        let (written, ()) = tokio::join!(
            download_to_part(&source, &part, 1 << 20, 10_000, Some(&progress)),
            watch
        );
        assert_eq!(written.unwrap(), 10_000);
        assert_eq!(std::fs::metadata(&part).unwrap().len(), 10_000);
        let reports = reports.lock().unwrap();
        assert_eq!(reports.last(), Some(&(10_000, 10_000)));
        for pair in reports.windows(2) {
            assert!(pair[0].0 < pair[1].0, "{reports:?}");
        }
    }

    #[test]
    fn a_second_receive_of_one_share_gets_a_file_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let share = Uuid::new_v4();
        let first = PartFile::claim(dir.path(), share, "dav\nx");
        let second = PartFile::claim(dir.path(), share, "dav\nx");
        let other_source = PartFile::claim(dir.path(), share, "fetch\nhost\n/x");
        assert!(first.resumable && !second.resumable && other_source.resumable);
        assert_ne!(first.path, second.path);
        assert_ne!(first.path, other_source.path);

        // The private file never outlives its receive; the shared one is kept to resume.
        std::fs::write(&first.path, b"partial").unwrap();
        std::fs::write(&second.path, b"partial").unwrap();
        let (first_path, second_path) = (first.path.clone(), second.path.clone());
        drop(second);
        drop(first);
        assert!(first_path.exists());
        assert!(!second_path.exists());

        // And once released it can be claimed again.
        assert!(PartFile::claim(dir.path(), share, "dav\nx").resumable);
    }
}
