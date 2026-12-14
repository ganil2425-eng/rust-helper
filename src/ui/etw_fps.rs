use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_SUCCESS};
use windows::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, ENABLE_TRACE_PARAMETERS,
    EVENT_FILTER_DESCRIPTOR, EVENT_RECORD, EVENT_TRACE_CONTROL_FLUSH, EVENT_TRACE_CONTROL_STOP,
    EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES, EnableTraceEx2, FlushTraceW, OpenTraceW,
    PROCESSTRACE_HANDLE, ProcessTrace, StartTraceW,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{GUID, PCWSTR, PWSTR, w};

use crate::log;

static DXGKRNL_PROVIDER_WIN11: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);
const EVENT_DXGKRNL_PRESENT_INFO: u16 = 184;
const DXGKRNL_KEYWORD_PRESENT: u64 = 0x0000_0000_0800_0000;
const EVENT_FILTER_TYPE_EVENT_ID: u32 = 0x8000_0200;
const ENABLE_TRACE_PARAMETERS_VERSION_2: u32 = 2;
const EVENT_CONTROL_CODE_DISABLE_PROVIDER: u32 = 0;
const EVENT_CONTROL_CODE_ENABLE_PROVIDER: u32 = 1;
const TRACE_LEVEL_INFORMATION: u8 = 4;
const WNODE_FLAG_TRACED_GUID: u32 = 0x0002_0000;
const EVENT_TRACE_REAL_TIME_MODE: u32 = 0x0000_0100;
const PROCESS_TRACE_MODE_REAL_TIME: u32 = 0x0000_0100;
const PROCESS_TRACE_MODE_RAW_TIMESTAMP: u32 = 0x0000_1000;
const PROCESS_TRACE_MODE_EVENT_RECORD: u32 = 0x1000_0000;
const ROLLING_WINDOW_SIZE: usize = 360;
const INVALID_PROCESSTRACE: u64 = u64::MAX;

#[repr(C)]
struct TracePropsBuf {
    props: EVENT_TRACE_PROPERTIES,
    logger_name: [u16; 1024],
}

impl TracePropsBuf {
    fn new() -> Self {
        let mut buf: Self = unsafe { std::mem::zeroed() };
        buf.props.Wnode.BufferSize = std::mem::size_of::<Self>() as u32;
        buf.props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        buf.props.Wnode.ClientContext = 1; // QPC timestamps
        buf.props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        buf.props.LoggerNameOffset = std::mem::offset_of!(Self, logger_name) as u32;
        buf.props.BufferSize = 8;
        buf.props.MinimumBuffers = 8;
        buf.props.MaximumBuffers = 16;
        buf
    }
}

struct EtwShared {
    target_pid: AtomicU32,
    ring: Mutex<FrameRing>,
}

struct FrameRing {
    timestamps: [i64; ROLLING_WINDOW_SIZE],
    head: usize,
    filled: usize,
}

impl FrameRing {
    fn new() -> Self {
        Self {
            timestamps: [0; ROLLING_WINDOW_SIZE],
            head: 0,
            filled: 0,
        }
    }

    fn clear(&mut self) {
        self.head = 0;
        self.filled = 0;
    }

    fn push(&mut self, ts: i64) {
        self.timestamps[self.head] = ts;
        self.head = (self.head + 1) % ROLLING_WINDOW_SIZE;
        if self.filled < ROLLING_WINDOW_SIZE {
            self.filled += 1;
        }
    }

    fn ordered_recent(&self) -> Vec<i64> {
        let mut out = Vec::with_capacity(self.filled);
        for offset in 0..self.filled {
            let idx =
                (self.head + ROLLING_WINDOW_SIZE - self.filled + offset) % ROLLING_WINDOW_SIZE;
            out.push(self.timestamps[idx]);
        }
        out
    }
}

pub struct EtwFpsMonitor {
    session_handle: u64,
    trace_handle: u64,
    shared: Arc<EtwShared>,
    running: Arc<AtomicBool>,
    last_flush_qpc: AtomicU64,
    thread: Option<JoinHandle<()>>,
    context_ptr: *mut Arc<EtwShared>,
}

impl EtwFpsMonitor {
    pub fn new() -> Self {
        Self {
            session_handle: 0,
            trace_handle: INVALID_PROCESSTRACE,
            shared: Arc::new(EtwShared {
                target_pid: AtomicU32::new(0),
                ring: Mutex::new(FrameRing::new()),
            }),
            running: Arc::new(AtomicBool::new(false)),
            last_flush_qpc: AtomicU64::new(0),
            thread: None,
            context_ptr: std::ptr::null_mut(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.session_handle != 0 && self.running.load(Ordering::Relaxed)
    }

    pub fn start(&mut self, initial_pid: u32) -> bool {
        if self.is_active() {
            self.set_target_pid(initial_pid);
            return true;
        }
        self.shared.target_pid.store(initial_pid, Ordering::Relaxed);
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.clear();
        }

        let session_name = w!("RustHelperFpsSession");
        let mut stop_buf = TracePropsBuf::new();
        unsafe {
            let _ = ControlTraceW(
                CONTROLTRACE_HANDLE::default(),
                session_name,
                &raw mut stop_buf.props,
                EVENT_TRACE_CONTROL_STOP,
            );
        }

        let mut props_buf = TracePropsBuf::new();
        let mut session = CONTROLTRACE_HANDLE::default();
        let mut rc =
            unsafe { StartTraceW(&raw mut session, session_name, &raw mut props_buf.props) };
        if rc == ERROR_ALREADY_EXISTS {
            let mut retry_stop = TracePropsBuf::new();
            unsafe {
                let _ = ControlTraceW(
                    CONTROLTRACE_HANDLE::default(),
                    session_name,
                    &raw mut retry_stop.props,
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
            props_buf = TracePropsBuf::new();
            rc = unsafe { StartTraceW(&raw mut session, session_name, &raw mut props_buf.props) };
        }
        if rc != ERROR_SUCCESS || session.Value == 0 {
            log::write_line(&format!("ETW FPS session unavailable (err={})", rc.0));
            return false;
        }

        self.session_handle = session.Value;
        if initial_pid != 0 {
            Self::enable_dxgkrnl(session);
        }

        let ctx_box = Box::new(Arc::clone(&self.shared));
        let ctx_ptr = Box::into_raw(ctx_box);
        self.context_ptr = ctx_ptr;

        let mut logger_w: Vec<u16> = "RustHelperFpsSession\0".encode_utf16().collect();
        let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        logfile.LoggerName = PWSTR(logger_w.as_mut_ptr());
        logfile.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME
            | PROCESS_TRACE_MODE_EVENT_RECORD
            | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
        logfile.Anonymous2.EventRecordCallback = Some(etw_record_callback);
        logfile.Context = ctx_ptr.cast::<c_void>();

        let trace = unsafe { OpenTraceW(&raw mut logfile) };
        if trace.Value == INVALID_PROCESSTRACE {
            self.stop();
            return false;
        }

        self.trace_handle = trace.Value;
        self.running.store(true, Ordering::Release);
        let running = Arc::clone(&self.running);
        let trace_val = trace.Value;
        match thread::Builder::new()
            .name("etw-fps".into())
            .spawn(move || {
                let handles = [PROCESSTRACE_HANDLE { Value: trace_val }];
                unsafe {
                    let _ = ProcessTrace(&handles, None, None);
                }
                running.store(false, Ordering::Release);
            }) {
            Ok(join) => {
                self.thread = Some(join);
                true
            }
            Err(_) => {
                self.stop();
                false
            }
        }
    }

    pub fn set_target_pid(&self, pid: u32) {
        let prev = self.shared.target_pid.swap(pid, Ordering::AcqRel);
        if prev == pid {
            return;
        }
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.clear();
        }
        if self.session_handle == 0 {
            return;
        }
        let handle = CONTROLTRACE_HANDLE {
            Value: self.session_handle,
        };
        if pid == 0 {
            unsafe {
                let _ = EnableTraceEx2(
                    handle,
                    &raw const DXGKRNL_PROVIDER_WIN11,
                    EVENT_CONTROL_CODE_DISABLE_PROVIDER,
                    0,
                    0,
                    0,
                    0,
                    None,
                );
            }
        } else if prev == 0 {
            Self::enable_dxgkrnl(handle);
        }
    }

    pub fn flush(&self) {
        if self.session_handle == 0 {
            return;
        }
        let now = qpc_now();
        let freq = qpc_freq().max(1) as u64;
        let prev = self.last_flush_qpc.load(Ordering::Relaxed);
        // Limit flush to every ~250ms when active to keep kernel trace lightweight.
        if (now as u64).saturating_sub(prev) < freq / 4 {
            return;
        }
        self.last_flush_qpc.store(now as u64, Ordering::Relaxed);
        let mut buf = TracePropsBuf::new();
        let _ = unsafe {
            FlushTraceW(
                CONTROLTRACE_HANDLE {
                    Value: self.session_handle,
                },
                PCWSTR::null(),
                &raw mut buf.props,
            )
        };
    }

    pub fn sample_fps(&self) -> f64 {
        let samples = {
            let Ok(ring) = self.shared.ring.lock() else {
                return 0.0;
            };
            ring.ordered_recent()
        };
        compute_fps_from_qpc(&samples, qpc_now(), qpc_freq())
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        if self.session_handle != 0 {
            let mut buf = TracePropsBuf::new();
            let handle = CONTROLTRACE_HANDLE {
                Value: self.session_handle,
            };
            unsafe {
                let _ = EnableTraceEx2(
                    handle,
                    &raw const DXGKRNL_PROVIDER_WIN11,
                    EVENT_CONTROL_CODE_DISABLE_PROVIDER,
                    0,
                    0,
                    0,
                    0,
                    None,
                );
                let _ = ControlTraceW(
                    handle,
                    PCWSTR::null(),
                    &raw mut buf.props,
                    EVENT_TRACE_CONTROL_FLUSH,
                );
                let _ = ControlTraceW(
                    handle,
                    PCWSTR::null(),
                    &raw mut buf.props,
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
            self.session_handle = 0;
        }
        if self.trace_handle != INVALID_PROCESSTRACE {
            unsafe {
                let _ = CloseTrace(PROCESSTRACE_HANDLE {
                    Value: self.trace_handle,
                });
            }
            self.trace_handle = INVALID_PROCESSTRACE;
        }
        if let Some(join) = self.thread.take() {
            let _ = join.join();
        }
        if !self.context_ptr.is_null() {
            unsafe {
                drop(Box::from_raw(self.context_ptr));
            }
            self.context_ptr = std::ptr::null_mut();
        }
    }

    fn enable_dxgkrnl(session: CONTROLTRACE_HANDLE) {
        // EVENT_FILTER_EVENT_ID: FilterIn(1), Reserved(0), Count(1), Events[0]
        let mut event_id_buf = [0u8; 6];
        event_id_buf[0] = 1;
        event_id_buf[1] = 0;
        event_id_buf[2..4].copy_from_slice(&1u16.to_le_bytes());
        event_id_buf[4..6].copy_from_slice(&EVENT_DXGKRNL_PRESENT_INFO.to_le_bytes());

        let mut desc = EVENT_FILTER_DESCRIPTOR {
            Ptr: event_id_buf.as_ptr() as u64,
            Size: event_id_buf.len() as u32,
            Type: EVENT_FILTER_TYPE_EVENT_ID,
        };
        let params = ENABLE_TRACE_PARAMETERS {
            Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
            EnableProperty: 0,
            ControlFlags: 0,
            SourceId: GUID::zeroed(),
            EnableFilterDesc: &raw mut desc,
            FilterDescCount: 1,
        };

        let rc = unsafe {
            EnableTraceEx2(
                session,
                &raw const DXGKRNL_PROVIDER_WIN11,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                TRACE_LEVEL_INFORMATION,
                DXGKRNL_KEYWORD_PRESENT,
                0,
                0,
                Some(&raw const params),
            )
        };
        if rc != ERROR_SUCCESS {
            unsafe {
                let _ = EnableTraceEx2(
                    session,
                    &raw const DXGKRNL_PROVIDER_WIN11,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                    TRACE_LEVEL_INFORMATION,
                    DXGKRNL_KEYWORD_PRESENT,
                    0,
                    0,
                    None,
                );
            }
        }
    }
}

impl Drop for EtwFpsMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

unsafe extern "system" fn etw_record_callback(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let rec = unsafe { &*record };
    if rec.EventHeader.ProviderId != DXGKRNL_PROVIDER_WIN11
        || rec.EventHeader.EventDescriptor.Id != EVENT_DXGKRNL_PRESENT_INFO
        || rec.UserContext.is_null()
    {
        return;
    }
    let shared = unsafe { &*(rec.UserContext as *const Arc<EtwShared>) };
    let target = shared.target_pid.load(Ordering::Relaxed);
    if target == 0 || rec.EventHeader.ProcessId != target {
        return;
    }
    if let Ok(mut ring) = shared.ring.lock() {
        ring.push(rec.EventHeader.TimeStamp);
    }
}

fn qpc_now() -> i64 {
    let mut now = 0i64;
    let _ = unsafe { QueryPerformanceCounter(&raw mut now) };
    now
}

fn qpc_freq() -> i64 {
    let mut freq = 10_000_000i64;
    let _ = unsafe { QueryPerformanceFrequency(&raw mut freq) };
    freq
}

pub fn compute_fps_from_qpc(timestamps: &[i64], now_qpc: i64, freq: i64) -> f64 {
    if timestamps.len() < 2 || freq <= 0 {
        return 0.0;
    }
    let newest = *timestamps.last().unwrap_or(&0);
    if now_qpc.saturating_sub(newest) > freq * 4 {
        return 0.0;
    }
    let cutoff = newest - freq;
    let mut oldest = newest;
    let mut count = 0usize;
    for &ts in timestamps.iter().rev() {
        if count > 0 && ts < cutoff {
            break;
        }
        oldest = ts;
        count += 1;
    }
    if count < 2 {
        return 0.0;
    }
    let elapsed = (newest - oldest) as f64 / freq as f64;
    if elapsed <= 0.0 {
        0.0
    } else {
        (count - 1) as f64 / elapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_fps_across_rolling_one_second_window() {
        let freq = 10_000_000i64;
        // 61 timestamps spaced evenly across 1.0s = 60 FPS
        let step = freq / 60;
        let samples: Vec<i64> = (0..=60).map(|i| 100_000_000 + i * step).collect();
        let fps = compute_fps_from_qpc(&samples, *samples.last().unwrap() + step, freq);
        assert!((fps - 60.0).abs() < 0.25, "fps was {fps}");
    }

    #[test]
    fn returns_zero_when_stale_or_insufficient() {
        let freq = 10_000_000i64;
        assert_eq!(compute_fps_from_qpc(&[1_000], 2_000, freq), 0.0);
        assert_eq!(
            compute_fps_from_qpc(&[100_000, 200_000], 100_000_000, freq),
            0.0
        );
    }
}
