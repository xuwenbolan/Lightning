//! Resumable uploads (`/api/v1/uploads`): a phone's upload survives a lost connection.

use super::*;

impl Fixture {
    /// Declare an upload and return its id.
    async fn open_upload(&self, name: &str, size: u64) -> String {
        let response = self
            .post("/api/v1/uploads")
            .json(&serde_json::json!({ "name": name, "size": size }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
        let status: serde_json::Value = response.json().await.unwrap();
        assert_eq!(status["offset"], 0);
        assert_eq!(status["complete"], false);
        status["id"].as_str().unwrap().to_owned()
    }

    async fn put_piece(&self, id: &str, offset: u64, bytes: &[u8]) -> reqwest::Response {
        self.client
            .put(self.url(&format!("/api/v1/uploads/{id}")))
            .bearer_auth(&self.token)
            .header("upload-offset", offset.to_string())
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap()
    }

    async fn upload_status(&self, id: &str) -> (u16, serde_json::Value) {
        let response = self
            .get(&format!("/api/v1/uploads/{id}"))
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = response.json().await.unwrap_or_default();
        (status, body)
    }

    /// Wait until the desktop holds `offset` bytes of upload `id`.
    async fn wait_for_offset(&self, id: &str, offset: u64) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (_, status) = self.upload_status(id).await;
            if status["offset"] == offset {
                return;
            }
            assert!(Instant::now() < deadline, "stuck at {status}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The head of a raw `PUT` of a piece that claims `len` bytes.
    fn piece_head(&self, id: &str, offset: u64, len: usize) -> String {
        format!(
            "PUT /api/v1/uploads/{id} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\
             Upload-Offset: {offset}\r\nContent-Length: {len}\r\n\r\n",
            self.addr, self.token
        )
    }
}

fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

#[tokio::test]
async fn a_file_sent_in_pieces_gets_its_name_only_when_complete() {
    let fx = Fixture::start(Mode::Tls).await;
    let id = fx.open_upload("holiday.mp4", 10).await;
    fx.delegate.wait_for("upload holiday.mp4: began").await;

    let first = fx.put_piece(&id, 0, b"hello").await;
    assert_eq!(first.status(), 200);
    let first: serde_json::Value = first.json().await.unwrap();
    assert_eq!(
        (first["offset"].as_u64(), first["complete"].as_bool()),
        (Some(5), Some(false))
    );
    assert!(
        !fx.saved_files().contains(&"holiday.mp4".to_owned()),
        "half a file never has the final name: {:?}",
        fx.saved_files()
    );

    let last: serde_json::Value = fx.put_piece(&id, 5, b"world").await.json().await.unwrap();
    assert_eq!(last["complete"], true);
    assert_eq!(last["saved_name"], "holiday.mp4");
    assert_eq!(fx.saved_files(), ["holiday.mp4"]);
    assert_eq!(
        std::fs::read(fx.delegate.save_dir.join("holiday.mp4")).unwrap(),
        b"helloworld"
    );
    fx.delegate
        .wait_for("upload holiday.mp4: completed 10 as holiday.mp4")
        .await;

    // The final answer was lost: asking again (or resending the last piece) tells the same,
    // and saves nothing twice.
    let (code, status) = fx.upload_status(&id).await;
    assert_eq!((code, status["complete"].as_bool()), (200, Some(true)));
    assert_eq!(fx.put_piece(&id, 10, b"").await.status(), 200);
    assert_eq!(fx.saved_files(), ["holiday.mp4"]);
    fx.shutdown().await;
}

#[tokio::test]
async fn an_upload_cut_in_the_middle_of_a_piece_resumes_where_the_bytes_stopped() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let video = payload(400 * 1024);
    let id = fx.open_upload("clip.mp4", video.len() as u64).await;

    // 300 kB of a piece meant to carry all of it, then the phone leaves the Wi-Fi.
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    let head = fx.piece_head(&id, 0, video.len());
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&video[..300 * 1024]).await.unwrap();
    fx.wait_for_offset(&id, 300 * 1024).await;
    drop(stream);

    // Back on the network: only the rest travels.
    let rest = fx.put_piece(&id, 300 * 1024, &video[300 * 1024..]).await;
    assert_eq!(rest.status(), 200);
    assert_eq!(fx.saved_files(), ["clip.mp4"]);
    assert_eq!(
        std::fs::read(fx.delegate.save_dir.join("clip.mp4")).unwrap(),
        video
    );
    fx.delegate
        .wait_for(&format!(
            "upload clip.mp4: completed {} as clip.mp4",
            video.len()
        ))
        .await;
    assert!(!fx.delegate.log().iter().any(|l| l.contains("interrupted")));
    fx.shutdown().await;
}

/// The phone gave up on a connection the desktop still thinks is alive (the browser was
/// frozen with the screen off, the Wi-Fi changed). The resume must not wait for that
/// connection's idle timeout, a minute by default.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_piece_takes_over_from_a_connection_that_hangs() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let data = payload(256 * 1024);
    let id = fx.open_upload("scan.pdf", data.len() as u64).await;

    let mut hanging = TcpStream::connect(fx.addr).await.unwrap();
    hanging
        .write_all(fx.piece_head(&id, 0, data.len()).as_bytes())
        .await
        .unwrap();
    hanging.write_all(&data[..100 * 1024]).await.unwrap();
    fx.wait_for_offset(&id, 100 * 1024).await;

    let started = Instant::now();
    let resumed = fx.put_piece(&id, 100 * 1024, &data[100 * 1024..]).await;
    assert_eq!(resumed.status(), 200);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        std::fs::read(fx.delegate.save_dir.join("scan.pdf")).unwrap(),
        data
    );

    // The old request is told it lost the upload, and where it stood.
    let head = read_head(&mut hanging).await;
    assert_eq!(status_of(&head), "HTTP/1.1 409 Conflict");
    assert!(head.to_ascii_lowercase().contains("upload-offset: "));
    fx.shutdown().await;
}

/// The user presses Stop on the desktop while a piece is arriving: the piece is answered
/// `cancelled_by_desktop`, the temporary file is removed, and the upload can never be
/// resumed: asking where it stands and sending the rest are both refused the same way.
#[tokio::test]
async fn an_upload_cancelled_on_the_desktop_during_a_piece_cannot_be_resumed() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let video = payload(400 * 1024);
    let id = fx.open_upload("clip.mp4", video.len() as u64).await;
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    stream
        .write_all(fx.piece_head(&id, 0, video.len()).as_bytes())
        .await
        .unwrap();
    stream.write_all(&video[..300 * 1024]).await.unwrap();
    fx.wait_for_offset(&id, 300 * 1024).await;

    fx.delegate.cancel("upload clip.mp4");
    let head = read_head(&mut stream).await;
    assert_eq!(status_of(&head), "HTTP/1.1 410 Gone");
    let (rest, _) = read_until_closed(&mut stream, Duration::from_secs(2)).await;
    assert!(contains(&rest, b"cancelled_by_desktop"));
    fx.delegate.wait_for("upload clip.mp4: cancelled").await;
    assert!(fx.saved_files().is_empty(), "{:?}", fx.saved_files());

    let (code, body) = fx.upload_status(&id).await;
    assert_eq!(
        (code, body["error"].as_str()),
        (410, Some("cancelled_by_desktop"))
    );
    let resumed = fx.put_piece(&id, 300 * 1024, &video[300 * 1024..]).await;
    assert_eq!(
        error_of(resumed).await,
        (410, "cancelled_by_desktop".into())
    );
    assert!(fx.saved_files().is_empty(), "{:?}", fx.saved_files());
    let log = fx.delegate.log();
    assert_eq!(
        log,
        ["upload clip.mp4: began", "upload clip.mp4: cancelled"]
    );

    // Starting the file again is a new upload, and works.
    let again = fx.open_upload("clip.mp4", video.len() as u64).await;
    assert_eq!(fx.put_piece(&again, 0, &video).await.status(), 200);
    assert_eq!(fx.saved_files(), ["clip.mp4"]);
    fx.shutdown().await;
}

/// Between two pieces nothing is arriving, and a cancel still ends the upload at once: the
/// desktop does not wait for the phone to send the next piece (it may never).
#[tokio::test]
async fn an_upload_cancelled_between_pieces_ends_at_once() {
    let fx = Fixture::start(Mode::Tls).await;
    let id = fx.open_upload("holiday.mp4", 10).await;
    assert_eq!(fx.put_piece(&id, 0, b"hello").await.status(), 200);

    fx.delegate.cancel("upload holiday.mp4");
    fx.delegate.wait_for("upload holiday.mp4: cancelled").await;
    assert!(fx.saved_files().is_empty(), "{:?}", fx.saved_files());
    let resumed = fx.put_piece(&id, 5, b"world").await;
    assert_eq!(
        error_of(resumed).await,
        (410, "cancelled_by_desktop".into())
    );
    assert!(fx.saved_files().is_empty(), "{:?}", fx.saved_files());
    fx.shutdown().await;
}

#[tokio::test]
async fn offsets_past_what_arrived_are_refused_and_earlier_ones_resend() {
    let fx = Fixture::start(Mode::Tls).await;
    let id = fx.open_upload("notes.txt", 4).await;

    let gap = fx.put_piece(&id, 2, b"cd").await;
    assert_eq!(gap.status(), 409);
    assert_eq!(gap.headers()["upload-offset"], "0");
    assert_eq!(error_of(gap).await.1, "offset_mismatch");

    assert_eq!(fx.put_piece(&id, 0, b"abc").await.status(), 200);
    // The phone is not sure the last bytes arrived and sends from an earlier offset.
    let resent: serde_json::Value = fx.put_piece(&id, 1, b"XYZ").await.json().await.unwrap();
    assert_eq!(resent["complete"], true);
    assert_eq!(
        std::fs::read(fx.delegate.save_dir.join("notes.txt")).unwrap(),
        b"aXYZ"
    );

    // More than was declared is refused, and nothing of it is kept.
    let id = fx.open_upload("short.txt", 2).await;
    let over = fx.put_piece(&id, 0, b"abc").await;
    assert_eq!(over.status(), 413);
    let (_, status) = fx.upload_status(&id).await;
    assert_eq!(status["offset"], 0);
    fx.shutdown().await;
}

#[tokio::test]
async fn a_cancelled_upload_leaves_nothing_and_is_reported() {
    let fx = Fixture::start(Mode::Tls).await;
    let id = fx.open_upload("big.mov", 1000).await;
    fx.put_piece(&id, 0, &payload(400)).await;
    assert_eq!(fx.saved_files().len(), 1, "the temporary file");

    let cancelled = fx
        .client
        .delete(fx.url(&format!("/api/v1/uploads/{id}")))
        .bearer_auth(&fx.token)
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled.status(), 204);
    fx.delegate.wait_for("upload big.mov: interrupted").await;
    assert!(fx.saved_files().is_empty(), "{:?}", fx.saved_files());
    assert_eq!(fx.upload_status(&id).await.0, 404);
    assert_eq!(fx.put_piece(&id, 400, b"x").await.status(), 404);
    fx.shutdown().await;
}

#[tokio::test]
async fn an_upload_nobody_comes_back_for_is_dropped_with_its_temporary_file() {
    let limits = BridgeLimits {
        resumable_upload_ttl: Duration::from_millis(200),
        ..BridgeLimits::default()
    };
    let fx = Fixture::start_with(Mode::Tls, limits).await;
    let id = fx.open_upload("left.jpg", 1000).await;
    fx.put_piece(&id, 0, &payload(10)).await;

    fx.delegate.wait_for("upload left.jpg: interrupted").await;
    assert!(fx.saved_files().is_empty(), "{:?}", fx.saved_files());
    assert_eq!(fx.upload_status(&id).await.0, 404);
    fx.shutdown().await;
}

#[tokio::test]
async fn shutdown_drops_unfinished_uploads() {
    let fx = Fixture::start(Mode::Tls).await;
    let id = fx.open_upload("away.jpg", 1000).await;
    fx.put_piece(&id, 0, &payload(10)).await;
    let delegate = fx.delegate.clone();
    let save_dir = fx.delegate.save_dir.clone();
    fx.shutdown().await;
    delegate.wait_for("upload away.jpg: interrupted").await;
    assert!(saved_in(&save_dir).is_empty());
}

#[tokio::test]
async fn names_are_made_safe_and_empty_files_work() {
    let fx = Fixture::start(Mode::Tls).await;
    let id = fx.open_upload("../../outside.txt", 0).await;
    let done: serde_json::Value = fx.put_piece(&id, 0, b"").await.json().await.unwrap();
    assert_eq!(done["complete"], true);
    assert_eq!(fx.saved_files(), ["outside.txt"]);
    assert!(!fx.dir.path().join("outside.txt").exists());
    fx.shutdown().await;
}

#[tokio::test]
async fn uploads_are_bounded_and_only_for_bearer_clients() {
    let fx = Fixture::start(Mode::Tls).await;
    let mut ids = Vec::new();
    for i in 0..8 {
        ids.push(fx.open_upload(&format!("{i}.jpg"), 10).await);
    }
    let refused = fx
        .post("/api/v1/uploads")
        .json(&serde_json::json!({ "name": "9.jpg", "size": 10 }))
        .send()
        .await
        .unwrap();
    assert_eq!(error_of(refused).await, (503, "busy".into()));
    // Finishing one makes room.
    fx.put_piece(&ids[0], 0, &payload(10)).await;
    fx.open_upload("9.jpg", 10).await;

    for bad in [
        serde_json::json!({ "name": "x" }),
        serde_json::json!({ "name": "x", "size": -1 }),
    ] {
        let response = fx.post("/api/v1/uploads").json(&bad).send().await.unwrap();
        assert_eq!(response.status(), 400);
    }
    let anonymous = fx
        .client
        .post(fx.url("/api/v1/uploads"))
        .json(&serde_json::json!({ "name": "x", "size": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);
    assert_eq!(fx.upload_status(&Uuid::new_v4().to_string()).await.0, 404);
    fx.shutdown().await;
}

#[tokio::test]
async fn the_signed_channel_is_sent_to_the_one_request_upload() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    let signer = fx.signer().await;
    let body = br#"{"name":"x.txt","size":1}"#;
    let request = signer
        .request("POST", "/api/v1/uploads", Some(("application/json", body)))
        .await;
    let response = fx.send_signed("POST", "/api/v1/uploads", &request).await;
    assert_eq!(response.status(), 400);
    assert!(fx.saved_files().is_empty());
    fx.shutdown().await;
}

/// A page reloaded in the middle of an upload forgets it; the desktop must not hold that
/// against the phone for the whole time to live.
#[tokio::test]
async fn uploads_a_phone_walked_away_from_make_room_for_new_ones() {
    let limits = BridgeLimits {
        transfer_idle_timeout: Duration::from_millis(300),
        ..BridgeLimits::default()
    };
    let fx = Fixture::start_with(Mode::Tls, limits).await;
    let mut ids = Vec::new();
    for i in 0..8 {
        ids.push(fx.open_upload(&format!("{i}.jpg"), 10).await);
    }
    // Fresh ones are not taken away.
    let refused = fx
        .post("/api/v1/uploads")
        .json(&serde_json::json!({ "name": "8.jpg", "size": 10 }))
        .send()
        .await
        .unwrap();
    assert_eq!(error_of(refused).await, (503, "busy".into()));

    tokio::time::sleep(Duration::from_millis(350)).await;
    // Every upload but the first is still in use.
    for id in &ids[1..] {
        assert_eq!(fx.upload_status(id).await.0, 200);
    }
    fx.open_upload("8.jpg", 10).await;
    fx.delegate.wait_for("upload 0.jpg: interrupted").await;
    assert_eq!(fx.upload_status(&ids[0]).await.0, 404);
    assert_eq!(fx.upload_status(&ids[1]).await.0, 200);
    fx.shutdown().await;
}

/// What the phone page sends arrives with the system's download mark, like a file posted to
/// `/api/v1/files` (SP-10): a program from a phone must not open without SmartScreen's
/// questions. Windows only: Linux has no such mark, and on macOS the attribute is set the
/// same way through `lightning_storage::mark_received`.
#[cfg(windows)]
#[tokio::test]
async fn a_file_sent_in_pieces_carries_the_download_mark() {
    let fx = Fixture::start(Mode::Tls).await;
    let id = fx.open_upload("setup.exe", 4).await;
    let done: serde_json::Value = fx.put_piece(&id, 0, b"MZ!!").await.json().await.unwrap();
    assert_eq!(done["complete"], true);
    let mut zone = fx.delegate.save_dir.join("setup.exe").into_os_string();
    zone.push(":Zone.Identifier");
    let mark = std::fs::read_to_string(zone).expect("the received file has no zone");
    assert!(mark.contains("ZoneId=3"), "{mark}");
    fx.shutdown().await;
}
