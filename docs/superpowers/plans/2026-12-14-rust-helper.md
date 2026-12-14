# Rust Helper (`FX506HF`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `RustHelper.exe`, a pure-Rust, zero-external-runtime replacement for `Asus Helper` tailored specifically for ASUS TUF Gaming F15 (`FX506HF`), featuring smooth Direct2D UI/animations, ultra-low idle RAM/CPU, zero idle dGPU wakeups, and GitHub Actions compilation.

**Architecture:** Two-thread core (`UI/Win32 GetMessageW` loop + serialized `Hardware Worker` thread with `AtomicU64` generation-based cancellation) backed by trait-abstracted OS/hardware interfaces (`AcpiBackend`, `NvmlBackend`), event-driven WMI/power listeners, and a pure Direct2D/DirectWrite retained widget & on-demand 60fps animation engine.

**Tech Stack:** Rust (`x86_64-pc-windows-msvc`, `+crt-static`), `windows` (scoped Win32/COM/Direct2D/DirectWrite/PowrProf/SetupAPI/ETW features), `serde` + `serde_json`, dynamic `System32\nvml.dll` FFI, GitHub Actions (`windows-latest`).

**Spec:** [2026-12-14-rust-helper-design.md](file:///C:/Users/ganil/Downloads/Rust%20Helper/docs/superpowers/specs/2026-12-14-rust-helper-design.md)

## Global Constraints

- Only 3 direct dependencies in `Cargo.toml`: `windows` (minimal scoped features), `serde`, `serde_json`; no `tokio`, no `egui`, no `Slint`, no `WebView2`, no `nvml-wrapper`.
- Target triple `x86_64-pc-windows-msvc` with static MSVC CRT (`-C target-feature=+crt-static`), `lto = "fat"`, `codegen-units = 1`, `strip = true`, `panic = "abort"`.
- Target hardware strictly `FX506HF` (`MaxTotal = 90`, `DefaultTotal = 45`, `MaxGPUBoost = 15`, `MaxGPUPower = 70`, fan max `[58, 60]`, charge limit `{60, 65, 70, 75, 80, 100}` default `80`).
- Zero idle polling in tray (`GetMessageW` sleep; `1000ms` sensor timer active *only* when Main/Power/Overlay window is visible unless `sensors_always = 1`; `16ms` animation timer killed immediately when animations finish).
- Zero idle dGPU wakeups: never call `nvml.dll` when `gpu_mode == Eco` or dGPU is in `D3cold`; fall back to EC `Temp_GPU (0x00120097)`.
- `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` at process startup; `nvml.dll` loaded strictly from `System32` (or `%ProgramFiles%\NVIDIA Corporation\NVSMI\nvml.dll`).
- Config stored at `%APPDATA%\RustHelper\config.json` (or portable `config.json` beside exe, plus admin-ACL-verified `%PROGRAMDATA%\RustHelper\config.json` mirror for `SYSTEM` `"charge"` task); 400-line in-memory log ring buffer by default.
- Every task must pass `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.

## Review Focus

- **Corrupted/reparse-point `config.json`:** Must reject symlinks/reparse points, recover valid key-value pairs on broken JSON, and write atomically via `.tmp` + `FlushFileBuffers` + replace (`Task 2`).
- **ACPI `DSTS`/`DEVS`/`TUF_KB` packet serialization:** Little-endian `u32` method/args framing, `DeviceGet = raw - 0x10000`, and 6-byte `[0xB4, mode, R, G, B, speed]` RGB packet with `TUF_KB2` (`0xB3`/`0xB4`) fallback (`Task 4`).
- **Rapid mode clicks race condition:** Clicking `Silent -> Balanced -> Turbo` rapidly must abort superseded settle delays via `AtomicU64` generation token without interleaving ACPI calls (`Task 6`).
- **Idle dGPU wakeup / Eco half-state:** `Eco` check and SetupAPI `D3cold` guard must block all NVML calls when sleeping, and switching to `Eco` must shutdown/clear cached NVML handles first (`Task 8`).
- **Widget hit-test drift & Battery slider snap:** Single-source DPI-scaled `RectF` for draw + hit-test, and Battery slider snapping strictly to `{60, 65, 70, 75, 80, 100}` (`Task 10`).

---

## File Structure

- `Cargo.toml`, `.cargo/config.toml`, `build.rs`, `app.manifest`, `resources/rust_helper.rc` — Crate manifest, static CRT, PerMonitorV2 `asInvoker` manifest, embedded icon.
- `.github/workflows/build.yml`, `.github/workflows/release.yml` — CI build/lint/test and release artifact workflows.
- `src/main.rs` — Entrypoint, `LOAD_LIBRARY_SEARCH_SYSTEM32`, single-instance mutex/IPC, `"charge"` & `"--diag"` CLI modes, UI/worker wiring.
- `src/log.rs` — Thread-safe 400-line `VecDeque` ring buffer + optional `file_log`.
- `src/config.rs` — `AppConfig` load, lenient recovery, debounced/atomic save, `%PROGRAMDATA%` admin-ACL mirror, `FX506HF` defaults.
- `src/platform/win32.rs` — RAII wrappers (`OwnedHandle`, `OwnedRegKey`, `OwnedIcon`), UTF-16 helpers, `SetProcessWorkingSetSizeEx` trim, admin/token helpers.
- `src/platform/power_events.rs` — `RegisterPowerSettingNotification` (AC/DC, Lid, Suspend/Resume).
- `src/platform/startup.rs` — Windows Task Scheduler COM registration (`RustHelper` + `SYSTEM` `"charge"`).
- `src/platform/services.rs` — SCM check/start/stop for `ASUSOptimization` / `ArmouryCrate*` / `SmartDisplayControl`.
- `src/acpi/constants.rs` — Verified `FX506HF` ACPI IDs, WMI event IDs, fan/power bounds.
- `src/acpi/mod.rs` — `AcpiBackend` trait + `AtkAcpi` (`\\.\ATKACPI` IOCTL `0x0022240C`, retry loop, support cache, `ATK4001` fallback).
- `src/acpi/wmi_events.rs` — Native COM `root\wmi` `AsusAtkWmiEvent` listener thread.
- `src/worker.rs` — Serialized `HardwareWorker` thread (`mpsc::Receiver<HwCommand>`, `AtomicU64` generation cancellation, `PostMessageW` state notifications).
- `src/features/modes.rs` — Performance modes (`0/1/2`), `PowrProf` overlay/plan, CPU boost AC/DC, ACPI power limits, `FX506HF` best defaults.
- `src/features/battery.rs` — Charge limit (`60–100%`), `charge_full`, battery status IOCTL, `powercfg /batteryreport`.
- `src/features/display.rs` — `QueryDisplayConfig` eDP detection, `60/144Hz/Auto` `ChangeDisplaySettingsExW`, WMI/DXVA brightness, Clamshell lid policy.
- `src/features/nvidia.rs` — `NvmlBackend` trait + dynamic `System32\nvml.dll` loader (`Init`/`Shutdown`/temp/power/VRAM/util/locked clocks/running procs).
- `src/features/gpu.rs` — `Eco`/`Standard`/`Optimized`, CfgMgr32 `D3cold` & problem checks, `Stop GPU Apps`.
- `src/features/keyboard.rs` — TUF ACPI brightness/RGB/power-state flags + idle timeout logic.
- `src/features/sensors.rs` — CPU/GPU temp, CPU/GPU fan RPM (`58/60`), CPU% (`GetSystemTimes`), RAM, battery rate.
- `src/input/mod.rs` — Global hotkeys, Software `Fn-Lock` (`F1–F11`), `SendInput`, WMI Fn-key & `M4` dispatch.
- `src/ui/theme.rs` — Dark/Light theme palette (`RForm.cs` parity) + `AppsUseLightTheme` detection.
- `src/ui/d2d.rs` — Direct2D/DirectWrite renderer, DPI scaling, cubic ease-out `AnimationEngine`.
- `src/ui/widgets.rs` — `Widget` layout/hit-test engine (`Card`, `Button`, `Slider`, `CheckBox`, `ComboBox`, `ColorPicker`, optional `FanChart`).
- `src/ui/tray.rs` — `Shell_NotifyIconW`, dynamic Eco/Standard icon, native `HMENU`, `WM_TASKBARCREATED`.
- `src/ui/main_window.rs` — Main Settings popup card matching `Asus Helper`.
- `src/ui/toast.rs` — Layered translucent fading Toast OSD pill.
- `src/ui/power_window.rs` — Power/GPU tuning window, `FX506HF` Summary Card, Best Defaults, optional Fan Curve chart.
- `src/ui/extra_window.rs` — Extra settings (Keybinds, TUF KB flags/timeouts, ASUS Services, Clamshell, TopMost, ASPM, Hibernate, Clear Cache).
- `src/ui/overlay.rs` & `src/ui/etw_fps.rs` — Layered click-through Hardware Overlay, `OverlayConfig` window, `SetWinEventHook` Z-order keeper, optional ETW `DxgKrnl` FPS + PDH Energy Meter.

---

## Phase 1: Skeleton, CI & Platform Core

### Task 1: Project Skeleton, Static CRT & GitHub Actions CI

**Files:**
- Create: `Cargo.toml`
- Create: `.cargo/config.toml`
- Create: `app.manifest`
- Create: `build.rs`
- Create: `resources/rust_helper.rc`
- Create: `src/main.rs`
- Create: `src/log.rs`
- Create: `.github/workflows/build.yml`
- Create: `.github/workflows/release.yml`

**Interfaces:**
- Produces: `log::write_line(msg: &str)`, `log::snapshot() -> Vec<String>`, `log::clear()`

- [ ] **Step 1: Write failing test for 400-line ring-buffer logger in `src/log.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ring_buffer_caps_at_400_lines_and_clears() {
        let mut buf = RingLog::new(400);
        for i in 0..450 {
            buf.push(&format!("line-{i}"));
        }
        let lines = buf.lines();
        assert_eq!(lines.len(), 400);
        assert!(lines[0].contains("line-50"));
        assert!(lines[399].contains("line-449"));
        buf.clear();
        assert!(buf.lines().is_empty());
    }
}
```

- [ ] **Step 2: Create `Cargo.toml`, `.cargo/config.toml`, `app.manifest`, `build.rs`, `resources/rust_helper.rc`, and minimal `src/main.rs` (`#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`)**
  - Pin exact 3 dependencies (`windows` scoped features, `serde`, `serde_json`), release profile (`opt-level = "z"`, `lto = "fat"`, `codegen-units = 1`, `strip = true`, `panic = "abort"`), and `+crt-static`.
  - Manifest sets `requestedExecutionLevel level="asInvoker"` and `dpiAwareness PerMonitorV2`.
  - Run `cargo test --lib` (verify `log::tests` fails before implementation).

- [ ] **Step 3: Implement `RingLog` and global `log::{write_line, snapshot, clear, set_file_logging}` in `src/log.rs`**
  - Thread-safe `Mutex<RingLog>` (`VecDeque<String>` capacity 400) with timestamp prefix and optional disk append only when `file_log == true`.

- [ ] **Step 4: Create `.github/workflows/build.yml` and `.github/workflows/release.yml`**
  - `windows-latest`, `dtolnay/rust-toolchain@stable` (with `clippy`, `rustfmt`), `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build --release`, artifact upload (`RustHelper.exe`).

- [ ] **Step 5: Verify build & tests**
  - Run: `cargo test` (or push to GitHub Actions if local Rust toolchain absent) — Expected: PASS.
  - Commit: `git init` (if needed) + `git add .` + `git commit -m "chore: scaffold project, CI workflows, and ring-buffer logger"`.

---

### Task 2: Platform RAII Helpers, Atomic `AppConfig`, Startup & Services

**Files:**
- Create: `src/platform/mod.rs`
- Create: `src/platform/win32.rs`
- Create: `src/platform/power_events.rs`
- Create: `src/platform/startup.rs`
- Create: `src/platform/services.rs`
- Create: `src/config.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `log::write_line`
- Produces:
  - `config::AppConfig` (`load`, `get_i64`, `get_str`, `set_i64`, `set_str`, `remove`, `flush`, `apply_fx506hf_defaults`)
  - `platform::win32::{OwnedHandle, trim_working_set, is_elevated, shell_open_de_elevated, try_acquire_single_instance}`
  - `platform::power_events::{PowerWatcher, PowerEvent}`
  - `platform::startup::{is_scheduled, set_scheduled}`
  - `platform::services::{asus_services_running, set_asus_services_enabled}`

- [ ] **Step 1: Write failing tests in `src/config.rs` (covers Review Focus #1)**

```rust
#[test]
fn recovers_valid_keys_from_broken_json_and_strips_trailing_commas() {
    let broken = r#"{ "charge_limit": 80, "gpu_auto": 1, BROKEN_TOKEN "performance_mode": 2, }"#;
    let recovered = AppConfig::parse_lenient_or_recover(broken).unwrap();
    assert_eq!(recovered.get("charge_limit").and_then(|v| v.as_i64()), Some(80));
    assert_eq!(recovered.get("gpu_auto").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(recovered.get("performance_mode").and_then(|v| v.as_i64()), Some(2));
}

#[test]
fn atomic_write_replaces_target_without_leaving_tmp_or_bak() {
    let dir = tempfile_test_dir();
    let cfg_path = dir.join("config.json");
    write_atomic(&cfg_path, r#"{"charge_limit":80}"#).unwrap();
    assert!(cfg_path.exists());
    assert!(!dir.join("config.json.tmp").exists());
    assert!(!dir.join("config.json.bak").exists());
}
```

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test config::tests` — Expected: FAIL (unimplemented).

- [ ] **Step 3: Implement `src/config.rs` and `src/platform/*.rs`**
  - `config.rs`: Reject files/parent dirs with `FILE_ATTRIBUTE_REPARSE_POINT`; validate `Administrators`/`SYSTEM` ownership before reading `%PROGRAMDATA%\RustHelper\config.json` when running as `SYSTEM`; write via `.tmp` + `sync_all()` + `fs::rename`; apply `FX506HF` best defaults (`charge_limit=80`, `gpu_auto=1`, `screen_auto=1`, `auto_boost_0=4`, `auto_boost_1=2`, `auto_boost_2=0`, `gpu_temp_0=83`, `gpu_temp_1=87`, `gpu_temp_2=78`, `gpu_boost_0=15`, `gpu_boost_1=15`, `gpu_boost_2=0`).
  - `platform/win32.rs`: `OwnedHandle` (`Drop` -> `CloseHandle`), `SetProcessWorkingSetSizeEx(-1, -1)` trim, single-instance named mutex `Global\RustHelperMutex` + `Global\RustHelper-Show` / `Global\RustHelper-Exit` events, `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)`.
  - `platform/power_events.rs`: `RegisterPowerSettingNotification` for `GUID_ACDC_POWER_SOURCE`, `GUID_LIDSWITCH_STATE_CHANGE`, `GUID_MONITOR_POWER_ON`, plus `PBT_APMRESUMEAUTOMATIC` handling.
  - `platform/startup.rs`: COM `ITaskService` to register/remove `RustHelper` logon task (`Highest` when elevated, `LUA` otherwise) and `SYSTEM` `"charge"` boot task.
  - `platform/services.rs`: SCM service query & start/stop for `ASUSOptimization`, `ArmouryCrateControlInterface`, `ArmouryCrateService`, `ASUSSmartDisplayControl`.

- [ ] **Step 4: Run tests and verify pass**
  - Run: `cargo test` & `cargo clippy --all-targets -- -D warnings` — Expected: PASS.

- [ ] **Step 5: Commit**
  - `git commit -m "feat: add platform RAII helpers, atomic AppConfig, power events, startup, and service control"`

---

## Phase 2: `\\.\ATKACPI` Engine, Worker Thread & WMI Events

### Task 3: ACPI Constants, Trait & `\\.\ATKACPI` IOCTL Driver

**Files:**
- Create: `src/acpi/constants.rs`
- Create: `src/acpi/mod.rs`

**Interfaces:**
- Consumes: `platform::win32::OwnedHandle`, `log::write_line`
- Produces:
  - `acpi::constants::*` (all `FX506HF` IDs: `PerformanceMode=0x00120075`, `GPUEcoROG=0x00090020`, `BatteryLimit=0x00120057`, `Temp_CPU=0x00120094`, `Temp_GPU=0x00120097`, `CPU_Fan=0x00110013`, `GPU_Fan=0x00110014`, `TUF_KB_BRIGHTNESS=0x00050021`, `TUF_KB=0x00100056`, `TUF_KB2=0x0010005A`, `TUF_KB_STATE=0x00100057`, `PPT_APUA0/A3/C0/C1/C2`, `FX506HF_MAX_TOTAL=90`, etc.)
  - `acpi::AcpiBackend` trait (`device_get`, `device_get_buf`, `device_set`, `device_set_buf`, `is_supported`, `device_init`, `tuf_kb_rgb`, `tuf_kb_brightness`, `tuf_kb_power`)
  - `acpi::AtkAcpi` (`connect_with_retry`, `MockAcpi` in `#[cfg(test)]`)

- [ ] **Step 1: Write failing tests in `src/acpi/mod.rs` (covers Review Focus #2)**

```rust
#[test]
fn builds_dsts_and_devs_ioctl_frames_correctly() {
    let frame = build_acpi_call_buf(DSTS, &0x00090020u32.to_le_bytes());
    assert_eq!(frame.len(), 12);
    assert_eq!(&frame[0..4], &DSTS.to_le_bytes());
    assert_eq!(&frame[4..8], &4u32.to_le_bytes());
    assert_eq!(&frame[8..12], &0x00090020u32.to_le_bytes());
    assert_eq!(decode_dsts_i32(&0x00010001u32.to_le_bytes()), 1);
    assert_eq!(decode_dsts_i32(&0u32.to_le_bytes()), -65536);
}

#[test]
fn tuf_rgb_falls_back_to_tuf_kb2_when_primary_returns_zero() {
    let mock = MockAcpi::with_devs_response(TUF_KB, 0);
    mock.tuf_kb_rgb(1, [255, 16, 32], 0xEB);
    let calls = mock.recorded_devs();
    assert_eq!(calls[0], (TUF_KB, vec![0xB4, 1, 255, 16, 32, 0xEB]));
    assert_eq!(calls[1], (TUF_KB2, vec![0xB3, 1, 255, 16, 32, 0xEB]));
    assert_eq!(calls[2], (TUF_KB2, vec![0xB4, 1, 255, 16, 32, 0xEB]));
}
```

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test acpi::tests` — Expected: FAIL.

- [ ] **Step 3: Implement `src/acpi/constants.rs` and `src/acpi/mod.rs`**
  - Open `\\.\ATKACPI` with up to 3x `1500ms` retry; IOCTL `0x0022240C` guarded by internal `Mutex` so reads/writes never race; cache `is_supported` results in `RwLock<HashMap<u32, bool>>`.

- [ ] **Step 4: Run tests and verify pass**
  - Run: `cargo test` — Expected: PASS.

- [ ] **Step 5: Commit**
  - `git commit -m "feat: add ATKACPI IOCTL backend, FX506HF constants, and unit tests"`

---

### Task 4: Serialized Hardware Worker, WMI Event Listener & `--diag` Probe

**Files:**
- Create: `src/acpi/wmi_events.rs`
- Create: `src/worker.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `acpi::AcpiBackend`
- Produces:
  - `acpi::wmi_events::spawn_wmi_listener(tx: mpsc::Sender<AppEvent>) -> JoinHandle<()>`
  - `worker::{HardwareWorker, HwCommand, UiNotification}` (`send`, `next_generation`, `is_current(gen)`)

- [ ] **Step 1: Write failing test for generation-based command cancellation in `src/worker.rs` (covers Review Focus #3)**

```rust
#[test]
fn newer_mode_command_cancels_pending_generation() {
    let gen = Arc::new(AtomicU64::new(0));
    let g1 = gen.fetch_add(1, Ordering::SeqCst) + 1;
    assert!(is_gen_current(&gen, g1));
    let g2 = gen.fetch_add(1, Ordering::SeqCst) + 1;
    assert!(!is_gen_current(&gen, g1));
    assert!(is_gen_current(&gen, g2));
}
```

- [ ] **Step 2: Run test to verify failure**
  - Run: `cargo test worker::tests` — Expected: FAIL.

- [ ] **Step 3: Implement `src/worker.rs`, `src/acpi/wmi_events.rs`, and `--diag` in `src/main.rs`**
  - `wmi_events.rs`: MTA COM thread subscribing via `IWbemServices::ExecNotificationQueryAsync` on `root\wmi` (`SELECT * FROM AsusAtkWmiEvent`), with optional `ATK4001` IOCTL fallback if WMI unavailable.
  - `--diag` CLI flag prints model name, ACPI connection, Eco flag, CPU/GPU temp & fan RPM, battery limit/status, and fan-curve support to console/clipboard-ready log without mutating state.

- [ ] **Step 4: Run tests and verify pass**
  - Run: `cargo test` & `cargo clippy --all-targets -- -D warnings` — Expected: PASS.

- [ ] **Step 5: Commit**
  - `git commit -m "feat: add serialized HardwareWorker with generation cancel, WMI listener, and --diag"`

---

## Phase 3: Power, Battery & Display Engines

### Task 5: Performance Modes (`PowrProf`, CPU Boost, `FX506HF` Defaults) & Battery Control

**Files:**
- Create: `src/features/mod.rs`
- Create: `src/features/modes.rs`
- Create: `src/features/battery.rs`

**Interfaces:**
- Consumes: `acpi::AcpiBackend`, `config::AppConfig`, `worker::is_gen_current`
- Produces:
  - `features::modes::{apply_performance_mode, set_cpu_boost, get_cpu_boost, set_power_overlay, apply_power_limits, reset_fx506hf_best}`
  - `features::battery::{set_charge_limit, toggle_charge_full, read_battery_status, open_battery_report, BatteryStatus}`

- [ ] **Step 1: Write failing tests in `src/features/modes.rs` and `src/features/battery.rs`**

```rust
#[test]
fn silent_balanced_turbo_map_to_expected_overlay_and_boost_defaults() {
    assert_eq!(default_boost_for_mode(0), 4); // Balanced: Efficient Aggressive
    assert_eq!(default_boost_for_mode(1), 2); // Turbo: Aggressive
    assert_eq!(default_boost_for_mode(2), 0); // Silent: Disabled
}

#[test]
fn charge_limit_snaps_to_supported_fx506hf_steps() {
    assert_eq!(clamp_fx506hf_charge_limit(55), 60);
    assert_eq!(clamp_fx506hf_charge_limit(83), 80);
    assert_eq!(clamp_fx506hf_charge_limit(90), 100);
}
```

- [ ] **Step 2: Run tests to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `modes.rs` & `battery.rs`**
  - `modes.rs`: `PowrProf.dll` (`PowerGetActiveScheme`/`PowerSetActiveScheme`, `PowerSetActiveOverlayScheme`, `PowerWriteACValueIndex`/`PowerWriteDCValueIndex` for `GUID_CPU`/`GUID_BOOST`), ACPI `PerformanceMode`, cancellable settle wait using generation token, plus `PPT_APUA3`/`PPT_APUA0`/`PPT_APUC1` when enabled.
  - `battery.rs`: ACPI `BatteryLimit (0x00120057)`, `charge_full` toggle, `GetSystemPowerStatus` + `IOCTL_BATTERY_QUERY_STATUS` + `BatteryDischarge` fallback, and `powercfg /batteryreport` launcher.

- [ ] **Step 4: Run tests and verify pass** — `cargo test` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add Performance Modes, PowrProf CPU boost, and Battery control"`

---

### Task 6: Display Refresh Rate (`60Hz`/`144Hz`/`Auto`), Brightness & Clamshell Mode

**Files:**
- Create: `src/features/display.rs`
- Create: `src/features/clamshell.rs`

**Interfaces:**
- Consumes: `config::AppConfig`, `acpi::AcpiBackend`
- Produces:
  - `features::display::{find_internal_panel, get_refresh_rate, get_max_refresh_rate, set_refresh_rate, auto_screen, adjust_brightness}`
  - `features::clamshell::{update_lid_action, is_external_display_connected}`

- [ ] **Step 1: Write failing test for AC/DC refresh rate selection & external display detection parsing**

```rust
#[test]
fn auto_screen_selects_max_rate_on_ac_and_min_on_battery() {
    assert_eq!(target_rate_for_power(true, 60, 144), 144);
    assert_eq!(target_rate_for_power(false, 60, 144), 60);
}
```

- [ ] **Step 2: Run test to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `display.rs` & `clamshell.rs`**
  - `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` to locate `DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL` adapter/target name -> `EnumDisplaySettingsExW` + `ChangeDisplaySettingsExW` (60/144Hz); `WmiMonitorBrightnessMethods` / DXVA `SetMonitorBrightness` helper for `Fn` brightness fallback; `PowrProf` `GUID_LIDACTION` update when `toggle_clamshell_mode` is enabled and external display is connected.

- [ ] **Step 4: Run tests and verify pass** — `cargo test` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add internal panel refresh switching, brightness, and clamshell control"`

---

## Phase 4: GPU & TUF Keyboard Engines

### Task 7: Dynamic `nvml.dll` FFI, `D3cold` Guard & GPU Mode Control

**Files:**
- Create: `src/features/nvidia.rs`
- Create: `src/features/gpu.rs`

**Interfaces:**
- Consumes: `acpi::AcpiBackend`, `config::AppConfig`
- Produces:
  - `features::nvidia::{NvmlBackend, SystemNvml, NvmlSnapshot}` (`try_load`, `shutdown`, `snapshot`, `set_locked_clocks`, `running_gpu_pids`)
  - `features::gpu::{GpuController, GpuMode, DgpuPowerState, set_gpu_mode, auto_gpu_mode, stop_gpu_apps, apply_gpu_limits}`

- [ ] **Step 1: Write failing tests in `src/features/gpu.rs` (covers Review Focus #4)**

```rust
#[test]
fn d3cold_or_eco_skips_nvml_and_uses_ec_temp_fallback() {
    let mock_nvml = MockNvml::new_counting();
    let state = GpuController::read_gpu_telemetry(GpuMode::Eco, DgpuPowerState::D3Cold, &mock_nvml, 49);
    assert_eq!(mock_nvml.call_count(), 0);
    assert_eq!(state.temp_c, Some(49));
}

#[test]
fn optimized_mode_maps_ac_to_standard_and_dc_to_eco() {
    assert_eq!(auto_gpu_target(true), GpuMode::Standard);
    assert_eq!(auto_gpu_target(false), GpuMode::Eco);
}
```

- [ ] **Step 2: Run tests to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `nvidia.rs` & `gpu.rs`**
  - `nvidia.rs`: Trusted `LoadLibraryExW` from `System32\nvml.dll` (or `%ProgramFiles%\NVIDIA Corporation\NVSMI\nvml.dll`); binds `nvmlInit_v2`, `nvmlShutdown`, `nvmlDeviceGetHandleByIndex_v2`, `nvmlDeviceGetTemperature`, `nvmlDeviceGetPowerUsage`, `nvmlDeviceGetMemoryInfo`, `nvmlDeviceGetUtilizationRates`, `nvmlDeviceSetGpuLockedClocks`, `nvmlDeviceResetGpuLockedClocks`, `nvmlDeviceGetGraphicsRunningProcesses_v3`.
  - `gpu.rs`: Checks `CM_Get_Device_ID_ListW` (`PCI\VEN_10DE`) + `DEVPKEY_Device_PowerData` (`D3cold`/`D0`) + `DN_HAS_PROBLEM`; shuts down NVML before setting `GPUEco = 1`; applies `PPT_GPUC2` (`75–87°C`) and `PPT_GPUC0` (`0–15W`); terminates active GPU apps via `nvmlDeviceGetGraphicsRunningProcesses_v3` + Restart Manager / module inspection fallback.

- [ ] **Step 4: Run tests and verify pass** — `cargo test` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add D3cold-safe dynamic nvml.dll FFI and GPU Eco/Standard/Optimized controller"`

---

### Task 8: TUF Keyboard RGB/Brightness/Timeout & On-Demand Sensors

**Files:**
- Create: `src/features/keyboard.rs`
- Create: `src/features/sensors.rs`

**Interfaces:**
- Consumes: `acpi::AcpiBackend`, `features::gpu::GpuController`
- Produces:
  - `features::keyboard::{AuraMode, AuraSpeed, set_brightness, cycle_brightness, apply_rgb, apply_power_flags, tick_idle_timeout}`
  - `features::sensors::{SensorSample, read_sensors, format_fan_speed}`

- [ ] **Step 1: Write failing tests for fan RPM formatting (`FX506HF` `[58, 60]`) & KB timeout logic**

```rust
#[test]
fn formats_fx506hf_fan_rpm_and_percent_correctly() {
    assert_eq!(format_fan_speed(30, 58, true), Some("3000 RPM".to_string()));
    assert_eq!(format_fan_speed(29, 58, false), Some("50%".to_string()));
    assert_eq!(format_fan_speed(-1, 58, true), None);
}
```

- [ ] **Step 2: Run test to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `keyboard.rs` & `sensors.rs`**
  - `keyboard.rs`: Pure ACPI `TUF_KB_BRIGHTNESS`, `TUF_KB`/`TUF_KB2` (`[0xB4, mode, R, G, B, speed]`), `TUF_KB_STATE`, and `GetLastInputInfo` idle check (active only when `kb_timeout > 0`).
  - `sensors.rs`: `CPU_Fan`/`GPU_Fan`, `Temp_CPU`/`Temp_GPU` (or NVML temp when awake), `GetSystemTimes` CPU%, `GlobalMemoryStatusEx` RAM, battery rate.

- [ ] **Step 4: Run tests and verify pass** — `cargo test` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add TUF ACPI keyboard lighting and on-demand sensor telemetry"`

---

## Phase 5: Direct2D Engine, Tray Icon, Main Popup Card & Toast OSD

### Task 9: Theme, Direct2D/DirectWrite Renderer, Animation Engine & Retained Widgets

**Files:**
- Create: `src/ui/mod.rs`
- Create: `src/ui/theme.rs`
- Create: `src/ui/d2d.rs`
- Create: `src/ui/widgets.rs`

**Interfaces:**
- Consumes: `config::AppConfig`
- Produces:
  - `ui::theme::{Theme, current_theme}` (`colorEco/Standard/Turbo/Custom`, dark/light `formBack`, `cardBack`, `foreMain`, `borderMain`)
  - `ui::d2d::{D2dCanvas, AnimationEngine}` (`animate_to`, `step(now_ms) -> bool`)
  - `ui::widgets::{WidgetTree, WidgetId, WidgetEvent, SliderSpec}` (`layout`, `hit_test`, `snap_value`, `draw`)

- [ ] **Step 1: Write failing tests in `src/ui/widgets.rs` and `src/ui/d2d.rs` (covers Review Focus #5)**

```rust
#[test]
fn battery_slider_snaps_to_fx506hf_steps_and_hit_tests_match_layout() {
    let steps = [60, 65, 70, 75, 80, 100];
    assert_eq!(snap_to_steps(78, &steps), 80);
    assert_eq!(snap_to_steps(91, &steps), 100);
    let rect = RectF { left: 20.0, top: 40.0, right: 220.0, bottom: 72.0 };
    assert!(rect.contains(100.0, 55.0));
    assert!(!rect.contains(10.0, 55.0));
}

#[test]
fn animation_engine_completes_and_reports_idle() {
    let mut anim = AnimationEngine::new();
    anim.start("hover", 0.0, 1.0, 180, 1000);
    assert!(anim.step(1090));
    assert!(!anim.step(1200));
    assert_eq!(anim.value("hover"), 1.0);
}
```

- [ ] **Step 2: Run tests to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `theme.rs`, `d2d.rs`, `widgets.rs`**
  - DPI-aware Direct2D `ID2D1HwndRenderTarget` + DirectWrite text formats, cubic ease-out `AnimationEngine` (returns `false` when settled so caller calls `KillTimer`), and retained widgets (`Card`, `Button`, `BadgeButton`, `Slider`, `CheckBox`, `ComboBox` via native `HMENU`, `ColorPicker`).

- [ ] **Step 4: Run tests and verify pass** — `cargo test` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add Direct2D theme, on-demand 60fps animation engine, and retained widgets"`

---

### Task 10: Tray Icon, Main Popup Card, Toast OSD & Window/Memory Lifecycle

**Files:**
- Create: `src/ui/tray.rs`
- Create: `src/ui/main_window.rs`
- Create: `src/ui/toast.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `ui::{theme, d2d, widgets}`, `worker::HardwareWorker`, `features::sensors`
- Produces:
  - `ui::tray::TrayController` (`Shell_NotifyIconW`, `WM_TASKBARCREATED`, Eco/Standard icon update, native context menu)
  - `ui::main_window::MainWindow` (Perf, GPU, Screen, Keyboard, Battery cards + Footer; starts/stops `1000ms` sensor timer & calls `trim_working_set` on hide)
  - `ui::toast::ToastWindow` (layered translucent OSD pill with 1.5s fade-out)

- [ ] **Step 1: Write test for tray popup anchor positioning above taskbar without clipping screen bounds**

```rust
#[test]
fn tray_popup_clamps_inside_work_area() {
    let work = RectI { left: 0, top: 0, right: 1920, bottom: 1032 };
    let (x, y) = compute_popup_origin(work, 420, 620, 12);
    assert_eq!(x, 1920 - 420 - 12);
    assert_eq!(y, 1032 - 620 - 12);
}
```

- [ ] **Step 2: Run test to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `tray.rs`, `main_window.rs`, `toast.rs`, and wire the `GetMessageW` event loop in `src/main.rs`**

- [ ] **Step 4: Verify compilation & tests** — `cargo test` & `cargo clippy --all-targets -- -D warnings` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add tray icon, Direct2D Main Popup Card, Toast OSD, and main event loop"`

---

## Phase 6: Power Window, Extra Window & Software `Fn-Lock`

### Task 11: Power / GPU Tuning Window (`FX506HF` Summary Card + Best Defaults)

**Files:**
- Create: `src/ui/power_window.rs`
- Modify: `src/ui/widgets.rs` (add compact optional 8-point `FanChart` widget if `DevsCPUFanCurve` supported)
- Modify: `src/ui/main_window.rs`

**Interfaces:**
- Consumes: `features::modes`, `features::gpu`, `ui::{d2d, widgets}`
- Produces: `ui::power_window::PowerWindow` (`Mode` selector, Windows Power Mode combo, CPU Boost combo, GPU Thermal Target / Dynamic Boost / Max Clock Limit sliders, `FX506HF` Summary Card, "Best Defaults" reset, optional Fan Curve chart if supported by BIOS).

- [ ] **Step 1: Write test for `FX506HF` summary text formatting & GPU slider clamping (`75..=87°C`, `0..=15W`, `400..=3000 MHz`)**

- [ ] **Step 2: Run test to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `src/ui/power_window.rs` and connect `Power` button from `MainWindow`**

- [ ] **Step 4: Verify compilation & tests** — `cargo test` & `cargo clippy --all-targets -- -D warnings` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add FX506HF Power and GPU tuning window with Best Defaults"`

---

### Task 12: Extra Window, Global Hotkeys & Software `Fn-Lock`

**Files:**
- Create: `src/input/mod.rs`
- Create: `src/ui/extra_window.rs`
- Modify: `src/ui/main_window.rs`

**Interfaces:**
- Consumes: `acpi::wmi_events`, `platform::{services, startup, win32}`, `features::{keyboard, clamshell, display}`, `ui::{d2d, widgets}`
- Produces:
  - `input::InputManager` (`register_hotkeys`, `handle_hotkey`, `handle_wmi_event`, `toggle_fn_lock`)
  - `ui::extra_window::ExtraWindow` (Keybinds, TUF KB Awake/Sleep/Boot flags & timeouts, Animation Speed, ASUS Services Start/Stop, Clamshell, TopMost, Kill GPU Apps on Eco, Disable PCIe ASPM, Standby Networking, Hibernate After, Clear Cache)

- [ ] **Step 1: Write failing tests in `src/input/mod.rs` for WMI event code mapping (`174/153` Mode, `56` M4, `178/179` Aura, `197/196` KB Backlight, `16/32` Brightness, `78` Fn-Lock) & custom hex keybind parsing**

- [ ] **Step 2: Run tests to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `src/input/mod.rs` & `src/ui/extra_window.rs`**

- [ ] **Step 4: Verify compilation & tests** — `cargo test` & `cargo clippy --all-targets -- -D warnings` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add Extra settings window, ASUS Services control, and Software Fn-Lock"`

---

## Phase 7: In-Game Hardware Overlay & ETW FPS Monitor

### Task 13: Layered Click-Through Overlay, `OverlayConfig` & Z-Order Hook

**Files:**
- Create: `src/ui/overlay.rs`
- Modify: `src/ui/main_window.rs`

**Interfaces:**
- Consumes: `ui::{d2d, theme}`, `features::sensors`
- Produces: `ui::overlay::{HardwareOverlay, OverlayConfigWindow, OverlayPreset}` (`Light`/`Default`/`Full`/`Complete`, `Ctrl+Shift+Alt+O` toggle, Drag/Wheel scale, `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` Z-order keeper).

- [ ] **Step 1: Write test for `OverlayPreset` metric visibility flags & alpha/scale clamping (`50..=200%`, `30..=255`)**

- [ ] **Step 2: Run test to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `HardwareOverlay` (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE`) & `OverlayConfigWindow`**

- [ ] **Step 4: Verify compilation & tests** — `cargo test` & `cargo clippy --all-targets -- -D warnings` — Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add click-through Direct2D Hardware Overlay and OverlayConfig window"`

---

### Task 14: On-Demand ETW `DxgKrnl` FPS Monitor & Optional PDH Energy Meter

**Files:**
- Create: `src/ui/etw_fps.rs`
- Modify: `src/ui/overlay.rs`

**Interfaces:**
- Consumes: `features::sensors`, `platform::win32::is_elevated`
- Produces: `ui::etw_fps::{EtwFpsMonitor, read_pdh_cpu_watts}` (starts ETW session *only* when Overlay + FPS enabled; stops cleanly on toggle off or exit; gracefully returns `None` if un-elevated or PDH `"Energy Meter"` absent).

- [ ] **Step 1: Write failing test for sliding 1-second FPS & 1% low frame-time calculation**

```rust
#[test]
fn computes_fps_and_one_percent_low_from_present_timestamps() {
    let mut calc = FpsCalculator::new();
    for i in 0..100 {
        calc.record_present_ns(i * 10_000_000); // 100 Hz = 10ms intervals
    }
    let stats = calc.snapshot_at_ns(1_000_000_000);
    assert!((stats.fps - 100.0).abs() < 2.0);
    assert!(stats.one_percent_low_fps > 95.0);
}
```

- [ ] **Step 2: Run test to verify failure** — Expected: FAIL.

- [ ] **Step 3: Implement `src/ui/etw_fps.rs` (`StartTraceW`/`OpenTraceW`/`ProcessTrace` on `DxgKrnl` provider + PDH query) and integrate into `HardwareOverlay`**

- [ ] **Step 4: Full final verification**
  - Run: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build --release` — Expected: ALL PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat: add on-demand ETW FPS monitor and optional PDH CPU wattage"`

---

## Self-Review Checklist

- **Spec Coverage:** Every spec item (minimal 3-crate `Cargo.toml`, static CRT, `asInvoker` + `SYSTEM` `"charge"`, `\\.\ATKACPI` + WMI, `FX506HF` Modes/GPU/Display/Battery/TUF RGB/Clamshell/Sensors, Direct2D + on-demand 60fps animation engine, Tray/Main/Power/Extra/Toast/Overlay/ETW, GitHub Actions CI/Release, and all 6 Section 7 mitigations) maps directly to Tasks 1–14.
- **Type Consistency:** `AcpiBackend`, `NvmlBackend`, `HardwareWorker`, `AppConfig`, `D2dCanvas`/`AnimationEngine`, and `WidgetTree` signatures match cleanly across dependent tasks.
- **Review Focus:** All 5 high-risk failure modes have explicit unit tests in Tasks 2, 3, 4, 7, and 9.
