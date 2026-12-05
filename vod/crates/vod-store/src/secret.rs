//! Keys are sealed with Windows DPAPI for the signed-in user: the database copied to another
//! computer or opened by another user holds nothing usable, and the service asks for its key again.

use zeroize::Zeroizing;

/// Mixed into the seal so another program of the same user cannot unseal by accident.
#[cfg(windows)]
const ENTROPY: &[u8] = b"vod-scout ai service key";

#[cfg(windows)]
pub(crate) fn seal(plain: &[u8]) -> Result<Vec<u8>, String> {
    windows_dpapi::encrypt_data(plain, windows_dpapi::Scope::User, Some(ENTROPY)).map_err(|e| format!("cannot protect the key: {e}"))
}

#[cfg(windows)]
pub(crate) fn unseal(sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    windows_dpapi::decrypt_data(sealed, windows_dpapi::Scope::User, Some(ENTROPY))
        .map(Zeroizing::new)
        .map_err(|_| "the key was saved by another Windows user or on another computer; enter it again".to_string())
}

#[cfg(not(windows))]
pub(crate) fn seal(_: &[u8]) -> Result<Vec<u8>, String> {
    Err("keys can only be stored on Windows".into())
}

#[cfg(not(windows))]
pub(crate) fn unseal(_: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    Err("keys can only be stored on Windows".into())
}
