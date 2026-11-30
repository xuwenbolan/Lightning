//! The OpenList / WebDAV backends and the archives built on them, against the in-process
//! mock server.

use crate::testing::MockOpenList;
use crate::testing::{MOCK_BASE_PATH, MOCK_PASSWORD, MOCK_SIGN, MOCK_USER};
use crate::*;
use bytes::Bytes;
use lightning_crypto::{blake3_hex, encode_key, encrypt_stream, generate_key};
use lightning_proto::{ArchiveEncryption, LightningTicket};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::tempdir;
use url::Url;
use uuid::Uuid;

/// Short enough that a test about a stalled server takes a fraction of a second.
fn quick() -> OpenListTimeouts {
    let short = Duration::from_millis(400);
    OpenListTimeouts {
        connect: Duration::from_secs(5),
        control: short,
        read_idle: short,
        upload_idle: short,
        upload_answer: short,
    }
}

fn backend(mock: &MockOpenList) -> OpenListBackend {
    OpenListBackend::with_timeouts(&mock.config(), quick()).unwrap()
}

/// Fetching from the mock, which listens on 127.0.0.1.
fn local_fetch() -> FetchAccess {
    FetchAccess {
        policy: FetchPolicy {
            allow_local_hosts: true,
        },
        net: lightning_netenv::NetEnv::direct(),
        timeouts: quick(),
    }
}

/// The fields of an E2EE link.
#[derive(Debug, Clone)]
struct Link {
    share_id: Uuid,
    remote_path: String,
    key_b64: String,
    file_name: String,
    is_zip: bool,
    total_bytes: u64,
    fetch_url: Option<String>,
    fetch_parts: Vec<String>,
}

impl Link {
    fn of(ticket: &LightningTicket) -> Self {
        match ticket.clone() {
            LightningTicket::OpenListE2ee {
                share_id,
                remote_path,
                key_b64,
                file_name,
                is_zip,
                total_bytes,
                fetch_url,
                fetch_parts,
            } => Self {
                share_id,
                remote_path,
                key_b64,
                file_name,
                is_zip,
                total_bytes,
                fetch_url,
                fetch_parts,
            },
            other => panic!("unexpected ticket: {other:?}"),
        }
    }

    fn request<'a>(&'a self, dest: &'a Path, tmp: &'a Path) -> E2eeDownload<'a> {
        E2eeDownload {
            share_id: self.share_id,
            key_b64: &self.key_b64,
            file_name: &self.file_name,
            is_zip: self.is_zip,
            total_bytes: self.total_bytes,
            dest_dir: dest,
            temp_dir: tmp,
            limits: ExtractLimits::default(),
            progress: None,
        }
    }

    fn stored_at(&self) -> String {
        format!("lightning-drop/{}", self.remote_path)
    }
}

/// Put an encrypted object on the mock as if a sender had uploaded `plain`.
async fn remote_object(mock: &MockOpenList, file_name: &str, plain: &[u8]) -> Link {
    let key = generate_key();
    let mut encrypted = Vec::new();
    encrypt_stream(plain, &mut encrypted, &key, 1024)
        .await
        .unwrap();
    let share_id = Uuid::new_v4();
    let link = Link {
        share_id,
        remote_path: format!("{share_id}.lenc"),
        key_b64: encode_key(&key),
        file_name: file_name.into(),
        is_zip: false,
        total_bytes: plain.len() as u64,
        fetch_url: None,
        fetch_parts: Vec::new(),
    };
    mock.put_file(&link.stored_at(), encrypted);
    link
}

fn names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn is_timeout(err: &StorageError) -> bool {
    match err {
        StorageError::Network(err) => err.is_timeout(),
        StorageError::Io(err) => err.kind() == io::ErrorKind::TimedOut,
        _ => false,
    }
}

#[tokio::test]
async fn openlist_e2ee_archive_resume_and_cleanup() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    backend.test_connection().await.unwrap();

    let src = tempdir().unwrap();
    let folder = src.path().join("docs_pack");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("hello.txt"), b"OpenList E2EE payload!").unwrap();

    let tmp = tempdir().unwrap();
    let share_id = Uuid::new_v4();
    let archived = archive_paths(
        &backend,
        share_id,
        &[folder],
        ArchiveEncryption::E2ee,
        tmp.path(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(archived.name, "docs_pack.zip");
    assert_eq!(archived.plain_bytes, 22);
    assert_eq!(archived.file_count, 1);
    // Neither the packed ZIP nor any encrypted copy is left on this machine.
    assert!(names(tmp.path()).is_empty(), "{:?}", names(tmp.path()));

    // The remote bytes are encrypted: the plaintext must not appear on the server.
    let link = Link::of(&archived.ticket);
    let raw_remote = mock.file(&link.stored_at()).unwrap();
    assert_eq!(raw_remote.len() as u64, archived.uploaded_bytes);
    assert!(raw_remote.starts_with(b"LENC"));
    assert!(!raw_remote
        .windows(b"OpenList E2EE".len())
        .any(|w| w == b"OpenList E2EE"));

    // A download that broke off after 32 bytes is continued, not started over.
    let out_dir = tempdir().unwrap();
    let first_try = download_e2ee_archive(
        &backend,
        &link.remote_path,
        &link.request(out_dir.path(), tmp.path()),
    )
    .await
    .unwrap();
    drop(first_try);
    let part = names(tmp.path());
    assert!(
        part.is_empty(),
        "the finished download is removed: {part:?}"
    );

    // Find out the part file's name by letting a download fail half way.
    mock.set(|m| m.stall = true);
    let _ = download_e2ee_archive(
        &backend,
        &link.remote_path,
        &link.request(out_dir.path(), tmp.path()),
    )
    .await
    .unwrap_err();
    mock.set(|m| m.stall = false);
    let part_name = format!(
        "{}.part",
        blake3_hex(
            format!(
                "{share_id}\ndav\n{}\n{}",
                backend.origin_id(),
                link.remote_path
            )
            .as_bytes()
        )
    );
    std::fs::write(tmp.path().join(&part_name), &raw_remote[..32]).unwrap();
    mock.forget_requests();

    let out_dir = tempdir().unwrap();
    let received = download_e2ee_archive(
        &backend,
        &link.remote_path,
        &link.request(out_dir.path(), tmp.path()),
    )
    .await
    .unwrap();
    assert_eq!(received.paths, [out_dir.path().join("docs_pack/hello.txt")]);
    assert_eq!(
        std::fs::read(&received.paths[0]).unwrap(),
        b"OpenList E2EE payload!"
    );
    assert_eq!(received.bytes, 22);
    let ranges: Vec<_> = mock
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET")
        .map(|r| r.range)
        .collect();
    assert_eq!(ranges, [Some("bytes=32-".to_string())]);
    // Nothing but the result in the destination, nothing at all in the temp folder.
    assert_eq!(names(out_dir.path()), ["docs_pack"]);
    assert!(names(tmp.path()).is_empty());

    backend.delete(&link.remote_path).await.unwrap();
    assert!(mock.file(&link.stored_at()).is_none());
}

#[tokio::test]
async fn plain_direct_uses_server_sign_and_global_path() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);

    let src = tempdir().unwrap();
    let file = src.path().join("a b#中%.txt");
    std::fs::write(&file, b"direct payload").unwrap();
    let tmp = tempdir().unwrap();
    let share_id = Uuid::new_v4();
    let archived = archive_paths(
        &backend,
        share_id,
        &[file],
        ArchiveEncryption::PlainDirect,
        tmp.path(),
        None,
    )
    .await
    .unwrap();

    // File name with `#` / `%` / space survives the WebDAV PUT unchanged.
    let stored_key = format!("lightning-drop/{share_id}/a b#中%.txt");
    assert_eq!(mock.file(&stored_key).unwrap(), b"direct payload");
    assert_eq!(archived.remote_path, format!("{share_id}/a b#中%.txt"));
    // fs/get is asked with the path relative to the user's base_path.
    let fs_get: Vec<_> = mock
        .requests()
        .into_iter()
        .filter(|r| r.path == "/api/fs/get")
        .map(|r| serde_json::from_str::<serde_json::Value>(&r.body).unwrap())
        .collect();
    assert_eq!(
        fs_get,
        [serde_json::json!({ "path": format!("/{stored_key}") })]
    );

    let LightningTicket::OpenListDirect { download_url, .. } = &archived.ticket else {
        panic!("unexpected ticket: {:?}", archived.ticket);
    };
    let expected = format!(
        "{}/d{MOCK_BASE_PATH}/lightning-drop/{share_id}/a%20b%23%E4%B8%AD%25.txt?sign=AbC-_x%3D%3A0",
        mock.base_url()
    );
    assert_eq!(download_url, &expected);
    assert_eq!(archived.public_url.as_deref(), Some(expected.as_str()));
    // The query decodes back to the exact server-issued sign.
    let parsed = Url::parse(download_url).unwrap();
    let sign = parsed.query_pairs().find(|(k, _)| k == "sign").unwrap().1;
    assert_eq!(sign, MOCK_SIGN);
}

#[tokio::test]
async fn plain_direct_login_failure_removes_orphan_upload() {
    let mock = MockOpenList::start().await;
    mock.set(|m| m.refuse_api_login = true);
    let backend = backend(&mock);

    let src = tempdir().unwrap();
    let file = src.path().join("f.txt");
    std::fs::write(&file, b"x").unwrap();
    let tmp = tempdir().unwrap();
    let err = archive_paths(
        &backend,
        Uuid::new_v4(),
        &[file],
        ArchiveEncryption::PlainDirect,
        tmp.path(),
        None,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("password is incorrect"), "{err}");
    // Neither the file nor the folder the share got for itself is left.
    assert!(mock.file_paths().is_empty());
    assert_eq!(mock.dir_paths(), ["lightning-drop"]);
}

/// An account that may use WebDAV but not the API still gets its encrypted archive; the
/// link just carries no public address.
#[tokio::test]
async fn an_encrypted_archive_does_not_need_a_signed_link() {
    let mock = MockOpenList::start().await;
    mock.set(|m| m.refuse_api_login = true);
    let backend = backend(&mock);
    let src = tempdir().unwrap();
    let file = src.path().join("f.txt");
    std::fs::write(&file, b"x").unwrap();
    let tmp = tempdir().unwrap();
    let archived = archive_paths(
        &backend,
        Uuid::new_v4(),
        &[file],
        ArchiveEncryption::E2ee,
        tmp.path(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(archived.public_url, None);
    let link = Link::of(&archived.ticket);
    assert_eq!(link.fetch_url, None);
    assert!(mock.file(&link.stored_at()).is_some());
}

#[test]
fn site_url_derivation() {
    let mut cfg = OpenListConfig {
        endpoint_url: "https://ol.example.com/dav/".into(),
        ..Default::default()
    };
    let b = OpenListBackend::new(&cfg).unwrap();
    assert_eq!(b.links().site_url().as_str(), "https://ol.example.com/");
    assert_eq!(
        b.links().api_url("auth/login").as_str(),
        "https://ol.example.com/api/auth/login"
    );

    // Legacy `/d` suffix in public_base_url is tolerated.
    cfg.public_base_url = Some("https://cdn.example.com/alist/d/".into());
    let b = OpenListBackend::new(&cfg).unwrap();
    assert_eq!(
        b.links().site_url().as_str(),
        "https://cdn.example.com/alist"
    );
    assert_eq!(
        b.links().api_url("me").as_str(),
        "https://cdn.example.com/alist/api/me"
    );
    assert_eq!(
        b.build_remote_url("x y/z.lenc"),
        "https://ol.example.com/dav/x%20y/z.lenc"
    );
}

/// `nas.local:5244/dav` parses as a URL with the scheme `nas.local`. It used to be
/// accepted and then panic on first use.
#[test]
fn an_address_that_is_not_http_is_invalid_config_not_a_panic() {
    let with_endpoint = |endpoint: &str| OpenListConfig {
        endpoint_url: endpoint.into(),
        ..Default::default()
    };
    for typo in [
        "localhost:5244/dav",
        "nas.local:5244/dav",
        "alist.example.com:5244/dav",
        "mailto:x@y",
        "ftp://host/dav",
        "file:///etc",
    ] {
        let err = OpenListBackend::new(&with_endpoint(typo))
            .err()
            .unwrap_or_else(|| panic!("{typo} was accepted"));
        assert!(matches!(err, StorageError::InvalidUrl(_)), "{typo}: {err}");
        // Settings can refuse the value before it is ever saved.
        let err = with_endpoint(typo).validate().unwrap_err();
        assert!(matches!(err, StorageError::InvalidUrl(_)), "{typo}: {err}");
    }
    // The same goes for the optional site address and the proxy.
    let mut cfg = with_endpoint("https://alist.example.com/dav");
    cfg.validate().unwrap();
    cfg.public_base_url = Some("alist.example.com:5244".into());
    assert!(matches!(
        OpenListBackend::new(&cfg).err(),
        Some(StorageError::InvalidUrl(_))
    ));
    assert!(matches!(cfg.validate(), Err(StorageError::InvalidUrl(_))));
    cfg.public_base_url = None;
    cfg.proxy_url = Some("not a proxy".into());
    assert!(matches!(
        OpenListBackend::new(&cfg).err(),
        Some(StorageError::InvalidUrl(_))
    ));
    assert!(matches!(cfg.validate(), Err(StorageError::InvalidUrl(_))));
    // Not configuring OpenList at all is a valid choice.
    with_endpoint("  ").validate().unwrap();
    assert!(matches!(
        OpenListBackend::new(&with_endpoint("  ")).err(),
        Some(StorageError::NotConfigured)
    ));
}

#[test]
fn cleartext_http_is_only_accepted_on_the_local_network_or_when_allowed() {
    let cfg = |endpoint: &str| OpenListConfig {
        endpoint_url: endpoint.into(),
        username: "u".into(),
        password: "secret".into(),
        ..Default::default()
    };
    // On the internet the password would travel unencrypted.
    let err = OpenListBackend::new(&cfg("http://alist.example.com/dav"))
        .err()
        .expect("public http must be refused");
    assert!(matches!(err, StorageError::InvalidUrl(_)), "{err}");
    assert!(!err.to_string().contains("secret"));

    // The site address is where the password is posted for a link: same rule.
    let mut split = cfg("https://alist.example.com/dav");
    split.public_base_url = Some("http://alist.example.com".into());
    assert!(OpenListBackend::new(&split).is_err());

    // A home server is fine, and the backend says that it is unencrypted.
    for local in [
        "http://192.168.1.10:5244/dav",
        "http://nas.local:5244/dav",
        "http://nas:5244/dav",
        "http://127.0.0.1:5244/dav",
    ] {
        let backend = OpenListBackend::new(&cfg(local)).unwrap();
        assert!(backend.uses_cleartext_http(), "{local}");
    }
    let https = OpenListBackend::new(&cfg("https://alist.example.com/dav")).unwrap();
    assert!(!https.uses_cleartext_http());

    // The user can accept the risk explicitly.
    let mut allowed = cfg("http://alist.example.com/dav");
    allowed.allow_insecure_http = true;
    assert!(OpenListBackend::new(&allowed)
        .unwrap()
        .uses_cleartext_http());
}

#[test]
fn the_insecure_http_switch_is_only_written_when_it_is_on() {
    let mut cfg = OpenListConfig::default();
    let off = serde_json::to_value(&cfg).unwrap();
    assert!(off.get("allow_insecure_http").is_none());
    cfg.allow_insecure_http = true;
    let on = serde_json::to_value(&cfg).unwrap();
    assert_eq!(on["allow_insecure_http"], true);
    let back: OpenListConfig = serde_json::from_value(on).unwrap();
    assert!(back.allow_insecure_http);
}

/// `http://user:pass@host/dav` is a common way to write a WebDAV address. The password
/// used to be copied into every public link.
#[tokio::test]
async fn credentials_in_the_address_authenticate_but_never_reach_a_link() {
    let mock = MockOpenList::start().await;
    let cfg = OpenListConfig {
        endpoint_url: format!("http://{MOCK_USER}:{MOCK_PASSWORD}@{}/dav", mock.addr),
        base_dir: "lightning-drop".into(),
        ..Default::default()
    };
    let backend = OpenListBackend::with_timeouts(&cfg, quick()).unwrap();
    // The mock only accepts the right credentials: they were taken from the address.
    backend.test_connection().await.unwrap();

    let src = tempdir().unwrap();
    let file = src.path().join("a.txt");
    std::fs::write(&file, b"x").unwrap();
    let tmp = tempdir().unwrap();
    for encryption in [ArchiveEncryption::PlainDirect, ArchiveEncryption::E2ee] {
        let archived = archive_paths(
            &backend,
            Uuid::new_v4(),
            std::slice::from_ref(&file),
            encryption,
            tmp.path(),
            None,
        )
        .await
        .unwrap();
        let public = archived.public_url.expect("a signed link");
        let url = Url::parse(&public).unwrap();
        assert_eq!(url.username(), "");
        assert_eq!(url.password(), None);
        assert!(!public.contains(MOCK_PASSWORD), "{public}");
        let ticket = serde_json::to_string(&archived.ticket).unwrap();
        assert!(!ticket.contains(&format!("{MOCK_USER}:")), "{ticket}");
    }
    assert!(!backend.build_remote_url("x").contains(MOCK_PASSWORD));
}

/// DELETE, MKCOL, PROPFIND and PUT used to follow a redirect with the method kept, and
/// reported success for whatever the other server answered; the login was replayed there
/// with the password in its body.
#[tokio::test]
async fn requests_with_credentials_are_never_redirected() {
    let mock = MockOpenList::start().await;
    let elsewhere = MockOpenList::start().await;
    let backend = backend(&mock);
    backend.test_connection().await.unwrap();
    let object = remote_object(&mock, "a.bin", b"data").await;
    mock.forget_requests();

    for status in [302u16, 307, 308] {
        mock.set(|m| {
            m.redirect_to = Some(elsewhere.base_url());
            m.redirect_status = Some(status);
        });
        let redirected = |err: StorageError| match err {
            StorageError::HttpStatus {
                status: got,
                message,
            } => {
                assert_eq!(got, status);
                // Names where it leads, so the user can fix the address ...
                assert!(message.contains(&elsewhere.base_url()), "{message}");
                // ... but not the path, which names the storage folder.
                assert!(!message.contains("lightning-drop"), "{message}");
            }
            other => panic!("{status}: expected a redirect error, got {other}"),
        };
        redirected(backend.test_connection().await.unwrap_err());
        redirected(backend.ensure_dir("sub").await.unwrap_err());
        redirected(backend.delete(&object.remote_path).await.unwrap_err());
        redirected(backend.stat(&object.remote_path).await.unwrap_err());
        redirected(
            backend
                .put_bytes("x.bin", b"body".to_vec())
                .await
                .unwrap_err(),
        );
        redirected(
            backend
                .links()
                .issue_get_link(&object.remote_path, None)
                .await
                .unwrap_err(),
        );
        redirected(backend.links().check().await.unwrap_err());
    }
    // Nothing was sent to the other server: no request, so no password and no token.
    assert_eq!(elsewhere.requests(), []);
    // And the object the "successful" delete used to report gone is still there.
    mock.set(|m| m.redirect_to = None);
    assert!(mock.file(&object.stored_at()).is_some());
}

#[tokio::test]
async fn a_server_that_stops_answering_ends_in_a_timeout() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    backend.test_connection().await.unwrap();
    let object = remote_object(&mock, "a.bin", b"data").await;
    let tmp = tempdir().unwrap();
    let out = tempdir().unwrap();
    let src = tempdir().unwrap();
    let small = src.path().join("small.txt");
    std::fs::write(&small, b"small").unwrap();

    mock.set(|m| m.stall = true);
    let started = Instant::now();
    let err = backend.test_connection().await.unwrap_err();
    assert!(is_timeout(&err), "test_connection: {err}");
    let err = backend.delete(&object.remote_path).await.unwrap_err();
    assert!(is_timeout(&err), "delete: {err}");
    let err = backend
        .links()
        .issue_get_link(&object.remote_path, None)
        .await
        .unwrap_err();
    assert!(is_timeout(&err), "direct_link: {err}");
    let err = download_e2ee_archive(
        &backend,
        &object.remote_path,
        &object.request(out.path(), tmp.path()),
    )
    .await
    .unwrap_err();
    assert!(is_timeout(&err), "download: {err}");
    // The whole upload fits into the connection's buffers, so it is "sent"; what never
    // comes is the server's answer.
    let err = backend
        .upload_file("up.txt", &small, None)
        .await
        .unwrap_err();
    assert!(is_timeout(&err), "upload answer: {err}");
    assert!(err.to_string().contains("confirm"), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
    // The message of a timeout does not repeat the server's address.
    assert!(!err.to_string().contains("127.0.0.1"), "{err}");
}

#[tokio::test]
async fn an_upload_the_server_stops_reading_is_given_up() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    backend.test_connection().await.unwrap();
    let src = tempdir().unwrap();
    // Far more than the connection buffers hold, so the upload cannot be handed over
    // in one go.
    let big = src.path().join("big.bin");
    std::fs::write(&big, vec![0x5au8; 32 * 1024 * 1024]).unwrap();

    mock.set(|m| m.stall_uploads = true);
    let started = Instant::now();
    let err = backend
        .upload_file("big.bin", &big, None)
        .await
        .unwrap_err();
    assert!(is_timeout(&err), "{err}");
    assert!(err.to_string().contains("stalled"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// An upload that is slow but moving is not a stalled one: what is limited is the time
/// without progress, never the total.
#[tokio::test]
async fn a_long_upload_that_keeps_moving_is_not_timed_out() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    backend.test_connection().await.unwrap();
    // One small chunk every 100 ms for three times the idle limit.
    let chunks = 12u64;
    let body = futures::stream::unfold(0u64, move |sent| async move {
        if sent == chunks {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        Some((Ok(Bytes::from_static(b"0123456789")), sent + 1))
    });
    backend
        .put("slow.bin", Box::pin(body), chunks * 10, None)
        .await
        .unwrap();
    assert_eq!(mock.file("lightning-drop/slow.bin").unwrap().len(), 120);
}

#[tokio::test]
async fn a_delete_is_only_reported_done_when_the_object_is_gone() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    backend.test_connection().await.unwrap();
    let object = remote_object(&mock, "a.bin", b"data").await;

    // The server says "deleted" and keeps the object.
    mock.set(|m| m.pretend_to_delete = true);
    let err = backend.delete(&object.remote_path).await.unwrap_err();
    assert!(matches!(err, StorageError::Remote(_)), "{err}");
    mock.set(|m| m.pretend_to_delete = false);

    // A failure is a failure ...
    mock.set(|m| m.fail_deletes = 1);
    let err = backend.delete(&object.remote_path).await.unwrap_err();
    assert!(
        matches!(err, StorageError::HttpStatus { status: 500, .. }),
        "{err}"
    );
    assert!(mock.file(&object.stored_at()).is_some());
    // ... and the next attempt succeeds.
    backend.delete(&object.remote_path).await.unwrap();
    assert!(mock.file(&object.stored_at()).is_none());
    // Already gone is success too.
    backend.delete(&object.remote_path).await.unwrap();

    // A plain archive's folder goes with everything in it.
    mock.put_file("lightning-drop/share-1/photo.jpg", b"x".to_vec());
    backend.delete("share-1").await.unwrap();
    assert!(mock.file_paths().is_empty());
    assert_eq!(mock.dir_paths(), ["lightning-drop"]);

    // The drop folder itself is never a delete target.
    for whole_folder in ["", "/", "//"] {
        assert!(backend.delete(whole_folder).await.is_err());
    }
    assert_eq!(mock.dir_paths(), ["lightning-drop"]);
}

#[tokio::test]
async fn an_upload_the_server_did_not_keep_in_full_is_an_error_and_is_removed() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    mock.set(|m| m.truncate_uploads_to = Some(10));
    let src = tempdir().unwrap();
    let file = src.path().join("f.bin");
    std::fs::write(&file, vec![1u8; 4096]).unwrap();
    let tmp = tempdir().unwrap();
    for encryption in [ArchiveEncryption::E2ee, ArchiveEncryption::PlainDirect] {
        let err = archive_paths(
            &backend,
            Uuid::new_v4(),
            std::slice::from_ref(&file),
            encryption,
            tmp.path(),
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, StorageError::Remote(_)), "{err}");
        assert!(mock.file_paths().is_empty(), "{:?}", mock.file_paths());
        assert_eq!(mock.dir_paths(), ["lightning-drop"]);
    }
}

#[tokio::test]
async fn the_connection_test_needs_a_webdav_answer() {
    let mock = MockOpenList::start().await;
    // The folder is created on the first test.
    let backend = backend(&mock);
    assert!(mock.dir_paths().is_empty());
    backend.test_connection().await.unwrap();
    assert_eq!(mock.dir_paths(), ["lightning-drop"]);

    // Wrong password.
    let mut cfg = mock.config();
    cfg.password = "wrong".into();
    let wrong = OpenListBackend::with_timeouts(&cfg, quick()).unwrap();
    assert!(matches!(
        wrong.test_connection().await,
        Err(StorageError::Unauthorized)
    ));

    // An address that is not the WebDAV root (here: the API path, which answers 404
    // to everything) is not reported as working just because MKCOL "succeeds".
    let mut cfg = mock.config();
    cfg.endpoint_url = format!("{}/api", mock.base_url());
    let not_dav = OpenListBackend::with_timeouts(&cfg, quick()).unwrap();
    assert!(not_dav.test_connection().await.is_err());
}

/// The name in a link is whatever its author wrote. It used to be joined to the
/// download folder as it was: `../x` and absolute paths wrote wherever they pointed.
#[tokio::test]
async fn a_hostile_file_name_cannot_leave_or_overwrite() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let work = tempdir().unwrap();
    let dest = work.path().join("downloads");
    std::fs::create_dir(&dest).unwrap();
    let outside = work.path().join("outside.txt");
    let tmp = work.path().join("tmp");

    let absolute = outside.to_string_lossy().into_owned();
    let hostile_names = [
        "../outside.txt",
        "../../outside.txt",
        "..\\outside.txt",
        absolute.as_str(),
        "C:\\Windows\\System32\\outside.txt",
        "sub/dir/outside.txt",
        "..",
        ".",
        "",
        "con",
        "a:b.txt",
    ];
    for name in hostile_names {
        let link = remote_object(&mock, name, b"attacker's bytes").await;
        let received =
            download_e2ee_archive(&backend, &link.remote_path, &link.request(&dest, &tmp))
                .await
                .unwrap_or_else(|err| panic!("{name:?}: {err}"));
        let [path] = received.paths.as_slice() else {
            panic!("{name:?}: one file expected");
        };
        // Directly inside the download folder, whatever the name said.
        assert_eq!(path.parent(), Some(dest.as_path()), "{name:?} -> {path:?}");
        assert_eq!(std::fs::read(path).unwrap(), b"attacker's bytes");
    }
    assert!(!outside.exists());
    // Only the downloads folder and the temp folder exist next to each other.
    assert_eq!(names(work.path()), ["downloads", "tmp"]);
    assert_eq!(names(&dest).len(), hostile_names.len());
}

/// The target used to be created (and so emptied) before the first byte was decrypted:
/// a link with any key destroyed a file of the same name.
#[tokio::test]
async fn a_download_that_does_not_decrypt_touches_nothing() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let work = tempdir().unwrap();
    let dest = work.path().join("downloads");
    std::fs::create_dir(&dest).unwrap();
    let tmp = work.path().join("tmp");
    std::fs::write(dest.join("report.pdf"), b"my own report").unwrap();

    let mut link = remote_object(&mock, "report.pdf", &vec![9u8; 5000]).await;
    let right_key = std::mem::replace(&mut link.key_b64, encode_key(&generate_key()));
    let err = download_e2ee_archive(&backend, &link.remote_path, &link.request(&dest, &tmp))
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Crypto(_)), "{err}");
    assert_eq!(
        std::fs::read(dest.join("report.pdf")).unwrap(),
        b"my own report"
    );
    // No partial plaintext, no temp file, no cached ciphertext.
    assert_eq!(names(&dest), ["report.pdf"]);
    assert!(names(&tmp).is_empty());

    // With the right key the file arrives next to the existing one, twice over.
    link.key_b64 = right_key;
    for expected in ["report (2).pdf", "report (3).pdf"] {
        let received =
            download_e2ee_archive(&backend, &link.remote_path, &link.request(&dest, &tmp))
                .await
                .unwrap();
        assert_eq!(received.paths, [dest.join(expected)]);
        assert_eq!(received.bytes, 5000);
    }
    assert_eq!(
        std::fs::read(dest.join("report.pdf")).unwrap(),
        b"my own report"
    );
}

/// One damaged cached download used to fail every later attempt: it was only removed
/// after a successful decryption, and "nothing more to send" counted as complete.
#[tokio::test]
async fn a_bad_partial_download_does_not_poison_the_next_attempt() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let work = tempdir().unwrap();
    let dest = work.path().join("downloads");
    let tmp = work.path().join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let plain = vec![7u8; 20_000];
    let link = remote_object(&mock, "big.bin", &plain).await;
    let good = mock.file(&link.stored_at()).unwrap();
    let part = tmp.join(format!(
        "{}.part",
        blake3_hex(
            format!(
                "{}\ndav\n{}\n{}",
                link.share_id,
                backend.origin_id(),
                link.remote_path
            )
            .as_bytes()
        )
    ));
    let receive = || async {
        download_e2ee_archive(&backend, &link.remote_path, &link.request(&dest, &tmp)).await
    };

    // A cached download of the right length with a flipped bit.
    let mut damaged = good.clone();
    damaged[3000] ^= 1;
    std::fs::write(&part, &damaged).unwrap();
    mock.forget_requests();
    let received = receive().await.unwrap();
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
    let ranges: Vec<_> = mock
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET")
        .map(|r| r.range)
        .collect();
    // "Complete" according to the server, did not decrypt, fetched again in full.
    assert_eq!(
        ranges,
        [Some(format!("bytes={}-", good.len())), None],
        "{ranges:?}"
    );

    // Longer than the object, and a half that is not a prefix of it.
    for stale in [vec![1u8; good.len() + 500], vec![2u8; good.len() / 2]] {
        std::fs::write(&part, &stale).unwrap();
        let received = receive().await.unwrap();
        assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
    }

    // The object itself is damaged: the receive fails, leaves nothing behind ...
    mock.put_file(&link.stored_at(), damaged);
    let before = names(&dest);
    let err = receive().await.unwrap_err();
    assert!(matches!(err, StorageError::Crypto(_)), "{err}");
    assert_eq!(
        names(&dest),
        before,
        "no truncated plaintext in the destination"
    );
    assert!(names(&tmp).is_empty(), "{:?}", names(&tmp));
    // ... and once the object is repaired the very next attempt works.
    mock.put_file(&link.stored_at(), good);
    let received = receive().await.unwrap();
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
    assert!(names(&tmp).is_empty());
}

#[tokio::test]
async fn a_server_that_ignores_the_range_does_not_corrupt_the_download() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let work = tempdir().unwrap();
    let (dest, tmp) = (work.path().join("d"), work.path().join("t"));
    std::fs::create_dir_all(&tmp).unwrap();
    let plain = vec![3u8; 9000];
    let link = remote_object(&mock, "f.bin", &plain).await;
    let good = mock.file(&link.stored_at()).unwrap();
    let part = tmp.join(format!(
        "{}.part",
        blake3_hex(
            format!(
                "{}\ndav\n{}\n{}",
                link.share_id,
                backend.origin_id(),
                link.remote_path
            )
            .as_bytes()
        )
    ));
    std::fs::write(&part, &good[..4000]).unwrap();
    mock.set(|m| m.ignore_ranges = true);
    let received = download_e2ee_archive(&backend, &link.remote_path, &link.request(&dest, &tmp))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
}

/// A decrypted archive that cannot be unpacked used to stay in the temp folder as
/// plaintext, with the cached download next to it.
#[tokio::test]
async fn a_refused_archive_leaves_no_plaintext_behind() {
    use std::io::Write as _;
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let work = tempdir().unwrap();
    let (dest, tmp) = (work.path().join("d"), work.path().join("t"));

    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("fine.txt", options).unwrap();
    zip.write_all(b"fine").unwrap();
    zip.start_file("../../escaped.txt", options).unwrap();
    zip.write_all(b"planted").unwrap();
    let zip_bytes = zip.finish().unwrap().into_inner();

    let mut link = remote_object(&mock, "bundle.zip", &zip_bytes).await;
    link.is_zip = true;
    let err = download_e2ee_archive(&backend, &link.remote_path, &link.request(&dest, &tmp))
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
    assert!(names(&dest).is_empty(), "{:?}", names(&dest));
    assert!(names(&tmp).is_empty(), "{:?}", names(&tmp));
    assert_eq!(names(work.path()), ["d", "t"]);
}

/// The point of the signed address in the link: a receiver with no OpenList account at
/// all downloads the ciphertext with a plain GET and decrypts it with the link's key.
#[tokio::test]
async fn a_receiver_without_credentials_fetches_through_the_signed_address() {
    let mock = MockOpenList::start().await;
    let sender = backend(&mock);
    let src = tempdir().unwrap();
    let file = src.path().join("holiday.jpg");
    let plain = vec![0xabu8; 200_000];
    std::fs::write(&file, &plain).unwrap();
    let tmp = tempdir().unwrap();
    let archived = archive_paths(
        &sender,
        Uuid::new_v4(),
        &[file],
        ArchiveEncryption::E2ee,
        tmp.path(),
        None,
    )
    .await
    .unwrap();
    let link = Link::of(&archived.ticket);
    let fetch_url = link.fetch_url.clone().expect("the link carries an address");
    assert_eq!(archived.public_url.as_deref(), Some(fetch_url.as_str()));
    // Signed by the server, never computed here.
    assert!(fetch_url.contains("sign=AbC-_x%3D%3A0"), "{fetch_url}");
    mock.forget_requests();

    let work = tempdir().unwrap();
    let (dest, receiver_tmp) = (work.path().join("d"), work.path().join("t"));
    let progress = Arc::new(Mutex::new(Vec::new()));
    let mut request = link.request(&dest, &receiver_tmp);
    request.progress = Some({
        let progress = progress.clone();
        Arc::new(move |done, total| progress.lock().unwrap().push((done, total)))
    });
    let received = fetch_e2ee_archive(&fetch_url, &local_fetch(), &request)
        .await
        .unwrap();
    assert_eq!(received.paths, [dest.join("holiday.jpg")]);
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);

    // One anonymous GET to the signed path: no credentials, no API, no WebDAV.
    let requests = mock.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].method, "GET");
    assert!(requests[0].path.starts_with("/d/"), "{}", requests[0].path);
    assert_eq!(requests[0].authorization, None);

    let progress = progress.lock().unwrap();
    let (done, total) = *progress.last().unwrap();
    assert_eq!(done, total);
    assert_eq!(done, archived.uploaded_bytes);
    assert!(progress.windows(2).all(|w| w[0].0 <= w[1].0));
}

#[tokio::test]
async fn an_address_from_a_link_is_fetched_carefully() {
    let mock = MockOpenList::start().await;
    let sender = backend(&mock);
    let src = tempdir().unwrap();
    let file = src.path().join("a.bin");
    std::fs::write(&file, vec![5u8; 3000]).unwrap();
    let tmp = tempdir().unwrap();
    let archived = archive_paths(
        &sender,
        Uuid::new_v4(),
        &[file],
        ArchiveEncryption::E2ee,
        tmp.path(),
        None,
    )
    .await
    .unwrap();
    let link = Link::of(&archived.ticket);
    let fetch_url = link.fetch_url.clone().unwrap();
    let work = tempdir().unwrap();
    let (dest, rtmp) = (work.path().join("d"), work.path().join("t"));
    let fetch = |url: String, access: FetchAccess, link: Link| {
        let (dest, rtmp) = (dest.clone(), rtmp.clone());
        async move { fetch_e2ee_archive(&url, &access, &link.request(&dest, &rtmp)).await }
    };
    // Archiving asked the API for the signed link; only what the receiver does counts.
    mock.forget_requests();

    // By default a link may not point at this machine: the mock is on 127.0.0.1.
    let strict = FetchAccess {
        timeouts: quick(),
        ..FetchAccess::default()
    };
    let err = fetch(fetch_url.clone(), strict.clone(), link.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::UnsafeUrl(_)), "{err}");
    // Nor at a name that only resolves to it.
    let by_name = fetch_url.replace("127.0.0.1", "localhost");
    let err = fetch(by_name, strict.clone(), link.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::UnsafeUrl(_)), "{err}");
    // Other schemes are not fetched at all.
    for other in ["file:///etc/passwd", "ftp://example.com/x", "not a url"] {
        let err = fetch(other.into(), local_fetch(), link.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::UnsafeUrl(_)), "{other}: {err}");
    }
    assert_eq!(mock.count("GET"), 0, "nothing was requested");

    // A signature the server no longer accepts.
    mock.set(|m| m.expire_signatures = true);
    let err = fetch(fetch_url.clone(), local_fetch(), link.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::LinkExpired), "{err}");
    mock.set(|m| m.expire_signatures = false);

    // The object is gone.
    let gone = fetch_url.replace(&link.remote_path, "nothing-here.lenc");
    let err = fetch(gone, local_fetch(), link.clone()).await.unwrap_err();
    assert!(matches!(err, StorageError::NotFound(_)), "{err}");

    // More data than the link declared: the download stops at the ceiling instead of
    // filling the disk, and keeps nothing.
    mock.set(|m| m.pad_downloads_with = 1024 * 1024);
    let err = fetch(fetch_url.clone(), local_fetch(), link.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
    // Also when only the bytes themselves say so: what arrived up to the ceiling is not
    // kept for a later attempt to resume into the same refusal.
    mock.set(|m| m.hide_download_length = true);
    let err = fetch(fetch_url.clone(), local_fetch(), link.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
    assert!(names(&rtmp).is_empty(), "{:?}", names(&rtmp));
    mock.set(|m| {
        m.pad_downloads_with = 0;
        m.hide_download_length = false;
    });
    let mut understated = link.clone();
    understated.total_bytes = 10;
    let err = fetch(fetch_url.clone(), local_fetch(), understated)
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
    assert!(names(&dest).is_empty());

    // An error page that never ends is not read to its end.
    mock.set(|m| m.endless_error_body = true);
    let answered = tokio::time::timeout(
        Duration::from_secs(10),
        fetch(fetch_url.clone(), local_fetch(), link.clone()),
    )
    .await
    .expect("the error page was read without end");
    assert!(
        matches!(answered, Err(StorageError::HttpStatus { status: 500, .. })),
        "{answered:?}"
    );
    mock.set(|m| m.endless_error_body = false);

    // A stalled server.
    mock.set(|m| m.stall = true);
    let err = fetch(fetch_url.clone(), local_fetch(), link.clone())
        .await
        .unwrap_err();
    assert!(is_timeout(&err), "{err}");
    // The address, signature included, is in no error message.
    assert!(!err.to_string().contains("sign"), "{err}");
    mock.set(|m| m.stall = false);

    // OpenList answers a download with a redirect to the storage behind it.
    let storage = MockOpenList::start().await;
    storage.put_file(&link.stored_at(), mock.file(&link.stored_at()).unwrap());
    mock.set(|m| {
        m.redirect_downloads_to = Some(fetch_url.replace(&mock.base_url(), &storage.base_url()))
    });
    let received = fetch(fetch_url.clone(), local_fetch(), link.clone())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), vec![5u8; 3000]);
    assert_eq!(storage.count("GET"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_receives_of_one_link_at_once_do_not_share_a_partial_file() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let work = tempdir().unwrap();
    let (dest, tmp) = (work.path().join("d"), work.path().join("t"));
    let plain: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
    let link = remote_object(&mock, "same.bin", &plain).await;

    let receives = (0..4).map(|_| {
        let (backend, link, dest, tmp) = (backend.clone(), link.clone(), dest.clone(), tmp.clone());
        tokio::spawn(async move {
            download_e2ee_archive(&backend, &link.remote_path, &link.request(&dest, &tmp)).await
        })
    });
    let mut paths = Vec::new();
    for receive in receives.collect::<Vec<_>>() {
        let received = receive.await.unwrap().expect("every receive succeeds");
        assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
        paths.extend(received.paths);
    }
    paths.sort();
    paths.dedup();
    assert_eq!(paths.len(), 4, "four separate files: {paths:?}");
    assert_eq!(names(&dest).len(), 4);
    assert!(names(&tmp).is_empty(), "{:?}", names(&tmp));
}

#[tokio::test]
async fn archiving_reports_packing_and_upload_progress() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let src = tempdir().unwrap();
    let folder = src.path().join("album");
    std::fs::create_dir(&folder).unwrap();
    // `.jpg` is stored, so the archive is about as large as the files.
    std::fs::write(folder.join("a.jpg"), vec![1u8; 700_000]).unwrap();
    std::fs::write(folder.join("b.jpg"), vec![2u8; 300_000]).unwrap();
    let tmp = tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let progress: ArchiveProgressFn = {
        let seen = seen.clone();
        Arc::new(move |phase, done, total| seen.lock().unwrap().push((phase, done, total)))
    };
    let archived = archive_paths(
        &backend,
        Uuid::new_v4(),
        &[folder],
        ArchiveEncryption::E2ee,
        tmp.path(),
        Some(progress),
    )
    .await
    .unwrap();
    assert_eq!(archived.plain_bytes, 1_000_000);
    assert_eq!(archived.file_count, 2);

    let seen = seen.lock().unwrap();
    let of = |phase| -> Vec<(u64, u64)> {
        seen.iter()
            .filter(|(p, _, _)| *p == phase)
            .map(|(_, done, total)| (*done, *total))
            .collect()
    };
    let packing = of(ArchivePhase::Packing);
    assert_eq!(packing.last(), Some(&(1_000_000, 1_000_000)));
    let uploading = of(ArchivePhase::Uploading);
    assert_eq!(
        uploading.last(),
        Some(&(archived.uploaded_bytes, archived.uploaded_bytes))
    );
    assert!(
        uploading.len() > 2,
        "progress while uploading, not only at the end"
    );
    assert!(uploading.windows(2).all(|w| w[0].0 <= w[1].0));
    // Packing comes first.
    let first_upload = seen
        .iter()
        .position(|(p, _, _)| *p == ArchivePhase::Uploading)
        .unwrap();
    assert!(seen[..first_upload]
        .iter()
        .all(|(p, _, _)| *p == ArchivePhase::Packing));
}

/// Dropping the future (the user cancels, the app quits) must not leave the packed
/// plaintext ZIP in the temp folder.
#[tokio::test]
async fn an_abandoned_archive_leaves_no_plaintext_zip() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    backend.test_connection().await.unwrap();
    let src = tempdir().unwrap();
    let folder = src.path().join("docs");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("secret.txt"), vec![b's'; 8 * 1024 * 1024]).unwrap();
    let tmp = tempdir().unwrap();

    // The upload never finishes; the caller gives up after a moment.
    mock.set(|m| m.stall_uploads = true);
    let abandoned = tokio::time::timeout(
        Duration::from_millis(150),
        archive_paths(
            &backend,
            Uuid::new_v4(),
            std::slice::from_ref(&folder),
            ArchiveEncryption::E2ee,
            tmp.path(),
            None,
        ),
    )
    .await;
    assert!(abandoned.is_err(), "the upload was still running");
    assert!(names(tmp.path()).is_empty(), "{:?}", names(tmp.path()));

    // The same when the upload fails by itself.
    let err = archive_paths(
        &backend,
        Uuid::new_v4(),
        &[folder],
        ArchiveEncryption::E2ee,
        tmp.path(),
        None,
    )
    .await
    .unwrap_err();
    assert!(is_timeout(&err), "{err}");
    assert!(names(tmp.path()).is_empty());
}

#[tokio::test]
async fn nothing_to_send_and_missing_files_are_plain_errors() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let tmp = tempdir().unwrap();
    let err = archive_paths(
        &backend,
        Uuid::new_v4(),
        &[],
        ArchiveEncryption::E2ee,
        tmp.path(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, StorageError::Io(ref e) if e.kind() == io::ErrorKind::InvalidInput));
    let err = archive_paths(
        &backend,
        Uuid::new_v4(),
        &[tmp.path().join("gone.txt")],
        ArchiveEncryption::E2ee,
        tmp.path(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, StorageError::Io(ref e) if e.kind() == io::ErrorKind::NotFound));
    // Nothing was sent for either.
    assert_eq!(mock.requests(), []);
}

#[test]
fn the_account_fingerprint_follows_address_folder_and_user() {
    let cfg = OpenListConfig {
        endpoint_url: "https://alist.example.com/dav".into(),
        username: "alice".into(),
        password: "one".into(),
        base_dir: "drop".into(),
        ..Default::default()
    };
    let id = |cfg: &OpenListConfig| OpenListBackend::new(cfg).unwrap().origin_id();
    let base = id(&cfg);
    assert_eq!(base.len(), 32);
    // A new password is the same account.
    let mut changed = cfg.clone();
    changed.password = "two".into();
    assert_eq!(id(&changed), base);
    // Another user, folder or server is not.
    for change in [
        |c: &mut OpenListConfig| c.username = "bob".into(),
        |c: &mut OpenListConfig| c.base_dir = "other".into(),
        |c: &mut OpenListConfig| c.endpoint_url = "https://other.example.com/dav".into(),
    ] {
        let mut other = cfg.clone();
        change(&mut other);
        assert_ne!(id(&other), base);
    }
}

#[test]
fn the_wait_for_an_upload_answer_grows_with_its_size() {
    let timeouts = OpenListTimeouts::default();
    assert_eq!(timeouts.upload_answer_for(0), Duration::from_secs(120));
    // A gigabyte may take over an hour to reach a slow cloud drive.
    assert_eq!(
        timeouts.upload_answer_for(1024 * 1024 * 1024),
        Duration::from_secs(120 + 4096)
    );
}

/// Plain WebDAV is storage only: encrypted archives for the user's own devices work, a link
/// for other people is never made, and a plain (browser) archive is refused before anything
/// is uploaded.
#[tokio::test]
async fn plain_webdav_stores_archives_but_issues_no_links() {
    let mock = MockOpenList::start().await;
    let webdav = WebDavBackend::with_timeouts(&mock.config(), quick()).unwrap();
    assert!(webdav.link_issuer().is_none());
    assert_eq!(webdav.kind(), StorageKind::Webdav);
    // Same account, same fingerprint, whichever kind of backend reaches it: shares recorded
    // by one are found by the other.
    assert_eq!(webdav.origin_id(), backend(&mock).origin_id());
    webdav.test_connection().await.unwrap();

    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("notes.txt");
    std::fs::write(&file, b"for my other laptop").unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let archived = archive_paths(
        &webdav,
        Uuid::new_v4(),
        std::slice::from_ref(&file),
        ArchiveEncryption::E2ee,
        tmp.path(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(archived.public_url, None);
    let link = Link::of(&archived.ticket);
    assert_eq!(link.fetch_url, None);
    // No API call was made: plain WebDAV has none.
    assert!(mock.requests().iter().all(|r| !r.path.starts_with("/api/")));

    let out = tempfile::tempdir().unwrap();
    let received = download_e2ee_archive(
        &webdav,
        &link.remote_path,
        &link.request(out.path(), tmp.path()),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(&received.paths[0]).unwrap(),
        b"for my other laptop"
    );

    let before = mock.file_paths();
    let err = archive_paths(
        &webdav,
        Uuid::new_v4(),
        &[file],
        ArchiveEncryption::PlainDirect,
        tmp.path(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, StorageError::LinksUnsupported), "{err}");
    assert_eq!(mock.file_paths(), before);
}

#[tokio::test]
async fn a_folder_lists_what_is_directly_inside_it() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    backend.test_connection().await.unwrap();
    mock.put_file("lightning-drop/share/a b.bin", vec![1; 10]);
    mock.put_file("lightning-drop/share/sub/deeper.bin", vec![2; 3]);
    mock.put_file("lightning-drop/other.bin", vec![3; 4]);

    let mut entries = backend.list("share").await.unwrap();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(
        entries,
        [
            RemoteEntry {
                name: "a b.bin".into(),
                object: RemoteObject {
                    size: Some(10),
                    is_dir: false
                }
            },
            RemoteEntry {
                name: "sub".into(),
                object: RemoteObject {
                    size: None,
                    is_dir: true
                }
            },
        ]
    );
    assert_eq!(
        backend.stat("share").await.unwrap(),
        Some(RemoteObject {
            size: None,
            is_dir: true
        })
    );
    assert!(matches!(
        backend.list("missing").await,
        Err(StorageError::NotFound(_))
    ));
}

/// Parts small enough for a test: an archive over 64 KiB goes up in parts of about
/// 64 KiB, three at a time, with quick retries.
fn small_parts() -> UploadTuning {
    UploadTuning {
        single_object_max: 64 * 1024,
        min_part: 64 * 1024,
        max_parts: 8,
        concurrency: 3,
        attempts: 3,
        first_retry: Duration::from_millis(10),
        max_retry: Duration::from_millis(50),
    }
}

/// Content that does not repeat, so a part in the wrong place cannot decrypt by accident.
fn varied(len: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect()
}

/// The objects a share's parts were stored as, in order.
fn stored_parts(mock: &MockOpenList, share_id: Uuid) -> Vec<String> {
    let folder = format!("lightning-drop/{share_id}.lenc/");
    mock.file_paths()
        .into_iter()
        .filter(|path| path.starts_with(&folder))
        .collect()
}

async fn archive_in_parts(
    backend: &OpenListBackend,
    share_id: Uuid,
    file: &Path,
    tmp: &Path,
    progress: Option<ArchiveProgressFn>,
) -> Result<ArchivedShare, StorageError> {
    archive_paths_with(
        backend,
        share_id,
        &[file.to_path_buf()],
        ArchiveEncryption::E2ee,
        tmp,
        progress,
        &small_parts(),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_archive_goes_up_in_parallel_parts_and_comes_back_whole() {
    let mock = MockOpenList::start().await;
    // Slow per connection, so that parts really overlap.
    mock.set(|m| m.put_bytes_per_sec = Some(8 * 1024 * 1024));
    let backend = backend(&mock);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("film.mov");
    let plain = varied(500_000);
    std::fs::write(&file, &plain).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let progress: ArchiveProgressFn = {
        let seen = seen.clone();
        Arc::new(move |phase, done, total| seen.lock().unwrap().push((phase, done, total)))
    };
    let share_id = Uuid::new_v4();

    let archived = archive_in_parts(&backend, share_id, &file, tmp.path(), Some(progress))
        .await
        .unwrap();

    // A folder of whole parts whose concatenation is the encrypted stream.
    let parts = stored_parts(&mock, share_id);
    assert!(parts.len() >= 4 && parts.len() <= 8, "{parts:?}");
    for (index, path) in parts.iter().enumerate() {
        assert!(path.ends_with(&format!("/{}", part_name(index))), "{path}");
    }
    let joined: Vec<u8> = parts.iter().flat_map(|p| mock.file(p).unwrap()).collect();
    assert_eq!(
        joined.len() as u64,
        lightning_crypto::encrypted_len(plain.len() as u64, lightning_crypto::DEFAULT_CHUNK_SIZE)
    );
    assert_eq!(archived.uploaded_bytes, joined.len() as u64);
    assert!(joined.starts_with(b"LENC"));
    assert!(!joined.windows(64).any(|w| w == &plain[1000..1064]));
    assert!(
        mock.most_concurrent_uploads() >= 2,
        "parts went up one by one"
    );
    assert!(
        mock.most_concurrent_uploads() <= 3,
        "more at once than allowed"
    );
    // Nothing was written to disk on the way.
    assert!(names(tmp.path()).is_empty(), "{:?}", names(tmp.path()));

    // The link carries a server-signed address for every part, and nothing else.
    let link = Link::of(&archived.ticket);
    assert_eq!(link.remote_path, format!("{share_id}.lenc"));
    assert_eq!(link.fetch_url, None);
    assert_eq!(link.fetch_parts.len(), parts.len());
    assert!(link.fetch_parts.iter().all(|u| u.contains("sign=")));
    assert!(archived.has_public_link());
    assert!(archived.ticket.encode_uri().unwrap().len() < lightning_proto::MAX_LINK_CHARS);

    // Progress covers the whole upload and never goes back.
    let uploading: Vec<(u64, u64)> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(p, _, _)| *p == ArchivePhase::Uploading)
        .map(|(_, d, t)| (*d, *t))
        .collect();
    assert_eq!(
        uploading.last(),
        Some(&(archived.uploaded_bytes, archived.uploaded_bytes))
    );
    assert!(uploading.windows(2).all(|w| w[0].0 <= w[1].0));

    // Someone with only the link gets it back through the signed addresses ...
    mock.forget_requests();
    let work = tempfile::tempdir().unwrap();
    let (dest, rtmp) = (work.path().join("d"), work.path().join("t"));
    let received = fetch_e2ee_archive_parts(
        &link.fetch_parts,
        &local_fetch(),
        &link.request(&dest, &rtmp),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
    assert!(mock.requests().iter().all(|r| r.authorization.is_none()));
    assert_eq!(mock.count("GET"), parts.len());

    // ... and the user's own device through its account, finding the parts by listing.
    let received = download_e2ee_archive(&backend, &link.remote_path, &link.request(&dest, &rtmp))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
    assert!(names(&rtmp).is_empty());

    // Removing the share removes every part.
    backend
        .delete(&remote_delete_target(share_id, ArchiveEncryption::E2ee))
        .await
        .unwrap();
    assert!(mock.file_paths().is_empty(), "{:?}", mock.file_paths());
}

/// A download that broke off inside the third part continues there, in that part.
#[tokio::test]
async fn a_download_of_parts_continues_where_it_stopped() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("a.bin");
    let plain = varied(300_000);
    std::fs::write(&file, &plain).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let share_id = Uuid::new_v4();
    let archived = archive_in_parts(&backend, share_id, &file, tmp.path(), None)
        .await
        .unwrap();
    let link = Link::of(&archived.ticket);
    let parts: Vec<Vec<u8>> = stored_parts(&mock, share_id)
        .iter()
        .map(|p| mock.file(p).unwrap())
        .collect();
    assert!(parts.len() >= 3);
    let into_third = 100;
    let mut partial: Vec<u8> = parts[..2].concat();
    partial.extend_from_slice(&parts[2][..into_third]);

    let rtmp = tmp.path().join("receive");
    std::fs::create_dir_all(&rtmp).unwrap();
    let part_file = rtmp.join(format!(
        "{}.part",
        blake3_hex(
            format!(
                "{share_id}\ndav\n{}\n{}",
                backend.origin_id(),
                link.remote_path
            )
            .as_bytes()
        )
    ));
    std::fs::write(&part_file, &partial).unwrap();
    mock.forget_requests();

    let dest = tmp.path().join("out");
    let received = download_e2ee_archive(&backend, &link.remote_path, &link.request(&dest, &rtmp))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
    let gets: Vec<(String, Option<String>)> = mock
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET")
        .map(|r| (r.path.rsplit('/').next().unwrap().to_owned(), r.range))
        .collect();
    let mut expected = vec![(part_name(2), Some(format!("bytes={into_third}-")))];
    expected.extend((3..parts.len()).map(|i| (part_name(i), None)));
    assert_eq!(gets, expected);
    assert!(!part_file.exists());
}

/// A part the server fails is sent again, on its own; the others are not.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_part_is_retried_with_backoff() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    mock.set(|m| m.fail_puts = 2);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("a.bin");
    let plain = varied(300_000);
    std::fs::write(&file, &plain).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let share_id = Uuid::new_v4();
    let archived = archive_in_parts(&backend, share_id, &file, tmp.path(), None)
        .await
        .unwrap();
    let parts = stored_parts(&mock, share_id);
    assert_eq!(mock.count("PUT"), parts.len() + 2);
    let link = Link::of(&archived.ticket);
    let out = tempfile::tempdir().unwrap();
    let received = fetch_e2ee_archive_parts(
        &link.fetch_parts,
        &local_fetch(),
        &link.request(out.path(), &tmp.path().join("r")),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);

    // A server that keeps failing ends the archive after the last attempt, and what it
    // kept of it is removed.
    mock.set(|m| m.fail_puts = 1000);
    let share_id = Uuid::new_v4();
    let err = archive_in_parts(&backend, share_id, &file, tmp.path(), None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, StorageError::HttpStatus { status: 503, .. }),
        "{err}"
    );
    assert!(stored_parts(&mock, share_id).is_empty());
    assert!(!mock
        .dir_paths()
        .contains(&format!("lightning-drop/{share_id}.lenc")));

    // Refusals are not retried.
    mock.set(|m| m.fail_puts = 0);
    let mut cfg = mock.config();
    cfg.password = "wrong".into();
    let wrong = OpenListBackend::with_timeouts(&cfg, quick()).unwrap();
    mock.forget_requests();
    let err = archive_in_parts(&wrong, Uuid::new_v4(), &file, tmp.path(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Unauthorized), "{err}");
    assert_eq!(mock.count("PUT"), 0, "refused at the folder already");
}

/// Dropping the upload (the user cancels) stops every part; deleting the share's target
/// afterwards (what the service does) leaves nothing on the server.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_upload_in_parts_can_be_removed_completely() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    mock.set(|m| m.stall_uploads_after = Some(3));
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("a.bin");
    std::fs::write(&file, varied(600_000)).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let share_id = Uuid::new_v4();
    let abandoned = tokio::time::timeout(
        Duration::from_millis(300),
        archive_in_parts(&backend, share_id, &file, tmp.path(), None),
    )
    .await;
    assert!(abandoned.is_err(), "the upload was still running");
    let partial = stored_parts(&mock, share_id);
    assert!(!partial.is_empty(), "some parts were already up");

    backend
        .delete(&remote_delete_target(share_id, ArchiveEncryption::E2ee))
        .await
        .unwrap();
    // Give the server a moment to see the stopped requests end.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(stored_parts(&mock, share_id).is_empty());
    assert_eq!(mock.dir_paths(), ["lightning-drop"]);
}

/// A folder that is not a complete set of parts is not received as one.
#[tokio::test]
async fn an_incomplete_set_of_parts_is_refused() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("a.bin");
    std::fs::write(&file, varied(300_000)).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let share_id = Uuid::new_v4();
    let archived = archive_in_parts(&backend, share_id, &file, tmp.path(), None)
        .await
        .unwrap();
    let link = Link::of(&archived.ticket);
    let parts = stored_parts(&mock, share_id);
    let out = tmp.path().join("out");
    let rtmp = tmp.path().join("r");

    // A missing part in the middle: the names say so.
    let second = mock.file(&parts[1]).unwrap();
    backend
        .delete(&format!("{share_id}.lenc/{}", part_name(1)))
        .await
        .unwrap();
    let err = download_e2ee_archive(&backend, &link.remote_path, &link.request(&out, &rtmp))
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Remote(_)), "{err}");

    // The last part missing: the stream is cut short, which decryption notices.
    mock.put_file(&parts[1], second);
    let last = mock.file(&parts[parts.len() - 1]).unwrap();
    backend
        .delete(&format!("{share_id}.lenc/{}", part_name(parts.len() - 1)))
        .await
        .unwrap();
    let err = download_e2ee_archive(&backend, &link.remote_path, &link.request(&out, &rtmp))
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Crypto(_)), "{err}");

    // Parts in the wrong order through the link: decryption notices that too.
    mock.put_file(&parts[parts.len() - 1], last);
    let mut swapped = link.fetch_parts.clone();
    swapped.swap(1, 2);
    let err = fetch_e2ee_archive_parts(&swapped, &local_fetch(), &link.request(&out, &rtmp))
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::Crypto(_)), "{err}");
    assert!(names(&out).is_empty(), "{:?}", names(&out));
}

/// Not a test: how much parallel parts gain against a server that limits each connection,
/// and how much memory the upload takes. `cargo test -p lightning-storage --features
/// testing -- --ignored --nocapture upload_speed`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn upload_speed_single_object_against_parts() {
    fn peak_rss_kib() -> Option<u64> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
        line.split_whitespace().nth(1)?.parse().ok()
    }
    let size = 256 * 1024 * 1024;
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("big.bin");
    {
        use std::io::Write as _;
        let mut out = std::io::BufWriter::new(std::fs::File::create(&file).unwrap());
        let block = varied(1024 * 1024);
        for _ in 0..size / block.len() {
            out.write_all(&block).unwrap();
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let rss_before = peak_rss_kib();
    for (label, tuning) in [
        (
            "one object",
            UploadTuning {
                single_object_max: u64::MAX,
                ..UploadTuning::default()
            },
        ),
        (
            "parts x4",
            UploadTuning {
                single_object_max: 16 * 1024 * 1024,
                min_part: 16 * 1024 * 1024,
                concurrency: 4,
                ..UploadTuning::default()
            },
        ),
    ] {
        let mock = MockOpenList::start().await;
        mock.set(|m| {
            m.put_bytes_per_sec = Some(32 * 1024 * 1024);
            m.discard_uploads = true;
        });
        let backend = OpenListBackend::new(&mock.config()).unwrap();
        let started = Instant::now();
        archive_paths_with(
            &backend,
            Uuid::new_v4(),
            std::slice::from_ref(&file),
            ArchiveEncryption::E2ee,
            tmp.path(),
            None,
            &tuning,
        )
        .await
        .unwrap();
        let secs = started.elapsed().as_secs_f64();
        println!(
            "{label}: {:.1} s, {:.1} MiB/s, at most {} uploads at once",
            secs,
            size as f64 / secs / 1024.0 / 1024.0,
            mock.most_concurrent_uploads()
        );
    }
    // The mock keeps nothing of what it receives: the growth is the client's.
    println!(
        "peak RSS before {rss_before:?} KiB, after {:?} KiB",
        peak_rss_kib()
    );
}

#[tokio::test]
async fn credentials_never_cross_a_remote_proxy_in_clear_text() {
    use lightning_netenv::{NetEnv, ProxyEndpoint, Purpose};
    let mock = MockOpenList::start().await;
    // A server on the internet over http://, which the user explicitly allowed.
    let cfg = OpenListConfig {
        endpoint_url: "http://openlist.example.test/dav".into(),
        allow_insecure_http: true,
        ..mock.config()
    };
    let mut settings = lightning_netenv::ProxySettings::automatic();
    settings.mode = lightning_netenv::ProxyMode::Manual;
    settings.manual = Some(ProxyEndpoint::parse("http://proxy.example.test:3128").unwrap());
    let net = NetEnv::with_settings(settings);
    let backend = OpenListBackend::with_net(&cfg, quick(), &net).unwrap();
    assert!(backend.via_proxy());
    for result in [
        backend.test_connection().await,
        backend.links().check().await,
        backend.ensure_dir("x").await,
        backend.put_bytes("x/y", b"data".to_vec()).await,
        backend.get_bytes("x/y").await.map(drop),
    ] {
        assert!(
            matches!(result, Err(StorageError::CleartextThroughProxy(_))),
            "{result:?}"
        );
    }
    // An account without credentials has nothing to expose.
    let guest = OpenListConfig {
        username: String::new(),
        password: String::new(),
        ..cfg
    };
    let guest_backend = WebDavBackend::with_net(&guest, quick(), &net).unwrap();
    assert!(!matches!(
        guest_backend.ensure_dir("x").await,
        Err(StorageError::CleartextThroughProxy(_))
    ));
    assert!(mock.requests().is_empty());
    // ... and its requests are not stopped by the factory either: only clients that carry
    // credentials are kept off a remote proxy over plain http.
    assert_eq!(guest_backend.purpose_used(), Purpose::CloudDownload);
    assert_eq!(backend.webdav().purpose_used(), Purpose::OpenList);
    let in_address = OpenListConfig {
        endpoint_url: "http://u:p@openlist.example.test/dav".into(),
        ..guest
    };
    let in_address = WebDavBackend::with_net(&in_address, quick(), &net).unwrap();
    assert_eq!(in_address.purpose_used(), Purpose::OpenList);
    assert!(matches!(
        in_address.ensure_dir("x").await,
        Err(StorageError::CleartextThroughProxy(_))
    ));
}

#[test]
fn the_per_service_proxy_is_checked_and_used_outside_a_service() {
    let mut cfg = OpenListConfig {
        endpoint_url: "https://openlist.example.com/dav".into(),
        proxy_url: Some("127.0.0.1:7890".into()),
        ..OpenListConfig::default()
    };
    assert_eq!(
        cfg.proxy_override().unwrap().unwrap().display(),
        "127.0.0.1:7890"
    );
    let backend = OpenListBackend::new(&cfg).unwrap();
    assert!(backend.via_proxy());
    cfg.proxy_url = Some("   ".into());
    assert_eq!(cfg.proxy_override().unwrap(), None);
}

/// The parts of a large archive come down over several connections at once, appended in
/// order; nothing downloaded ahead stays behind, also when the receive is dropped mid-way.
#[tokio::test(flavor = "multi_thread")]
async fn the_parts_of_a_link_download_at_the_same_time() {
    let mock = MockOpenList::start().await;
    let backend = backend(&mock);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("film.mov");
    let plain = varied(500_000);
    std::fs::write(&file, &plain).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let archived = archive_in_parts(&backend, Uuid::new_v4(), &file, tmp.path(), None)
        .await
        .unwrap();
    let link = Link::of(&archived.ticket);
    assert!(link.fetch_parts.len() >= 4, "{:?}", link.fetch_parts);

    // About 0.3 s a part: one after the other would take well over a second.
    mock.set(|m| m.get_bytes_per_sec = Some(256 * 1024));
    let work = tempfile::tempdir().unwrap();
    let (dest, rtmp) = (work.path().join("d"), work.path().join("t"));
    let received = fetch_e2ee_archive_parts(
        &link.fetch_parts,
        &local_fetch(),
        &link.request(&dest, &rtmp),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
    let most = mock.most_concurrent_downloads();
    assert!(most >= 2, "the parts came down one by one");
    assert!(most <= 1 + crate::parts::PARTS_AHEAD, "{most} at once");
    assert!(names(&rtmp).is_empty(), "{:?}", names(&rtmp));

    // Dropped while parts are downloading ahead: their files go with it.
    let dest2 = work.path().join("d2");
    let (access, req) = (local_fetch(), link.request(&dest2, &rtmp));
    let receive = fetch_e2ee_archive_parts(&link.fetch_parts, &access, &req);
    // At this rate the whole archive takes well over half a second even four at a time.
    let finished = tokio::time::timeout(Duration::from_millis(200), receive)
        .await
        .is_ok();
    assert!(!finished, "the receive was not cut short");
    let left: Vec<String> = names(&rtmp)
        .into_iter()
        .filter(|n| n.ends_with(".ahead"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    assert!(names(&dest2).is_empty(), "{:?}", names(&dest2));
}
