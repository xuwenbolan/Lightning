use crate::{extract_zip_safely, pack_paths_to_zip, StorageBackend, StorageError, UploadReceipt};
use async_trait::async_trait;
use futures::StreamExt;
use lightning_crypto::{
    decode_key, decrypt_stream, encode_key, encrypt_stream, generate_key, DEFAULT_CHUNK_SIZE,
};
use lightning_proto::{ArchiveEncryption, LightningTicket, SyncClipboardProfileJson};
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use tracing::{debug, info};
use uuid::Uuid;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenListConfig {
    /// WebDAV endpoint URL, e.g. `https://alist.example.com/dav`
    pub endpoint_url: String,
    pub username: String,
    pub password: String,
    /// Subdirectory under WebDAV root used for Lightning drops, e.g. `lightning-drop`
    pub base_dir: String,
    /// Optional OpenList site URL used for API calls and `/d/` direct links
    /// (e.g. `https://alist.example.com`). Defaults to `endpoint_url` with the trailing
    /// `/dav` removed. A trailing `/d` (old meaning of this field) is tolerated.
    pub public_base_url: Option<String>,
    /// Optional HTTP/HTTPS/SOCKS5 proxy URL.
    pub proxy_url: Option<String>,
}

impl OpenListConfig {
    pub fn is_configured(&self) -> bool {
        !self.endpoint_url.trim().is_empty()
    }
}

#[derive(Clone)]
pub struct OpenListWebDavBackend {
    client: Client,
    endpoint: String,
    username: String,
    password: String,
    base_dir: String,
    /// OpenList site root (no trailing slash), e.g. `https://alist.example.com`.
    site_url: String,
}

#[derive(Deserialize)]
struct ApiResp<T> {
    code: u16,
    #[serde(default)]
    message: String,
    data: Option<T>,
}

#[derive(Deserialize)]
struct LoginData {
    token: String,
}

#[derive(Deserialize)]
struct MeData {
    #[serde(default)]
    base_path: String,
}

#[derive(Deserialize)]
struct FsGetData {
    #[serde(default)]
    sign: String,
}

impl OpenListWebDavBackend {
    pub fn new(cfg: &OpenListConfig) -> Result<Self, StorageError> {
        if !cfg.is_configured() {
            return Err(StorageError::NotConfigured);
        }
        let endpoint = cfg.endpoint_url.trim().trim_end_matches('/').to_string();
        url::Url::parse(&endpoint).map_err(|e| StorageError::InvalidUrl(e.to_string()))?;

        let mut builder = Client::builder().user_agent("Lightning/0.1.0");
        if let Some(ref proxy_str) = cfg.proxy_url {
            if !proxy_str.trim().is_empty() {
                let proxy = reqwest::Proxy::all(proxy_str.trim())?;
                builder = builder.proxy(proxy);
            }
        }
        let client = builder.build()?;

        let base_dir = cfg.base_dir.trim().trim_matches('/').to_string();
        let site_url = match cfg
            .public_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => {
                let s = s.trim_end_matches('/');
                s.strip_suffix("/d").unwrap_or(s).to_string()
            }
            None => endpoint
                .strip_suffix("/dav")
                .unwrap_or(&endpoint)
                .to_string(),
        };
        url::Url::parse(&site_url).map_err(|e| StorageError::InvalidUrl(e.to_string()))?;

        Ok(Self {
            client,
            endpoint,
            username: cfg.username.clone(),
            password: cfg.password.clone(),
            base_dir,
            site_url,
        })
    }

    /// Path segments of `remote_path` relative to the WebDAV root (base_dir included).
    fn dav_segments<'a>(&'a self, remote_path: &'a str) -> impl Iterator<Item = &'a str> {
        self.base_dir
            .split('/')
            .chain(remote_path.split('/'))
            .filter(|s| !s.is_empty())
    }

    /// `base` with `segments` appended as percent-encoded path segments, so file names
    /// containing `#`, `?`, `%` or spaces stay intact.
    fn join_url<'a>(base: &str, segments: impl IntoIterator<Item = &'a str>) -> String {
        let mut url = url::Url::parse(base).expect("validated in OpenListWebDavBackend::new");
        url.path_segments_mut()
            .expect("http(s) URL")
            .pop_if_empty()
            .extend(segments);
        url.to_string()
    }

    pub fn build_remote_url(&self, remote_path: &str) -> String {
        Self::join_url(&self.endpoint, self.dav_segments(remote_path))
    }

    async fn api_call<T: serde::de::DeserializeOwned>(
        &self,
        req: reqwest::RequestBuilder,
        what: &str,
    ) -> Result<T, StorageError> {
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(StorageError::HttpStatus {
                status: status.as_u16(),
                message: format!("OpenList {what}: {}", resp.text().await.unwrap_or_default()),
            });
        }
        // OpenList reports API errors in the JSON body (`code`), usually with HTTP 200.
        let body: ApiResp<T> = resp.json().await?;
        match (body.code, body.data) {
            (200, Some(data)) => Ok(data),
            (401 | 403, _) => Err(StorageError::Unauthorized),
            (code, _) => Err(StorageError::HttpStatus {
                status: code,
                message: format!("OpenList {what}: {}", body.message),
            }),
        }
    }

    /// Build a browser-usable OpenList direct link (`/d/...?sign=...`) for an uploaded file.
    ///
    /// The `/d/` signature is an HMAC keyed with the OpenList *admin* token, so it must never
    /// be computed client-side. Instead we log in with the (scoped) WebDAV account and ask
    /// `/api/fs/get` for the server-computed `sign`. `/d/` paths are global, so the account's
    /// `base_path` (from `/api/me`) is prepended. The sign's lifetime follows the server's
    /// `link_expiration` setting (`0` = never expires; Lightning TTL cleanup deletes the file).
    pub async fn direct_link(&self, remote_path: &str) -> Result<String, StorageError> {
        let api = |p: &str| format!("{}/api/{p}", self.site_url);

        let token = if self.username.is_empty() {
            None // anonymous / guest access
        } else {
            let login: LoginData = self
                .api_call(
                    self.client
                        .post(api("auth/login"))
                        .json(&serde_json::json!({
                            "username": self.username,
                            "password": self.password,
                        })),
                    "login",
                )
                .await?;
            Some(login.token)
        };
        let with_auth = |req: reqwest::RequestBuilder| match &token {
            Some(t) => req.header(reqwest::header::AUTHORIZATION, t),
            None => req,
        };

        let base_path = if token.is_some() {
            let me: MeData = self
                .api_call(with_auth(self.client.get(api("me"))), "me")
                .await?;
            me.base_path
        } else {
            String::new()
        };

        let user_path = format!(
            "/{}",
            self.dav_segments(remote_path).collect::<Vec<_>>().join("/")
        );
        let obj: FsGetData = self
            .api_call(
                with_auth(self.client.post(api("fs/get")))
                    .json(&serde_json::json!({ "path": user_path })),
                "fs/get",
            )
            .await?;

        let segments = std::iter::once("d")
            .chain(base_path.split('/'))
            .chain(self.dav_segments(remote_path))
            .filter(|s| !s.is_empty());
        let mut url = url::Url::parse(&Self::join_url(&self.site_url, segments))
            .map_err(|e| StorageError::InvalidUrl(e.to_string()))?;
        if !obj.sign.is_empty() {
            url.query_pairs_mut().append_pair("sign", &obj.sign);
        }
        Ok(url.to_string())
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.username.is_empty() && self.password.is_empty() {
            req
        } else {
            req.basic_auth(&self.username, Some(&self.password))
        }
    }

    /// Archive local file(s)/folder(s) to OpenList in either E2EE zero-knowledge mode
    /// or PlainDirect mode (for OpenList direct link / browser download).
    pub async fn archive_paths(
        &self,
        share_id: Uuid,
        paths: &[PathBuf],
        encryption: ArchiveEncryption,
        temp_dir: &Path,
    ) -> Result<(LightningTicket, UploadReceipt), StorageError> {
        if paths.is_empty() {
            return Err(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "no paths provided",
            )));
        }

        tokio::fs::create_dir_all(temp_dir).await?;
        let single_file = paths.len() == 1 && paths[0].is_file();

        let (payload_path, file_name, is_zip, cleanup_zip): (
            PathBuf,
            String,
            bool,
            Option<PathBuf>,
        ) = if single_file {
            let name = paths[0]
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "file.bin".into());
            (paths[0].clone(), name, false, None)
        } else {
            let base_name = if paths.len() == 1 {
                paths[0]
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "archive".into())
            } else {
                format!("lightning-{share_id}")
            };
            let zip_name = format!("{base_name}.zip");
            let zip_path = temp_dir.join(format!("{share_id}.zip"));
            let paths_owned = paths.to_vec();
            let zip_path_clone = zip_path.clone();
            tokio::task::spawn_blocking(move || pack_paths_to_zip(&paths_owned, &zip_path_clone))
                .await
                .map_err(|e| StorageError::Zip(e.to_string()))??;
            (zip_path.clone(), zip_name, true, Some(zip_path))
        };

        let plain_size = tokio::fs::metadata(&payload_path).await?.len();
        self.ensure_dir("").await?;

        // Run inside an async block so `?` / early returns still reach the temp-zip cleanup.
        let result: Result<_, StorageError> = async {
            match encryption {
                ArchiveEncryption::E2ee => {
                    let key = generate_key();
                    let enc_path = temp_dir.join(format!("{share_id}.lenc"));
                    let src_file = tokio::fs::File::open(&payload_path).await?;
                    let dst_file = tokio::fs::File::create(&enc_path).await?;
                    encrypt_stream(src_file, dst_file, &key, DEFAULT_CHUNK_SIZE).await?;

                    let remote_path = format!("{share_id}.lenc");
                    let receipt = self.upload_file(&remote_path, &enc_path).await;
                    let _ = tokio::fs::remove_file(&enc_path).await;
                    let receipt = receipt?;

                    let ticket = LightningTicket::OpenListE2ee {
                        share_id,
                        remote_path: receipt.remote_path.clone(),
                        key_b64: encode_key(&key),
                        file_name,
                        is_zip,
                        total_bytes: plain_size,
                    };
                    Ok((ticket, receipt))
                }
                ArchiveEncryption::PlainDirect => {
                    let remote_path = format!("{share_id}/{file_name}");
                    self.ensure_dir(&share_id.to_string()).await?;
                    let mut receipt = self.upload_file(&remote_path, &payload_path).await?;
                    let download_url = match self.direct_link(&remote_path).await {
                        Ok(url) => url,
                        Err(err) => {
                            // A raw WebDAV URL needs credentials, so it is useless to the
                            // recipient. Remove the orphan upload and surface the error.
                            let _ = self.delete(&remote_path).await;
                            let _ = self.delete(&share_id.to_string()).await;
                            return Err(err);
                        }
                    };
                    receipt.public_url = Some(download_url.clone());
                    let ticket = LightningTicket::OpenListDirect {
                        share_id,
                        download_url,
                        file_name,
                        total_bytes: plain_size,
                    };
                    Ok((ticket, receipt))
                }
            }
        }
        .await;

        if let Some(zip_tmp) = cleanup_zip {
            let _ = tokio::fs::remove_file(zip_tmp).await;
        }

        result
    }

    /// Download and decrypt an `OpenListE2ee` share into `dest_dir` with Range resume support.
    pub async fn download_e2ee_archive(
        &self,
        remote_path: &str,
        key_b64: &str,
        file_name: &str,
        is_zip: bool,
        dest_dir: &Path,
        temp_dir: &Path,
    ) -> Result<Vec<PathBuf>, StorageError> {
        let key = decode_key(key_b64)?;
        tokio::fs::create_dir_all(dest_dir).await?;
        tokio::fs::create_dir_all(temp_dir).await?;

        let part_path = temp_dir.join(format!(
            "{}.part",
            lightning_crypto::blake3_hex(remote_path.as_bytes())
        ));
        let existing_len = tokio::fs::metadata(&part_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);

        self.download_to_file(remote_path, &part_path, existing_len)
            .await?;

        let decrypted_target = if is_zip {
            temp_dir.join(format!("dec-{}.zip", Uuid::new_v4()))
        } else {
            dest_dir.join(file_name)
        };

        let enc_file = tokio::fs::File::open(&part_path).await?;
        let out_file = tokio::fs::File::create(&decrypted_target).await?;
        decrypt_stream(enc_file, out_file, &key).await?;
        let _ = tokio::fs::remove_file(&part_path).await;

        if is_zip {
            let zip_clone = decrypted_target.clone();
            let dest_clone = dest_dir.to_path_buf();
            let extracted =
                tokio::task::spawn_blocking(move || extract_zip_safely(&zip_clone, &dest_clone))
                    .await
                    .map_err(|e| StorageError::Zip(e.to_string()))??;
            let _ = tokio::fs::remove_file(&decrypted_target).await;
            Ok(extracted)
        } else {
            Ok(vec![decrypted_target])
        }
    }

    /// SyncClipboard-compatible WebDAV clipboard push (`SyncClipboard.json` + optional `/file/`).
    pub async fn push_sync_clipboard(
        &self,
        profile: &SyncClipboardProfileJson,
        binary_data: Option<Vec<u8>>,
    ) -> Result<(), StorageError> {
        self.ensure_dir("clipboard").await?;
        if let Some(bytes) = binary_data {
            self.ensure_dir("clipboard/file").await?;
            self.upload_bytes(&format!("clipboard/file/{}", profile.data_name), bytes)
                .await?;
        }
        let json = serde_json::to_vec_pretty(profile)?;
        self.upload_bytes("clipboard/SyncClipboard.json", json)
            .await?;
        Ok(())
    }

    /// SyncClipboard-compatible WebDAV clipboard pull.
    pub async fn pull_sync_clipboard(
        &self,
    ) -> Result<Option<(SyncClipboardProfileJson, Option<Vec<u8>>)>, StorageError> {
        let json_bytes = match self.download_bytes("clipboard/SyncClipboard.json").await {
            Ok(b) => b,
            Err(StorageError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let profile: SyncClipboardProfileJson = serde_json::from_slice(&json_bytes)?;
        let bin = if profile.has_data && !profile.data_name.is_empty() {
            Some(
                self.download_bytes(&format!("clipboard/file/{}", profile.data_name))
                    .await?,
            )
        } else {
            None
        };
        Ok(Some((profile, bin)))
    }
}

#[async_trait]
impl StorageBackend for OpenListWebDavBackend {
    async fn test_connection(&self) -> Result<(), StorageError> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("valid method");
        let url = self.build_remote_url("");
        let resp = self
            .apply_auth(self.client.request(propfind, &url).header("Depth", "0"))
            .send()
            .await?;

        match resp.status() {
            s if s.is_success() || s == StatusCode::MULTI_STATUS => Ok(()),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
            StatusCode::NOT_FOUND => {
                // Base directory may not exist yet; attempt to create it.
                self.ensure_dir("").await
            }
            s => Err(StorageError::HttpStatus {
                status: s.as_u16(),
                message: resp.text().await.unwrap_or_default(),
            }),
        }
    }

    async fn ensure_dir(&self, remote_dir: &str) -> Result<(), StorageError> {
        let mkcol = Method::from_bytes(b"MKCOL").expect("valid method");
        let mut segments: Vec<&str> = Vec::new();
        if !self.base_dir.is_empty() {
            segments.extend(self.base_dir.split('/').filter(|s| !s.is_empty()));
        }
        segments.extend(remote_dir.split('/').filter(|s| !s.is_empty()));

        for i in 1..=segments.len() {
            let acc = Self::join_url(&self.endpoint, segments[..i].iter().copied());
            let resp = self
                .apply_auth(self.client.request(mkcol.clone(), &acc))
                .send()
                .await?;
            match resp.status() {
                StatusCode::CREATED
                | StatusCode::OK
                | StatusCode::NO_CONTENT
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::CONFLICT
                | StatusCode::MOVED_PERMANENTLY => {
                    debug!(url = %acc, status = %resp.status(), "WebDAV MKCOL ok/exists");
                }
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    return Err(StorageError::Unauthorized);
                }
                s => {
                    return Err(StorageError::HttpStatus {
                        status: s.as_u16(),
                        message: resp.text().await.unwrap_or_default(),
                    });
                }
            }
        }
        Ok(())
    }

    async fn upload_bytes(
        &self,
        remote_path: &str,
        data: Vec<u8>,
    ) -> Result<UploadReceipt, StorageError> {
        let len = data.len() as u64;
        let url = self.build_remote_url(remote_path);
        let resp = self
            .apply_auth(self.client.put(&url).body(data))
            .send()
            .await?;
        check_write_status(resp).await?;
        Ok(UploadReceipt {
            remote_path: remote_path.to_string(),
            public_url: None,
            bytes_uploaded: len,
        })
    }

    async fn upload_file(
        &self,
        remote_path: &str,
        local_path: &Path,
    ) -> Result<UploadReceipt, StorageError> {
        let len = tokio::fs::metadata(local_path).await?.len();
        let file = tokio::fs::File::open(local_path).await?;
        let stream = ReaderStream::new(file);
        let body = reqwest::Body::wrap_stream(stream);

        let url = self.build_remote_url(remote_path);
        info!(%remote_path, bytes = len, "uploading stream to OpenList WebDAV");
        let resp = self
            .apply_auth(
                self.client
                    .put(&url)
                    .header(reqwest::header::CONTENT_LENGTH, len)
                    .body(body),
            )
            .send()
            .await?;
        check_write_status(resp).await?;

        Ok(UploadReceipt {
            remote_path: remote_path.to_string(),
            public_url: None,
            bytes_uploaded: len,
        })
    }

    async fn download_bytes(&self, remote_path: &str) -> Result<Vec<u8>, StorageError> {
        let url = self.build_remote_url(remote_path);
        let resp = self.apply_auth(self.client.get(&url)).send().await?;
        match resp.status() {
            s if s.is_success() => Ok(resp.bytes().await?.to_vec()),
            StatusCode::NOT_FOUND => Err(StorageError::NotFound(remote_path.to_string())),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
            s => Err(StorageError::HttpStatus {
                status: s.as_u16(),
                message: resp.text().await.unwrap_or_default(),
            }),
        }
    }

    async fn download_to_file(
        &self,
        remote_path: &str,
        dest_path: &Path,
        resume_from: u64,
    ) -> Result<u64, StorageError> {
        let url = self.build_remote_url(remote_path);
        let mut req = self.apply_auth(self.client.get(&url));
        if resume_from > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={resume_from}-"));
        }
        let resp = req.send().await?;

        let status = resp.status();
        if status == StatusCode::RANGE_NOT_SATISFIABLE && resume_from > 0 {
            // File already fully downloaded.
            return Ok(resume_from);
        }
        if status == StatusCode::NOT_FOUND {
            return Err(StorageError::NotFound(remote_path.to_string()));
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(StorageError::Unauthorized);
        }
        if !status.is_success() {
            return Err(StorageError::HttpStatus {
                status: status.as_u16(),
                message: resp.text().await.unwrap_or_default(),
            });
        }

        if let Some(parent) = dest_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let mut file = if status == StatusCode::PARTIAL_CONTENT && resume_from > 0 {
            tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dest_path)
                .await?
        } else {
            tokio::fs::File::create(dest_path).await?
        };

        let mut written = if status == StatusCode::PARTIAL_CONTENT {
            resume_from
        } else {
            0
        };
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            file.write_all(&bytes).await?;
            written += bytes.len() as u64;
        }
        file.flush().await?;
        Ok(written)
    }

    async fn delete(&self, remote_path: &str) -> Result<(), StorageError> {
        let url = self.build_remote_url(remote_path);
        let resp = self.apply_auth(self.client.delete(&url)).send().await?;
        match resp.status() {
            s if s.is_success() || s == StatusCode::NOT_FOUND => Ok(()),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
            s => Err(StorageError::HttpStatus {
                status: s.as_u16(),
                message: resp.text().await.unwrap_or_default(),
            }),
        }
    }
}

async fn check_write_status(resp: reqwest::Response) -> Result<(), StorageError> {
    match resp.status() {
        s if s.is_success() => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
        s => Err(StorageError::HttpStatus {
            status: s.as_u16(),
            message: resp.text().await.unwrap_or_default(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Bytes,
        extract::{Path as AxumPath, State},
        http::{header, HeaderMap, Request},
        response::IntoResponse,
        routing::any,
        Router,
    };
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;
    use tokio::net::TcpListener;

    #[derive(Default)]
    struct MockDavStore {
        files: Mutex<HashMap<String, Vec<u8>>>,
    }

    async fn mock_dav_handler(
        State(store): State<Arc<MockDavStore>>,
        AxumPath(path): AxumPath<String>,
        headers: HeaderMap,
        req: Request<axum::body::Body>,
    ) -> impl IntoResponse {
        let method = req.method().as_str().to_string();
        match method.as_str() {
            "PROPFIND" => (StatusCode::MULTI_STATUS, "<multistatus/>").into_response(),
            "MKCOL" => StatusCode::CREATED.into_response(),
            "PUT" => {
                let bytes: Bytes = axum::body::to_bytes(req.into_body(), 32 * 1024 * 1024)
                    .await
                    .unwrap();
                store.files.lock().unwrap().insert(path, bytes.to_vec());
                StatusCode::CREATED.into_response()
            }
            "GET" => {
                let map = store.files.lock().unwrap();
                let Some(data) = map.get(&path) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some(start_str) = range_val
                        .strip_prefix("bytes=")
                        .and_then(|s| s.strip_suffix('-'))
                    {
                        if let Ok(start) = start_str.parse::<usize>() {
                            if start >= data.len() {
                                return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                            }
                            return (StatusCode::PARTIAL_CONTENT, data[start..].to_vec())
                                .into_response();
                        }
                    }
                }
                (StatusCode::OK, data.clone()).into_response()
            }
            "DELETE" => {
                store.files.lock().unwrap().remove(&path);
                StatusCode::NO_CONTENT.into_response()
            }
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
    }

    #[tokio::test]
    async fn openlist_e2ee_archive_resume_and_cleanup() {
        let store = Arc::new(MockDavStore::default());
        let app = Router::new()
            .route("/dav/{*path}", any(mock_dav_handler))
            .with_state(store.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let cfg = OpenListConfig {
            endpoint_url: format!("http://{addr}/dav"),
            username: "admin".into(),
            password: "pw".into(),
            base_dir: "lightning-drop".into(),
            public_base_url: Some(format!("http://{addr}/d")),
            proxy_url: None,
        };
        let backend = OpenListWebDavBackend::new(&cfg).unwrap();
        backend.test_connection().await.unwrap();

        // Create nested source folder
        let src = tempdir().unwrap();
        let folder = src.path().join("docs_pack");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("hello.txt"), b"OpenList E2EE payload!").unwrap();

        let tmp = tempdir().unwrap();
        let share_id = Uuid::new_v4();
        let (ticket, receipt) = backend
            .archive_paths(share_id, &[folder], ArchiveEncryption::E2ee, tmp.path())
            .await
            .unwrap();

        // Ensure remote bytes are encrypted (plaintext must NOT appear in WebDAV store)
        let stored_key = format!("lightning-drop/{}", receipt.remote_path);
        let raw_remote = store
            .files
            .lock()
            .unwrap()
            .get(&stored_key)
            .unwrap()
            .clone();
        assert!(raw_remote.starts_with(b"LENC"));
        assert!(!raw_remote
            .windows(b"OpenList E2EE".len())
            .any(|w| w == b"OpenList E2EE"));

        // Simulate partial download before resuming
        let (remote_path, key_b64, file_name, is_zip) = match ticket {
            LightningTicket::OpenListE2ee {
                remote_path,
                key_b64,
                file_name,
                is_zip,
                ..
            } => (remote_path, key_b64, file_name, is_zip),
            other => panic!("unexpected ticket: {other:?}"),
        };

        let part_file = tmp.path().join(format!(
            "{}.part",
            lightning_crypto::blake3_hex(remote_path.as_bytes())
        ));
        std::fs::write(&part_file, &raw_remote[..32]).unwrap();

        let out_dir = tempdir().unwrap();
        let extracted = backend
            .download_e2ee_archive(
                &remote_path,
                &key_b64,
                &file_name,
                is_zip,
                out_dir.path(),
                tmp.path(),
            )
            .await
            .unwrap();
        assert_eq!(extracted.len(), 1);
        assert_eq!(
            std::fs::read(out_dir.path().join("docs_pack/hello.txt")).unwrap(),
            b"OpenList E2EE payload!"
        );

        // TTL cleanup deletion
        backend.delete(&remote_path).await.unwrap();
        assert!(!store.files.lock().unwrap().contains_key(&stored_key));
    }

    /// Minimal OpenList API mock: `/api/auth/login`, `/api/me`, `/api/fs/get`.
    #[derive(Default)]
    struct MockApi {
        fs_get_paths: Mutex<Vec<String>>,
    }

    const MOCK_JWT: &str = "jwt-for-lightning";
    const MOCK_SIGN: &str = "AbC-_x=:0";

    async fn mock_login(axum::Json(body): axum::Json<serde_json::Value>) -> impl IntoResponse {
        if body["username"] == "lightning" && body["password"] == "pw" {
            axum::Json(
                serde_json::json!({"code":200,"message":"success","data":{"token":MOCK_JWT}}),
            )
        } else {
            axum::Json(
                serde_json::json!({"code":400,"message":"password is incorrect","data":null}),
            )
        }
    }

    fn authorized(headers: &HeaderMap) -> bool {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            == Some(MOCK_JWT)
    }

    async fn mock_me(headers: HeaderMap) -> impl IntoResponse {
        if !authorized(&headers) {
            return axum::Json(
                serde_json::json!({"code":401,"message":"unauthorized","data":null}),
            );
        }
        axum::Json(
            serde_json::json!({"code":200,"message":"success","data":{"base_path":"/gdrive-c/lightning"}}),
        )
    }

    async fn mock_fs_get(
        State(api): State<Arc<MockApi>>,
        headers: HeaderMap,
        axum::Json(body): axum::Json<serde_json::Value>,
    ) -> impl IntoResponse {
        if !authorized(&headers) {
            return axum::Json(
                serde_json::json!({"code":401,"message":"unauthorized","data":null}),
            );
        }
        let path = body["path"].as_str().unwrap_or_default().to_string();
        api.fs_get_paths.lock().unwrap().push(path);
        axum::Json(
            serde_json::json!({"code":200,"message":"success","data":{"name":"x","sign":MOCK_SIGN}}),
        )
    }

    async fn spawn_mock_openlist() -> (SocketAddr, Arc<MockDavStore>, Arc<MockApi>) {
        let store = Arc::new(MockDavStore::default());
        let api = Arc::new(MockApi::default());
        let api_routes = Router::new()
            .route("/api/auth/login", axum::routing::post(mock_login))
            .route("/api/me", axum::routing::get(mock_me))
            .route("/api/fs/get", axum::routing::post(mock_fs_get))
            .with_state(api.clone());
        let app = Router::new()
            .route("/dav/{*path}", any(mock_dav_handler))
            .with_state(store.clone())
            .merge(api_routes);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (addr, store, api)
    }

    fn plain_cfg(addr: SocketAddr, password: &str) -> OpenListConfig {
        OpenListConfig {
            endpoint_url: format!("http://{addr}/dav"),
            username: "lightning".into(),
            password: password.into(),
            base_dir: "lightning-drop".into(),
            public_base_url: None,
            proxy_url: None,
        }
    }

    #[tokio::test]
    async fn plain_direct_uses_server_sign_and_global_path() {
        let (addr, store, api) = spawn_mock_openlist().await;
        let backend = OpenListWebDavBackend::new(&plain_cfg(addr, "pw")).unwrap();

        let src = tempdir().unwrap();
        let file = src.path().join("a b#中%.txt");
        std::fs::write(&file, b"direct payload").unwrap();
        let tmp = tempdir().unwrap();
        let share_id = Uuid::new_v4();
        let (ticket, receipt) = backend
            .archive_paths(
                share_id,
                &[file],
                ArchiveEncryption::PlainDirect,
                tmp.path(),
            )
            .await
            .unwrap();

        // File name with `#` / `%` / space survives the WebDAV PUT unchanged.
        let stored_key = format!("lightning-drop/{share_id}/a b#中%.txt");
        assert_eq!(
            store.files.lock().unwrap().get(&stored_key).unwrap(),
            b"direct payload"
        );
        // fs/get is asked with the path relative to the user's base_path.
        assert_eq!(
            *api.fs_get_paths.lock().unwrap(),
            vec![format!("/lightning-drop/{share_id}/a b#中%.txt")]
        );

        let LightningTicket::OpenListDirect { download_url, .. } = ticket else {
            panic!("unexpected ticket: {ticket:?}");
        };
        let expected = format!(
            "http://{addr}/d/gdrive-c/lightning/lightning-drop/{share_id}/a%20b%23%E4%B8%AD%25.txt?sign=AbC-_x%3D%3A0"
        );
        assert_eq!(download_url, expected);
        assert_eq!(receipt.public_url.as_deref(), Some(expected.as_str()));
        // The query decodes back to the exact server-issued sign.
        let parsed = url::Url::parse(&download_url).unwrap();
        let sign = parsed.query_pairs().find(|(k, _)| k == "sign").unwrap().1;
        assert_eq!(sign, MOCK_SIGN);
    }

    #[tokio::test]
    async fn plain_direct_login_failure_removes_orphan_upload() {
        let (addr, store, _api) = spawn_mock_openlist().await;
        let backend = OpenListWebDavBackend::new(&plain_cfg(addr, "wrong")).unwrap();

        let src = tempdir().unwrap();
        let file = src.path().join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        let tmp = tempdir().unwrap();
        let err = backend
            .archive_paths(
                Uuid::new_v4(),
                &[file],
                ArchiveEncryption::PlainDirect,
                tmp.path(),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("password is incorrect"), "{err}");
        assert!(store.files.lock().unwrap().is_empty());
    }

    #[test]
    fn site_url_derivation() {
        let mut cfg = OpenListConfig {
            endpoint_url: "https://ol.example.com/dav/".into(),
            ..Default::default()
        };
        let b = OpenListWebDavBackend::new(&cfg).unwrap();
        assert_eq!(b.site_url, "https://ol.example.com");

        // Legacy `/d` suffix in public_base_url is tolerated.
        cfg.public_base_url = Some("https://cdn.example.com/alist/d/".into());
        let b = OpenListWebDavBackend::new(&cfg).unwrap();
        assert_eq!(b.site_url, "https://cdn.example.com/alist");
    }

    #[tokio::test]
    async fn sync_clipboard_webdav_profile_roundtrip() {
        let store = Arc::new(MockDavStore::default());
        let app = Router::new()
            .route("/dav/{*path}", any(mock_dav_handler))
            .with_state(store);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let cfg = OpenListConfig {
            endpoint_url: format!("http://{addr}/dav"),
            username: String::new(),
            password: String::new(),
            base_dir: "lightning-drop".into(),
            public_base_url: None,
            proxy_url: None,
        };
        let backend = OpenListWebDavBackend::new(&cfg).unwrap();
        let prof = SyncClipboardProfileJson::from_text(
            "outside-lan clipboard".into(),
            lightning_crypto::blake3_hex(b"outside-lan clipboard"),
        );
        backend.push_sync_clipboard(&prof, None).await.unwrap();

        let (pulled, bin) = backend.pull_sync_clipboard().await.unwrap().unwrap();
        assert_eq!(pulled.text, "outside-lan clipboard");
        assert!(bin.is_none());
    }
}
