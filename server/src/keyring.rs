//! Read-only access to the system credential stores the CLIs and Zed use:
//! Secret Service on Linux and the BSDs, Credential Manager on Windows, and
//! the Keychain on macOS.
//!
//! Nothing here writes, renews, or unlocks anything. A locked Secret Service
//! collection is reported as locked rather than unlocked, since that would
//! show a password prompt from a background process.

/// The result of looking up one secret.
#[derive(Debug, PartialEq)]
pub enum Lookup {
    Found(Vec<u8>),
    NotFound,
    /// The item exists but its keyring is locked.
    Locked,
    Failed(String),
}

#[cfg(all(unix, not(target_vendor = "apple")))]
pub use secret_service_store::find;
#[cfg(windows)]
pub use windows_store::{read_generic, utf16_to_string};
#[cfg(target_os = "macos")]
pub use keychain::{find_generic_password, find_internet_password};

#[cfg(all(unix, not(target_vendor = "apple")))]
mod secret_service_store {
    use std::collections::HashMap;

    use secret_service::EncryptionType;
    use secret_service::blocking::SecretService;

    use super::Lookup;

    /// The secret of the first unlocked item matching all `attributes` for
    /// which `accept` returns true. `accept` gets each item's attributes.
    pub fn find(attributes: &[(&str, &str)], accept: impl Fn(&HashMap<String, String>) -> bool) -> Lookup {
        // No Secret Service on this machine: nothing could have been stored.
        let Ok(service) = SecretService::connect(EncryptionType::Dh) else {
            return Lookup::NotFound;
        };
        let found = match service.search_items(attributes.iter().copied().collect()) {
            Ok(found) => found,
            Err(err) => return Lookup::Failed(format!("keyring search failed: {err}")),
        };
        let item = found
            .unlocked
            .into_iter()
            .find(|item| item.get_attributes().is_ok_and(|attrs| accept(&attrs)));
        match item {
            Some(item) => match item.get_secret() {
                Ok(secret) => Lookup::Found(secret),
                Err(err) => Lookup::Failed(format!("can't read the keyring item: {err}")),
            },
            None if found.locked.is_empty() => Lookup::NotFound,
            None => Lookup::Locked,
        }
    }
}

#[cfg(windows)]
mod windows_store {
    use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW};

    use super::Lookup;

    const ERROR_NOT_FOUND: i32 = 1168;

    /// The blob of the generic credential named `target`.
    pub fn read_generic(target: &str) -> Lookup {
        let target: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated and outlives the call;
        // `credential` receives a buffer that is freed below.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(ERROR_NOT_FOUND) => Lookup::NotFound,
                _ => Lookup::Failed(format!("Credential Manager read failed: {err}")),
            };
        }
        if credential.is_null() {
            return Lookup::NotFound;
        }
        // SAFETY: CredReadW succeeded, so `credential` points to a valid
        // CREDENTIALW whose blob holds `CredentialBlobSize` bytes, until
        // CredFree.
        let blob = unsafe {
            let c = &*credential;
            let blob = if c.CredentialBlob.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
            };
            CredFree(credential as *const _);
            blob
        };
        Lookup::Found(blob)
    }

    /// Decodes a blob written as UTF-16, as the `keyring` crate does.
    pub fn utf16_to_string(blob: &[u8]) -> Option<String> {
        if blob.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = blob.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        String::from_utf16(&units).ok()
    }
}

#[cfg(target_os = "macos")]
mod keychain {
    use std::time::Duration;

    use super::Lookup;

    /// Long enough to answer a Keychain prompt.
    const TIMEOUT: Duration = Duration::from_secs(60);
    /// `security` exit status for "item not found".
    const NOT_FOUND: &str = "exit status: 44";

    /// A generic password, through Apple's `security` tool. Items Claude Code
    /// saves through that tool read back without a prompt.
    pub fn find_generic_password(service: &str) -> Lookup {
        security(&["find-generic-password", "-s", service, "-w"])
    }

    /// An internet password. Reading another app's item shows a Keychain
    /// prompt asking whether to allow it.
    pub fn find_internet_password(server: &str, account: &str) -> Lookup {
        security(&["find-internet-password", "-s", server, "-a", account, "-w"])
    }

    fn security(args: &[&str]) -> Lookup {
        let mut command = crate::process::command("/usr/bin/security");
        command.args(args);
        match crate::process::run(&mut command, TIMEOUT) {
            Ok(output) => Lookup::Found(decode(output.trim_end_matches('\n'))),
            Err(err) if err.contains(NOT_FOUND) => Lookup::NotFound,
            Err(err) => Lookup::Failed(format!("Keychain read failed: {err}")),
        }
    }

    /// `security -w` prints a password as hex when it isn't plain text.
    fn decode(output: &str) -> Vec<u8> {
        let is_hex = !output.is_empty() && output.len() % 2 == 0 && output.bytes().all(|b| b.is_ascii_hexdigit());
        if is_hex && !output.starts_with('{') {
            let bytes: Option<Vec<u8>> = (0..output.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&output[i..i + 2], 16).ok())
                .collect();
            if let Some(bytes) = bytes {
                return bytes;
            }
        }
        output.as_bytes().to_vec()
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn decodes_hex_output() {
            assert_eq!(super::decode("7b7d"), b"{}");
            assert_eq!(super::decode("{\"a\":1}"), b"{\"a\":1}");
        }
    }
}

/// `sha256(text)` as lowercase hex, cut to `len` characters. Claude Code and
/// Codex both name keyring entries this way.
pub fn sha256_prefix(text: &str, len: usize) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    hex[..len.min(hex.len())].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_like_the_clis() {
        assert_eq!(sha256_prefix("", 16), "e3b0c44298fc1c14");
        assert_eq!(sha256_prefix("abc", 8), "ba7816bf");
    }

    #[cfg(windows)]
    #[test]
    fn decodes_utf16() {
        let blob: Vec<u8> = "{\"a\":1}".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(utf16_to_string(&blob).as_deref(), Some("{\"a\":1}"));
        assert_eq!(utf16_to_string(&[1]), None);
    }
}
