//! Termius's sealed fields and the key that opens them.
//!
//! A sealed field is base64 of `04 01`, a 24-byte nonce, then NaCl's
//! secretbox (XSalsa20 with a Poly1305 tag in front). The key is 32 bytes,
//! base64 in the system's credential store, under keytar's names: the
//! service is Termius's program name ("Termius", "Termius (MAS)" from the Mac
//! App Store, "termius-app" on Linux), the account "localKey". Which one fits
//! a profile is decided by the tag: a wrong key never opens a field.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use poly1305::{universal_hash::KeyInit, Poly1305};
use salsa20::{
    cipher::{KeyIvInit, StreamCipher},
    XSalsa20,
};
use zeroize::Zeroizing;

const HEADER: [u8; 2] = [0x04, 0x01];
const NONCE: usize = 24;
const TAG: usize = 16;
const OVERHEAD: usize = HEADER.len() + NONCE + TAG;
pub(super) const ACCOUNT: &str = "localKey";

pub(super) type LocalKey = Zeroizing<[u8; 32]>;

/// The bytes of a sealed field, when `value` is one: base64 of the header,
/// the nonce, the tag and at least nothing more (an empty field is sealed
/// too).
pub(super) fn sealed(value: &str) -> Option<Vec<u8>> {
    if value.len() < 56 || !value.len().is_multiple_of(4) {
        return None;
    }
    let raw = B64.decode(value).ok()?;
    (raw.len() >= OVERHEAD && raw[..HEADER.len()] == HEADER).then_some(raw)
}

/// Whether a value looks sealed some other way than this file knows: long
/// base64 with no `.` or `:` (an address has them, or isn't this long). Used
/// only to tell "Termius changed its format" from "nothing to read".
pub(super) fn looks_sealed_otherwise(value: &str) -> bool {
    value.len() >= 56
        && value.len().is_multiple_of(4)
        && !value.contains(['.', ':'])
        && sealed(value).is_none()
        && B64.decode(value).is_ok()
}

/// A sealed field's text, or `None` when the key doesn't open it.
pub(super) fn open(key: &[u8; 32], raw: &[u8]) -> Option<Zeroizing<String>> {
    let bytes = open_bytes(key, raw)?;
    Some(Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned()))
}

fn open_bytes(key: &[u8; 32], raw: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    if raw.len() < OVERHEAD || raw[..HEADER.len()] != HEADER {
        return None;
    }
    let nonce = &raw[HEADER.len()..HEADER.len() + NONCE];
    let tag = &raw[HEADER.len() + NONCE..OVERHEAD];
    let body = &raw[OVERHEAD..];
    let mut cipher = XSalsa20::new_from_slices(key, nonce).ok()?;
    // The first 32 bytes of the stream are the Poly1305 key; the text is
    // sealed with the rest.
    let mut mac_key = Zeroizing::new([0u8; 32]);
    cipher.try_apply_keystream(&mut mac_key[..]).ok()?;
    let expected = Poly1305::new_from_slice(&mac_key[..]).ok()?.compute_unpadded(body);
    if !same(expected.as_slice(), tag) {
        return None;
    }
    let mut text = Zeroizing::new(body.to_vec());
    cipher.try_apply_keystream(&mut text).ok()?;
    Some(text)
}

/// Equal, in a time that doesn't depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

/// The 32-byte key from what the credential store holds: base64 text,
/// as keytar saves it (UTF-8), or as Windows' own tools save text (UTF-16).
pub(super) fn key_from_secret(secret: &[u8]) -> Option<LocalKey> {
    let text = Zeroizing::new(match std::str::from_utf8(secret) {
        Ok(s) if !s.contains('\0') => s.to_string(),
        _ => {
            if !secret.len().is_multiple_of(2) {
                return None;
            }
            let units: Vec<u16> = secret.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            String::from_utf16(&units).ok()?
        }
    });
    let raw = Zeroizing::new(B64.decode(text.trim()).ok()?);
    let key: [u8; 32] = raw.as_slice().try_into().ok()?;
    Some(Zeroizing::new(key))
}

/// What became of looking for the key.
pub(super) enum Lookup {
    /// The key that opens `sample`.
    Found(LocalKey),
    /// No key under any of the names.
    Missing,
    /// Keys were found, and none opens the data.
    WrongKey,
}

/// The key under the first of `services` that opens `sample`, a sealed
/// field of the profile. Each lookup can show a prompt on macOS, so the
/// search stops at the first that fits.
pub(super) fn find_key(services: &[&str], sample: &[u8]) -> Result<Lookup, String> {
    let mut found_any = false;
    for service in services {
        let Some(secret) = store::read(service, ACCOUNT)? else { continue };
        found_any = true;
        if let Some(key) = key_from_secret(&secret) {
            if open(&key, sample).is_some() {
                return Ok(Lookup::Found(key));
            }
        }
    }
    Ok(if found_any { Lookup::WrongKey } else { Lookup::Missing })
}

/// The credential store, read only: a secret by keytar's service and account.
#[cfg(windows)]
mod store {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC};
    use zeroize::Zeroizing;

    /// keytar keeps a secret as a generic credential named "service/account".
    pub(crate) fn read(service: &str, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        let target: Vec<u16> = format!("{service}/{account}").encode_utf16().chain(Some(0)).collect();
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: the target is NUL-terminated and outlives the call; on
        // success Windows hands back one allocation, freed once below.
        match unsafe { CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut credential) } {
            Ok(()) => {
                // SAFETY: CredReadW succeeded, so `credential` points to a
                // CREDENTIALW whose blob is `CredentialBlobSize` bytes (or null
                // when empty). It's wiped and freed exactly once.
                unsafe {
                    let c = &*credential;
                    let size = c.CredentialBlobSize as usize;
                    let secret = if c.CredentialBlob.is_null() || size == 0 {
                        Vec::new()
                    } else {
                        let bytes = std::slice::from_raw_parts(c.CredentialBlob, size).to_vec();
                        std::ptr::write_bytes(c.CredentialBlob, 0, size);
                        bytes
                    };
                    CredFree(credential as *const core::ffi::c_void);
                    Ok(Some(Zeroizing::new(secret)))
                }
            }
            Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(None),
            Err(e) => Err(format!("Windows' Credential Manager couldn't be read: {}", e.message())),
        }
    }

    #[cfg(test)]
    mod tests {
        use windows::core::PWSTR;
        use windows::Win32::Security::Credentials::{CredDeleteW, CredWriteW, CRED_PERSIST_SESSION};

        use super::*;

        /// Removes the test's credential however the test ends.
        struct Remove(Vec<u16>);
        impl Drop for Remove {
            fn drop(&mut self) {
                // SAFETY: a NUL-terminated name.
                let _ = unsafe { CredDeleteW(PCWSTR(self.0.as_ptr()), CRED_TYPE_GENERIC, None) };
            }
        }

        /// Reads a credential written the way keytar writes Termius's key.
        /// It writes to this Windows user's Credential Manager (for this
        /// logon session only, removed at the end), so it runs on request:
        /// `cargo test -- --ignored credential_manager`.
        #[test]
        #[ignore = "writes to this user's Credential Manager"]
        fn credential_manager_round_trip() {
            let service = format!("SubmarineTest-{}", std::process::id());
            let mut target: Vec<u16> = format!("{service}/localKey").encode_utf16().chain(Some(0)).collect();
            let _remove = Remove(target.clone());
            let mut blob = b"AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=".to_vec();
            let credential = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(target.as_mut_ptr()),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_SESSION,
                ..Default::default()
            };
            // SAFETY: every pointer in `credential` lives until after the call.
            unsafe { CredWriteW(&credential, 0) }.expect("write the test credential");
            let secret = read(&service, "localKey").unwrap().expect("found");
            let key = super::super::key_from_secret(&secret).expect("a 32-byte key");
            assert_eq!(key[0], 1);
            assert_eq!(key[31], 32);
            assert!(read(&format!("{service}-none"), "localKey").unwrap().is_none());
        }
    }
}

/// The login keychain: a generic password by service and account. Reading
/// another app's item makes macOS ask the user (Allow, Always Allow, Deny),
/// so it is only done when they ask to import. Not in the Mac App Store
/// build: its sandbox can't reach Termius's data or keychain item.
#[cfg(all(target_os = "macos", not(feature = "app-store")))]
mod store {
    use std::ffi::c_void;
    use zeroize::Zeroizing;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecKeychainFindGenericPassword(
            keychain_or_array: *const c_void,
            service_name_length: u32,
            service_name: *const u8,
            account_name_length: u32,
            account_name: *const u8,
            password_length: *mut u32,
            password_data: *mut *mut c_void,
            item_ref: *mut *mut c_void,
        ) -> i32;
        fn SecKeychainItemFreeContent(attr_list: *mut c_void, data: *mut c_void) -> i32;
    }

    const ITEM_NOT_FOUND: i32 = -25300;
    const AUTH_FAILED: i32 = -25293;
    const USER_CANCELED: i32 = -128;

    pub(crate) fn read(service: &str, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        let mut length: u32 = 0;
        let mut data: *mut c_void = std::ptr::null_mut();
        // SAFETY: the names are passed with their lengths (no NUL needed);
        // on success the keychain hands back `length` bytes at `data`, freed
        // once below. No item reference is asked for.
        let status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                service.len() as u32,
                service.as_ptr(),
                account.len() as u32,
                account.as_ptr(),
                &mut length,
                &mut data,
                std::ptr::null_mut(),
            )
        };
        match status {
            0 => {
                // SAFETY: see above; wiped before it goes back.
                let secret = unsafe {
                    let bytes = if data.is_null() {
                        Vec::new()
                    } else {
                        let b = std::slice::from_raw_parts(data as *const u8, length as usize).to_vec();
                        std::ptr::write_bytes(data as *mut u8, 0, length as usize);
                        b
                    };
                    SecKeychainItemFreeContent(std::ptr::null_mut(), data);
                    bytes
                };
                Ok(Some(Zeroizing::new(secret)))
            }
            ITEM_NOT_FOUND => Ok(None),
            AUTH_FAILED | USER_CANCELED => {
                Err("macOS didn't let Submarine use Termius's key. Try again and choose Allow when the keychain asks.".into())
            }
            other => Err(format!("The keychain couldn't be read (error {other}).")),
        }
    }
}

/// The Secret Service (GNOME Keyring, KWallet), over D-Bus: keytar keeps a
/// secret there with `service` and `account` attributes.
#[cfg(target_os = "linux")]
mod store {
    use std::collections::HashMap;

    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
    use zeroize::Zeroizing;

    const NAME: &str = "org.freedesktop.secrets";
    /// `GetSecrets`' answer: each item's secret (session, parameters, value, content type).
    type Secrets = HashMap<OwnedObjectPath, (OwnedObjectPath, Vec<u8>, Vec<u8>, String)>;

    pub(crate) fn read(service: &str, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        let unavailable = |e: zbus::Error| format!("No keyring service answered (Termius keeps its key there): {e}");
        let connection = Connection::session().map_err(unavailable)?;
        let secrets = Proxy::new(&connection, NAME, "/org/freedesktop/secrets", "org.freedesktop.Secret.Service")
            .map_err(unavailable)?;
        let attributes: HashMap<&str, &str> = HashMap::from([("service", service), ("account", account)]);
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
            secrets.call("SearchItems", &(attributes,)).map_err(unavailable)?;
        let Some(item) = unlocked.into_iter().next() else {
            if locked.is_empty() {
                return Ok(None);
            }
            return Err("Your keyring is locked, so Termius's key can't be read. Unlock it (in Passwords and Keys, or by logging in again), then try again.".into());
        };
        // A plain session: the secret crosses the local bus as it is, as
        // libsecret's own tools do.
        let (_, session): (OwnedValue, OwnedObjectPath) =
            secrets.call("OpenSession", &("plain", Value::from(""))).map_err(unavailable)?;
        let found: Result<Secrets, _> =
            secrets.call("GetSecrets", &(vec![item.clone()], session.clone()));
        if let Ok(s) = Proxy::new(&connection, NAME, session.as_str(), "org.freedesktop.Secret.Session") {
            let _: Result<(), _> = s.call("Close", &());
        }
        let mut found = found.map_err(unavailable)?;
        Ok(found.remove(&item).map(|(_, _, value, _)| Zeroizing::new(value)))
    }
}

/// Elsewhere (a phone, the Mac App Store build) Termius's data isn't
/// reachable, and nothing calls this.
#[cfg(not(any(windows, all(target_os = "macos", not(feature = "app-store")), target_os = "linux")))]
mod store {
    use zeroize::Zeroizing;

    pub(crate) fn read(_service: &str, _account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        Ok(None)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Seals as Termius does (for the tests' own data).
    pub(crate) fn seal(key: &[u8; 32], nonce: &[u8; 24], text: &[u8]) -> String {
        let mut cipher = XSalsa20::new_from_slices(key, nonce).unwrap();
        let mut mac_key = [0u8; 32];
        cipher.apply_keystream(&mut mac_key);
        let mut body = text.to_vec();
        cipher.apply_keystream(&mut body);
        let tag = Poly1305::new_from_slice(&mac_key).unwrap().compute_unpadded(&body);
        B64.encode([&HEADER[..], nonce, tag.as_slice(), &body].concat())
    }

    /// libsodium's own secretbox test (test/default/secretbox.c and .exp):
    /// the opening is checked against NaCl itself, not only against `seal`.
    #[test]
    fn opens_libsodiums_secretbox_test_vector() {
        let key: [u8; 32] = [
            0x1b, 0x27, 0x55, 0x64, 0x73, 0xe9, 0x85, 0xd4, 0x62, 0xcd, 0x51, 0x19, 0x7a, 0x9a, 0x46, 0xc7, 0x60, 0x09,
            0x54, 0x9e, 0xac, 0x64, 0x74, 0xf2, 0x06, 0xc4, 0xee, 0x08, 0x44, 0xf6, 0x83, 0x89,
        ];
        let nonce: [u8; 24] = [
            0x69, 0x69, 0x6e, 0xe9, 0x55, 0xb6, 0x2b, 0x73, 0xcd, 0x62, 0xbd, 0xa8, 0x75, 0xfc, 0x73, 0xd6, 0x82, 0x19,
            0xe0, 0x03, 0x6b, 0x7a, 0x0b, 0x37,
        ];
        let message: [u8; 131] = [
            0xbe, 0x07, 0x5f, 0xc5, 0x3c, 0x81, 0xf2, 0xd5, 0xcf, 0x14, 0x13, 0x16, 0xeb, 0xeb, 0x0c, 0x7b, 0x52, 0x28,
            0xc5, 0x2a, 0x4c, 0x62, 0xcb, 0xd4, 0x4b, 0x66, 0x84, 0x9b, 0x64, 0x24, 0x4f, 0xfc, 0xe5, 0xec, 0xba, 0xaf,
            0x33, 0xbd, 0x75, 0x1a, 0x1a, 0xc7, 0x28, 0xd4, 0x5e, 0x6c, 0x61, 0x29, 0x6c, 0xdc, 0x3c, 0x01, 0x23, 0x35,
            0x61, 0xf4, 0x1d, 0xb6, 0x6c, 0xce, 0x31, 0x4a, 0xdb, 0x31, 0x0e, 0x3b, 0xe8, 0x25, 0x0c, 0x46, 0xf0, 0x6d,
            0xce, 0xea, 0x3a, 0x7f, 0xa1, 0x34, 0x80, 0x57, 0xe2, 0xf6, 0x55, 0x6a, 0xd6, 0xb1, 0x31, 0x8a, 0x02, 0x4a,
            0x83, 0x8f, 0x21, 0xaf, 0x1f, 0xde, 0x04, 0x89, 0x77, 0xeb, 0x48, 0xf5, 0x9f, 0xfd, 0x49, 0x24, 0xca, 0x1c,
            0x60, 0x90, 0x2e, 0x52, 0xf0, 0xa0, 0x89, 0xbc, 0x76, 0x89, 0x70, 0x40, 0xe0, 0x82, 0xf9, 0x37, 0x76, 0x38,
            0x48, 0x64, 0x5e, 0x07, 0x05,
        ];
        // The tag, then the sealed text (crypto_secretbox's output from byte 16).
        let sealed_box: [u8; 147] = [
            0xf3, 0xff, 0xc7, 0x70, 0x3f, 0x94, 0x00, 0xe5, 0x2a, 0x7d, 0xfb, 0x4b, 0x3d, 0x33, 0x05, 0xd9, 0x8e, 0x99,
            0x3b, 0x9f, 0x48, 0x68, 0x12, 0x73, 0xc2, 0x96, 0x50, 0xba, 0x32, 0xfc, 0x76, 0xce, 0x48, 0x33, 0x2e, 0xa7,
            0x16, 0x4d, 0x96, 0xa4, 0x47, 0x6f, 0xb8, 0xc5, 0x31, 0xa1, 0x18, 0x6a, 0xc0, 0xdf, 0xc1, 0x7c, 0x98, 0xdc,
            0xe8, 0x7b, 0x4d, 0xa7, 0xf0, 0x11, 0xec, 0x48, 0xc9, 0x72, 0x71, 0xd2, 0xc2, 0x0f, 0x9b, 0x92, 0x8f, 0xe2,
            0x27, 0x0d, 0x6f, 0xb8, 0x63, 0xd5, 0x17, 0x38, 0xb4, 0x8e, 0xee, 0xe3, 0x14, 0xa7, 0xcc, 0x8a, 0xb9, 0x32,
            0x16, 0x45, 0x48, 0xe5, 0x26, 0xae, 0x90, 0x22, 0x43, 0x68, 0x51, 0x7a, 0xcf, 0xea, 0xbd, 0x6b, 0xb3, 0x73,
            0x2b, 0xc0, 0xe9, 0xda, 0x99, 0x83, 0x2b, 0x61, 0xca, 0x01, 0xb6, 0xde, 0x56, 0x24, 0x4a, 0x9e, 0x88, 0xd5,
            0xf9, 0xb3, 0x79, 0x73, 0xf6, 0x22, 0xa4, 0x3d, 0x14, 0xa6, 0x59, 0x9b, 0x1f, 0x65, 0x4c, 0xb4, 0x5a, 0x74,
            0xe3, 0x55, 0xa5,
        ];
        let raw = [&HEADER[..], &nonce, &sealed_box].concat();
        let text = open_bytes(&key, &raw).expect("NaCl's box opens");
        assert_eq!(text.as_slice(), &message[..]);
        // And sealing gives NaCl's bytes back.
        assert_eq!(B64.decode(seal(&key, &nonce, &message)).unwrap(), raw);
        // One bit off anywhere, or another key: not opened.
        let mut bad = raw.clone();
        bad[60] ^= 0x40;
        assert!(open(&key, &bad).is_none());
        let mut other = key;
        other[0] ^= 1;
        assert!(open(&other, &raw).is_none());
    }

    #[test]
    fn sealed_fields_are_told_from_plain_ones() {
        let key = [7u8; 32];
        let empty = seal(&key, &[1; 24], b"");
        let raw = sealed(&empty).expect("an empty field is sealed too");
        assert_eq!(open(&key, &raw).unwrap().as_str(), "");
        let host = seal(&key, &[2; 24], "srv.example.com".as_bytes());
        assert_eq!(open(&key, &sealed(&host).unwrap()).unwrap().as_str(), "srv.example.com");
        for plain in ["", "10.0.0.5", "web", "dGhpcyBpcyBub3QgYSBzZWFsZWQgZmllbGQ="] {
            assert!(sealed(plain).is_none(), "{plain}");
        }
        assert!(!looks_sealed_otherwise(&host));
        let other = B64.encode([&[0x05, 0x01][..], &[9u8; 60]].concat());
        assert!(looks_sealed_otherwise(&other));
        assert!(!looks_sealed_otherwise("very-long-host-name-in-a-company-network.example.com.internal"));
    }

    #[test]
    fn keys_as_keytar_and_windows_save_them() {
        let text = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";
        let utf8 = key_from_secret(text.as_bytes()).unwrap();
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(*key_from_secret(&utf16).unwrap(), *utf8);
        assert_eq!(utf8[0], 1);
        assert!(key_from_secret(b"c2hvcnQ=").is_none(), "not 32 bytes");
        assert!(key_from_secret(b"\xff\xfe\xfd").is_none());
    }
}
