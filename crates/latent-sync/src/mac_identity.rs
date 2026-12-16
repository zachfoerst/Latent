//! Mac sync identity in the Keychain (P3-9).
//!
//! Stores the Noise static key as a generic password with
//! `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` (never synced to iCloud).
//! The account is the absolute path of `sync.sqlite` so each catalog keeps its own key.

#![cfg(target_os = "macos")]

use std::ffi::{c_char, c_void, CString};
use std::path::Path;
use std::ptr;

type OSStatus = i32;

const ERR_SEC_SUCCESS: OSStatus = 0;
const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const SERVICE: &str = "app.latent.desktop.sync-identity";

#[link(name = "CoreFoundation", kind = "framework")]
#[link(name = "Security", kind = "framework")]
extern "C" {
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
    static kCFBooleanTrue: *const c_void;

    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> *const c_void;
    fn CFDataGetLength(data: *const c_void) -> isize;
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    fn CFStringCreateWithCString(
        allocator: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    fn SecItemCopyMatching(query: *const c_void, result: *mut *const c_void) -> OSStatus;
    fn SecItemAdd(attributes: *const c_void, result: *mut *const c_void) -> OSStatus;
    fn SecItemDelete(query: *const c_void) -> OSStatus;
}

fn cf_string(s: &str) -> Result<*const c_void, String> {
    let c = CString::new(s).map_err(|_| "identity string contains NUL".to_string())?;
    let cf = unsafe { CFStringCreateWithCString(ptr::null(), c.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
    if cf.is_null() {
        return Err("CFStringCreateWithCString failed".into());
    }
    Ok(cf)
}

fn account_for(store_path: &Path) -> String {
    // Caller (`ServerStore::open`) already canonicalises when possible.
    store_path.to_string_lossy().into_owned()
}

fn delete_item(service: *const c_void, account: *const c_void) {
    let keys = unsafe { [kSecClass, kSecAttrService, kSecAttrAccount] };
    let values = [unsafe { kSecClassGenericPassword }, service, account];
    let dict = unsafe {
        CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            3,
            ptr::null(),
            ptr::null(),
        )
    };
    if !dict.is_null() {
        let _ = unsafe { SecItemDelete(dict) };
        unsafe { CFRelease(dict) };
    }
}

/// Load the stored identity hex for this sync store, if any.
pub fn load(store_path: &Path) -> Result<Option<String>, String> {
    let service = cf_string(SERVICE)?;
    let account = cf_string(&account_for(store_path))?;
    let keys = unsafe {
        [
            kSecClass,
            kSecAttrService,
            kSecAttrAccount,
            kSecReturnData,
            kSecMatchLimit,
        ]
    };
    let values = [
        unsafe { kSecClassGenericPassword },
        service,
        account,
        unsafe { kCFBooleanTrue },
        unsafe { kSecMatchLimitOne },
    ];
    let dict = unsafe {
        CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            5,
            ptr::null(),
            ptr::null(),
        )
    };
    if dict.is_null() {
        unsafe {
            CFRelease(service);
            CFRelease(account);
        }
        return Err("CFDictionaryCreate failed".into());
    }

    let mut out: *const c_void = ptr::null();
    let status = unsafe { SecItemCopyMatching(dict, &mut out) };
    unsafe {
        CFRelease(dict);
        CFRelease(service);
        CFRelease(account);
    }

    if status == ERR_SEC_ITEM_NOT_FOUND {
        return Ok(None);
    }
    if status != ERR_SEC_SUCCESS {
        return Err(format!("SecItemCopyMatching failed ({status})"));
    }
    if out.is_null() {
        return Ok(None);
    }
    let len = unsafe { CFDataGetLength(out) } as usize;
    let ptr_bytes = unsafe { CFDataGetBytePtr(out) };
    let bytes = unsafe { std::slice::from_raw_parts(ptr_bytes, len) };
    let s = String::from_utf8(bytes.to_vec()).map_err(|_| "identity is not UTF-8".to_string())?;
    unsafe { CFRelease(out) };
    Ok(Some(s))
}

/// Save (replace) the identity hex for this sync store.
pub fn save(store_path: &Path, hex: &str) -> Result<(), String> {
    let service = cf_string(SERVICE)?;
    let account = cf_string(&account_for(store_path))?;
    let data = unsafe { CFDataCreate(ptr::null(), hex.as_ptr(), hex.len() as isize) };
    if data.is_null() {
        unsafe {
            CFRelease(service);
            CFRelease(account);
        }
        return Err("CFDataCreate failed".into());
    }

    delete_item(service, account);

    let keys = unsafe {
        [
            kSecClass,
            kSecAttrService,
            kSecAttrAccount,
            kSecValueData,
            kSecAttrAccessible,
        ]
    };
    let values = [
        unsafe { kSecClassGenericPassword },
        service,
        account,
        data,
        unsafe { kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly },
    ];
    let dict = unsafe {
        CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            5,
            ptr::null(),
            ptr::null(),
        )
    };
    if dict.is_null() {
        unsafe {
            CFRelease(service);
            CFRelease(account);
            CFRelease(data);
        }
        return Err("CFDictionaryCreate failed".into());
    }
    let status = unsafe { SecItemAdd(dict, ptr::null_mut()) };
    unsafe {
        CFRelease(dict);
        CFRelease(service);
        CFRelease(account);
        CFRelease(data);
    }
    if status != ERR_SEC_SUCCESS {
        return Err(format!("SecItemAdd failed ({status})"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn keychain_round_trip() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("latent-keychain-test-{stamp}.sqlite"));
        let _ = std::fs::File::create(&path);
        let hex = "aa".repeat(64);
        save(&path, &hex).expect("save");
        let loaded = load(&path).expect("load").expect("present");
        assert_eq!(loaded, hex);
        let service = cf_string(SERVICE).unwrap();
        let account = cf_string(&account_for(&path)).unwrap();
        delete_item(service, account);
        unsafe {
            CFRelease(service);
            CFRelease(account);
        }
        let _ = std::fs::remove_file(&path);
    }
}
