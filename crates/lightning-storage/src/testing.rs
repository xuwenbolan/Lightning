//! An in-process stand-in for an OpenList server, for tests in this crate and (behind the
//! `testing` feature) in the crates above it.
//!
//! It speaks as much WebDAV and OpenList API as the backend uses: folders that have to be
//! created before a file can be put into them, basic authentication, ranged downloads, the
//! login / `me` / `fs/get` calls that produce a signed link, and the `/d/` path such a link
//! points at. Each test switches on the misbehaviour it is about with [`MockOpenList::set`].

use crate::endpoint::percent_decode;
use crate::OpenListConfig;
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, Method, Request, Response, StatusCode};
use axum::routing::any;
use futures::StreamExt;
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::net::TcpListener;

pub const MOCK_USER: &str = "lightning";
pub const MOCK_PASSWORD: &str = "pw";
/// `Basic` plus base64 of `lightning:pw`: the only WebDAV credentials the mock accepts.
const MOCK_BASIC_AUTH: &str = "Basic bGlnaHRuaW5nOnB3";
/// The token the mock API hands out at login.
pub const MOCK_JWT: &str = "jwt-for-lightning";
/// The signature the mock puts on every direct link. Has characters that need escaping.
pub const MOCK_SIGN: &str = "AbC-_x=:0";
/// Where the mock account's files live in the server's global tree (`/api/me`).
pub const MOCK_BASE_PATH: &str = "/gdrive-c/lightning";

/// One request the mock received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    pub method: String,
    /// The decoded path, without the query.
    pub path: String,
    pub authorization: Option<String>,
    pub range: Option<String>,
    /// The request body, for requests whose body the mock reads as a whole (the API).
    pub body: String,
}

/// What the mock does wrong on purpose. Everything is off by default.
#[derive(Debug, Default, Clone)]
pub struct Misbehaviour {
    /// Accept requests and never answer them.
    pub stall: bool,
    /// Accept uploads and never read their body.
    pub stall_uploads: bool,
    /// Like `stall_uploads`, but only for uploads after the first this many.
    pub stall_uploads_after: Option<usize>,
    /// Read this many uploads in full, then answer them with a server error (503).
    pub fail_puts: usize,
    /// Take every upload's body at no more than this many bytes per second, as a server
    /// (or the path to it) that limits each connection does.
    pub put_bytes_per_sec: Option<u64>,
    /// Count what uploads send but keep none of it (stored objects are empty, `PROPFIND`
    /// reports the size that was sent): for measuring the client's own memory.
    pub discard_uploads: bool,
    /// Answer this many DELETE requests with a server error before deleting again.
    pub fail_deletes: usize,
    /// Answer DELETE with success without deleting anything.
    pub pretend_to_delete: bool,
    /// Keep only this many bytes of every upload, and still answer "created".
    pub truncate_uploads_to: Option<usize>,
    /// Refuse API logins (as for an account that may only use WebDAV).
    pub refuse_api_login: bool,
    /// Answer every WebDAV and API request with a redirect to the same path under this
    /// address (`http://127.0.0.1:1234`).
    pub redirect_to: Option<String>,
    /// The status code for that redirect (307 when unset).
    pub redirect_status: Option<u16>,
    /// Answer `/d/` downloads with a redirect to this full address.
    pub redirect_downloads_to: Option<String>,
    /// Refuse `/d/` downloads as if the signature had expired.
    pub expire_signatures: bool,
    /// Ignore `Range` and always send the whole object.
    pub ignore_ranges: bool,
    /// Send this many extra bytes after every `/d/` download.
    pub pad_downloads_with: usize,
    /// Send whole-object downloads in pieces without a `Content-Length`, so that only the
    /// bytes themselves tell the receiver how much is coming.
    pub hide_download_length: bool,
    /// Refuse `/d/` downloads with a server error whose body never ends.
    pub endless_error_body: bool,
    /// Send each `/d/` download at most this fast (per connection), so that downloads
    /// running at the same time really overlap.
    pub get_bytes_per_sec: Option<u64>,
}

struct MockState {
    /// Uploads being received right now, the most at once so far, and all so far.
    puts_now: AtomicUsize,
    puts_most: AtomicUsize,
    puts_seen: AtomicUsize,
    /// `/d/` downloads being sent right now (with `get_bytes_per_sec`), and the most at once.
    gets_now: AtomicUsize,
    gets_most: AtomicUsize,
    /// Sizes of uploads whose bytes were discarded.
    discarded: Mutex<BTreeMap<String, usize>>,
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    dirs: Mutex<BTreeSet<String>>,
    requests: Mutex<Vec<RecordedRequest>>,
    misbehaviour: Mutex<Misbehaviour>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running mock server. It stops when this is dropped.
pub struct MockOpenList {
    pub addr: SocketAddr,
    state: Arc<MockState>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for MockOpenList {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl MockOpenList {
    pub async fn start() -> Self {
        let state = Arc::new(MockState {
            puts_now: AtomicUsize::new(0),
            puts_most: AtomicUsize::new(0),
            puts_seen: AtomicUsize::new(0),
            gets_now: AtomicUsize::new(0),
            gets_most: AtomicUsize::new(0),
            discarded: Mutex::default(),
            files: Mutex::default(),
            dirs: Mutex::default(),
            requests: Mutex::default(),
            misbehaviour: Mutex::default(),
        });
        let app = axum::Router::new()
            .route("/dav", any(dav_entry))
            .route("/dav/", any(dav_entry))
            .route("/dav/{*path}", any(dav_entry))
            .fallback(other_entry)
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            addr,
            state,
            server,
        }
    }

    /// `http://127.0.0.1:PORT`
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Settings that reach this server with the account it accepts.
    pub fn config(&self) -> OpenListConfig {
        OpenListConfig {
            endpoint_url: format!("{}/dav", self.base_url()),
            username: MOCK_USER.into(),
            password: MOCK_PASSWORD.into(),
            base_dir: "lightning-drop".into(),
            ..Default::default()
        }
    }

    /// Change how the server misbehaves from now on.
    pub fn set(&self, change: impl FnOnce(&mut Misbehaviour)) {
        change(&mut lock(&self.state.misbehaviour));
    }

    /// A stored object by its path below the WebDAV root (`lightning-drop/<id>.lenc`).
    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        lock(&self.state.files).get(path).cloned()
    }

    /// Store (or replace) an object, creating its folders.
    pub fn put_file(&self, path: &str, data: Vec<u8>) {
        let mut dirs = lock(&self.state.dirs);
        let mut at = 0;
        while let Some(slash) = path[at..].find('/') {
            dirs.insert(path[..at + slash].to_owned());
            at += slash + 1;
        }
        lock(&self.state.files).insert(path.to_owned(), data);
    }

    /// Paths of every stored object, sorted.
    pub fn file_paths(&self) -> Vec<String> {
        lock(&self.state.files).keys().cloned().collect()
    }

    /// Paths of every folder, sorted.
    pub fn dir_paths(&self) -> Vec<String> {
        lock(&self.state.dirs).iter().cloned().collect()
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        lock(&self.state.requests).clone()
    }

    /// How many requests with `method` arrived so far.
    pub fn count(&self, method: &str) -> usize {
        lock(&self.state.requests)
            .iter()
            .filter(|r| r.method == method)
            .count()
    }

    /// The most `/d/` downloads sent at the same time (counted with `get_bytes_per_sec`).
    pub fn most_concurrent_downloads(&self) -> usize {
        self.state.gets_most.load(Ordering::Relaxed)
    }

    /// The most uploads that were being received at the same time.
    pub fn most_concurrent_uploads(&self) -> usize {
        self.state.puts_most.load(Ordering::Relaxed)
    }

    pub fn forget_requests(&self) {
        lock(&self.state.requests).clear();
    }
}

/// Counts an upload as over when it is, however its handler ends.
struct PutDone<'a>(&'a AtomicUsize);

impl Drop for PutDone<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

type Reply = Response<Body>;

/// Counts a download as running until its body is dropped.
struct GetDone(Arc<MockState>);

impl Drop for GetDone {
    fn drop(&mut self) {
        self.0.gets_now.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `answer` with its body sent at `rate` bytes a second.
async fn throttled(state: Arc<MockState>, answer: Reply, rate: u64) -> Reply {
    let (parts, body) = answer.into_parts();
    let data = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default();
    let now = state.gets_now.fetch_add(1, Ordering::Relaxed) + 1;
    state.gets_most.fetch_max(now, Ordering::Relaxed);
    let done = GetDone(state);
    const PIECE: usize = 16 * 1024;
    let pause = Duration::from_secs_f64(PIECE as f64 / rate.max(1) as f64);
    let pieces =
        futures::stream::unfold((data, 0usize, done), move |(data, at, done)| async move {
            if at >= data.len() {
                return None;
            }
            tokio::time::sleep(pause).await;
            let end = (at + PIECE).min(data.len());
            let piece = data.slice(at..end);
            Some((Ok::<_, std::io::Error>(piece), (data, end, done)))
        });
    Response::from_parts(parts, Body::from_stream(pieces))
}

fn reply(status: StatusCode) -> Reply {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}

fn reply_with(status: StatusCode, body: impl Into<Body>) -> Reply {
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    response
}

fn json(value: serde_json::Value) -> Reply {
    let mut response = Response::new(Body::from(value.to_string()));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

fn header_text(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// What both entry points do before looking at the request: record it, and misbehave.
/// Returns the answer when the misbehaviour already decides it.
async fn intercept(
    state: &MockState,
    method: &Method,
    raw_path: &str,
    path: &str,
    headers: &HeaderMap,
    body: String,
) -> Result<Misbehaviour, Reply> {
    lock(&state.requests).push(RecordedRequest {
        method: method.to_string(),
        path: path.to_owned(),
        authorization: header_text(headers, header::AUTHORIZATION),
        range: header_text(headers, header::RANGE),
        body,
    });
    let misbehaviour = lock(&state.misbehaviour).clone();
    if misbehaviour.stall {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
    if let (Some(target), false) = (&misbehaviour.redirect_to, path.starts_with("/d/")) {
        let status = misbehaviour
            .redirect_status
            .and_then(|code| StatusCode::from_u16(code).ok())
            .unwrap_or(StatusCode::TEMPORARY_REDIRECT);
        let mut response = reply(status);
        if let Ok(location) = format!("{target}{raw_path}").parse() {
            response.headers_mut().insert(header::LOCATION, location);
        }
        return Err(response);
    }
    Ok(misbehaviour)
}

/// Everything under `/dav`. The body is left unread until the request is known to be an
/// upload that will be accepted.
async fn dav_entry(State(state): State<Arc<MockState>>, request: Request<Body>) -> Reply {
    let method = request.method().clone();
    let raw_path = request.uri().path().to_owned();
    let path = percent_decode(&raw_path).unwrap_or_else(|| raw_path.clone());
    let headers = request.headers().clone();
    let misbehaviour =
        match intercept(&state, &method, &raw_path, &path, &headers, String::new()).await {
            Ok(misbehaviour) => misbehaviour,
            Err(answer) => return answer,
        };
    let put_number = if method == Method::PUT {
        state.puts_seen.fetch_add(1, Ordering::Relaxed)
    } else {
        0
    };
    let stall_this = misbehaviour.stall_uploads
        || misbehaviour
            .stall_uploads_after
            .is_some_and(|after| put_number >= after);
    if stall_this && method == Method::PUT {
        // Holding the request keeps the connection open without reading the body.
        let _held = request;
        tokio::time::sleep(Duration::from_secs(3600)).await;
        return reply(StatusCode::GATEWAY_TIMEOUT);
    }
    if header_text(&headers, header::AUTHORIZATION).as_deref() != Some(MOCK_BASIC_AUTH) {
        return reply(StatusCode::UNAUTHORIZED);
    }
    let rel = path
        .strip_prefix("/dav")
        .unwrap_or(&path)
        .trim_matches('/')
        .to_owned();
    dav(
        &state,
        &misbehaviour,
        &method,
        &rel,
        &headers,
        request.into_body(),
    )
    .await
}

/// The API and the `/d/` download path.
async fn other_entry(State(state): State<Arc<MockState>>, request: Request<Body>) -> Reply {
    let method = request.method().clone();
    let raw_path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or_default().to_owned();
    let path = percent_decode(&raw_path).unwrap_or_else(|| raw_path.clone());
    let headers = request.headers().clone();
    let body = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let body_text = String::from_utf8_lossy(&body).into_owned();
    let misbehaviour = match intercept(&state, &method, &raw_path, &path, &headers, body_text).await
    {
        Ok(misbehaviour) => misbehaviour,
        Err(answer) => return answer,
    };
    if path.starts_with("/api/") {
        api(&state, &misbehaviour, &path, &headers, &body)
    } else if path.starts_with("/d/") {
        let answer = download(&state, &misbehaviour, &path, &query, &headers);
        match misbehaviour.get_bytes_per_sec {
            Some(rate) => throttled(state.clone(), answer, rate).await,
            None => answer,
        }
    } else {
        reply(StatusCode::NOT_FOUND)
    }
}

async fn dav(
    state: &MockState,
    misbehaviour: &Misbehaviour,
    method: &Method,
    rel: &str,
    headers: &HeaderMap,
    body: Body,
) -> Reply {
    let parent = rel.rsplit_once('/').map(|(parent, _)| parent.to_owned());
    let parent_exists = match &parent {
        Some(parent) => lock(&state.dirs).contains(parent),
        None => true,
    };
    let is_dir = rel.is_empty() || lock(&state.dirs).contains(rel);
    let file_len = lock(&state.files)
        .get(rel)
        .map(Vec::len)
        .map(|len| lock(&state.discarded).get(rel).copied().unwrap_or(len));

    match method.as_str() {
        "PROPFIND" if is_dir && headers.get("depth").is_some_and(|depth| depth == "1") => {
            reply_with(StatusCode::MULTI_STATUS, listing(state, rel))
        }
        "PROPFIND" => match (is_dir, file_len) {
            (true, _) => reply_with(
                StatusCode::MULTI_STATUS,
                "<?xml version=\"1.0\"?><D:multistatus xmlns:D=\"DAV:\"><D:response>\
                 <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype>\
                 </D:prop></D:propstat></D:response></D:multistatus>",
            ),
            (false, Some(len)) => reply_with(
                StatusCode::MULTI_STATUS,
                format!(
                    "<?xml version=\"1.0\"?><D:multistatus xmlns:D=\"DAV:\"><D:response>\
                     <D:propstat><D:prop><D:resourcetype/>\
                     <D:getcontentlength>{len}</D:getcontentlength>\
                     </D:prop></D:propstat></D:response></D:multistatus>"
                ),
            ),
            (false, None) => reply(StatusCode::NOT_FOUND),
        },
        "MKCOL" => {
            if is_dir || file_len.is_some() {
                reply(StatusCode::METHOD_NOT_ALLOWED)
            } else if !parent_exists {
                reply(StatusCode::CONFLICT)
            } else {
                lock(&state.dirs).insert(rel.to_owned());
                reply(StatusCode::CREATED)
            }
        }
        "PUT" => {
            if !parent_exists || is_dir {
                return reply(StatusCode::CONFLICT);
            }
            let now = state.puts_now.fetch_add(1, Ordering::Relaxed) + 1;
            state.puts_most.fetch_max(now, Ordering::Relaxed);
            let _done = PutDone(&state.puts_now);
            let mut data = Vec::new();
            let mut sent = 0usize;
            let mut stream = body.into_data_stream();
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(bytes) => {
                        if misbehaviour.discard_uploads {
                            sent += bytes.len();
                        } else {
                            data.extend_from_slice(&bytes);
                        }
                        if let Some(rate) = misbehaviour.put_bytes_per_sec {
                            let secs = bytes.len() as f64 / rate.max(1) as f64;
                            tokio::time::sleep(Duration::from_secs_f64(secs)).await;
                        }
                    }
                    // The client gave up: nothing is stored, as on a real server.
                    Err(_) => return reply(StatusCode::BAD_REQUEST),
                }
            }
            {
                let mut misbehaviour = lock(&state.misbehaviour);
                if misbehaviour.fail_puts > 0 {
                    misbehaviour.fail_puts -= 1;
                    return reply(StatusCode::SERVICE_UNAVAILABLE);
                }
            }
            if let Some(keep) = misbehaviour.truncate_uploads_to {
                data.truncate(keep);
            }
            if misbehaviour.discard_uploads {
                lock(&state.discarded).insert(rel.to_owned(), sent);
            } else {
                lock(&state.discarded).remove(rel);
            }
            lock(&state.files).insert(rel.to_owned(), data);
            reply(StatusCode::CREATED)
        }
        "GET" => match lock(&state.files).get(rel) {
            Some(data) => serve(data, headers, misbehaviour, 0),
            None => reply(StatusCode::NOT_FOUND),
        },
        "DELETE" => {
            {
                let mut misbehaviour = lock(&state.misbehaviour);
                if misbehaviour.fail_deletes > 0 {
                    misbehaviour.fail_deletes -= 1;
                    return reply(StatusCode::INTERNAL_SERVER_ERROR);
                }
            }
            if !is_dir && file_len.is_none() {
                return reply(StatusCode::NOT_FOUND);
            }
            if !misbehaviour.pretend_to_delete {
                let below = format!("{rel}/");
                lock(&state.files).retain(|path, _| path != rel && !path.starts_with(&below));
                lock(&state.dirs).retain(|path| path != rel && !path.starts_with(&below));
            }
            reply(StatusCode::NO_CONTENT)
        }
        _ => reply(StatusCode::METHOD_NOT_ALLOWED),
    }
}

/// A `Depth: 1` answer for the folder `rel`: the folder itself, then what is directly in it,
/// with percent-encoded absolute paths as `href`s (as Apache and OpenList write them).
fn listing(state: &MockState, rel: &str) -> String {
    let href = |path: &str, dir: bool| {
        let mut url = url::Url::parse("http://mock/dav").expect("a valid url");
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.extend(path.split('/').filter(|s| !s.is_empty()));
            if dir {
                segments.push("");
            }
        }
        url.path().to_owned()
    };
    let inside = |path: &str| match path.rsplit_once('/') {
        Some((parent, _)) => parent == rel,
        None => rel.is_empty(),
    };
    let mut out = String::from("<?xml version=\"1.0\"?><D:multistatus xmlns:D=\"DAV:\">");
    let dir_entry = |path: &str| {
        format!(
            "<D:response><D:href>{}</D:href><D:propstat><D:prop><D:resourcetype>\
             <D:collection/></D:resourcetype></D:prop></D:propstat></D:response>",
            href(path, true)
        )
    };
    out.push_str(&dir_entry(rel));
    for dir in lock(&state.dirs).iter().filter(|d| inside(d)) {
        out.push_str(&dir_entry(dir));
    }
    for (path, data) in lock(&state.files).iter().filter(|(p, _)| inside(p)) {
        out.push_str(&format!(
            "<D:response><D:href>{}</D:href><D:propstat><D:prop><D:resourcetype/>\
             <D:getcontentlength>{}</D:getcontentlength></D:prop></D:propstat></D:response>",
            href(path, false),
            data.len()
        ));
    }
    out.push_str("</D:multistatus>");
    out
}

/// Send `data`, honouring `Range: bytes=N-` the way a real server does.
fn serve(data: &[u8], headers: &HeaderMap, misbehaviour: &Misbehaviour, padding: usize) -> Reply {
    let start = header_text(headers, header::RANGE)
        .filter(|_| !misbehaviour.ignore_ranges)
        .and_then(|range| {
            range
                .strip_prefix("bytes=")?
                .strip_suffix('-')?
                .parse::<usize>()
                .ok()
        });
    let mut body = match start {
        Some(start) if start >= data.len() => {
            let mut response = reply(StatusCode::RANGE_NOT_SATISFIABLE);
            if let Ok(value) = format!("bytes */{}", data.len()).parse() {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
            return response;
        }
        Some(start) => {
            let mut response = reply_with(StatusCode::PARTIAL_CONTENT, data[start..].to_vec());
            let range = format!("bytes {start}-{}/{}", data.len() - 1, data.len());
            if let Ok(value) = range.parse() {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
            return response;
        }
        None => data.to_vec(),
    };
    body.extend(std::iter::repeat_n(0u8, padding));
    if misbehaviour.hide_download_length {
        let pieces: Vec<Result<Vec<u8>, std::io::Error>> =
            body.chunks(16 * 1024).map(|c| Ok(c.to_vec())).collect();
        return reply_with(
            StatusCode::OK,
            Body::from_stream(futures::stream::iter(pieces)),
        );
    }
    reply_with(StatusCode::OK, body)
}

fn api(
    state: &MockState,
    misbehaviour: &Misbehaviour,
    path: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Reply {
    let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let unauthorized =
        || json(serde_json::json!({"code": 401, "message": "unauthorized", "data": null}));
    let authorized = header_text(headers, header::AUTHORIZATION).as_deref() == Some(MOCK_JWT);
    match path {
        "/api/auth/login" => {
            let accepted = body["username"] == MOCK_USER
                && body["password"] == MOCK_PASSWORD
                && !misbehaviour.refuse_api_login;
            if accepted {
                json(serde_json::json!({
                    "code": 200, "message": "success", "data": {"token": MOCK_JWT}
                }))
            } else {
                json(serde_json::json!({
                    "code": 400, "message": "password is incorrect", "data": null
                }))
            }
        }
        "/api/me" if authorized => json(serde_json::json!({
            "code": 200, "message": "success", "data": {"base_path": MOCK_BASE_PATH}
        })),
        "/api/fs/get" if authorized => {
            let wanted = body["path"].as_str().unwrap_or_default().trim_matches('/');
            match lock(&state.files).get(wanted) {
                Some(data) => json(serde_json::json!({
                    "code": 200,
                    "message": "success",
                    "data": {"name": "x", "size": data.len(), "sign": MOCK_SIGN}
                })),
                None => json(serde_json::json!({
                    "code": 500, "message": "object not found", "data": null
                })),
            }
        }
        "/api/me" | "/api/fs/get" => unauthorized(),
        _ => reply(StatusCode::NOT_FOUND),
    }
}

/// `/d/<base path>/<path below the WebDAV root>?sign=...`: what a direct link points at.
fn download(
    state: &MockState,
    misbehaviour: &Misbehaviour,
    path: &str,
    query: &str,
    headers: &HeaderMap,
) -> Reply {
    if misbehaviour.endless_error_body {
        let page = futures::stream::repeat_with(|| Ok::<_, std::io::Error>(vec![b'x'; 16 * 1024]));
        return reply_with(StatusCode::INTERNAL_SERVER_ERROR, Body::from_stream(page));
    }
    if let Some(target) = &misbehaviour.redirect_downloads_to {
        let mut response = reply(StatusCode::FOUND);
        if let Ok(location) = target.parse() {
            response.headers_mut().insert(header::LOCATION, location);
        }
        return response;
    }
    let signed = url::form_urlencoded::parse(query.as_bytes())
        .any(|(key, value)| key == "sign" && value == MOCK_SIGN);
    if !signed || misbehaviour.expire_signatures {
        return reply(StatusCode::UNAUTHORIZED);
    }
    let prefix = format!("/d{MOCK_BASE_PATH}/");
    let Some(rel) = path.strip_prefix(&prefix) else {
        return reply(StatusCode::NOT_FOUND);
    };
    match lock(&state.files).get(rel) {
        Some(data) => serve(data, headers, misbehaviour, misbehaviour.pad_downloads_with),
        None => reply(StatusCode::NOT_FOUND),
    }
}
