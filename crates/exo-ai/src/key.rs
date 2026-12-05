//! API keys: where they are kept and what counts as one.
//!
//! A key lives in the login Keychain as a generic password, service `Exo AI key`, account
//! `anthropic` or `openai`. Whether a key is saved is read from there and nowhere else.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::Provider;

/// The longest key Exo keeps, in characters.
pub const MAX_KEY: usize = 512;

/// Why a key wasn't kept or read. No variant carries the key.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// Nothing was typed.
    #[error("Type or paste a key.")]
    Empty,
    /// More than [`MAX_KEY`] characters.
    #[error("That is too long to be a key (over 512 characters).")]
    TooLong,
    /// A space, a line break or a character outside printable ASCII.
    #[error("A key has no spaces and only plain letters, digits and symbols.")]
    NotPlain,
    /// The store couldn't be read or written.
    #[error("The Keychain couldn't be used: {0}")]
    Store(Box<dyn std::error::Error + Send + Sync>),
}

/// What was typed as a key, made ready to keep: trimmed, 1 to [`MAX_KEY`] characters, each of them
/// printable ASCII and not a space. Nothing else is checked; asking with the key says whether it
/// works.
///
/// # Errors
/// [`KeyError::Empty`], [`KeyError::NotPlain`] or [`KeyError::TooLong`].
pub fn checked(typed: &str) -> Result<String, KeyError> {
    let key = typed.trim();
    if key.is_empty() {
        return Err(KeyError::Empty);
    }
    if !key.chars().all(|c| ('!'..='~').contains(&c)) {
        return Err(KeyError::NotPlain);
    }
    // Every character is ASCII here, so bytes are characters.
    if key.len() > MAX_KEY {
        return Err(KeyError::TooLong);
    }
    Ok(key.to_owned())
}

/// The last four characters of `key`, which is all of a saved key the AI page shows. A key under
/// eight characters shows nothing, so most of it never does.
pub fn ending(key: &str) -> String {
    let count = key.chars().count();
    if count < 8 {
        return String::new();
    }
    key.chars().skip(count - 4).collect()
}

/// Keeps one API key per provider.
///
/// Calls are synchronous and may block, because the Keychain can ask the user to allow access.
/// Keep them off the UI thread.
pub trait KeyStore: Send + Sync + 'static {
    /// The key saved for `provider`, if there is one.
    ///
    /// # Errors
    /// [`KeyError::Store`] when the store can't be read.
    fn get(&self, provider: Provider) -> Result<Option<String>, KeyError>;

    /// Saves `key` for `provider` as [`checked`] returns it, replacing any earlier one.
    ///
    /// # Errors
    /// What [`checked`] refuses, and [`KeyError::Store`] when the store can't be written.
    fn set(&self, provider: Provider, key: &str) -> Result<(), KeyError>;

    /// Forgets `provider`'s key. Forgetting one that isn't there succeeds.
    ///
    /// # Errors
    /// [`KeyError::Store`] when the store can't be written.
    fn delete(&self, provider: Provider) -> Result<(), KeyError>;
}

/// Lets a caller keep a handle on the store it hands over.
impl<S: KeyStore + ?Sized> KeyStore for Arc<S> {
    fn get(&self, provider: Provider) -> Result<Option<String>, KeyError> {
        (**self).get(provider)
    }

    fn set(&self, provider: Provider, key: &str) -> Result<(), KeyError> {
        (**self).set(provider, key)
    }

    fn delete(&self, provider: Provider) -> Result<(), KeyError> {
        (**self).delete(provider)
    }
}

/// Keys in memory only, for tests.
#[derive(Default)]
pub struct MemoryKeys(Mutex<HashMap<Provider, String>>);

/// Leaves the keys out.
impl std::fmt::Debug for MemoryKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MemoryKeys").finish_non_exhaustive()
    }
}

impl MemoryKeys {
    fn keys(&self) -> std::sync::MutexGuard<'_, HashMap<Provider, String>> {
        self.0.lock().expect("key map is never poisoned")
    }
}

impl KeyStore for MemoryKeys {
    fn get(&self, provider: Provider) -> Result<Option<String>, KeyError> {
        Ok(self.keys().get(&provider).cloned())
    }

    fn set(&self, provider: Provider, key: &str) -> Result<(), KeyError> {
        let key = checked(key)?;
        self.keys().insert(provider, key);
        Ok(())
    }

    fn delete(&self, provider: Provider) -> Result<(), KeyError> {
        self.keys().remove(&provider);
        Ok(())
    }
}

/// The login keychain: a generic password per provider under `Exo AI key`, named as Keychain
/// Access shows them.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, Default)]
pub struct KeychainKeys;

#[cfg(target_os = "macos")]
mod keychain {
    use security_framework::passwords::{
        PasswordOptions, delete_generic_password, generic_password, set_generic_password,
    };

    use super::{KeyError, KeyStore, KeychainKeys, checked};
    use crate::Provider;

    const SERVICE: &str = "Exo AI key";
    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;

    fn failed(error: impl std::error::Error + Send + Sync + 'static) -> KeyError {
        KeyError::Store(Box::new(error))
    }

    /// The item's text. The error leaves the bytes out (`FromUtf8Error` would list them).
    fn text(key: Vec<u8>) -> Result<String, KeyError> {
        String::from_utf8(key).map_err(|error| failed(error.utf8_error()))
    }

    fn get(account: &str) -> Result<Option<String>, KeyError> {
        match generic_password(PasswordOptions::new_generic_password(SERVICE, account)) {
            Ok(key) => text(key).map(Some),
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            Err(error) => Err(failed(error)),
        }
    }

    fn set(account: &str, key: &str) -> Result<(), KeyError> {
        let key = checked(key)?;
        set_generic_password(SERVICE, account, key.as_bytes()).map_err(failed)
    }

    fn delete(account: &str) -> Result<(), KeyError> {
        match delete_generic_password(SERVICE, account) {
            Err(error) if error.code() != NOT_FOUND => Err(failed(error)),
            _ => Ok(()),
        }
    }

    impl KeyStore for KeychainKeys {
        fn get(&self, provider: Provider) -> Result<Option<String>, KeyError> {
            get(provider.account())
        }

        fn set(&self, provider: Provider, key: &str) -> Result<(), KeyError> {
            set(provider.account(), key)
        }

        fn delete(&self, provider: Provider) -> Result<(), KeyError> {
            delete(provider.account())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_garbled_item_stays_out_of_errors() {
            // The `Debug` of `FromUtf8Error` lists its bytes. `[115, 107, 45, …]` is `sk-`.
            let error = text(b"sk-secret\xff".to_vec()).unwrap_err();
            assert!(
                !format!("{error} {error:?}").contains("115, 107, 45"),
                "{error:?}"
            );
        }

        #[test]
        #[ignore = "writes to the login keychain"]
        fn round_trips_through_the_login_keychain() {
            // An account of its own, so a real key is never touched.
            let account = "exo-ai-test";
            delete(account).unwrap();
            assert_eq!(get(account).unwrap(), None);
            set(account, "sk-test-first-0001").unwrap();
            set(account, "  sk-test-second-0002\n").unwrap();
            assert_eq!(
                get(account).unwrap().as_deref(),
                Some("sk-test-second-0002")
            );
            assert!(matches!(set(account, "sk two"), Err(KeyError::NotPlain)));
            delete(account).unwrap();
            assert_eq!(get(account).unwrap(), None);
            delete(account).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_trimmed_and_must_be_plain() {
        assert_eq!(checked("  sk-abc123XYZ \n").unwrap(), "sk-abc123XYZ");
        assert!(matches!(checked(""), Err(KeyError::Empty)));
        assert!(matches!(checked(" \t\n"), Err(KeyError::Empty)));
        assert!(matches!(checked("sk abc"), Err(KeyError::NotPlain)));
        assert!(matches!(checked("sk-é"), Err(KeyError::NotPlain)));
        assert!(matches!(checked("sk-\u{7f}"), Err(KeyError::NotPlain)));
        assert!(matches!(checked("sk-a\nb"), Err(KeyError::NotPlain)));
        assert_eq!(checked(&"k".repeat(512)).unwrap().len(), 512);
        assert!(matches!(checked(&"k".repeat(513)), Err(KeyError::TooLong)));
    }

    #[test]
    fn only_the_end_of_a_key_is_shown() {
        assert_eq!(ending("sk-ant-0123456789ab12"), "ab12");
        assert_eq!(ending("12345678"), "5678");
        assert_eq!(ending("short"), "");
        assert_eq!(ending(""), "");
    }

    #[test]
    fn debug_and_errors_leave_keys_out() {
        let keys = MemoryKeys::default();
        keys.set(Provider::Anthropic, "sk-ant-secret-0001").unwrap();
        assert!(!format!("{keys:?}").contains("secret"));

        let refused = keys.set(Provider::Openai, "sk secret 0002").unwrap_err();
        assert!(
            !format!("{refused} {refused:?}").contains("secret"),
            "{refused:?}"
        );
        let long = format!("sk-secret-{}", "k".repeat(MAX_KEY));
        let refused = keys.set(Provider::Openai, &long).unwrap_err();
        assert!(
            !format!("{refused} {refused:?}").contains("secret"),
            "{refused:?}"
        );
    }

    #[test]
    fn memory_keys_keep_one_key_per_provider() {
        let keys = MemoryKeys::default();
        assert_eq!(keys.get(Provider::Anthropic).unwrap(), None);
        keys.set(Provider::Anthropic, "sk-ant-first-0001").unwrap();
        keys.set(Provider::Anthropic, " sk-ant-second-0002 ")
            .unwrap();
        keys.set(Provider::Openai, "sk-openai-0003").unwrap();
        assert_eq!(
            keys.get(Provider::Anthropic).unwrap().as_deref(),
            Some("sk-ant-second-0002")
        );
        assert_eq!(
            keys.get(Provider::Openai).unwrap().as_deref(),
            Some("sk-openai-0003")
        );

        keys.delete(Provider::Anthropic).unwrap();
        keys.delete(Provider::Anthropic).unwrap();
        assert_eq!(keys.get(Provider::Anthropic).unwrap(), None);
        assert!(keys.get(Provider::Openai).unwrap().is_some());
    }

    #[test]
    fn a_store_can_be_shared() {
        let keys = Arc::new(MemoryKeys::default());
        let handed_over: Box<dyn KeyStore> = Box::new(keys.clone());
        handed_over.set(Provider::Openai, "sk-openai-0003").unwrap();
        assert_eq!(
            keys.get(Provider::Openai).unwrap().as_deref(),
            Some("sk-openai-0003")
        );
    }
}
