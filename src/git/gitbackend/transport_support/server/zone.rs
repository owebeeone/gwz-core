//! Where libgit2 signs in with the user's Windows session without being told to.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::core::{GUID, HRESULT};

// `urlmon.h`: `CLSID_InternetSecurityManager` and `IID_IInternetSecurityManager`.
const CLASS: GUID = GUID::from_u128(0x7b8a2d94_0ac9_11d1_896c_00c04fb6bfc4);
const INTERFACE: GUID = GUID::from_u128(0x79eac9ee_baf9_11ce_8c82_00aa004ba90b);
/// `combaseapi.h`.
const CLSCTX_ALL: u32 = 23;

// `windows-sys` has these under a feature that this crate does not enable; libgit2
// links the same library.
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *const c_void, model: u32) -> HRESULT;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const GUID,
        outer: *mut c_void,
        context: u32,
        interface: *const GUID,
        object: *mut *mut Manager,
    ) -> HRESULT;
}

/// `IInternetSecurityManager`, up to the method that is used.
#[repr(C)]
struct Manager {
    methods: *const Methods,
}

#[repr(C)]
struct Methods {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut Manager) -> u32,
    set_security_site: usize,
    get_security_site: usize,
    map_url_to_zone: unsafe extern "system" fn(*mut Manager, *const u16, *mut u32, u32) -> HRESULT,
}

/// Whether a call to `url` could use the session of the user where its redirects lead:
/// `acquire_fallback_cred` in `transports/winhttp.c` does if `url` itself is on this
/// machine, in the intranet or trusted, and a server can keep git2 from asking gwz
/// first. Also true if Windows does not tell.
pub(super) fn signs_in_by_itself(url: &str) -> bool {
    let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    let mut zone = 0;
    // SAFETY: the calls and their order are those of libgit2. `url` ends in a zero, the
    // manager is used only if it was made, and is released once, before COM is left.
    unsafe {
        let started = CoInitializeEx(null(), 0) >= 0;
        let mut manager = null_mut();
        if CoCreateInstance(&CLASS, null_mut(), CLSCTX_ALL, &INTERFACE, &mut manager) >= 0 {
            let methods = &*(*manager).methods;
            if (methods.map_url_to_zone)(manager, url.as_ptr(), &mut zone, 0) < 0 {
                zone = 0;
            }
            (methods.release)(manager);
        }
        if started {
            CoUninitialize();
        }
    }
    // `URLZONE_LOCAL_MACHINE`, `URLZONE_INTRANET` and `URLZONE_TRUSTED`.
    zone <= 2
}

cfg_if::cfg_if! {
    if #[cfg(test)] {
        #[test]
        fn windows_tells_this_machine_from_the_internet() {
            assert!(signs_in_by_itself("file:///C:/a.git"));
            assert!(!signs_in_by_itself("https://example.com/a.git"));
        }
    }
}
