//! Opening a shared library at run time without a link-time dependency on it: `dlopen` /
//! `dlsym` on Unix, `LoadLibraryA` / `GetProcAddress` (kernel32, always present) on Windows.

use anyhow::{anyhow, Result};
use std::ffi::{c_void, CString};

pub struct Lib {
    handle: *mut c_void,
    pub name: String,
}

// SAFETY: a library handle may be used from any thread.
unsafe impl Send for Lib {}
unsafe impl Sync for Lib {}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryA(name: *const std::ffi::c_char) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
    fn GetLastError() -> u32;
}

impl Lib {
    /// Open the first of `names` that loads.
    pub fn open(names: &[&str]) -> Result<Lib> {
        let mut errs = vec![];
        for n in names {
            let c = CString::new(*n)?;
            #[cfg(unix)]
            {
                // SAFETY: plain dlopen of a NUL-terminated name.
                let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                if !h.is_null() {
                    return Ok(Lib { handle: h, name: n.to_string() });
                }
                // SAFETY: dlerror returns a thread-local string or null.
                let e = unsafe { libc::dlerror() };
                errs.push(if e.is_null() { format!("{n}: not found") } else { unsafe { std::ffi::CStr::from_ptr(e) }.to_string_lossy().into_owned() });
            }
            #[cfg(windows)]
            {
                // SAFETY: LoadLibraryA of a NUL-terminated name.
                let h = unsafe { LoadLibraryA(c.as_ptr()) };
                if !h.is_null() {
                    return Ok(Lib { handle: h, name: n.to_string() });
                }
                errs.push(format!("{n}: cannot load (error {})", unsafe { GetLastError() }));
            }
        }
        Err(anyhow!("{}", errs.join("; ")))
    }

    /// The address of `sym`, as a function pointer type `T`.
    ///
    /// # Safety
    /// `T` must be the symbol's real function pointer type.
    pub unsafe fn sym<T: Copy>(&self, sym: &str) -> Result<T> {
        assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
        let c = CString::new(sym)?;
        #[cfg(unix)]
        let p = libc::dlsym(self.handle, c.as_ptr());
        #[cfg(windows)]
        let p = GetProcAddress(self.handle, c.as_ptr());
        if p.is_null() {
            return Err(anyhow!("{} has no {sym}", self.name));
        }
        Ok(std::mem::transmute_copy::<*mut c_void, T>(&p))
    }
}
