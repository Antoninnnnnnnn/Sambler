//! Linux Secret Service D-Bus + ChaCha20-Poly1305 authenticated local protector.
//!
//! Stores a random 32-byte master key in the user's unlocked Secret Service
//! keyring (`org.freedesktop.secrets`, default collection) and encrypts each
//! local blob with ChaCha20-Poly1305:
//!   `b"SBL1"` (4 bytes) || 12-byte random nonce || ciphertext + 16-byte tag.
//!
//! Losing the master key loses the whole profile: a stored key is never
//! replaced, and "no key" is only concluded from an unlocked keyring.

use crate::ports::{ProtectError, Protector};
use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead, AeadCore, KeyInit, OsRng},
};
use std::{
    collections::HashMap,
    fmt,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use zbus::{
    blocking::{
        Connection, Proxy, connection::Builder as ConnectionBuilder, proxy::Builder as ProxyBuilder,
    },
    proxy::CacheProperties,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};
use zeroize::{Zeroize, Zeroizing};

const MAGIC: &[u8; 4] = b"SBL1";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const MIN_BLOB_LEN: usize = MAGIC.len() + NONCE_LEN + TAG_LEN;

const DBUS_METHOD_TIMEOUT: Duration = Duration::from_secs(5);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(30);
const PROMPT_DISMISS_WAIT: Duration = Duration::from_millis(250);
/// A refusal answers the reads that follow at once, so that opening a profile
/// made of several files asks to unlock the keyring only once.
const REFUSAL_TTL: Duration = Duration::from_secs(3);

const SECRET_SERVICE: &str = "org.freedesktop.secrets";
const SECRET_PATH: &str = "/org/freedesktop/secrets";
const SECRET_SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
const SECRET_COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
const SECRET_SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
const SECRET_PROMPT_IFACE: &str = "org.freedesktop.Secret.Prompt";
const DEFAULT_ALIAS: &str = "default";
const KEY_PURPOSE: &str = "storage-master-key";
/// The Secret Service's "none", for prompts, collections and items.
const NO_OBJECT: &str = "/";
const KEY_LABEL: &str = "Sambler Local Storage Key";

type SecretPayload = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);
type MasterKey = Zeroizing<[u8; 32]>;

/// Why there is no key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyFailure {
    /// The unlocked keyring states that it has none.
    Missing,
    /// Locked, dismissed, damaged, no keyring service, ... : a key may well
    /// exist, so nothing may replace it.
    Refused,
}

#[derive(Default)]
struct KeyCache {
    key: Option<MasterKey>,
    refused: Option<Instant>,
}

pub struct LinuxProtector {
    cache: Mutex<KeyCache>,
    /// `purpose` attribute of the keyring item; tests have their own.
    purpose: &'static str,
}

impl fmt::Debug for LinuxProtector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinuxProtector").finish_non_exhaustive()
    }
}

impl LinuxProtector {
    pub fn new() -> Self {
        Self::for_purpose(KEY_PURPOSE)
    }

    fn for_purpose(purpose: &'static str) -> Self {
        Self {
            cache: Mutex::default(),
            purpose,
        }
    }

    fn master_key(&self, create_if_missing: bool) -> Result<MasterKey, ProtectError> {
        let purpose = self.purpose;
        self.master_key_from(create_if_missing, move || {
            // `zbus::blocking` panics inside a Tokio runtime, from which
            // `protect` and `unprotect` may be called.
            thread::Builder::new()
                .name("sambler-secret-service".into())
                .spawn(move || load_or_create_secret_key(create_if_missing, purpose))
                .ok()
                .and_then(|loading| loading.join().ok())
                .unwrap_or(Err(KeyFailure::Refused))
        })
    }

    fn master_key_from(
        &self,
        create_if_missing: bool,
        load: impl FnOnce() -> Result<MasterKey, KeyFailure>,
    ) -> Result<MasterKey, ProtectError> {
        let refusal = if create_if_missing {
            ProtectError::Protect
        } else {
            ProtectError::Unreadable
        };
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = &cache.key {
            return Ok(key.clone());
        }
        if cache.refused.is_some_and(|at| at.elapsed() < REFUSAL_TTL) {
            return Err(refusal);
        }
        let loaded = load();
        cache.refused = matches!(loaded, Err(KeyFailure::Refused)).then(Instant::now);
        let key = loaded.map_err(|failure| match failure {
            KeyFailure::Missing => ProtectError::KeyMissing,
            KeyFailure::Refused => refusal,
        })?;
        cache.key = Some(key.clone());
        Ok(key)
    }
}

impl Default for LinuxProtector {
    fn default() -> Self {
        Self::new()
    }
}

impl Protector for LinuxProtector {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
        let key = self.master_key(true)?;
        encrypt_with_key(&key, plain)
    }

    fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
        // Not a blob of ours: no need to bother the keyring.
        if !has_header(blob) {
            return Err(ProtectError::Unreadable);
        }
        let key = self.master_key(false)?;
        decrypt_with_key(&key, blob)
    }
}

fn has_header(blob: &[u8]) -> bool {
    blob.len() >= MIN_BLOB_LEN && blob.starts_with(MAGIC)
}

fn encrypt_with_key(key: &[u8; 32], plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
    let cipher = ChaCha20Poly1305::new(&Key::from(*key));
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ciphertext = cipher
        .encrypt(&nonce, plain)
        .map_err(|_| ProtectError::Protect)?;
    let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(nonce.as_slice());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn decrypt_with_key(key: &[u8; 32], blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
    if !has_header(blob) {
        return Err(ProtectError::Unreadable);
    }
    let nonce_bytes: [u8; NONCE_LEN] = blob[MAGIC.len()..MAGIC.len() + NONCE_LEN]
        .try_into()
        .map_err(|_| ProtectError::Unreadable)?;
    let nonce = Nonce::from(nonce_bytes);
    let ciphertext = &blob[MAGIC.len() + NONCE_LEN..];
    let cipher = ChaCha20Poly1305::new(&Key::from(*key));
    let plain = cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|_| ProtectError::Unreadable)?;
    Ok(Zeroizing::new(plain))
}

fn key_attributes(purpose: &'static str) -> HashMap<&'static str, &'static str> {
    HashMap::from([("application", "org.sambler.app"), ("purpose", purpose)])
}

struct SessionGuard<'a> {
    conn: &'a Connection,
    path: OwnedObjectPath,
}

impl Drop for SessionGuard<'_> {
    fn drop(&mut self) {
        if let Ok(proxy) = Proxy::new(
            self.conn,
            SECRET_SERVICE,
            self.path.as_str(),
            SECRET_SESSION_IFACE,
        ) {
            let _: Result<(), _> = proxy.call("Close", &());
        }
    }
}

fn run_prompt(conn: &Connection, prompt_path: &OwnedObjectPath) -> Result<OwnedValue, ()> {
    let prompt_proxy = Proxy::new(
        conn,
        SECRET_SERVICE,
        prompt_path.as_str(),
        SECRET_PROMPT_IFACE,
    )
    .map_err(|_| ())?;

    // Subscribe to `Completed` BEFORE invoking `Prompt` so fast completions
    // or immediate dismissals can never race past our listener.
    let mut signals = prompt_proxy.receive_signal("Completed").map_err(|_| ())?;
    let (tx, rx) = mpsc::sync_channel::<Option<(bool, OwnedValue)>>(1);
    let waiter = thread::Builder::new()
        .name("sambler-secret-prompt".into())
        .spawn(move || {
            let outcome = signals
                .next()
                .and_then(|msg| msg.body().deserialize::<(bool, OwnedValue)>().ok());
            let _ = tx.send(outcome);
        })
        .map_err(|_| ())?;

    if prompt_proxy.call::<_, _, ()>("Prompt", &("",)).is_err() {
        let _: Result<(), _> = prompt_proxy.call("Dismiss", &());
        if rx.recv_timeout(PROMPT_DISMISS_WAIT).is_ok() {
            let _ = waiter.join();
        } else {
            let _ = conn.clone().close();
        }
        return Err(());
    }

    match rx.recv_timeout(PROMPT_TIMEOUT) {
        Ok(Some((false, result))) => {
            let _ = waiter.join();
            Ok(result)
        }
        Ok(Some((true, _))) | Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = waiter.join();
            Err(())
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let _: Result<(), _> = prompt_proxy.call("Dismiss", &());
            if rx.recv_timeout(PROMPT_DISMISS_WAIT).is_ok() {
                let _ = waiter.join();
            } else {
                // Close the connection so the signal iterator unblocks promptly.
                let _ = conn.clone().close();
            }
            Err(())
        }
    }
}

/// Unlock, with the standard prompt when needed. What it really unlocked has to
/// be asked afterwards: providers do not all report it.
fn unlock_objects(
    conn: &Connection,
    service: &Proxy<'_>,
    objects: &[OwnedObjectPath],
) -> Result<(), ()> {
    let (_unlocked, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
        service.call("Unlock", &(objects,)).map_err(|_| ())?;
    if prompt.as_str() != NO_OBJECT {
        run_prompt(conn, &prompt)?;
    }
    Ok(())
}

fn fetch_key_from_items(
    service: &Proxy<'_>,
    session_path: &OwnedObjectPath,
    item_paths: &[OwnedObjectPath],
) -> Result<Option<MasterKey>, ()> {
    let mut secrets: HashMap<OwnedObjectPath, SecretPayload> = service
        .call("GetSecrets", &(item_paths, session_path))
        .map_err(|_| ())?;
    let mut found = None;
    for item in item_paths {
        if let Some((_, mut params, mut value, _)) = secrets.remove(item) {
            params.zeroize();
            if found.is_none() {
                found = decode_key_bytes(&value);
            }
            value.zeroize();
        }
    }
    // Zeroize any remaining entries regardless of outcome.
    for (_, (_, mut params, mut value, _)) in secrets {
        params.zeroize();
        value.zeroize();
    }
    Ok(found)
}

/// The stored key; `Ok(None)` only when the keyring has no such item. An item
/// that stays locked or holds no valid key is an error: it must be neither
/// ignored nor replaced.
fn search_and_load_key(
    conn: &Connection,
    service: &Proxy<'_>,
    session_path: &OwnedObjectPath,
    attrs: &HashMap<&'static str, &'static str>,
) -> Result<Option<MasterKey>, ()> {
    let search = || -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), ()> {
        service.call("SearchItems", &(attrs,)).map_err(|_| ())
    };
    let (mut unlocked, locked) = search()?;
    if unlocked.is_empty() {
        if locked.is_empty() {
            return Ok(None);
        }
        unlock_objects(conn, service, &locked)?;
        unlocked = search()?.0;
        if unlocked.is_empty() {
            return Err(());
        }
    }
    fetch_key_from_items(service, session_path, &unlocked)?
        .map(Some)
        .ok_or(())
}

fn collection_proxy<'a>(
    conn: &Connection,
    path: &'a OwnedObjectPath,
) -> Result<Proxy<'a>, zbus::Error> {
    ProxyBuilder::new(conn)
        .destination(SECRET_SERVICE)?
        .path(path)?
        .interface(SECRET_COLLECTION_IFACE)?
        // `Locked` is read again after a prompt, and not every provider
        // announces its changes.
        .cache_properties(CacheProperties::No)
        .build()
}

/// The real path of the default collection: some providers accept the alias path
/// for part of the methods only. `None` when there is no default collection.
fn default_collection(service: &Proxy<'_>) -> Result<Option<OwnedObjectPath>, ()> {
    let path: OwnedObjectPath = service
        .call("ReadAlias", &(DEFAULT_ALIAS,))
        .map_err(|_| ())?;
    Ok((path.as_str() != NO_OBJECT).then_some(path))
}

fn create_default_collection(
    conn: &Connection,
    service: &Proxy<'_>,
) -> Result<OwnedObjectPath, ()> {
    let properties = HashMap::from([(
        "org.freedesktop.Secret.Collection.Label",
        Value::from("Default"),
    )]);
    let (mut path, prompt): (OwnedObjectPath, OwnedObjectPath) = service
        .call("CreateCollection", &(properties, DEFAULT_ALIAS))
        .map_err(|_| ())?;
    if prompt.as_str() != NO_OBJECT {
        path = OwnedObjectPath::try_from(run_prompt(conn, &prompt)?).map_err(|_| ())?;
    }
    (path.as_str() != NO_OBJECT).then_some(path).ok_or(())
}

fn load_or_create_secret_key(
    create_if_missing: bool,
    purpose: &'static str,
) -> Result<MasterKey, KeyFailure> {
    let refused = |_: zbus::Error| KeyFailure::Refused;
    let conn = ConnectionBuilder::session()
        .map_err(refused)?
        .method_timeout(DBUS_METHOD_TIMEOUT)
        .build()
        .map_err(refused)?;
    let service =
        Proxy::new(&conn, SECRET_SERVICE, SECRET_PATH, SECRET_SERVICE_IFACE).map_err(refused)?;

    let (_output, session_path): (OwnedValue, OwnedObjectPath) = service
        .call("OpenSession", &("plain", Value::from("")))
        .map_err(refused)?;
    let session = SessionGuard {
        conn: &conn,
        path: session_path,
    };
    find_or_create_key(
        &conn,
        &service,
        &session.path,
        key_attributes(purpose),
        create_if_missing,
    )
}

fn find_or_create_key(
    conn: &Connection,
    service: &Proxy<'_>,
    session_path: &OwnedObjectPath,
    attrs: HashMap<&'static str, &'static str>,
    create_if_missing: bool,
) -> Result<MasterKey, KeyFailure> {
    let refused = |()| KeyFailure::Refused;
    let search = || search_and_load_key(conn, service, session_path, &attrs).map_err(refused);
    if let Some(key) = search()? {
        return Ok(key);
    }

    let collection_path = match default_collection(service).map_err(refused)? {
        Some(path) => path,
        None if create_if_missing => create_default_collection(conn, service).map_err(refused)?,
        // A password manager with no database open also answers this.
        None => return Err(KeyFailure::Refused),
    };
    let collection = collection_proxy(conn, &collection_path).map_err(|_| KeyFailure::Refused)?;

    // Some Secret Service providers hide items inside a locked collection: unlock
    // it, showing the standard prompt if needed, and look again before saying
    // that there is no key.
    let is_unlocked = || matches!(collection.get_property::<bool>("Locked"), Ok(false));
    if !is_unlocked() {
        unlock_objects(conn, service, std::slice::from_ref(&collection_path)).map_err(refused)?;
        if !is_unlocked() {
            return Err(KeyFailure::Refused);
        }
        if let Some(key) = search()? {
            return Ok(key);
        }
    }
    if !create_if_missing {
        return Err(KeyFailure::Missing);
    }

    let mut generated = Zeroizing::new([0_u8; 32]);
    {
        let mut raw = ChaCha20Poly1305::generate_key(&mut OsRng);
        generated.copy_from_slice(raw.as_slice());
        raw.as_mut_slice().zeroize();
    }
    store_key(
        conn,
        &collection,
        session_path,
        attrs,
        encode_key_hex(&generated).as_bytes(),
    )
    .map_err(refused)?;
    Ok(generated)
}

fn store_key(
    conn: &Connection,
    collection: &Proxy<'_>,
    session_path: &OwnedObjectPath,
    attrs: HashMap<&'static str, &'static str>,
    encoded: &[u8],
) -> Result<(), ()> {
    let mut properties: HashMap<&str, Value<'_>> = HashMap::new();
    properties.insert("org.freedesktop.Secret.Item.Label", Value::from(KEY_LABEL));
    properties.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs));
    let empty_params: &[u8] = &[];
    let secret = (
        session_path,
        empty_params,
        encoded,
        "text/plain; charset=utf8",
    );

    // Never `replace`: other data may depend on a key we failed to see.
    let (mut item_path, prompt): (OwnedObjectPath, OwnedObjectPath) = collection
        .call("CreateItem", &(properties, secret, false))
        .map_err(|_| ())?;
    if prompt.as_str() != NO_OBJECT
        && let Ok(created) = OwnedObjectPath::try_from(run_prompt(conn, &prompt)?)
    {
        item_path = created;
    }
    (item_path.as_str() != NO_OBJECT).then_some(()).ok_or(())
}

fn encode_key_hex(key: &[u8; 32]) -> Zeroizing<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = Zeroizing::new(String::with_capacity(64));
    for &b in key {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_key_bytes(raw: &[u8]) -> Option<Zeroizing<[u8; 32]>> {
    if raw.len() == 32 {
        let mut out = Zeroizing::new([0_u8; 32]);
        out.copy_from_slice(raw);
        return Some(out);
    }
    let text = std::str::from_utf8(raw).ok()?.trim();
    if text.len() != 64 {
        return None;
    }
    let mut out = Zeroizing::new([0_u8; 32]);
    for (i, chunk) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aead_envelope_round_trips_and_uses_fresh_nonces() {
        let key = [0x42_u8; 32];
        let plain = b"sensitive rambler credentials";
        let blob1 = encrypt_with_key(&key, plain).expect("encrypt 1");
        let blob2 = encrypt_with_key(&key, plain).expect("encrypt 2");

        assert_eq!(&blob1[..4], MAGIC);
        assert_eq!(&blob2[..4], MAGIC);
        assert_ne!(&blob1[4..16], &blob2[4..16], "nonces must be random");
        assert!(!blob1.windows(plain.len()).any(|w| w == plain));

        let dec1 = decrypt_with_key(&key, &blob1).expect("decrypt 1");
        let dec2 = decrypt_with_key(&key, &blob2).expect("decrypt 2");
        assert_eq!(&*dec1, plain);
        assert_eq!(&*dec2, plain);

        // Empty plaintext also round-trips cleanly.
        let empty = encrypt_with_key(&key, b"").expect("encrypt empty");
        assert_eq!(empty.len(), MIN_BLOB_LEN);
        assert_eq!(
            &*decrypt_with_key(&key, &empty).expect("decrypt empty"),
            b""
        );
    }

    #[test]
    fn aead_envelope_rejects_tampering_wrong_key_and_truncation() {
        let key = [0x11_u8; 32];
        let wrong_key = [0x22_u8; 32];
        let blob = encrypt_with_key(&key, b"payload").expect("encrypt");

        // Wrong key.
        assert_eq!(
            decrypt_with_key(&wrong_key, &blob),
            Err(ProtectError::Unreadable)
        );

        // Tamper every byte position (magic, nonce, ciphertext, tag).
        for i in 0..blob.len() {
            let mut tampered = blob.clone();
            tampered[i] ^= 0x01;
            assert_eq!(
                decrypt_with_key(&key, &tampered),
                Err(ProtectError::Unreadable),
                "tampered byte {i} should fail authentication"
            );
        }

        // Truncated inputs.
        for len in [0, 3, 4, 15, 16, MIN_BLOB_LEN - 1] {
            assert_eq!(
                decrypt_with_key(&key, &blob[..len]),
                Err(ProtectError::Unreadable)
            );
        }
    }

    #[test]
    fn key_hex_encoding_and_raw_decoding_round_trip() {
        let key: [u8; 32] = std::array::from_fn(|i| i as u8);
        let hex = encode_key_hex(&key);
        assert_eq!(hex.len(), 64);
        assert_eq!(*decode_key_bytes(hex.as_bytes()).unwrap(), key);
        assert_eq!(*decode_key_bytes(&key).unwrap(), key);
        assert!(decode_key_bytes(b"short").is_none());
        assert!(decode_key_bytes(&[b'z'; 64]).is_none());
    }

    #[test]
    fn foreign_blobs_never_reach_the_keyring() {
        let protector = LinuxProtector::new();
        let foreign = [b"SBM1".as_slice(), &[0; MIN_BLOB_LEN]].concat();
        for blob in [b"".as_slice(), b"SBL1", &foreign] {
            assert_eq!(protector.unprotect(blob), Err(ProtectError::Unreadable));
        }
        // Asking would have left a key or a refusal behind.
        let cache = protector.cache.lock().unwrap();
        assert!(cache.key.is_none() && cache.refused.is_none());
    }

    #[test]
    fn a_refusal_is_not_asked_again_at_once() {
        let protector = LinuxProtector::new();
        let asked = std::cell::Cell::new(0);
        let load = |result: Result<MasterKey, KeyFailure>| {
            || {
                asked.set(asked.get() + 1);
                result
            }
        };
        let refused = || load(Err(KeyFailure::Refused));
        let ask = |create, load| protector.master_key_from(create, load);
        assert_eq!(ask(false, refused()), Err(ProtectError::Unreadable));
        for _ in 0..4 {
            assert_eq!(ask(false, refused()), Err(ProtectError::Unreadable));
        }
        assert_eq!(ask(true, refused()), Err(ProtectError::Protect));
        assert_eq!(asked.get(), 1);

        protector.cache.lock().unwrap().refused = Instant::now().checked_sub(REFUSAL_TTL);
        let missing = || protector.master_key_from(false, load(Err(KeyFailure::Missing)));
        // "No key" needs no prompt: it is asked every time.
        assert_eq!(missing(), Err(ProtectError::KeyMissing));
        assert_eq!(missing(), Err(ProtectError::KeyMissing));
        assert_eq!(asked.get(), 3);
        let key = Zeroizing::new([7; 32]);
        let created = protector.master_key_from(true, load(Ok(key.clone())));
        assert_eq!(created, Ok(key.clone()));
        assert_eq!(missing(), Ok(key));
        assert_eq!(asked.get(), 4);
    }

    /// Run in a session of its own, whose default keyring is unlocked:
    /// `dbus-run-session -- sh -c 'printf test | gnome-keyring-daemon --unlock
    /// --components=secrets; cargo test -- --ignored live_secret_service'`.
    #[test]
    #[ignore = "needs an unlocked Secret Service; adds an item, then locks it"]
    fn live_secret_service_never_replaces_or_forgets_a_key() {
        const PURPOSE: &str = "live-test";
        let protector = || LinuxProtector::for_purpose(PURPOSE);
        let foreign = encrypt_with_key(&[1; 32], b"old").unwrap();
        // Unlocked and empty: the key really is missing.
        assert_eq!(
            protector().unprotect(&foreign),
            Err(ProtectError::KeyMissing)
        );

        let blob = protector().protect(b"profile").expect("new key");
        assert_eq!(
            **protector().unprotect(&blob).expect("same key"),
            *b"profile"
        );
        assert_eq!(
            protector().unprotect(&foreign),
            Err(ProtectError::Unreadable)
        );

        let conn = Connection::session().unwrap();
        let service = Proxy::new(&conn, SECRET_SERVICE, SECRET_PATH, SECRET_SERVICE_IFACE).unwrap();
        let items = || -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
            service
                .call("SearchItems", &(key_attributes(PURPOSE),))
                .unwrap()
        };
        assert_eq!(items().0.len(), 1);

        // A damaged item is an error, and stays as it is.
        let (_, session): (OwnedValue, OwnedObjectPath) = service
            .call("OpenSession", &("plain", Value::from("")))
            .unwrap();
        let item = items().0.remove(0);
        let item = Proxy::new(
            &conn,
            SECRET_SERVICE,
            item.as_str(),
            "org.freedesktop.Secret.Item",
        )
        .unwrap();
        let set = |value: &[u8]| {
            let secret = (&session, [].as_slice() as &[u8], value, "text/plain");
            item.call::<_, _, ()>("SetSecret", &(secret,)).unwrap();
        };
        set(b"damaged");
        assert_eq!(protector().unprotect(&blob), Err(ProtectError::Unreadable));
        assert_eq!(protector().protect(b"x"), Err(ProtectError::Protect));
        assert_eq!(items().0.len(), 1);

        // Locked, and nobody to answer the prompt: refused, never "missing".
        let collection = default_collection(&service).unwrap().expect("default");
        let _: (Vec<OwnedObjectPath>, OwnedObjectPath) =
            service.call("Lock", &(vec![&collection],)).unwrap();
        let locked = protector();
        assert_eq!(locked.unprotect(&blob), Err(ProtectError::Unreadable));
        let again = Instant::now();
        assert_eq!(locked.protect(b"x"), Err(ProtectError::Protect));
        assert!(again.elapsed() < Duration::from_millis(100));
        assert_eq!((items().0.len(), items().1.len()), (0, 1));
    }
}
