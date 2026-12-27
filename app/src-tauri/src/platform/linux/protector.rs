//! Linux Secret Service D-Bus + ChaCha20-Poly1305 authenticated local protector.
//!
//! Stores a random 32-byte master key in the user's unlocked Secret Service
//! keyring (`org.freedesktop.secrets`, default collection) and encrypts each
//! local blob with ChaCha20-Poly1305:
//!   `b"SBL1"` (4 bytes) || 12-byte random nonce || ciphertext + 16-byte tag.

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
    time::Duration,
};
use zbus::{
    blocking::{Connection, Proxy, connection::Builder as ConnectionBuilder},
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

const SECRET_SERVICE: &str = "org.freedesktop.secrets";
const SECRET_PATH: &str = "/org/freedesktop/secrets";
const SECRET_SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
const SECRET_COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
const SECRET_SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
const SECRET_PROMPT_IFACE: &str = "org.freedesktop.Secret.Prompt";
const DEFAULT_COLLECTION_PATH: &str = "/org/freedesktop/secrets/aliases/default";
const KEY_LABEL: &str = "Sambler Local Storage Key";

type SecretPayload = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

pub struct LinuxProtector {
    cached_key: Mutex<Option<Zeroizing<[u8; 32]>>>,
}

impl fmt::Debug for LinuxProtector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinuxProtector").finish_non_exhaustive()
    }
}

impl LinuxProtector {
    pub fn new() -> Self {
        Self {
            cached_key: Mutex::new(None),
        }
    }

    fn master_key(&self, create_if_missing: bool) -> Result<Zeroizing<[u8; 32]>, ProtectError> {
        let mut guard = self.cached_key.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = guard.as_ref() {
            return Ok(Zeroizing::new(**key));
        }

        // Execute zbus::blocking on a short-lived dedicated OS thread so calling
        // protect()/unprotect() from Tokio spawn_blocking never hits nested
        // runtime panics.
        let handle = thread::Builder::new()
            .name("sambler-secret-service".into())
            .spawn(move || load_or_create_secret_key(create_if_missing))
            .map_err(|_| {
                if create_if_missing {
                    ProtectError::Protect
                } else {
                    ProtectError::Unreadable
                }
            })?;

        let key = handle.join().map_err(|_| {
            if create_if_missing {
                ProtectError::Protect
            } else {
                ProtectError::Unreadable
            }
        })??;

        let copy = Zeroizing::new(*key);
        *guard = Some(key);
        Ok(copy)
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
        let key = self.master_key(false)?;
        decrypt_with_key(&key, blob)
    }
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
    if blob.len() < MIN_BLOB_LEN || &blob[..MAGIC.len()] != MAGIC {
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

fn key_attributes() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("application", "org.sambler.app"),
        ("purpose", "storage-master-key"),
    ])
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

fn unlock_objects(
    conn: &Connection,
    service: &Proxy<'_>,
    objects: &[OwnedObjectPath],
) -> Result<Vec<OwnedObjectPath>, ()> {
    let (mut now_unlocked, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
        service.call("Unlock", &(objects,)).map_err(|_| ())?;
    if prompt.as_str() != "/" {
        let result = run_prompt(conn, &prompt)?;
        if let Ok(prompt_unlocked) = Vec::<OwnedObjectPath>::try_from(result) {
            now_unlocked.extend(prompt_unlocked);
        }
    }
    Ok(now_unlocked)
}

fn fetch_key_from_items(
    service: &Proxy<'_>,
    session_path: &OwnedObjectPath,
    item_paths: &[OwnedObjectPath],
) -> Result<Option<Zeroizing<[u8; 32]>>, ()> {
    if item_paths.is_empty() {
        return Ok(None);
    }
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

fn search_and_load_key(
    conn: &Connection,
    service: &Proxy<'_>,
    session_path: &OwnedObjectPath,
    attrs: &HashMap<&'static str, &'static str>,
) -> Result<Option<Zeroizing<[u8; 32]>>, ()> {
    let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
        service.call("SearchItems", &(attrs,)).map_err(|_| ())?;

    if !unlocked.is_empty() {
        return fetch_key_from_items(service, session_path, &unlocked);
    }

    if !locked.is_empty() {
        let mut now_unlocked = unlock_objects(conn, service, &locked)?;
        if now_unlocked.is_empty() {
            let (re_unlocked, _): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
                service.call("SearchItems", &(attrs,)).map_err(|_| ())?;
            now_unlocked = re_unlocked;
        }
        return fetch_key_from_items(service, session_path, &now_unlocked);
    }

    Ok(None)
}

fn load_or_create_secret_key(create_if_missing: bool) -> Result<Zeroizing<[u8; 32]>, ProtectError> {
    let fail = if create_if_missing {
        ProtectError::Protect
    } else {
        ProtectError::Unreadable
    };

    let conn = ConnectionBuilder::session()
        .map_err(|_| fail)?
        .method_timeout(DBUS_METHOD_TIMEOUT)
        .build()
        .map_err(|_| fail)?;
    let service =
        Proxy::new(&conn, SECRET_SERVICE, SECRET_PATH, SECRET_SERVICE_IFACE).map_err(|_| fail)?;

    let (_output, session_path): (OwnedValue, OwnedObjectPath) = service
        .call("OpenSession", &("plain", Value::from("")))
        .map_err(|_| fail)?;
    let session = SessionGuard {
        conn: &conn,
        path: session_path,
    };

    let attrs = key_attributes();
    if let Some(key) =
        search_and_load_key(&conn, &service, &session.path, &attrs).map_err(|()| fail)?
    {
        return Ok(key);
    }

    let collection = Proxy::new(
        &conn,
        SECRET_SERVICE,
        DEFAULT_COLLECTION_PATH,
        SECRET_COLLECTION_IFACE,
    )
    .map_err(|_| fail)?;

    // Some Secret Service providers hide items inside a locked collection.
    // Unlock the default collection (showing the standard OS prompt if needed)
    // and re-search before failing unprotect or calling CreateItem(replace=true).
    if collection.get_property::<bool>("Locked").unwrap_or(true) {
        let col_path = OwnedObjectPath::try_from(DEFAULT_COLLECTION_PATH).map_err(|_| fail)?;
        let unlocked = unlock_objects(&conn, &service, &[col_path]).map_err(|()| fail)?;
        if unlocked.is_empty() && collection.get_property::<bool>("Locked").unwrap_or(true) {
            return Err(fail);
        }
        if let Some(key) =
            search_and_load_key(&conn, &service, &session.path, &attrs).map_err(|()| fail)?
        {
            return Ok(key);
        }
    }

    if !create_if_missing {
        return Err(ProtectError::Unreadable);
    }

    let mut generated = Zeroizing::new([0_u8; 32]);
    {
        let mut raw = ChaCha20Poly1305::generate_key(&mut OsRng);
        generated.copy_from_slice(raw.as_slice());
        raw.as_mut_slice().zeroize();
    }

    let encoded_hex = encode_key_hex(&generated);
    let mut properties: HashMap<&str, Value<'_>> = HashMap::new();
    properties.insert("org.freedesktop.Secret.Item.Label", Value::from(KEY_LABEL));
    properties.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs));
    let empty_params: &[u8] = &[];
    let secret = (
        &session.path,
        empty_params,
        encoded_hex.as_bytes(),
        "text/plain; charset=utf8",
    );

    let (mut item_path, prompt): (OwnedObjectPath, OwnedObjectPath) = collection
        .call("CreateItem", &(properties, secret, true))
        .map_err(|_| ProtectError::Protect)?;
    if prompt.as_str() != "/" {
        let result = run_prompt(&conn, &prompt).map_err(|()| ProtectError::Protect)?;
        if let Ok(created) = OwnedObjectPath::try_from(result) {
            item_path = created;
        }
    }
    if item_path.as_str() == "/" {
        return Err(ProtectError::Protect);
    }

    Ok(generated)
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
}
