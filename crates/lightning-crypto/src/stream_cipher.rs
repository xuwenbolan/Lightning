use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const STREAM_MAGIC: &[u8; 4] = b"LENC";
pub const STREAM_VERSION: u8 = 1;
pub const DEFAULT_CHUNK_SIZE: u32 = 64 * 1024;
const HEADER_LEN: usize = 4 + 1 + 4 + 16; // magic + version + chunk_size + base_nonce(16)
const POLY1305_TAG_LEN: usize = 16;

#[derive(Debug, Error)]
pub enum CipherError {
    #[error("invalid key length, expected 32 bytes")]
    InvalidKeyLength,
    #[error("failed to decode base64 key: {0}")]
    InvalidKeyBase64(#[from] base64::DecodeError),
    #[error("invalid encrypted stream header")]
    InvalidHeader,
    #[error("unsupported encrypted stream version: {0}")]
    UnsupportedVersion(u8),
    #[error("invalid chunk size in header: {0}")]
    InvalidChunkSize(u32),
    #[error("authentication failed or corrupted chunk at index {0}")]
    AuthenticationFailed(u64),
    #[error("unexpected end of encrypted stream before final chunk marker")]
    TruncatedStream,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

pub fn generate_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    rand::fill(&mut key);
    key
}

pub fn encode_key(key: &[u8; 32]) -> String {
    URL_SAFE_NO_PAD.encode(key)
}

pub fn decode_key(key_b64: &str) -> Result<[u8; 32], CipherError> {
    let raw = URL_SAFE_NO_PAD.decode(key_b64.trim())?;
    let key: [u8; 32] = raw.try_into().map_err(|_| CipherError::InvalidKeyLength)?;
    Ok(key)
}

fn derive_chunk_nonce(base_nonce: &[u8; 16], chunk_index: u64) -> XNonce {
    let mut nonce = [0u8; 24];
    nonce[..16].copy_from_slice(base_nonce);
    nonce[16..].copy_from_slice(&chunk_index.to_le_bytes());
    XNonce::from(nonce)
}

fn build_aad(header: &[u8; HEADER_LEN], chunk_index: u64, is_final: bool) -> [u8; HEADER_LEN + 9] {
    let mut aad = [0u8; HEADER_LEN + 9];
    aad[..HEADER_LEN].copy_from_slice(header);
    aad[HEADER_LEN..HEADER_LEN + 8].copy_from_slice(&chunk_index.to_le_bytes());
    aad[HEADER_LEN + 8] = u8::from(is_final);
    aad
}

/// The exact size of what [`encrypt_stream`] writes for `plain_len` bytes of input: the
/// header, then one frame (flag, length, tag) per chunk around the data itself. An empty
/// input still has one, empty, final chunk. Lets an upload declare its length up front.
pub fn encrypted_len(plain_len: u64, chunk_size: u32) -> u64 {
    let chunk = u64::from(chunk_size.max(1));
    let chunks = plain_len.div_ceil(chunk).max(1);
    let frame_overhead = (1 + 4 + POLY1305_TAG_LEN) as u64;
    (HEADER_LEN as u64)
        .saturating_add(chunks.saturating_mul(frame_overhead))
        .saturating_add(plain_len)
}

/// Stream-encrypt plaintext into authenticated chunks using XChaCha20-Poly1305.
/// Format:
///   Header (25 bytes): "LENC" | version(1) | chunk_size(u32 LE) | base_nonce(16)
///   Per chunk: is_final(1) | ciphertext_len(u32 LE) | ciphertext_with_tag
/// Even a 0-byte input produces a single authenticated empty final chunk to prevent truncation.
pub async fn encrypt_stream<R, W>(
    mut reader: R,
    mut writer: W,
    key: &[u8; 32],
    chunk_size: u32,
) -> Result<u64, CipherError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if chunk_size == 0 || chunk_size > 16 * 1024 * 1024 {
        return Err(CipherError::InvalidChunkSize(chunk_size));
    }

    let cipher = XChaCha20Poly1305::new(key.into());
    let mut base_nonce = [0u8; 16];
    rand::fill(&mut base_nonce);

    let mut header = [0u8; HEADER_LEN];
    header[..4].copy_from_slice(STREAM_MAGIC);
    header[4] = STREAM_VERSION;
    header[5..9].copy_from_slice(&chunk_size.to_le_bytes());
    header[9..25].copy_from_slice(&base_nonce);
    writer.write_all(&header).await?;

    let mut written: u64 = HEADER_LEN as u64;
    let mut buf = vec![0u8; chunk_size as usize];
    let mut next_buf = vec![0u8; chunk_size as usize];
    let mut chunk_index: u64 = 0;

    let mut cur_len = read_exact_or_eof(&mut reader, &mut buf).await?;

    loop {
        let next_len = if cur_len == buf.len() {
            read_exact_or_eof(&mut reader, &mut next_buf).await?
        } else {
            0
        };
        let is_final = next_len == 0;

        let nonce = derive_chunk_nonce(&base_nonce, chunk_index);
        let aad = build_aad(&header, chunk_index, is_final);
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: &buf[..cur_len],
                    aad: &aad,
                },
            )
            .map_err(|_| CipherError::AuthenticationFailed(chunk_index))?;

        let flag_byte = [u8::from(is_final)];
        let len_bytes = (ciphertext.len() as u32).to_le_bytes();
        writer.write_all(&flag_byte).await?;
        writer.write_all(&len_bytes).await?;
        writer.write_all(&ciphertext).await?;
        written += 1 + 4 + ciphertext.len() as u64;

        if is_final {
            break;
        }

        std::mem::swap(&mut buf, &mut next_buf);
        cur_len = next_len;
        chunk_index += 1;
    }

    writer.flush().await?;
    Ok(written)
}

/// The same format as [`encrypt_stream`], but with every chunk encrypted on its own: the
/// nonce and the authenticated data of a chunk depend only on the header, its index and
/// whether it is the last one, all known up front from the plain length. So different parts
/// of one input can be encrypted at the same time, in any order, and a part can be encrypted
/// again (for a retried upload) with exactly the same result. The concatenation of
/// [`ChunkEncryptor::header`] and every chunk's frame in index order is a stream
/// [`decrypt_stream`] reads.
pub struct ChunkEncryptor {
    cipher: XChaCha20Poly1305,
    header: [u8; HEADER_LEN],
    base_nonce: [u8; 16],
    chunk_size: u32,
    plain_len: u64,
}

impl ChunkEncryptor {
    /// An encryptor for `plain_len` bytes of input, with a fresh random nonce.
    pub fn new(key: &[u8; 32], chunk_size: u32, plain_len: u64) -> Result<Self, CipherError> {
        let mut base_nonce = [0u8; 16];
        rand::fill(&mut base_nonce);
        Self::with_nonce(key, chunk_size, plain_len, base_nonce)
    }

    fn with_nonce(
        key: &[u8; 32],
        chunk_size: u32,
        plain_len: u64,
        base_nonce: [u8; 16],
    ) -> Result<Self, CipherError> {
        if chunk_size == 0 || chunk_size > 16 * 1024 * 1024 {
            return Err(CipherError::InvalidChunkSize(chunk_size));
        }
        let mut header = [0u8; HEADER_LEN];
        header[..4].copy_from_slice(STREAM_MAGIC);
        header[4] = STREAM_VERSION;
        header[5..9].copy_from_slice(&chunk_size.to_le_bytes());
        header[9..25].copy_from_slice(&base_nonce);
        Ok(Self {
            cipher: XChaCha20Poly1305::new(key.into()),
            header,
            base_nonce,
            chunk_size,
            plain_len,
        })
    }

    /// What the stream starts with.
    pub fn header(&self) -> &[u8] {
        &self.header
    }

    pub fn chunk_size(&self) -> u32 {
        self.chunk_size
    }

    /// How many chunks the input is cut into. An empty input still has one, empty, chunk.
    pub fn chunk_count(&self) -> u64 {
        self.plain_len.div_ceil(u64::from(self.chunk_size)).max(1)
    }

    /// Where chunk `index` starts in the input, and how long it is.
    pub fn chunk_plain_range(&self, index: u64) -> (u64, usize) {
        let start = index.saturating_mul(u64::from(self.chunk_size));
        let len = self
            .plain_len
            .saturating_sub(start)
            .min(u64::from(self.chunk_size));
        (start, len as usize)
    }

    /// The size of chunk `index`'s frame in the stream.
    pub fn frame_len(&self, index: u64) -> u64 {
        let (_, len) = self.chunk_plain_range(index);
        (1 + 4 + POLY1305_TAG_LEN + len) as u64
    }

    /// The frame for chunk `index`: its flag, its length and its ciphertext. `plain` must be
    /// exactly that chunk of the input.
    pub fn encrypt_chunk(&self, index: u64, plain: &[u8]) -> Result<Vec<u8>, CipherError> {
        let chunks = self.chunk_count();
        if index >= chunks || plain.len() != self.chunk_plain_range(index).1 {
            return Err(CipherError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the chunk does not match the input it was made for",
            )));
        }
        let is_final = index + 1 == chunks;
        let nonce = derive_chunk_nonce(&self.base_nonce, index);
        let aad = build_aad(&self.header, index, is_final);
        let ciphertext = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plain,
                    aad: &aad,
                },
            )
            .map_err(|_| CipherError::AuthenticationFailed(index))?;
        let mut frame = Vec::with_capacity(5 + ciphertext.len());
        frame.push(u8::from(is_final));
        frame.extend_from_slice(&(ciphertext.len() as u32).to_le_bytes());
        frame.extend_from_slice(&ciphertext);
        Ok(frame)
    }
}

/// Stream-decrypt authenticated chunks produced by `encrypt_stream`.
pub async fn decrypt_stream<R, W>(
    mut reader: R,
    mut writer: W,
    key: &[u8; 32],
) -> Result<u64, CipherError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut header = [0u8; HEADER_LEN];
    reader
        .read_exact(&mut header)
        .await
        .map_err(|_| CipherError::InvalidHeader)?;

    if &header[..4] != STREAM_MAGIC {
        return Err(CipherError::InvalidHeader);
    }
    if header[4] != STREAM_VERSION {
        return Err(CipherError::UnsupportedVersion(header[4]));
    }
    let chunk_size = u32::from_le_bytes(header[5..9].try_into().unwrap());
    if chunk_size == 0 || chunk_size > 16 * 1024 * 1024 {
        return Err(CipherError::InvalidChunkSize(chunk_size));
    }
    let mut base_nonce = [0u8; 16];
    base_nonce.copy_from_slice(&header[9..25]);

    let cipher = XChaCha20Poly1305::new(key.into());
    let mut total_plain: u64 = 0;
    let mut chunk_index: u64 = 0;
    let max_ct_len = chunk_size as usize + POLY1305_TAG_LEN;

    loop {
        let mut frame_hdr = [0u8; 5];
        match reader.read_exact(&mut frame_hdr).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(CipherError::TruncatedStream);
            }
            Err(e) => return Err(CipherError::Io(e)),
        }

        let is_final = match frame_hdr[0] {
            0 => false,
            1 => true,
            _ => return Err(CipherError::AuthenticationFailed(chunk_index)),
        };
        let ct_len = u32::from_le_bytes(frame_hdr[1..5].try_into().unwrap()) as usize;
        if ct_len < POLY1305_TAG_LEN || ct_len > max_ct_len {
            return Err(CipherError::AuthenticationFailed(chunk_index));
        }

        let mut ct = vec![0u8; ct_len];
        reader
            .read_exact(&mut ct)
            .await
            .map_err(|_| CipherError::TruncatedStream)?;

        let nonce = derive_chunk_nonce(&base_nonce, chunk_index);
        let aad = build_aad(&header, chunk_index, is_final);
        let plaintext = cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: &ct,
                    aad: &aad,
                },
            )
            .map_err(|_| CipherError::AuthenticationFailed(chunk_index))?;

        if !plaintext.is_empty() {
            writer.write_all(&plaintext).await?;
            total_plain += plaintext.len() as u64;
        }

        if is_final {
            // Ensure no trailing unauthenticated garbage exists.
            let mut extra = [0u8; 1];
            if reader.read(&mut extra).await? > 0 {
                return Err(CipherError::AuthenticationFailed(chunk_index + 1));
            }
            break;
        }

        chunk_index += 1;
    }

    writer.flush().await?;
    Ok(total_plain)
}

async fn read_exact_or_eof<R: AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn roundtrip(data: &[u8], chunk_size: u32) {
        let key = generate_key();
        let encoded_key = encode_key(&key);
        assert_eq!(decode_key(&encoded_key).unwrap(), key);

        let mut encrypted = Vec::new();
        encrypt_stream(data, &mut encrypted, &key, chunk_size)
            .await
            .expect("encrypt");

        let mut decrypted = Vec::new();
        let plain_len = decrypt_stream(encrypted.as_slice(), &mut decrypted, &key)
            .await
            .expect("decrypt");
        assert_eq!(plain_len as usize, data.len());
        assert_eq!(decrypted, data);
    }

    /// Chunks encrypted on their own, in any order, make the same stream as
    /// `encrypt_stream` with the same nonce, and that stream decrypts.
    #[tokio::test]
    async fn chunks_encrypted_separately_form_the_same_stream() {
        let key = generate_key();
        for (len, chunk) in [
            (0usize, 1024u32),
            (1, 1024),
            (1024, 1024),
            (5000, 1024),
            (3, 1),
        ] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut streamed = Vec::new();
            encrypt_stream(data.as_slice(), &mut streamed, &key, chunk)
                .await
                .unwrap();
            let nonce: [u8; 16] = streamed[9..25].try_into().unwrap();
            let enc = ChunkEncryptor::with_nonce(&key, chunk, len as u64, nonce).unwrap();
            assert_eq!(enc.header(), &streamed[..HEADER_LEN]);

            let mut frames: Vec<(u64, Vec<u8>)> = (0..enc.chunk_count())
                .rev()
                .map(|i| {
                    let (start, n) = enc.chunk_plain_range(i);
                    let start = start as usize;
                    let frame = enc.encrypt_chunk(i, &data[start..start + n]).unwrap();
                    assert_eq!(frame.len() as u64, enc.frame_len(i));
                    (i, frame)
                })
                .collect();
            frames.sort_by_key(|(i, _)| *i);
            let mut joined = enc.header().to_vec();
            for (_, frame) in frames {
                joined.extend(frame);
            }
            assert_eq!(joined, streamed, "len {len}");
            assert_eq!(joined.len() as u64, encrypted_len(len as u64, chunk));

            let mut out = Vec::new();
            decrypt_stream(joined.as_slice(), &mut out, &key)
                .await
                .unwrap();
            assert_eq!(out, data);
        }
        // A chunk of the wrong size is refused rather than producing a broken stream.
        let enc = ChunkEncryptor::new(&key, 1024, 2000).unwrap();
        assert!(enc.encrypt_chunk(0, &[0u8; 10]).is_err());
        assert!(enc.encrypt_chunk(2, &[]).is_err());
    }

    #[tokio::test]
    async fn encrypt_decrypt_empty_single_and_multichunk() {
        roundtrip(b"", 1024).await;
        roundtrip(b"hello lightning v2", 1024).await;
        let exact_boundary = vec![0xABu8; 1024 * 3];
        roundtrip(&exact_boundary, 1024).await;
        let multi = vec![0x5Au8; 1024 * 3 + 317];
        roundtrip(&multi, 1024).await;
    }

    #[tokio::test]
    async fn encrypted_len_matches_what_is_written() {
        let key = generate_key();
        for chunk_size in [1u32, 7, 1024] {
            for len in [0usize, 1, 6, 7, 8, 1023, 1024, 1025, 2048, 5000] {
                let data = vec![0x33u8; len];
                let mut encrypted = Vec::new();
                let written = encrypt_stream(data.as_slice(), &mut encrypted, &key, chunk_size)
                    .await
                    .unwrap();
                assert_eq!(written, encrypted.len() as u64);
                assert_eq!(
                    encrypted_len(len as u64, chunk_size),
                    written,
                    "len {len}, chunk {chunk_size}"
                );
            }
        }
        // Does not overflow on a size no file has.
        assert_eq!(encrypted_len(u64::MAX, 1), u64::MAX);
    }

    #[tokio::test]
    async fn detects_tampered_ciphertext() {
        let key = generate_key();
        let data = vec![42u8; 4096];
        let mut encrypted = Vec::new();
        encrypt_stream(data.as_slice(), &mut encrypted, &key, 1024)
            .await
            .unwrap();

        // Flip a bit in the ciphertext payload
        let last = encrypted.len() - 5;
        encrypted[last] ^= 0x01;

        let mut out = Vec::new();
        let err = decrypt_stream(encrypted.as_slice(), &mut out, &key)
            .await
            .unwrap_err();
        assert!(matches!(err, CipherError::AuthenticationFailed(_)));
    }

    #[tokio::test]
    async fn detects_truncated_stream() {
        let key = generate_key();
        let data = vec![7u8; 4096];
        let mut encrypted = Vec::new();
        encrypt_stream(data.as_slice(), &mut encrypted, &key, 1024)
            .await
            .unwrap();

        // Drop the final chunk completely
        encrypted.truncate(HEADER_LEN + 1 + 4 + 1024 + POLY1305_TAG_LEN);

        let mut out = Vec::new();
        let err = decrypt_stream(encrypted.as_slice(), &mut out, &key)
            .await
            .unwrap_err();
        assert!(matches!(err, CipherError::TruncatedStream));
    }

    #[tokio::test]
    async fn rejects_wrong_key() {
        let key1 = generate_key();
        let key2 = generate_key();
        let mut encrypted = Vec::new();
        encrypt_stream(&b"secret"[..], &mut encrypted, &key1, 1024)
            .await
            .unwrap();
        let mut out = Vec::new();
        let err = decrypt_stream(encrypted.as_slice(), &mut out, &key2)
            .await
            .unwrap_err();
        assert!(matches!(err, CipherError::AuthenticationFailed(0)));
    }

    #[tokio::test]
    async fn detects_reordered_chunks_and_header_tampering() {
        let key = generate_key();
        let mut data = vec![0x11u8; 1024];
        data.extend_from_slice(&vec![0x22u8; 1024]);
        let mut encrypted = Vec::new();
        encrypt_stream(data.as_slice(), &mut encrypted, &key, 1024)
            .await
            .unwrap();

        // Tamper chunk_size field in header (bytes 5..9) -> must fail chunk 0 AAD check
        let mut bad_header = encrypted.clone();
        let larger = (2048u32).to_le_bytes();
        bad_header[5..9].copy_from_slice(&larger);
        let mut out = Vec::new();
        let err = decrypt_stream(bad_header.as_slice(), &mut out, &key)
            .await
            .unwrap_err();
        assert!(matches!(err, CipherError::AuthenticationFailed(0)));

        // Swap chunk 0 and chunk 1 -> must fail chunk_index / is_final AAD check
        let frame_size = 1 + 4 + 1024 + POLY1305_TAG_LEN;
        let c0 = encrypted[HEADER_LEN..HEADER_LEN + frame_size].to_vec();
        let c1 = encrypted[HEADER_LEN + frame_size..HEADER_LEN + 2 * frame_size].to_vec();
        let mut swapped = encrypted[..HEADER_LEN].to_vec();
        swapped.extend_from_slice(&c1);
        swapped.extend_from_slice(&c0);
        // Flip flags so parser tries to decrypt c1 as non-final chunk 0
        swapped[HEADER_LEN] = 0;
        let mut out2 = Vec::new();
        let err2 = decrypt_stream(swapped.as_slice(), &mut out2, &key)
            .await
            .unwrap_err();
        assert!(matches!(err2, CipherError::AuthenticationFailed(0)));
    }
}
