//! macOS: generic passwords in the login keychain. The item's service (shown as its name in
//! Keychain Access) is the key name; the account is always [`ACCOUNT`].

use crate::{Backend, Result, SecretError, SecretKey};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use zeroize::Zeroizing;

const ACCOUNT: &str = "Lightning";
/// `errSecItemNotFound`.
const ITEM_NOT_FOUND: i32 = -25300;

pub(crate) struct Keychain;

fn unavailable(err: security_framework::base::Error) -> SecretError {
    SecretError::Unavailable(format!("keychain error {}: {err}", err.code()))
}

impl Backend for Keychain {
    fn get(&self, key: &SecretKey) -> Result<Option<Zeroizing<String>>> {
        match get_generic_password(key.as_str(), ACCOUNT) {
            Ok(bytes) => {
                let bytes = Zeroizing::new(bytes);
                let text = std::str::from_utf8(&bytes).map_err(|_| {
                    SecretError::Unavailable("the keychain item is not text".into())
                })?;
                Ok(Some(Zeroizing::new(text.to_owned())))
            }
            Err(err) if err.code() == ITEM_NOT_FOUND => Ok(None),
            Err(err) => Err(unavailable(err)),
        }
    }

    fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        set_generic_password(key.as_str(), ACCOUNT, value.as_bytes()).map_err(unavailable)
    }

    fn delete(&self, key: &SecretKey) -> Result<bool> {
        match delete_generic_password(key.as_str(), ACCOUNT) {
            Ok(()) => Ok(true),
            Err(err) if err.code() == ITEM_NOT_FOUND => Ok(false),
            Err(err) => Err(unavailable(err)),
        }
    }
}
