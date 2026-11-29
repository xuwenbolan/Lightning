use rcgen::{CertificateParams, DnType, KeyPair};
use rustls::ServerConfig;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::path::Path;
use std::sync::Arc;
use tokio_rustls::TlsAcceptor;

pub struct BridgeTlsMaterial {
    pub acceptor: TlsAcceptor,
    pub cert_der: Vec<u8>,
    pub cert_fingerprint_blake3: String,
}

/// Load or generate a persistent self-signed TLS certificate for the LAN Bridge.
/// Persisting the certificate allows paired clients (iOS / LAN peers) to pin its fingerprint.
pub fn load_or_generate_tls(
    cert_dir: Option<&Path>,
    host_sans: Vec<String>,
) -> Result<BridgeTlsMaterial, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let (cert_der, key_der) = if let Some(dir) = cert_dir {
        let cert_path = dir.join("bridge_cert.der");
        let key_path = dir.join("bridge_key.der");
        if cert_path.exists() && key_path.exists() {
            let c = std::fs::read(&cert_path).map_err(|e| e.to_string())?;
            let k = std::fs::read(&key_path).map_err(|e| e.to_string())?;
            (c, k)
        } else {
            let (c, k) = generate_self_signed(host_sans)?;
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            std::fs::write(&cert_path, &c).map_err(|e| e.to_string())?;
            std::fs::write(&key_path, &k).map_err(|e| e.to_string())?;
            (c, k)
        }
    } else {
        generate_self_signed(host_sans)?
    };

    let fingerprint = lightning_crypto::blake3_hex(&cert_der);
    let cert_chain = vec![CertificateDer::from(cert_der.clone())];
    let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));

    let server_cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain, priv_key)
        .map_err(|e| format!("failed to build rustls ServerConfig: {e}"))?;

    Ok(BridgeTlsMaterial {
        acceptor: TlsAcceptor::from(Arc::new(server_cfg)),
        cert_der,
        cert_fingerprint_blake3: fingerprint,
    })
}

fn generate_self_signed(mut sans: Vec<String>) -> Result<(Vec<u8>, Vec<u8>), String> {
    if !sans.iter().any(|s| s == "localhost") {
        sans.push("localhost".into());
    }
    if !sans.iter().any(|s| s == "127.0.0.1") {
        sans.push("127.0.0.1".into());
    }
    let mut params = CertificateParams::new(sans).map_err(|e| e.to_string())?;
    params
        .distinguished_name
        .push(DnType::CommonName, "Lightning LAN Bridge");
    let key_pair = KeyPair::generate().map_err(|e| e.to_string())?;
    let cert = params.self_signed(&key_pair).map_err(|e| e.to_string())?;
    Ok((cert.der().to_vec(), key_pair.serialize_der()))
}
