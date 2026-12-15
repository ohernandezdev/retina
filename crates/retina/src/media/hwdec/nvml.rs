//! Free video memory from NVML (`libnvidia-ml.so.1`, part of the NVIDIA driver), opened at run
//! time. It answers without a CUDA context, which itself takes about 200 MB of video memory:
//! a GPU that other programs have filled up is left alone.

use super::dl::Lib;
use anyhow::{bail, Result};
use std::ffi::{c_int, c_uint, c_void};
use std::sync::OnceLock;

#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    free: u64,
    used: u64,
}

struct Api {
    _lib: Lib,
    count: unsafe extern "C" fn(*mut c_uint) -> c_int,
    handle: unsafe extern "C" fn(c_uint, *mut *mut c_void) -> c_int,
    memory: unsafe extern "C" fn(*mut c_void, *mut Memory) -> c_int,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

fn api() -> Result<&'static Api> {
    API.get_or_init(|| {
        (|| -> Result<Api> {
            let lib = if cfg!(windows) { Lib::open(&["nvml.dll"])? } else { Lib::open(&["libnvidia-ml.so.1", "libnvidia-ml.so"])? };
            // SAFETY: the C prototypes of these NVML entry points.
            unsafe {
                let init: unsafe extern "C" fn() -> c_int = lib.sym("nvmlInit_v2")?;
                let r = init();
                if r != 0 {
                    bail!("nvmlInit: error {r}");
                }
                Ok(Api {
                    count: lib.sym("nvmlDeviceGetCount_v2")?,
                    handle: lib.sym("nvmlDeviceGetHandleByIndex_v2")?,
                    memory: lib.sym("nvmlDeviceGetMemoryInfo")?,
                    _lib: lib,
                })
            }
        })()
        .map_err(|e| format!("{e:#}"))
    })
    .as_ref()
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// (free, total) bytes of video memory on GPU `index`, or an error when NVML is missing.
pub fn memory(index: u32) -> Result<(u64, u64)> {
    let a = api()?;
    let mut n = 0;
    let mut h = std::ptr::null_mut();
    let mut m = Memory::default();
    // SAFETY: valid out pointers.
    unsafe {
        if (a.count)(&mut n) != 0 || index >= n {
            bail!("no NVIDIA GPU {index} ({n} found)");
        }
        let r = (a.handle)(index, &mut h);
        if r != 0 {
            bail!("nvmlDeviceGetHandleByIndex: error {r}");
        }
        let r = (a.memory)(h, &mut m);
        if r != 0 {
            bail!("nvmlDeviceGetMemoryInfo: error {r}");
        }
    }
    Ok((m.free, m.total))
}
