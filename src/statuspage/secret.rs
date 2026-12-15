//! The Better Stack API token at rest: XChaCha20-Poly1305 with a random 32-byte key kept in a file
//! of its own in `APPDATA_DIR` (made on first use, mode 600 on Unix). The database holds only the
//! ciphertext and its nonce, so a copy of the database alone does not give the token away. When the
//! key file is gone the token cannot be read and has to be entered again (never a hard failure).

use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

use chacha20poly1305::{
    aead::{Aead, Payload},
    KeyInit, XChaCha20Poly1305, XNonce,
};

/// File name of the key in `APPDATA_DIR`.
pub const KEY_FILE: &str = "statuspage.key";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
/// Binds a ciphertext to its purpose (a ciphertext of something else never decrypts as the token).
const AAD: &[u8] = b"lynx/statuspage/token/v1";

/// A secret string whose Debug and Display never show it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Last 4 characters, for "ends in ...abcd".
    pub fn hint(&self) -> String {
        let chars: Vec<char> = self.0.chars().collect();
        chars[chars.len().saturating_sub(4)..].iter().collect()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// No key file (deleted, or a new APPDATA_DIR): the token must be entered again.
    #[error("the key file is missing; enter the token again")]
    KeyMissing,
    /// The key changed or the data is damaged: the token must be entered again.
    #[error("the token can no longer be read; enter it again")]
    Unreadable,
    #[error("key file: {0}")]
    Io(#[from] io::Error),
}

pub fn key_path(appdata: &Path) -> PathBuf {
    appdata.join(KEY_FILE)
}

fn read_key(path: &Path) -> Result<Option<[u8; KEY_LEN]>, io::Error> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(<[u8; KEY_LEN]>::try_from(bytes.as_slice()).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Write a fresh random key (replacing a damaged one), readable by the owner only.
fn create_key(path: &Path) -> Result<[u8; KEY_LEN], io::Error> {
    let mut key = [0u8; KEY_LEN];
    getrandom::fill(&mut key).map_err(|e| io::Error::other(format!("random source: {e}")))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("key.tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(&key)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(key)
}

/// Encrypt `token`, making the key file first when there is none. Returns (ciphertext, nonce).
pub fn encrypt(key_file: &Path, token: &Secret) -> Result<(Vec<u8>, Vec<u8>), SecretError> {
    let key = match read_key(key_file)? {
        Some(k) => k,
        None => create_key(key_file)?,
    };
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| io::Error::other(format!("random source: {e}")))?;
    let cipher = XChaCha20Poly1305::new((&key).into());
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: token.expose().as_bytes(),
                aad: AAD,
            },
        )
        .map_err(|_| SecretError::Unreadable)?;
    Ok((ct, nonce.to_vec()))
}

/// Decrypt a stored token.
pub fn decrypt(key_file: &Path, ct: &[u8], nonce: &[u8]) -> Result<Secret, SecretError> {
    let key = match read_key(key_file)? {
        Some(k) => k,
        None if key_file.exists() => return Err(SecretError::Unreadable),
        None => return Err(SecretError::KeyMissing),
    };
    if nonce.len() != NONCE_LEN {
        return Err(SecretError::Unreadable);
    }
    let cipher = XChaCha20Poly1305::new((&key).into());
    let plain = cipher
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: AAD })
        .map_err(|_| SecretError::Unreadable)?;
    String::from_utf8(plain).map(Secret).map_err(|_| SecretError::Unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("lynx-secret-test-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn round_trip_and_key_file() {
        let d = dir();
        let path = key_path(&d);
        let token = Secret::new("bs_token_1234567890abcd");
        let (ct, nonce) = encrypt(&path, &token).unwrap();
        assert!(path.exists(), "the key file is made on first use");
        assert_eq!(std::fs::read(&path).unwrap().len(), KEY_LEN);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(!ct.windows(token.expose().len()).any(|w| w == token.expose().as_bytes()), "not in the clear");
        assert_eq!(decrypt(&path, &ct, &nonce).unwrap(), token);
        // A second token reuses the key, with a new nonce.
        let (ct2, nonce2) = encrypt(&path, &token).unwrap();
        assert_ne!(nonce, nonce2);
        assert_ne!(ct, ct2);
        assert_eq!(decrypt(&path, &ct2, &nonce2).unwrap(), token);
        // Tampering is detected.
        let mut bad = ct.clone();
        bad[0] ^= 1;
        assert!(matches!(decrypt(&path, &bad, &nonce), Err(SecretError::Unreadable)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_or_replaced_key_asks_for_the_token_again() {
        let d = dir();
        let path = key_path(&d);
        let token = Secret::new("abcdefgh");
        let (ct, nonce) = encrypt(&path, &token).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(decrypt(&path, &ct, &nonce), Err(SecretError::KeyMissing)));
        // A new key (made by the next encrypt) cannot read the old ciphertext.
        encrypt(&path, &Secret::new("other")).unwrap();
        assert!(matches!(decrypt(&path, &ct, &nonce), Err(SecretError::Unreadable)));
        // A damaged key file.
        std::fs::write(&path, b"short").unwrap();
        assert!(matches!(decrypt(&path, &ct, &nonce), Err(SecretError::Unreadable)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn secrets_never_print() {
        let s = Secret::new("super-secret-token-wxyz");
        assert_eq!(format!("{s:?}"), "<redacted>");
        assert_eq!(s.hint(), "wxyz");
        assert_eq!(Secret::new("ab").hint(), "ab");
    }
}
