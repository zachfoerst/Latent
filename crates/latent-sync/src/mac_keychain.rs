//! macOS Keychain storage for the Mac's Noise static identity (P3-9).
//!
//! Mirrors the iPhone Keychain policy: generic password, this-device-only, after first unlock.
//! Identity is migrated from `sync.sqlite` meta on first use so already-paired phones keep
//! working. Keychain calls use `kSecUseAuthenticationUIFail` so headless/tests never hang
//! on an auth dialog — callers fall back to sqlite when the Keychain is unavailable.

#![cfg(target_os = "macos")]

use std::ffi::c_void;
use std::ptr;

const SERVICE: &str = "app.latent.desktop.sync-identity";
const ACCOUNT: &str = "mac";

type OSStatus = i32;
const ERR_SUCCESS: OSStatus = 0;
const ERR_ITEM_NOT_FOUND: OSStatus = -25300;
const KCF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

#[repr(C)]
struct CFDictionary(u8);
#[repr(C)]
struct CFString(u8);
#[repr(C)]
struct CFData(u8);

#[link(name = "Security", kind = "framework")]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn SecItemCopyMatching(query: *const CFDictionary, result: *mut *const c_void) -> OSStatus;
    fn SecItemAdd(attributes: *const CFDictionary, result: *mut *const c_void) -> OSStatus;
    fn SecItemDelete(query: *const CFDictionary) -> OSStatus;

    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *const CFDictionary;
    fn CFRelease(cf: *const c_void);
    fn CFStringCreateWithCString(
        allocator: *const c_void,
        c_str: *const std::ffi::c_char,
        encoding: u32,
    ) -> *const CFString;
    fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> *const CFData;
    fn CFDataGetBytePtr(data: *const CFData) -> *const u8;
    fn CFDataGetLength(data: *const CFData) -> isize;

    static kSecClass: *const c_void;
    static kSecClassGenericPassword: *const c_void;
    static kSecAttrService: *const c_void;
    static kSecAttrAccount: *const c_void;
    static kSecValueData: *const c_void;
    static kSecReturnData: *const c_void;
    static kSecMatchLimit: *const c_void;
    static kSecMatchLimitOne: *const c_void;
    static kSecAttrAccessible: *const c_void;
    static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: *const c_void;
    static kSecUseAuthenticationUI: *const c_void;
    static kSecUseAuthenticationUIFail: *const c_void;
    static kCFBooleanTrue: *const c_void;
}

unsafe fn cf_str(s: &str) -> *const CFString {
    let c = std::ffi::CString::new(s).expect("no interior NUL");
    CFStringCreateWithCString(ptr::null(), c.as_ptr(), KCF_STRING_ENCODING_UTF8)
}

/// Build a CFDictionary. Callers keep CFString/CFData alive for the call; callbacks are null
/// so the dictionary does not retain/release values (lifetime is caller's).
unsafe fn dict(pairs: &[(*const c_void, *const c_void)]) -> *const CFDictionary {
    let keys: Vec<*const c_void> = pairs.iter().map(|p| p.0).collect();
    let vals: Vec<*const c_void> = pairs.iter().map(|p| p.1).collect();
    CFDictionaryCreate(
        ptr::null(),
        keys.as_ptr(),
        vals.as_ptr(),
        pairs.len() as isize,
        ptr::null(),
        ptr::null(),
    )
}

/// Load the Mac identity hex from the Keychain, if present.
pub fn load_identity() -> Option<String> {
    unsafe {
        let service = cf_str(SERVICE);
        let account = cf_str(ACCOUNT);
        let query = dict(&[
            (kSecClass, kSecClassGenericPassword),
            (kSecAttrService, service as *const c_void),
            (kSecAttrAccount, account as *const c_void),
            (kSecReturnData, kCFBooleanTrue),
            (kSecMatchLimit, kSecMatchLimitOne),
            // Never present an unlock/auth UI — fail fast for tests and headless callers.
            (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
        ]);
        let mut out: *const c_void = ptr::null();
        let status = SecItemCopyMatching(query, &mut out);
        CFRelease(query as *const c_void);
        CFRelease(service as *const c_void);
        CFRelease(account as *const c_void);
        if status == ERR_ITEM_NOT_FOUND || status != ERR_SUCCESS || out.is_null() {
            return None;
        }
        let data = out as *const CFData;
        let len = CFDataGetLength(data);
        let p = CFDataGetBytePtr(data);
        let bytes = std::slice::from_raw_parts(p, len as usize).to_vec();
        CFRelease(out);
        String::from_utf8(bytes).ok()
    }
}

/// Store (replace) the Mac identity hex in the Keychain.
pub fn save_identity(hex: &str) -> Result<(), String> {
    unsafe {
        let service = cf_str(SERVICE);
        let account = cf_str(ACCOUNT);
        let data = CFDataCreate(ptr::null(), hex.as_ptr(), hex.len() as isize);
        let base = dict(&[
            (kSecClass, kSecClassGenericPassword),
            (kSecAttrService, service as *const c_void),
            (kSecAttrAccount, account as *const c_void),
            (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
        ]);
        let _ = SecItemDelete(base);
        CFRelease(base as *const c_void);

        let add = dict(&[
            (kSecClass, kSecClassGenericPassword),
            (kSecAttrService, service as *const c_void),
            (kSecAttrAccount, account as *const c_void),
            (kSecValueData, data as *const c_void),
            (kSecAttrAccessible, kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly),
            (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
        ]);
        let status = SecItemAdd(add, ptr::null_mut());
        CFRelease(add as *const c_void);
        CFRelease(data as *const c_void);
        CFRelease(service as *const c_void);
        CFRelease(account as *const c_void);
        if status != ERR_SUCCESS {
            return Err(format!("Keychain SecItemAdd failed: {status}"));
        }
        Ok(())
    }
}

/// Load identity from Keychain, or migrate `fallback` into Keychain, or generate via `generate`.
pub fn load_or_migrate(fallback: Option<String>, generate: impl FnOnce() -> String) -> Result<String, String> {
    if let Some(existing) = load_identity() {
        return Ok(existing);
    }
    let value = fallback.unwrap_or_else(generate);
    save_identity(&value)?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keychain_round_trip_or_skips_in_restricted_env() {
        let sample = format!("kc-test-{}", std::process::id());
        let sample = format!("{sample:0<128}").chars().take(128).collect::<String>();
        match save_identity(&sample) {
            Ok(()) => {
                let loaded = load_identity().expect("load after save");
                assert_eq!(loaded, sample);
            }
            Err(e) => eprintln!("skipping Keychain round-trip (environment): {e}"),
        }
    }
}
