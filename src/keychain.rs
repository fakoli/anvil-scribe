//! Native OS credential-store integration for non-secret `credential_ref` labels.
//!
//! Security invariants:
//! - Strictly opt-in: never touches the OS keychain at application launch.
//! - Every `credential_ref` is validated with [`crate::core::validate_credential_ref`]
//!   and must be non-empty before any OS keychain API is called.
//! - On macOS, calls Keychain Services (`Security.framework`) directly in-process via
//!   `security-framework` under service `"com.fakoli.anvil-scribe"` — zero shell
//!   subprocesses, zero secret arguments on command lines, zero plaintext files on disk.
//! - Content-free error taxonomy ([`KeychainError`]): never reflects secret bytes or
//!   raw OS error text into UI messages or logs.

use std::fmt;

use crate::core::validate_credential_ref;

/// macOS Keychain generic-password service identifier for Anvil Scribe.
#[cfg(any(target_os = "macos", test))]
pub const KEYCHAIN_SERVICE: &str = "com.fakoli.anvil-scribe";

/// Maximum accepted secret byte length (4 KiB).
pub const MAX_SECRET_BYTES: usize = 4096;

/// Content-free error taxonomy for OS credential-store operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeychainError {
    InvalidReference(&'static str),
    EmptySecret,
    SecretTooLong,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    UnsupportedPlatform,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    AccessDenied,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    StorageError,
}

impl KeychainError {
    /// Safe, user-facing description that never leaks secret material or OS diagnostics.
    pub fn user_message(&self) -> &'static str {
        match self {
            Self::InvalidReference(msg) => msg,
            Self::EmptySecret => "Enter a secret value to store in Keychain.",
            Self::SecretTooLong => "Secret value exceeds the 4 KiB maximum length.",
            Self::UnsupportedPlatform => {
                "Native OS Keychain storage is currently available on macOS."
            }
            Self::AccessDenied => {
                "Keychain access was denied or cancelled. Allow access in macOS Keychain to continue."
            }
            Self::StorageError => "Unable to read or update the macOS Keychain item.",
        }
    }
}

impl fmt::Display for KeychainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.user_message())
    }
}

impl std::error::Error for KeychainError {}

/// Returns `true` when the current platform provides native OS Keychain storage.
pub const fn is_supported() -> bool {
    cfg!(target_os = "macos")
}

/// Validates and normalizes a non-empty credential reference label.
fn require_valid_ref(credential_ref: &str) -> Result<String, KeychainError> {
    let valid = validate_credential_ref(credential_ref).map_err(KeychainError::InvalidReference)?;
    if valid.is_empty() {
        return Err(KeychainError::InvalidReference(
            "Enter a credential reference label (e.g. keychain:scribe-token).",
        ));
    }
    Ok(valid)
}

/// Stores or updates a secret in the OS Keychain under `credential_ref`.
pub fn store_secret(credential_ref: &str, secret: &str) -> Result<(), KeychainError> {
    let account = require_valid_ref(credential_ref)?;
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err(KeychainError::EmptySecret);
    }
    if trimmed.len() > MAX_SECRET_BYTES {
        return Err(KeychainError::SecretTooLong);
    }
    platform::store(&account, trimmed.as_bytes())
}

/// Loads a secret from the OS Keychain for `credential_ref`, returning `Ok(None)` if absent.
pub fn load_secret(credential_ref: &str) -> Result<Option<String>, KeychainError> {
    let account = require_valid_ref(credential_ref)?;
    platform::load(&account)
}

/// Deletes a secret from the OS Keychain for `credential_ref` (idempotent if already absent).
pub fn delete_secret(credential_ref: &str) -> Result<(), KeychainError> {
    let account = require_valid_ref(credential_ref)?;
    platform::delete(&account)
}

#[cfg(target_os = "macos")]
mod platform {
    use security_framework::base::Error as SecError;
    use security_framework::passwords::{
        PasswordOptions, delete_generic_password, generic_password, set_generic_password,
    };

    use super::{KEYCHAIN_SERVICE, KeychainError};

    // Standard macOS Security.framework OSStatus codes.
    const ERR_SEC_USER_CANCELED: i32 = -128;
    const ERR_SEC_AUTH_FAILED: i32 = -25293;
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
    const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;

    fn map_sec_error(err: SecError) -> KeychainError {
        match err.code() {
            ERR_SEC_USER_CANCELED | ERR_SEC_AUTH_FAILED | ERR_SEC_INTERACTION_NOT_ALLOWED => {
                KeychainError::AccessDenied
            }
            _ => KeychainError::StorageError,
        }
    }

    pub fn store(account: &str, secret: &[u8]) -> Result<(), KeychainError> {
        set_generic_password(KEYCHAIN_SERVICE, account, secret).map_err(map_sec_error)
    }

    pub fn load(account: &str) -> Result<Option<String>, KeychainError> {
        let options = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, account);
        match generic_password(options) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => Ok(Some(text)),
                Err(utf8_err) => {
                    let mut raw = utf8_err.into_bytes();
                    raw.fill(0);
                    Err(KeychainError::StorageError)
                }
            },
            Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(err) => Err(map_sec_error(err)),
        }
    }

    pub fn delete(account: &str) -> Result<(), KeychainError> {
        match delete_generic_password(KEYCHAIN_SERVICE, account) {
            Ok(()) => Ok(()),
            Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
            Err(err) => Err(map_sec_error(err)),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::KeychainError;

    pub fn store(_account: &str, _secret: &[u8]) -> Result<(), KeychainError> {
        Err(KeychainError::UnsupportedPlatform)
    }

    pub fn load(_account: &str) -> Result<Option<String>, KeychainError> {
        Err(KeychainError::UnsupportedPlatform)
    }

    pub fn delete(_account: &str) -> Result<(), KeychainError> {
        Err(KeychainError::UnsupportedPlatform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guards_reject_invalid_references_before_touching_os_keychain() {
        for bad_ref in [
            "",
            "   ",
            "sk-1234567890",
            "gho_example",
            "Bearer token",
            "has spaces",
        ] {
            assert!(matches!(
                store_secret(bad_ref, "synthetic-value"),
                Err(KeychainError::InvalidReference(_))
            ));
            assert!(matches!(
                load_secret(bad_ref),
                Err(KeychainError::InvalidReference(_))
            ));
            assert!(matches!(
                delete_secret(bad_ref),
                Err(KeychainError::InvalidReference(_))
            ));
        }
    }

    #[test]
    fn store_rejects_empty_and_oversized_secrets_before_touching_os_keychain() {
        assert_eq!(
            store_secret("keychain:scribe-token", "   "),
            Err(KeychainError::EmptySecret)
        );
        let huge = "a".repeat(MAX_SECRET_BYTES + 1);
        assert_eq!(
            store_secret("keychain:scribe-token", &huge),
            Err(KeychainError::SecretTooLong)
        );
    }

    #[test]
    fn keychain_errors_are_content_free_and_human_readable() {
        let cases = [
            KeychainError::InvalidReference("Bad ref"),
            KeychainError::EmptySecret,
            KeychainError::SecretTooLong,
            KeychainError::UnsupportedPlatform,
            KeychainError::AccessDenied,
            KeychainError::StorageError,
        ];
        for err in cases {
            assert!(!err.user_message().is_empty());
            assert_eq!(err.to_string(), err.user_message());
        }
        assert_eq!(KEYCHAIN_SERVICE, "com.fakoli.anvil-scribe");
    }
}
