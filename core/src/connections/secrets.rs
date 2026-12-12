use std::{
    collections::HashMap,
    fmt,
    sync::{Mutex, PoisonError},
};

use crate::model::Secret;

/// Where saved passwords live. The app uses [`Keychain`]; tests use
/// [`MemorySecrets`]. An `account` names one secret, such as
/// `<connection id>:password`.
pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<Secret>, SecretError>;

    fn set(&self, account: &str, secret: &Secret) -> Result<(), SecretError>;

    /// Removes the secret. Removing a secret that does not exist succeeds.
    fn delete(&self, account: &str) -> Result<(), SecretError>;
}

/// The keychain refused a read or a write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretError(pub String);

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the OS keychain refused: {}", self.0)
    }
}

impl std::error::Error for SecretError {}

/// The OS keychain: Windows Credential Manager, macOS Keychain, or the Linux
/// Secret Service. Every entry has the service name `krust`.
pub struct Keychain;

const SERVICE: &str = "krust";

impl Keychain {
    fn entry(account: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(SERVICE, account).map_err(keychain_error)
    }
}

impl SecretStore for Keychain {
    fn get(&self, account: &str) -> Result<Option<Secret>, SecretError> {
        match Self::entry(account)?.get_password() {
            Ok(password) => Ok(Some(Secret::new(password))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(keychain_error(error)),
        }
    }

    fn set(&self, account: &str, secret: &Secret) -> Result<(), SecretError> {
        Self::entry(account)?
            .set_password(secret.expose())
            .map_err(keychain_error)
    }

    fn delete(&self, account: &str) -> Result<(), SecretError> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(keychain_error(error)),
        }
    }
}

fn keychain_error(error: keyring::Error) -> SecretError {
    SecretError(error.to_string())
}

/// Secrets in memory, for tests.
#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);

impl MemorySecrets {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SecretStore for MemorySecrets {
    fn get(&self, account: &str) -> Result<Option<Secret>, SecretError> {
        Ok(self.map().get(account).cloned().map(Secret::new))
    }

    fn set(&self, account: &str, secret: &Secret) -> Result<(), SecretError> {
        self.map()
            .insert(account.to_owned(), secret.expose().to_owned());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), SecretError> {
        self.map().remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes, reads, and deletes one entry in the real OS keychain. Runs
    /// when `KRUST_KEYCHAIN=1`, because CI machines may have no keychain.
    #[test]
    fn keychain_round_trip() {
        if !std::env::var("KRUST_KEYCHAIN").is_ok_and(|value| value == "1") {
            eprintln!("skipped: set KRUST_KEYCHAIN=1 to use the OS keychain");
            return;
        }
        let account = "krust-test:password";
        Keychain.set(account, &Secret::new("krust-dev")).unwrap();
        assert_eq!(
            Keychain.get(account).unwrap().unwrap().expose(),
            "krust-dev"
        );
        Keychain.delete(account).unwrap();
        assert_eq!(Keychain.get(account).unwrap(), None);
        Keychain.delete(account).unwrap();
    }
}
