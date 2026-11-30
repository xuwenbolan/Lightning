//! Windows: generic credentials in Credential Manager. The credential's target name is the
//! key name; it is kept for this user on this machine (`CRED_PERSIST_LOCAL_MACHINE`, which
//! does not roam with the profile).

use crate::{Backend, Result, SecretError, SecretKey};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
use windows_sys::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
    CRED_TYPE_GENERIC,
};
use zeroize::Zeroizing;

const USER_NAME: &str = "Lightning";

pub(crate) struct CredentialManager;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_error(what: &str) -> (u32, SecretError) {
    // SAFETY: reads this thread's last-error value; no preconditions.
    let code = unsafe { GetLastError() };
    (
        code,
        SecretError::Unavailable(format!(
            "Credential Manager could not {what} (error {code})"
        )),
    )
}

impl Backend for CredentialManager {
    fn get(&self, key: &SecretKey) -> Result<Option<Zeroizing<String>>> {
        let target = wide(key.as_str());
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is a NUL-terminated UTF-16 string that outlives the call; on
        // success the system allocates `credential`, which is freed below with `CredFree`.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
        if ok == 0 {
            let (code, err) = last_error("read a credential");
            return if code == ERROR_NOT_FOUND {
                Ok(None)
            } else {
                Err(err)
            };
        }
        // SAFETY: `credential` points to a valid CREDENTIALW the system filled in; its blob
        // is `CredentialBlobSize` bytes long (or null when empty). It is copied out before
        // the allocation is freed, and never used after.
        let value = unsafe {
            let cred = &*credential;
            let bytes = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                Zeroizing::new(Vec::new())
            } else {
                Zeroizing::new(
                    std::slice::from_raw_parts(
                        cred.CredentialBlob,
                        cred.CredentialBlobSize as usize,
                    )
                    .to_vec(),
                )
            };
            CredFree(credential as *const core::ffi::c_void);
            bytes
        };
        let text = std::str::from_utf8(&value)
            .map_err(|_| SecretError::Unavailable("the credential is not text".into()))?;
        Ok(Some(Zeroizing::new(text.to_owned())))
    }

    fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        let mut target = wide(key.as_str());
        let mut user = wide(USER_NAME);
        let mut blob = Zeroizing::new(value.as_bytes().to_vec());
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: u32::try_from(blob.len()).unwrap_or(u32::MAX),
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: user.as_mut_ptr(),
            ..CREDENTIALW::default()
        };
        // SAFETY: every pointer in `credential` points into a buffer that lives until the
        // end of this function; the system copies what it keeps.
        let ok = unsafe { CredWriteW(&credential, 0) };
        if ok == 0 {
            return Err(last_error("save a credential").1);
        }
        Ok(())
    }

    fn delete(&self, key: &SecretKey) -> Result<bool> {
        let target = wide(key.as_str());
        // SAFETY: `target` is a NUL-terminated UTF-16 string that outlives the call.
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let (code, err) = last_error("delete a credential");
            return if code == ERROR_NOT_FOUND {
                Ok(false)
            } else {
                Err(err)
            };
        }
        Ok(true)
    }
}
