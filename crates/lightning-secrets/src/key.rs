//! Key names: `lightning/<area>/<name>`.

use std::fmt;

/// The longest key name.
const MAX_KEY_LEN: usize = 200;
const PREFIX: &str = "lightning/";

/// A key name was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("a secret key starts with `lightning/` and names an area and an item")]
    Shape,
    #[error("a secret key holds printable ASCII only, without spaces")]
    Characters,
    #[error("a secret key is at most {MAX_KEY_LEN} characters")]
    TooLong,
}

/// The name a secret is kept under: `lightning/<area>/<name>`, printable ASCII without
/// spaces, at most 200 characters. The same name is the keychain item's name on macOS and
/// the credential's target name on Windows, so the user can find it there.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SecretKey(String);

impl SecretKey {
    /// A key name, checked.
    pub fn new(name: impl Into<String>) -> Result<Self, KeyError> {
        let name = name.into();
        if name.len() > MAX_KEY_LEN {
            return Err(KeyError::TooLong);
        }
        if !name.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(KeyError::Characters);
        }
        let rest = name.strip_prefix(PREFIX).ok_or(KeyError::Shape)?;
        let mut parts = rest.splitn(2, '/');
        let area = parts.next().unwrap_or_default();
        let item = parts.next().unwrap_or_default();
        if area.is_empty() || item.is_empty() || item.split('/').any(str::is_empty) {
            return Err(KeyError::Shape);
        }
        Ok(Self(name))
    }

    /// The password of the proxy at `host:port`: `lightning/proxy/<host>:<port>`, the host in
    /// lowercase (an IPv6 address in brackets).
    pub fn proxy(host: &str, port: u16) -> Result<Self, KeyError> {
        let host = host.trim().to_ascii_lowercase();
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host
        };
        Self::new(format!("{PREFIX}proxy/{host}:{port}"))
    }

    /// The token of the relay server at `host:port`: `lightning/relay/<host>:<port>`, the host
    /// in lowercase (an IPv6 address in brackets).
    pub fn relay(host: &str, port: u16) -> Result<Self, KeyError> {
        let host = host.trim().to_ascii_lowercase();
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host
        };
        Self::new(format!("{PREFIX}relay/{host}:{port}"))
    }

    /// The credentials of storage backend `id`: `lightning/storage/<id>`.
    pub fn storage(id: &str) -> Result<Self, KeyError> {
        Self::new(format!("{PREFIX}storage/{}", id.trim()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretKey({})", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_have_an_area_and_an_item() {
        assert_eq!(
            SecretKey::proxy("Proxy.Example.COM", 3128)
                .unwrap()
                .as_str(),
            "lightning/proxy/proxy.example.com:3128"
        );
        assert_eq!(
            SecretKey::proxy("::1", 7890).unwrap().as_str(),
            "lightning/proxy/[::1]:7890"
        );
        assert_eq!(
            SecretKey::relay("Relay.Example.com", 443).unwrap().as_str(),
            "lightning/relay/relay.example.com:443"
        );
        assert_eq!(
            SecretKey::storage("0b6f4c1e-0000-4000-8000-000000000000")
                .unwrap()
                .as_str(),
            "lightning/storage/0b6f4c1e-0000-4000-8000-000000000000"
        );
        assert!(SecretKey::new("lightning/a/b/c").is_ok());
        for bad in [
            "proxy/x",
            "lightning/",
            "lightning/proxy",
            "lightning/proxy/",
            "lightning//x",
            "lightning/a/b//c",
        ] {
            assert_eq!(SecretKey::new(bad), Err(KeyError::Shape), "{bad}");
        }
        assert_eq!(SecretKey::new("lightning/a/b c"), Err(KeyError::Characters));
        assert_eq!(SecretKey::new("lightning/a/ü"), Err(KeyError::Characters));
        assert_eq!(
            SecretKey::new(format!("lightning/a/{}", "x".repeat(200))),
            Err(KeyError::TooLong)
        );
    }
}
