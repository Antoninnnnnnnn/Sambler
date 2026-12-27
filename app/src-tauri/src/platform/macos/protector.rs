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
use objc2_core_foundation::{CFData, CFDictionary, CFString, CFType};
use security_framework::passwords::{delete_generic_password, get_generic_password};
use std::{
    fmt, ptr,
    sync::Mutex,
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

const SERVICE: &str = "org.sambler.app";
const ACCOUNT: &str = "master-key";
/// `errSecItemNotFound`: the only status that means "no key yet".
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
/// `errSecDuplicateItem`: another process stored a key first.
const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
/// A refusal answers the reads that follow at once, so that opening a profile
/// made of several files asks for the Keychain password only once.
const REFUSAL_TTL: Duration = Duration::from_secs(3);

const MAGIC: &[u8; 4] = b"SBM1";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = MAGIC.len() + NONCE_LEN;
const MIN_BLOB_LEN: usize = HEADER_LEN + TAG_LEN;

type MasterKey = Zeroizing<[u8; 32]>;

#[derive(Default)]
struct KeyCache {
    key: Option<MasterKey>,
    refused: Option<Instant>,
}

pub struct MacProtector {
    cache: Mutex<KeyCache>,
}

impl fmt::Debug for MacProtector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MacProtector").finish_non_exhaustive()
    }
}

impl MacProtector {
    pub fn new() -> Self {
        Self {
            cache: Mutex::default(),
        }
    }

    fn master_key(&self, create_if_missing: bool) -> Result<MasterKey, ProtectError> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = &cache.key {
            return Ok(key.clone());
        }
        if cache.refused.is_some_and(|at| at.elapsed() < REFUSAL_TTL) {
            return Err(ProtectError::Unreadable);
        }
        let loaded = load_or_create_key(create_if_missing, read_keychain, add_to_keychain);
        cache.refused = (loaded == Err(ProtectError::Unreadable)).then(Instant::now);
        let key = loaded?;
        cache.key = Some(key.clone());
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

    fn discard_malformed_key(&self) -> Result<(), ProtectError> {
        // Held for the whole operation, so that no key is created meanwhile.
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if discard_if_malformed(read_keychain, || {
            delete_generic_password(SERVICE, ACCOUNT).map_err(|err| keychain_error(err.code()))
        })? {
            *cache = KeyCache::default();
        }
        Ok(())
    }
}

/// Why the Keychain returned no key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeychainError {
    NotFound,
    /// There is a key already, which was not touched.
    Duplicate,
    /// Locked, denied by the user, interaction not allowed, ... : a key may
    /// well exist, so nothing may replace it.
    Refused,
}

fn keychain_error(status: i32) -> KeychainError {
    match status {
        ERR_SEC_ITEM_NOT_FOUND => KeychainError::NotFound,
        ERR_SEC_DUPLICATE_ITEM => KeychainError::Duplicate,
        _ => KeychainError::Refused,
    }
}

fn read_keychain() -> Result<Zeroizing<Vec<u8>>, KeychainError> {
    get_generic_password(SERVICE, ACCOUNT)
        .map(Zeroizing::new)
        .map_err(|err| keychain_error(err.code()))
}

/// Store a new key. Unlike `set_generic_password`, which updates an existing
/// item, this never replaces a key that other data may depend on.
fn add_to_keychain(key: &[u8; 32]) -> Result<(), KeychainError> {
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecClass: &'static CFString;
        static kSecClassGenericPassword: &'static CFString;
        static kSecAttrService: &'static CFString;
        static kSecAttrAccount: &'static CFString;
        static kSecValueData: &'static CFString;
        fn SecItemAdd(attributes: &CFDictionary, result: *mut *const CFType) -> i32;
    }
    let service = CFString::from_static_str(SERVICE);
    let account = CFString::from_static_str(ACCOUNT);
    let value = CFData::from_bytes(key);
    // SAFETY: constants initialized when the framework loads.
    let attributes = unsafe {
        CFDictionary::<CFString, CFType>::from_slices(
            &[kSecClass, kSecAttrService, kSecAttrAccount, kSecValueData],
            &[
                kSecClassGenericPassword.as_ref(),
                (*service).as_ref(),
                (*account).as_ref(),
                (*value).as_ref(),
            ],
        )
    };
    // SAFETY: documented attributes with their documented types; no result asked.
    match unsafe { SecItemAdd(attributes.as_opaque(), ptr::null_mut()) } {
        0 => Ok(()),
        status => Err(keychain_error(status)),
    }
}

fn parse_key(stored: &[u8]) -> Result<MasterKey, ProtectError> {
    <[u8; 32]>::try_from(stored)
        .map(Zeroizing::new)
        .map_err(|_| ProtectError::KeyMismatch)
}

/// Remove the stored value when it is not a key at all, and tell whether it was.
/// It would otherwise keep any new profile from being protected.
fn discard_if_malformed(
    read: impl FnOnce() -> Result<Zeroizing<Vec<u8>>, KeychainError>,
    delete: impl FnOnce() -> Result<(), KeychainError>,
) -> Result<bool, ProtectError> {
    match read() {
        Ok(stored) if parse_key(&stored).is_err() => match delete() {
            Ok(()) | Err(KeychainError::NotFound) => Ok(true),
            Err(_) => Err(ProtectError::Protect),
        },
        Ok(_) | Err(KeychainError::NotFound) => Ok(false),
        Err(_) => Err(ProtectError::Unreadable),
    }
}

/// The stored master key, or a new one when `create_if_missing` and the
/// Keychain states that there is none. A key is only used once stored.
fn load_or_create_key(
    create_if_missing: bool,
    read: impl Fn() -> Result<Zeroizing<Vec<u8>>, KeychainError>,
    add: impl FnOnce(&[u8; 32]) -> Result<(), KeychainError>,
) -> Result<MasterKey, ProtectError> {
    match read() {
        Ok(stored) => return parse_key(&stored),
        Err(KeychainError::NotFound) if create_if_missing => {}
        Err(KeychainError::NotFound) => return Err(ProtectError::KeyMissing),
        Err(_) => return Err(ProtectError::Unreadable),
    }
    let mut raw = ChaCha20Poly1305::generate_key(&mut OsRng);
    let mut key = Zeroizing::new([0_u8; 32]);
    key.copy_from_slice(raw.as_slice());
    raw.as_mut_slice().zeroize();
    match add(&key) {
        Ok(()) => Ok(key),
        Err(KeychainError::Duplicate) => {
            let stored = read().map_err(|_| ProtectError::Unreadable)?;
            parse_key(&stored)
        }
        Err(_) => Err(ProtectError::Protect),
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
        // A blob of ours, and a key: they do not belong together.
        .map_err(|_| ProtectError::KeyMismatch)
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
    fn a_wrong_key_is_told_apart_from_a_foreign_blob() {
        let key = [0x11_u8; 32];
        let blob = seal(&key, b"payload").expect("seal");
        assert_eq!(open(&[0x22; 32], &blob), Err(ProtectError::KeyMismatch));

        // Every byte counts: header, nonce, ciphertext and tag.
        for i in 0..blob.len() {
            let mut tampered = blob.clone();
            tampered[i] ^= 0x01;
            let expected = if i < MAGIC.len() {
                ProtectError::Unreadable
            } else {
                ProtectError::KeyMismatch
            };
            assert_eq!(open(&key, &tampered), Err(expected), "byte {i}");
        }
        for len in [0, 3, 4, 15, 16, MIN_BLOB_LEN - 1] {
            assert_eq!(open(&key, &blob[..len]), Err(ProtectError::Unreadable));
        }
        let truncated = &blob[..blob.len() - 1];
        assert_eq!(open(&key, truncated), Err(ProtectError::KeyMismatch));
    }

    #[test]
    fn only_a_value_that_is_no_key_is_discarded() {
        let stored = |len: usize| move || Ok(Zeroizing::new(vec![7; len]));
        let never = || -> Result<(), KeychainError> { panic!("no deletion expected") };
        assert_eq!(discard_if_malformed(stored(32), never), Ok(false));
        assert_eq!(
            discard_if_malformed(|| Err(KeychainError::NotFound), never),
            Ok(false)
        );
        assert_eq!(
            discard_if_malformed(|| Err(KeychainError::Refused), never),
            Err(ProtectError::Unreadable)
        );
        assert_eq!(discard_if_malformed(stored(31), || Ok(())), Ok(true));
        assert_eq!(
            discard_if_malformed(stored(0), || Err(KeychainError::Refused)),
            Err(ProtectError::Protect)
        );
    }

    #[test]
    fn a_foreign_blob_never_reaches_the_keychain() {
        let protector = MacProtector::new();
        assert_eq!(
            protector.unprotect(b"unreadable profile"),
            Err(ProtectError::Unreadable)
        );
        let cache = protector.cache.lock().unwrap();
        assert!(cache.key.is_none() && cache.refused.is_none());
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
                Err(ProtectError::KeyMismatch)
            );
            assert_eq!(
                load_or_create_key(create, || Ok(Zeroizing::new(vec![7; 32])), never),
                Ok(Zeroizing::new([7; 32]))
            );
        }

        // Reading an old blob without its key does not create another one.
        assert_eq!(
            load_or_create_key(false, missing, never),
            Err(ProtectError::KeyMissing)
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
    fn a_key_stored_meanwhile_is_used_rather_than_replaced() {
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            match reads.get() {
                1 => Err(KeychainError::NotFound),
                _ => Ok(Zeroizing::new(vec![7; 32])),
            }
        };
        assert_eq!(
            load_or_create_key(true, read, |_| Err(KeychainError::Duplicate)),
            Ok(Zeroizing::new([7; 32]))
        );
        assert_eq!(reads.get(), 2);
        // It cannot be read: do not pretend that there is none.
        assert_eq!(
            load_or_create_key(
                true,
                || Err(KeychainError::NotFound),
                |_| Err(KeychainError::Duplicate)
            ),
            Err(ProtectError::Unreadable)
        );
    }

    #[test]
    fn only_item_not_found_means_that_there_is_no_key() {
        assert_eq!(keychain_error(-25300), KeychainError::NotFound);
        assert_eq!(keychain_error(-25299), KeychainError::Duplicate);
        // errSecInteractionNotAllowed, errSecAuthFailed, errSecUserCanceled,
        // errSecNotAvailable, errSecMissingEntitlement.
        for status in [-25308, -25293, -128, -25291, -34018, 0] {
            assert_eq!(keychain_error(status), KeychainError::Refused);
        }
    }
}
