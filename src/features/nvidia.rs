#![allow(dead_code)] // Full surface consumed in Phases 4-7

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{PCSTR, PCWSTR, w};

use crate::log;
use crate::platform::win32;

const NVML_SUCCESS: i32 = 0;
const NVML_ERROR_UNINITIALIZED: i32 = 1;
const NVML_ERROR_INSUFFICIENT_SIZE: i32 = 7;
const NVML_ERROR_GPU_IS_LOST: i32 = 15;
const NVML_TEMPERATURE_GPU: u32 = 0;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlProcessInfo {
    pid: u32,
    used_gpu_memory: u64,
    gpu_instance_id: u32,
    compute_instance_id: u32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct NvmlSnapshot {
    pub temp_c: Option<i32>,
    pub power_w: Option<f32>,
    pub gpu_util_pct: Option<u32>,
    pub vram_used_mb: Option<u64>,
    pub vram_total_mb: Option<u64>,
}

pub trait NvmlBackend: Send + Sync {
    fn snapshot(&self) -> Option<NvmlSnapshot>;
    fn set_locked_clocks(&self, min_mhz: u32, max_mhz: u32) -> bool;
    fn reset_locked_clocks(&self) -> bool;
    fn running_gpu_pids(&self) -> Vec<u32>;
    fn shutdown(&self);
}

type FnInit = unsafe extern "system" fn() -> i32;
type FnShutdown = unsafe extern "system" fn() -> i32;
type FnGetHandle = unsafe extern "system" fn(u32, *mut *mut c_void) -> i32;
type FnGetTemp = unsafe extern "system" fn(*mut c_void, u32, *mut u32) -> i32;
type FnGetPower = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
type FnGetMem = unsafe extern "system" fn(*mut c_void, *mut NvmlMemory) -> i32;
type FnGetUtil = unsafe extern "system" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type FnSetLockedClocks = unsafe extern "system" fn(*mut c_void, u32, u32) -> i32;
type FnResetLockedClocks = unsafe extern "system" fn(*mut c_void) -> i32;
type FnGetProcs = unsafe extern "system" fn(*mut c_void, *mut u32, *mut NvmlProcessInfo) -> i32;

struct NvmlApi {
    module: HMODULE,
    device: *mut c_void,
    shutdown_fn: FnShutdown,
    get_temp: FnGetTemp,
    get_power: Option<FnGetPower>,
    get_mem: Option<FnGetMem>,
    get_util: Option<FnGetUtil>,
    set_clocks: Option<FnSetLockedClocks>,
    reset_clocks: Option<FnResetLockedClocks>,
    get_procs: Option<FnGetProcs>,
}

unsafe impl Send for NvmlApi {}
unsafe impl Sync for NvmlApi {}

impl Drop for NvmlApi {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.shutdown_fn)();
            let _ = FreeLibrary(self.module);
        }
    }
}

pub struct SystemNvml {
    inner: Mutex<Option<NvmlApi>>,
}

impl SystemNvml {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    fn with_api<R>(&self, f: impl FnOnce(&NvmlApi) -> (R, bool)) -> Option<R> {
        let mut guard = self.inner.lock().ok()?;
        if guard.is_none() {
            *guard = load_nvml_api();
        }
        let (res, reset) = {
            let api = guard.as_ref()?;
            f(api)
        };
        if reset {
            *guard = None;
        }
        Some(res)
    }
}

impl NvmlBackend for SystemNvml {
    fn snapshot(&self) -> Option<NvmlSnapshot> {
        self.with_api(|api| {
            let mut snap = NvmlSnapshot::default();
            let mut temp = 0u32;
            let temp_rc =
                unsafe { (api.get_temp)(api.device, NVML_TEMPERATURE_GPU, &raw mut temp) };
            if matches!(temp_rc, NVML_ERROR_UNINITIALIZED | NVML_ERROR_GPU_IS_LOST) {
                return (snap, true);
            }
            if temp_rc == NVML_SUCCESS && temp < 125 {
                snap.temp_c = Some(temp as i32);
            }

            if let Some(get_power) = api.get_power {
                let mut mw = 0u32;
                if unsafe { get_power(api.device, &raw mut mw) } == NVML_SUCCESS && mw <= 200_000 {
                    snap.power_w = Some(mw as f32 / 1000.0);
                }
            }

            if let Some(get_util) = api.get_util {
                let mut util = NvmlUtilization::default();
                if unsafe { get_util(api.device, &raw mut util) } == NVML_SUCCESS {
                    snap.gpu_util_pct = Some(util.gpu.min(100));
                }
            }

            if let Some(get_mem) = api.get_mem {
                let mut mem = NvmlMemory::default();
                if unsafe { get_mem(api.device, &raw mut mem) } == NVML_SUCCESS && mem.total > 0 {
                    const MB: u64 = 1024 * 1024;
                    snap.vram_used_mb = Some(mem.used / MB);
                    snap.vram_total_mb = Some(mem.total / MB);
                }
            }

            (snap, false)
        })
    }

    fn set_locked_clocks(&self, min_mhz: u32, max_mhz: u32) -> bool {
        self.with_api(|api| {
            let Some(set_fn) = api.set_clocks else {
                return (false, false);
            };
            let rc = unsafe { set_fn(api.device, min_mhz, max_mhz) };
            let lost = matches!(rc, NVML_ERROR_UNINITIALIZED | NVML_ERROR_GPU_IS_LOST);
            (rc == NVML_SUCCESS, lost)
        })
        .unwrap_or(false)
    }

    fn reset_locked_clocks(&self) -> bool {
        self.with_api(|api| {
            let Some(reset_fn) = api.reset_clocks else {
                return (false, false);
            };
            let rc = unsafe { reset_fn(api.device) };
            let lost = matches!(rc, NVML_ERROR_UNINITIALIZED | NVML_ERROR_GPU_IS_LOST);
            (rc == NVML_SUCCESS, lost)
        })
        .unwrap_or(false)
    }

    fn running_gpu_pids(&self) -> Vec<u32> {
        self.with_api(|api| {
            let Some(get_procs) = api.get_procs else {
                return (Vec::new(), false);
            };
            let mut count = 32u32;
            let mut buf = vec![NvmlProcessInfo::default(); count as usize];
            let mut rc = unsafe { get_procs(api.device, &raw mut count, buf.as_mut_ptr()) };
            if rc == NVML_ERROR_INSUFFICIENT_SIZE && count > 0 {
                buf.resize(count as usize, NvmlProcessInfo::default());
                rc = unsafe { get_procs(api.device, &raw mut count, buf.as_mut_ptr()) };
            }
            if matches!(rc, NVML_ERROR_UNINITIALIZED | NVML_ERROR_GPU_IS_LOST) {
                return (Vec::new(), true);
            }
            if rc != NVML_SUCCESS {
                return (Vec::new(), false);
            }
            buf.truncate(count as usize);
            (buf.into_iter().map(|p| p.pid).collect(), false)
        })
        .unwrap_or_default()
    }

    fn shutdown(&self) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        if guard.take().is_some() {
            log::write_line("NVML shut down cleanly");
        }
    }
}

unsafe fn resolve_fn<T>(module: HMODULE, name: &std::ffi::CStr) -> Option<T> {
    let proc = unsafe { GetProcAddress(module, PCSTR(name.as_ptr().cast())) }?;
    Some(unsafe { std::mem::transmute_copy(&proc) })
}

fn load_trusted_nvml_module() -> Option<HMODULE> {
    if let Ok(m) = unsafe { LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        return Some(m);
    }

    let pf = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    let nvsmi_dir = pf.join("NVIDIA Corporation").join("NVSMI");
    let nvsmi = nvsmi_dir.join("nvml.dll");
    if !win32::is_admin_owned_dir(&nvsmi_dir) || !nvsmi.is_file() || win32::is_reparse_point(&nvsmi)
    {
        return None;
    }

    let wide = win32::to_wide_null(&nvsmi.to_string_lossy());
    unsafe {
        LoadLibraryExW(
            PCWSTR(wide.as_ptr()),
            None,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }
    .ok()
}

fn load_nvml_api() -> Option<NvmlApi> {
    let module = load_trusted_nvml_module()?;

    let init_fn: Option<FnInit> = unsafe { resolve_fn(module, c"nvmlInit_v2") };
    let shutdown_fn: Option<FnShutdown> = unsafe { resolve_fn(module, c"nvmlShutdown") };
    let get_handle: Option<FnGetHandle> =
        unsafe { resolve_fn(module, c"nvmlDeviceGetHandleByIndex_v2") };
    let get_temp: Option<FnGetTemp> = unsafe { resolve_fn(module, c"nvmlDeviceGetTemperature") };

    let (Some(init_fn), Some(shutdown_fn), Some(get_handle), Some(get_temp)) =
        (init_fn, shutdown_fn, get_handle, get_temp)
    else {
        unsafe {
            let _ = FreeLibrary(module);
        }
        return None;
    };

    if unsafe { init_fn() } != NVML_SUCCESS {
        unsafe {
            let _ = FreeLibrary(module);
        }
        return None;
    }

    let mut device: *mut c_void = std::ptr::null_mut();
    if unsafe { get_handle(0, &raw mut device) } != NVML_SUCCESS || device.is_null() {
        unsafe {
            let _ = shutdown_fn();
            let _ = FreeLibrary(module);
        }
        return None;
    }

    Some(NvmlApi {
        module,
        device,
        shutdown_fn,
        get_temp,
        get_power: unsafe { resolve_fn(module, c"nvmlDeviceGetPowerUsage") },
        get_mem: unsafe { resolve_fn(module, c"nvmlDeviceGetMemoryInfo") },
        get_util: unsafe { resolve_fn(module, c"nvmlDeviceGetUtilizationRates") },
        set_clocks: unsafe { resolve_fn(module, c"nvmlDeviceSetGpuLockedClocks") },
        reset_clocks: unsafe { resolve_fn(module, c"nvmlDeviceResetGpuLockedClocks") },
        get_procs: unsafe { resolve_fn(module, c"nvmlDeviceGetGraphicsRunningProcesses_v3") },
    })
}

#[cfg(test)]
pub mod mock {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub struct MockNvml {
        pub calls: AtomicUsize,
        pub shutdowns: AtomicUsize,
        pub snap: Option<NvmlSnapshot>,
    }

    impl MockNvml {
        pub fn new_counting() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                shutdowns: AtomicUsize::new(0),
                snap: Some(NvmlSnapshot {
                    temp_c: Some(54),
                    power_w: Some(12.5),
                    gpu_util_pct: Some(15),
                    vram_used_mb: Some(512),
                    vram_total_mb: Some(4096),
                }),
            }
        }

        pub fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl NvmlBackend for MockNvml {
        fn snapshot(&self) -> Option<NvmlSnapshot> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.snap
        }

        fn set_locked_clocks(&self, _min_mhz: u32, _max_mhz: u32) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            true
        }

        fn reset_locked_clocks(&self) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            true
        }

        fn running_gpu_pids(&self) -> Vec<u32> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        }

        fn shutdown(&self) {
            self.shutdowns.fetch_add(1, Ordering::SeqCst);
        }
    }
}
