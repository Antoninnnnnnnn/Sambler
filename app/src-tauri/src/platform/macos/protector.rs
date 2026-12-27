//! macOS Keychain + ChaCha20-Poly1305 authenticated local protector.
//!
//! Stores a random 32-byte master key in the user's login Keychain and encrypts
//! each local blob with ChaCha20-Poly1305:
//!   `b"SBM1"` (4 bytes) || 12-byte random nonce || ciphertext + 16-byte tag.

use crate::ports::{ProtectError, Protector};
use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead, AeadCore, KeyInit, OsRng},
};
use security_framework::passwords::{get_generic_password, set_generic_password};
use std::{fmt, sync::Mutex};
use zeroize::{Zeroize, Zeroizing};

const SERVICE: &str = "org.sambler.app";
const ACCOUNT: &str = "master-key";
/// `errSecItemNotFound`: the only status that means "no key yet".
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

const MAGIC: &[u8; 4] = b"SBM1";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = MAGIC.len() + NONCE_LEN;
const MIN_BLOB_LEN: usize = HEADER_LEN + TAG_LEN;

type MasterKey = Zeroizing<[u8; 32]>;

pub struct MacProtector {
    cached_key: Mutex<Option<MasterKey>>,
}

impl fmt::Debug for MacProtector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MacProtector").finish_non_exhaustive()
    }
}

impl MacProtector {
    pub fn new() -> Self {
        Self {
            cached_key: Mutex::new(None),
        }
    }

    fn master_key(&self, create_if_missing: bool) -> Result<MasterKey, ProtectError> {
        let mut cached = self.cached_key.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = cached.as_ref() {
            return Ok(key.clone());
        }
        let key = load_or_create_key(create_if_missing, read_keychain, write_keychain)?;
        *cached = Some(key.clone());
        Ok(key)
    }
}

impl Default for MacProtector {
    fn default() -> Self {
        Self::new()
    }
}

impl Protector for MacProtector {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
        seal(&*self.master_key(true)?, plain)
    }

    fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
        // Not a blob of ours: no need to bother the Keychain.
        if !has_header(blob) {
            return Err(ProtectError::Unreadable);
        }
        open(&*self.master_key(false)?, blob)
    }
}

/// Why the Keychain returned no key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeychainError {
    NotFound,
    /// Locked, denied by the user, interaction not allowed, ... : a key may
    /// well exist, so nothing may replace it.
    Refused,
}

fn keychain_error(status: i32) -> KeychainError {
    if status == ERR_SEC_ITEM_NOT_FOUND {
        KeychainError::NotFound
    } else {
        KeychainError::Refused
    }
}

fn read_keychain() -> Result<Zeroizing<Vec<u8>>, KeychainError> {
    get_generic_password(SERVICE, ACCOUNT)
        .map(Zeroizing::new)
        .map_err(|err| keychain_error(err.code()))
}

fn write_keychain(key: &[u8; 32]) -> Result<(), KeychainError> {
    set_generic_password(SERVICE, ACCOUNT, key).map_err(|err| keychain_error(err.code()))
}

/// The stored master key, or a new one when `create_if_missing` and the
/// Keychain states that there is none. A key is only used once stored.
fn load_or_create_key(
    create_if_missing: bool,
    read: impl FnOnce() -> Result<Zeroizing<Vec<u8>>, KeychainError>,
    write: impl FnOnce(&[u8; 32]) -> Result<(), KeychainError>,
) -> Result<MasterKey, ProtectError> {
    match read() {
        Ok(stored) => {
            if stored.len() != 32 {
                return Err(ProtectError::Unreadable);
            }
            let mut key = Zeroizing::new([0_u8; 32]);
            key.copy_from_slice(&stored);
            Ok(key)
        }
        Err(KeychainError::NotFound) if create_if_missing => {
            let mut raw = ChaCha20Poly1305::generate_key(&mut OsRng);
            let mut key = Zeroizing::new([0_u8; 32]);
            key.copy_from_slice(raw.as_slice());
            raw.as_mut_slice().zeroize();
            write(&key).map_err(|_| ProtectError::Protect)?;
            Ok(key)
        }
        Err(KeychainError::NotFound | KeychainError::Refused) => Err(ProtectError::Unreadable),
    }
}

fn has_header(blob: &[u8]) -> bool {
    blob.len() >= MIN_BLOB_LEN && blob.starts_with(MAGIC)
}

fn seal(key: &[u8; 32], plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
    let cipher = ChaCha20Poly1305::new(&Key::from(*key));
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ciphertext = cipher
        .encrypt(&nonce, plain)
        .map_err(|_| ProtectError::Protect)?;
    let mut blob = Vec::with_capacity(HEADER_LEN + ciphertext.len());
    blob.extend_from_slice(MAGIC);
    blob.extend_from_slice(nonce.as_slice());
    blob.extend_from_slice(&ciphertext);
    Ok(blob)
}

fn open(key: &[u8; 32], blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
    if !has_header(blob) {
        return Err(ProtectError::Unreadable);
    }
    let nonce: [u8; NONCE_LEN] = blob[MAGIC.len()..HEADER_LEN]
        .try_into()
        .map_err(|_| ProtectError::Unreadable)?;
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt(&Nonce::from(nonce), &blob[HEADER_LEN..])
        .map(Zeroizing::new)
        .map_err(|_| ProtectError::Unreadable)
}

/// None of these tests touches the system Keychain.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_blobs_round_trip_and_use_fresh_nonces() {
        let key = [0x42_u8; 32];
        let plain = b"sensitive rambler credentials";
        let first = seal(&key, plain).expect("seal");
        let second = seal(&key, plain).expect("seal");
        assert!(first.starts_with(MAGIC));
        assert_ne!(first[4..16], second[4..16], "nonces must be random");
        assert!(!first.windows(plain.len()).any(|w| w == plain));
        for blob in [&first, &second] {
            assert_eq!(**open(&key, blob).expect("open"), *plain);
        }

        let empty = seal(&key, b"").expect("seal");
        assert_eq!(empty.len(), MIN_BLOB_LEN);
        assert!(open(&key, &empty).expect("open").is_empty());
    }

    #[test]
    fn tampering_a_wrong_key_and_short_blobs_are_unreadable() {
        let key = [0x11_u8; 32];
        let blob = seal(&key, b"payload").expect("seal");
        assert_eq!(open(&[0x22; 32], &blob), Err(ProtectError::Unreadable));

        // Every byte counts: header, nonce, ciphertext and tag.
        for i in 0..blob.len() {
            let mut tampered = blob.clone();
            tampered[i] ^= 0x01;
            assert_eq!(
                open(&key, &tampered),
                Err(ProtectError::Unreadable),
                "byte {i}"
            );
        }
        for len in [0, 3, 4, 15, 16, MIN_BLOB_LEN - 1, blob.len() - 1] {
            assert_eq!(open(&key, &blob[..len]), Err(ProtectError::Unreadable));
        }
    }

    #[test]
    fn a_foreign_blob_never_reaches_the_keychain() {
        let protector = MacProtector::new();
        assert_eq!(
            protector.unprotect(b"unreadable profile"),
            Err(ProtectError::Unreadable)
        );
        assert!(protector.cached_key.lock().unwrap().is_none());
    }

    #[test]
    fn a_new_key_is_only_created_when_the_keychain_has_none() {
        let refused = || -> Result<_, KeychainError> { Err(KeychainError::Refused) };
        let missing = || -> Result<_, KeychainError> { Err(KeychainError::NotFound) };
        let never = |_: &[u8; 32]| -> Result<(), KeychainError> { panic!("no write expected") };

        // Locked or denied: never replaced, whatever the operation.
        for create in [true, false] {
            assert_eq!(
                load_or_create_key(create, refused, never),
                Err(ProtectError::Unreadable)
            );
            // Nor is a stored value Sambler does not understand.
            assert_eq!(
                load_or_create_key(create, || Ok(Zeroizing::new(vec![1; 31])), never),
                Err(ProtectError::Unreadable)
            );
            assert_eq!(
                load_or_create_key(create, || Ok(Zeroizing::new(vec![7; 32])), never),
                Ok(Zeroizing::new([7; 32]))
            );
        }

        // Reading an old blob without its key does not create another one.
        assert_eq!(
            load_or_create_key(false, missing, never),
            Err(ProtectError::Unreadable)
        );

        let mut stored = None;
        let created = load_or_create_key(true, missing, |key| {
            stored = Some(*key);
            Ok(())
        })
        .expect("new key");
        assert_eq!(stored, Some(*created));
        assert_ne!(*created, [0; 32]);

        // A key that could not be stored is not used.
        assert_eq!(
            load_or_create_key(true, missing, |_| Err(KeychainError::Refused)),
            Err(ProtectError::Protect)
        );
    }

    #[test]
    fn only_item_not_found_means_that_there_is_no_key() {
        assert_eq!(keychain_error(-25300), KeychainError::NotFound);
        // errSecInteractionNotAllowed, errSecAuthFailed, errSecUserCanceled,
        // errSecNotAvailable, errSecMissingEntitlement.
        for status in [-25308, -25293, -128, -25291, -34018, 0] {
            assert_eq!(keychain_error(status), KeychainError::Refused);
        }
    }
}
