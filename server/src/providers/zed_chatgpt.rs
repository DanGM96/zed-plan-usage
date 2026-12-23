//! The token from Zed's own ChatGPT sign-in (the "ChatGPT Subscription"
//! provider), for people who use it without the Codex CLI.
//!
//! Zed keeps it in the system credential store under the URL
//! `https://chatgpt.com/backend-api/codex` and the username `Bearer`. The
//! secret is JSON with `access_token`, `refresh_token`, `expires_at_ms`, and
//! `account_id`. It's the same ChatGPT account login Codex uses, so the same
//! usage request works with it.
//!
//! The server only reads this token. Zed renews it when it uses ChatGPT, and
//! renewing it here would rotate the refresh token Zed holds.

use serde::Deserialize;

use crate::keyring::Lookup;

const ZED_CREDENTIALS_URL: &str = "https://chatgpt.com/backend-api/codex";
// Windows finds the credential by its target name alone.
#[cfg_attr(windows, allow(dead_code))]
const ZED_CREDENTIALS_USERNAME: &str = "Bearer";

#[derive(Debug, Deserialize)]
pub struct ZedToken {
    pub access_token: String,
    pub account_id: Option<String>,
    pub expires_at_ms: Option<i64>,
}

impl ZedToken {
    pub fn expired(&self, now_ms: i64) -> bool {
        self.expires_at_ms.is_some_and(|exp| exp <= now_ms)
    }
}

/// Why no token could be read.
#[derive(Debug)]
pub enum ReadError {
    /// Zed isn't signed in to ChatGPT, or there's no credential store.
    NotSignedIn,
    /// The item exists but the keyring is locked.
    Locked,
    Failed(String),
}

/// Reads Zed's token from where GPUI stores credentials on this OS.
pub fn read_token() -> Result<ZedToken, ReadError> {
    match lookup() {
        Lookup::Found(secret) => parse_secret(&secret),
        Lookup::NotFound => Err(ReadError::NotSignedIn),
        Lookup::Locked => Err(ReadError::Locked),
        Lookup::Failed(msg) => Err(ReadError::Failed(msg)),
    }
}

/// Secret Service: an item with `url` and `username` attributes.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn lookup() -> Lookup {
    crate::keyring::find(&[("url", ZED_CREDENTIALS_URL)], |attrs| {
        attrs.get("username").is_none_or(|u| u == ZED_CREDENTIALS_USERNAME)
    })
}

/// Credential Manager: a generic credential named `zed:url=<url>` whose blob
/// is the JSON's bytes.
#[cfg(windows)]
fn lookup() -> Lookup {
    crate::keyring::read_generic(&format!("zed:url={ZED_CREDENTIALS_URL}"))
}

/// Keychain: an internet password with the URL as its server. Only Zed may
/// read it without asking, so macOS shows a prompt. After one failed or
/// refused read, this process stops asking.
#[cfg(target_os = "macos")]
fn lookup() -> Lookup {
    use std::sync::atomic::{AtomicBool, Ordering};
    static REFUSED: AtomicBool = AtomicBool::new(false);
    if REFUSED.load(Ordering::Relaxed) {
        return Lookup::Failed("Keychain access to Zed's ChatGPT sign-in was refused or failed earlier".into());
    }
    let lookup = crate::keyring::find_internet_password(ZED_CREDENTIALS_URL, ZED_CREDENTIALS_USERNAME);
    if matches!(lookup, Lookup::Failed(_)) {
        REFUSED.store(true, Ordering::Relaxed);
    }
    lookup
}

fn parse_secret(secret: &[u8]) -> Result<ZedToken, ReadError> {
    // Leave out serde's message: it can quote the value it rejected, which
    // here could be a token.
    let token: ZedToken = serde_json::from_slice(secret)
        .map_err(|_| ReadError::Failed("unexpected format for Zed's ChatGPT credentials".into()))?;
    if token.access_token.is_empty() {
        return Err(ReadError::Failed("Zed's ChatGPT credentials have no access token".into()));
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_zed_credentials() {
        let secret = br#"{"access_token":"a","refresh_token":"r","expires_at_ms":5000,"account_id":"acc","email":"e"}"#;
        let token = parse_secret(secret).unwrap();
        assert_eq!((token.access_token.as_str(), token.account_id.as_deref()), ("a", Some("acc")));
        assert!(token.expired(5000) && !token.expired(4999));

        assert!(matches!(parse_secret(b"not json"), Err(ReadError::Failed(_))));
        // The error must not repeat any part of the secret.
        for secret in [r#""hidden""#, r#"{"access_token":"a","expires_at_ms":"hidden"}"#] {
            let Err(ReadError::Failed(message)) = parse_secret(secret.as_bytes()) else {
                panic!("expected a format error");
            };
            assert!(!message.contains("hidden"), "{message}");
        }
        assert!(matches!(
            parse_secret(br#"{"access_token":"","refresh_token":"r","expires_at_ms":1}"#),
            Err(ReadError::Failed(_))
        ));
    }
}
