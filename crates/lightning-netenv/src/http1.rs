//! Just enough HTTP/1.1 for a proxy: read and parse a request or response head, write one
//! back. Bodies are never parsed; after the head the bytes are spliced through.

use std::io;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

/// The largest head accepted. Proxy requests are a request line and a few headers.
pub(crate) const MAX_HEAD: usize = 16 * 1024;

/// A request or response head, and the bytes that arrived after it.
#[derive(Debug)]
pub(crate) struct Head {
    /// `CONNECT host:443 HTTP/1.1` or `HTTP/1.1 200 Connection established`.
    pub first_line: String,
    /// In arrival order; names as sent.
    pub headers: Vec<(String, String)>,
    /// Read past the head: the start of the body or of the tunnelled stream.
    pub rest: Vec<u8>,
}

impl Head {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// `(method, target, version)` of a request line.
    pub(crate) fn request_line(&self) -> Option<(&str, &str, &str)> {
        let mut parts = self.first_line.split(' ').filter(|p| !p.is_empty());
        let method = parts.next()?;
        let target = parts.next()?;
        let version = parts.next()?;
        version
            .starts_with("HTTP/1.")
            .then_some((method, target, version))
    }

    /// The status code of a response line.
    pub(crate) fn status(&self) -> Option<u16> {
        let mut parts = self.first_line.split(' ').filter(|p| !p.is_empty());
        parts.next().filter(|v| v.starts_with("HTTP/1."))?;
        parts.next()?.parse().ok()
    }
}

/// Read a head (up to the blank line) within `timeout`.
pub(crate) async fn read_head<R: AsyncRead + Unpin>(
    reader: &mut R,
    timeout: Duration,
) -> io::Result<Head> {
    tokio::time::timeout(timeout, read_head_inner(reader))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no complete HTTP head in time"))?
}

async fn read_head_inner<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Head> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = find_head_end(&buf) {
            return parse_head(&buf[..end], buf[end..].to_vec());
        }
        if buf.len() > MAX_HEAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP head too large",
            ));
        }
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before the HTTP head ended",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// The index just past `\r\n\r\n`.
fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

fn parse_head(head: &[u8], rest: Vec<u8>) -> io::Result<Head> {
    let text = std::str::from_utf8(head)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "HTTP head is not text"))?;
    let mut lines = text.split("\r\n");
    let first_line = lines.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed header"))?;
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
    }
    Ok(Head {
        first_line,
        headers,
        rest,
    })
}

/// Write a whole head: the first line, the headers and the blank line.
pub(crate) async fn write_head<W: AsyncWrite + Unpin>(
    writer: &mut W,
    first_line: &str,
    headers: &[(&str, &str)],
) -> io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut out = String::with_capacity(256);
    out.push_str(first_line);
    out.push_str("\r\n");
    for (name, value) in headers {
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    writer.write_all(out.as_bytes()).await?;
    writer.flush().await
}

/// A short error answer that closes the connection.
pub(crate) async fn write_status<W: AsyncWrite + Unpin>(
    writer: &mut W,
    status: u16,
    reason: &str,
    extra: &[(&str, &str)],
) -> io::Result<()> {
    let mut headers = vec![("Content-Length", "0"), ("Connection", "close")];
    headers.extend_from_slice(extra);
    write_head(writer, &format!("HTTP/1.1 {status} {reason}"), &headers).await
}

/// `host:port` -> `(host, port)`; `[::1]:443` -> `("::1", 443)`.
pub(crate) fn split_authority(authority: &str) -> Option<(String, u16)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        return Some((host.to_owned(), port.parse().ok()?));
    }
    let (host, port) = authority.rsplit_once(':')?;
    if host.is_empty() || host.contains(':') {
        return None;
    }
    Some((host.to_owned(), port.parse().ok()?))
}

/// `host:port` for a CONNECT line or a Host header, with brackets for IPv6.
pub(crate) fn authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn heads_are_read_and_the_rest_is_kept() {
        let raw = b"CONNECT relay.example:443 HTTP/1.1\r\nHost: relay.example:443\r\nProxy-Authorization: Basic eA==\r\n\r\nTLS";
        let head = read_head(&mut &raw[..], Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(
            head.request_line(),
            Some(("CONNECT", "relay.example:443", "HTTP/1.1"))
        );
        assert_eq!(head.header("proxy-authorization"), Some("Basic eA=="));
        assert_eq!(head.rest, b"TLS");
        let response = b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n";
        let head = read_head(&mut &response[..], Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(head.status(), Some(407));
    }

    #[tokio::test]
    async fn bad_heads_are_errors() {
        let cut = b"GET / HTTP/1.1\r\nHost: x\r\n";
        assert!(read_head(&mut &cut[..], Duration::from_secs(1))
            .await
            .is_err());
        let huge = vec![b'a'; MAX_HEAD + 4096];
        assert!(read_head(&mut &huge[..], Duration::from_secs(1))
            .await
            .is_err());
        let malformed = b"GET / HTTP/1.1\r\nno colon here\r\n\r\n";
        assert!(read_head(&mut &malformed[..], Duration::from_secs(1))
            .await
            .is_err());
    }

    #[test]
    fn authorities() {
        assert_eq!(
            split_authority("h.example:443"),
            Some(("h.example".into(), 443))
        );
        assert_eq!(split_authority("[::1]:8080"), Some(("::1".into(), 8080)));
        assert_eq!(split_authority("h.example"), None);
        assert_eq!(split_authority("::1:80"), None);
        assert_eq!(authority("::1", 80), "[::1]:80");
        assert_eq!(authority("h", 80), "h:80");
    }
}
