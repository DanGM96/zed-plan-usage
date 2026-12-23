//! The token from Zed's own ChatGPT sign-in (the "ChatGPT Subscription"
//! provider), for people who use it without the Codex CLI.
//!
//! Zed keeps it in the system keyring through the Secret Service API, under
//! the attributes `url = https://chatgpt.com/backend-api/codex` and
//! `username = Bearer`. The secret is JSON with `access_token`,
//! `refresh_token`, `expires_at_ms`, and `account_id`. It's the same ChatGPT
//! account login Codex uses, so the same usage request works with it.
//!
//! The server only reads this token. Zed renews it when it uses ChatGPT, and
//! renewing it here would rotate the refresh token Zed holds. Locked keyrings
//! are skipped: unlocking one would show a password prompt from a background
//! process.

use serde::Deserialize;

const ZED_CREDENTIALS_URL: &str = "https://chatgpt.com/backend-api/codex";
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
    /// Zed isn't signed in to ChatGPT, or there's no keyring.
    NotSignedIn,
    /// The item exists but the keyring is locked.
    Locked,
    Failed(String),
}

#[cfg(all(unix, not(target_vendor = "apple")))]
pub fn read_token() -> Result<ZedToken, ReadError> {
    use std::collections::HashMap;

    use secret_service::EncryptionType;
    use secret_service::blocking::SecretService;

    let service = SecretService::connect(EncryptionType::Dh)
        // No Secret Service on this machine: nothing Zed could have stored.
        .map_err(|_| ReadError::NotSignedIn)?;
    let attributes = HashMap::from([("url", ZED_CREDENTIALS_URL)]);
    let found = service
        .search_items(attributes)
        .map_err(|err| ReadError::Failed(format!("keyring search failed: {err}")))?;

    let item = found.unlocked.into_iter().find(|item| {
        item.get_attributes()
            .is_ok_and(|attrs| attrs.get("username").is_none_or(|u| u == ZED_CREDENTIALS_USERNAME))
    });
    let Some(item) = item else {
        return Err(if found.locked.is_empty() { ReadError::NotSignedIn } else { ReadError::Locked });
    };
    let secret = item
        .get_secret()
        .map_err(|err| ReadError::Failed(format!("can't read the keyring item: {err}")))?;
    parse_secret(&secret)
}

/// Not read on this OS yet.
#[cfg(not(all(unix, not(target_vendor = "apple"))))]
pub fn read_token() -> Result<ZedToken, ReadError> {
    Err(ReadError::NotSignedIn)
}

fn parse_secret(secret: &[u8]) -> Result<ZedToken, ReadError> {
    let token: ZedToken = serde_json::from_slice(secret)
        .map_err(|err| ReadError::Failed(format!("unexpected format for Zed's ChatGPT credentials: {err}")))?;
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
        assert!(matches!(
            parse_secret(br#"{"access_token":"","refresh_token":"r","expires_at_ms":1}"#),
            Err(ReadError::Failed(_))
        ));
    }
}
