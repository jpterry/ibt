//! The two things ibt needs from IOKit: the USB link speed and a hold on idle sleep.

use std::ffi::{CStr, c_char, c_void};

use core_foundation_sys::{
    base::{CFAllocatorRef, CFGetTypeID, CFRelease, CFTypeRef, kCFAllocatorDefault},
    dictionary::{CFDictionaryRef, CFMutableDictionaryRef},
    number::{CFNumberGetTypeID, CFNumberGetValue, kCFNumberSInt64Type},
    string::{CFStringCreateWithCString, CFStringGetCString, CFStringGetTypeID, CFStringRef, kCFStringEncodingUTF8},
};

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingServices(port: u32, matching: CFDictionaryRef, iter: *mut u32) -> i32;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IOObjectRelease(obj: u32) -> i32;
    fn IOPMAssertionCreateWithName(kind: CFStringRef, level: u32, name: CFStringRef, id: *mut u32) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
    fn IORegistryEntryCreateCFProperty(entry: u32, key: CFStringRef, alloc: CFAllocatorRef, opts: u32) -> CFTypeRef;
}

/// Keeps the Mac awake until it is dropped. The display can still sleep.
pub struct Awake(Option<u32>);

/// A Mac that goes to sleep breaks a long backup or restore. Best effort: a refusal is no reason
/// to stop.
pub fn keep_awake() -> Awake {
    let mut id = 0;
    // SAFETY: both strings are owned here and released once. 255 is kIOPMAssertionLevelOn.
    let err = unsafe {
        let kind = cfstr(c"PreventUserIdleSystemSleep");
        let name = cfstr(c"ibt works with a device");
        let err = IOPMAssertionCreateWithName(kind, 255, name, &mut id);
        CFRelease(kind as CFTypeRef);
        CFRelease(name as CFTypeRef);
        err
    };
    Awake((err == 0).then_some(id))
}

impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            // SAFETY: the id is ours and is released once.
            unsafe { IOPMAssertionRelease(id) };
        }
    }
}

/// The caller releases the string.
unsafe fn cfstr(s: &CStr) -> CFStringRef {
    unsafe { CFStringCreateWithCString(kCFAllocatorDefault, s.as_ptr(), kCFStringEncodingUTF8) }
}

/// Link speed in bits/s of the USB device with this UDID, from the I/O Registry, the source of
/// System Information. usbmuxd has a `ConnectionSpeed` too, but it can say 480 Mb/s for a device
/// on a 5 Gb/s link. `None` when it is not on USB or macOS
/// does not know the speed.
pub fn link_speed(udid: &str) -> Option<u64> {
    let mut iter = 0;
    // SAFETY: IOServiceGetMatchingServices consumes the matching dictionary and fills `iter`.
    // Port 0 is the default main port.
    if unsafe { IOServiceGetMatchingServices(0, IOServiceMatching(c"IOUSBHostDevice".as_ptr()), &mut iter) } != 0 {
        return None;
    }
    let mut speed = None;
    loop {
        // SAFETY: `iter` is valid until its release below; every entry is released once.
        let dev = unsafe { IOIteratorNext(iter) };
        if dev == 0 {
            break;
        }
        if string(dev, c"USB Serial Number").is_some_and(|s| is_serial_of(&s, udid)) {
            speed = number(dev, c"UsbLinkSpeed");
        }
        unsafe { IOObjectRelease(dev) };
    }
    unsafe { IOObjectRelease(iter) };
    speed
}

/// The USB serial number is the UDID without its dash.
fn is_serial_of(serial: &str, udid: &str) -> bool {
    serial == udid.replace('-', "")
}

fn string(dev: u32, key: &CStr) -> Option<String> {
    property(dev, key, |v| {
        let mut buf = [0 as c_char; 256];
        // SAFETY: the type is checked first; the call writes at most buf.len() bytes, with a NUL.
        unsafe {
            (CFGetTypeID(v) == CFStringGetTypeID()
                && CFStringGetCString(v as CFStringRef, buf.as_mut_ptr(), buf.len() as isize, kCFStringEncodingUTF8)
                    != 0)
                .then(|| CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
        }
    })
}

fn number(dev: u32, key: &CStr) -> Option<u64> {
    property(dev, key, |v| {
        let mut n = 0i64;
        // SAFETY: the type is checked first; `n` is the 64-bit integer the type constant asks for.
        let ok = unsafe {
            CFGetTypeID(v) == CFNumberGetTypeID()
                && CFNumberGetValue(v as _, kCFNumberSInt64Type, &mut n as *mut i64 as *mut c_void)
        };
        ok.then_some(n as u64)
    })
}

/// Read one registry property and release it after `read`.
fn property<T>(dev: u32, key: &CStr, read: impl FnOnce(CFTypeRef) -> Option<T>) -> Option<T> {
    // SAFETY: both Create calls return an owned reference (or null), released here once.
    unsafe {
        let k = cfstr(key);
        let v = IORegistryEntryCreateCFProperty(dev, k, kCFAllocatorDefault, 0);
        CFRelease(k as CFTypeRef);
        if v.is_null() {
            return None;
        }
        let out = read(v);
        CFRelease(v);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_is_the_udid_without_dash() {
        assert!(is_serial_of("00001234000A1B2C3D4E001E", "00001234-000A1B2C3D4E001E"));
        assert!(!is_serial_of("00001234000A1B2C3D4E001E", "00001234-000A1B2C3D4E001F"));
    }

    #[test]
    fn awake_only_while_held() {
        let held = || {
            let out = std::process::Command::new("pmset").args(["-g", "assertions"]).output().unwrap();
            let mine = format!("pid {}(", std::process::id());
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|l| l.contains(&mine) && l.contains("PreventUserIdleSystemSleep"))
        };
        let awake = keep_awake();
        assert!(held());
        drop(awake);
        assert!(!held());
    }

    #[test]
    fn unknown_device_has_no_speed() {
        assert_eq!(link_speed("no-such-device"), None);
    }
}
