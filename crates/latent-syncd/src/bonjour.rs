//! Bonjour (DNS-SD) advertisement of the sync endpoint on the local network.
//!
//! Uses `DNSServiceRegister` from macOS's own `dns_sd.h` (part of libSystem), so there is no
//! extra dependency. Advertising only makes the Mac *discoverable* on the LAN; it grants
//! nothing — every connection still needs a Noise handshake with an authorised key.

use std::ffi::{c_char, c_void, CString};

#[allow(non_camel_case_types)]
type DNSServiceRef = *mut c_void;

extern "C" {
    fn DNSServiceRegister(
        sd_ref: *mut DNSServiceRef,
        flags: u32,
        interface_index: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        host: *const c_char,
        port_network_order: u16,
        txt_len: u16,
        txt_record: *const c_void,
        callback: *const c_void,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceRefDeallocate(sd_ref: DNSServiceRef);
}

/// A live registration; dropping it withdraws the advertisement.
pub struct Advertisement(DNSServiceRef);

// SAFETY: the ref is only touched again in Drop.
unsafe impl Send for Advertisement {}

impl Drop for Advertisement {
    fn drop(&mut self) {
        // SAFETY: created by a successful DNSServiceRegister and deallocated once.
        unsafe { DNSServiceRefDeallocate(self.0) }
    }
}

fn txt(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (k, v) in entries {
        let e = format!("{k}={v}");
        let b = &e.as_bytes()[..e.len().min(255)];
        out.push(b.len() as u8);
        out.extend_from_slice(b);
    }
    out
}

/// Advertise `_latent-sync._tcp` on `port` with the given instance name.
pub fn advertise(name: &str, port: u16, fingerprint: &str) -> Result<Advertisement, String> {
    let name = CString::new(name).map_err(|e| e.to_string())?;
    let regtype = CString::new(latent_sync::protocol::BONJOUR_SERVICE).unwrap();
    let record = txt(&[("pv", &latent_sync::protocol::PROTOCOL_VERSION.to_string()), ("fp", fingerprint)]);
    let mut sd: DNSServiceRef = std::ptr::null_mut();
    // SAFETY: all pointers are valid for the call; a NULL callback is documented as allowed
    // (the registration then simply stays up until the ref is deallocated).
    let rc = unsafe {
        DNSServiceRegister(
            &mut sd,
            0,
            0,
            name.as_ptr(),
            regtype.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            port.to_be(),
            record.len() as u16,
            record.as_ptr() as *const c_void,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if rc != 0 || sd.is_null() {
        return Err(format!("DNSServiceRegister failed with code {rc}"));
    }
    Ok(Advertisement(sd))
}
