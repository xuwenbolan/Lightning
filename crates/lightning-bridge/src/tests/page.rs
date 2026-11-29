//! What the phone's browser loads besides the API: the icons, the manifest, and the way
//! there from an address typed without `https://`.

use super::*;

/// Width and height from a PNG's IHDR chunk.
fn png_size(png: &[u8]) -> (u32, u32) {
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "a PNG");
    let be = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    (be(16), be(20))
}

#[tokio::test]
async fn the_manifest_and_every_icon_it_names_are_served() {
    let fx = Fixture::start(Mode::Tls).await;
    let page = fx.anonymous("/").await.text().await.unwrap();
    for link in [
        r#"<link rel="manifest" href="/manifest.webmanifest" />"#,
        r#"<link rel="icon" type="image/png" sizes="32x32" href="/icon-32.png" />"#,
        r#"<link rel="apple-touch-icon" href="/icon-180.png" />"#,
    ] {
        assert!(page.contains(link), "{link}");
    }

    let response = fx.anonymous("/manifest.webmanifest").await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/manifest+json"
    );
    let csp = response.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap();
    assert!(csp.contains("manifest-src 'self'"), "{csp}");
    let manifest: serde_json::Value = response.json().await.unwrap();
    assert_eq!(manifest["start_url"], "/");
    assert_eq!(manifest["display"], "standalone");
    let mut icons: Vec<(String, String)> = manifest["icons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["src"].as_str().unwrap().into(),
                i["sizes"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(manifest["icons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["purpose"] == "maskable"));
    icons.push(("/icon-32.png".into(), "32x32".into()));
    icons.push(("/icon-180.png".into(), "180x180".into()));
    for (src, sizes) in icons {
        let response = fx.anonymous(&src).await;
        assert_eq!(response.status(), 200, "{src}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
        let (w, h) = png_size(&response.bytes().await.unwrap());
        assert_eq!(format!("{w}x{h}"), sizes, "{src}");
    }
    fx.shutdown().await;
}

/// MW-03: `192.168.1.23:53318` typed into a browser is plain HTTP. The TLS port answered it
/// with bytes no browser could show; now it sends the browser to the HTTPS page.
#[tokio::test]
async fn plain_http_on_the_tls_port_is_sent_to_https() {
    let fx = Fixture::start(Mode::Tls).await;
    let host = fx.addr.to_string();

    let response = exchange(
        fx.addr,
        format!("GET /?t=secret HTTP/1.1\r\nHost: {host}\r\n\r\n"),
    )
    .await;
    assert_eq!(status_of(&response), "HTTP/1.1 307 Temporary Redirect");
    let lower = response.to_ascii_lowercase();
    assert!(
        lower.contains(&format!("location: https://{host}/\r\n")),
        "{response}"
    );
    assert!(
        lower.contains("cache-control: no-store"),
        "not remembered: {response}"
    );

    // Nothing but page loads, and only for this machine's own names.
    let post = exchange(
        fx.addr,
        format!("POST /api/v1/clipboard HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert_eq!(status_of(&post), "HTTP/1.1 426 Upgrade Required");
    let rebound = exchange(
        fx.addr,
        "GET / HTTP/1.1\r\nHost: attacker.example\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status_of(&rebound), "HTTP/1.1 421 Misdirected Request");

    // HTTPS on the same port is unaffected.
    assert_eq!(fx.anonymous("/api/v1/health").await.status(), 200);
    fx.shutdown().await;
}

/// The page tells a transfer the computer stopped from a network failure by the error code
/// the API answers with, and says so in both languages. (The page has no script test
/// harness; this keeps the code and its wording from drifting apart from the server.)
#[test]
fn the_page_knows_the_desktop_cancel_in_both_languages() {
    let page = crate::web_ui::PAGE_JS;
    assert_eq!(
        crate::http::ApiError::CANCELLED_BY_DESKTOP.code,
        "cancelled_by_desktop"
    );
    assert!(page.contains("const CANCELLED_BY_DESKTOP = 'cancelled_by_desktop';"));
    assert!(page.contains("cancelled_by_desktop: 'Cancelled on the computer',"));
    assert!(page.contains("cancelled_by_desktop: '电脑端已取消',"));
    // Never retried by itself: the send loop stops the file before the retry logic runs.
    let send = &page[page.find("async function send(item)").unwrap()..];
    let caught = send
        .find("if (stop.kind === CANCELLED_BY_DESKTOP)")
        .unwrap();
    let retry = send.find("++item.attempts > AUTO_RETRIES ||").unwrap();
    assert!(caught < retry);
}
