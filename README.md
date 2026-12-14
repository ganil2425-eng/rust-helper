# Rust Helper (`FX506HF`)

A lightweight, pure-Rust, zero-runtime-dependency control tool for **ASUS TUF Gaming F15 (`FX506HF` — Intel Core i5-11400H + NVIDIA GeForce RTX 2050 70W)**, inspired by `Asus Helper` (`G-Helper`).

> **Why Pure Rust?**  
> Compiles to a single standalone native `x64` executable (`RustHelper.exe`) with static MSVC CRT — no `.NET Desktop Runtime`, no `WebView2`, no background runtime bloat, 0% idle CPU, and minimal RAM usage.

---

## Architecture & Design

- **Design Spec:** [docs/superpowers/specs/2026-12-14-rust-helper-design.md](docs/superpowers/specs/2026-12-14-rust-helper-design.md)
- **Implementation Plan:** [docs/superpowers/plans/2026-12-14-rust-helper.md](docs/superpowers/plans/2026-12-14-rust-helper.md)
- **Dependencies:** Strictly limited to `windows`, `serde`, and `serde_json` (plus dynamic `System32\nvml.dll` loaded only when the RTX 2050 is awake).
- **ACPI Interface:** Uses Windows' signed `\\.\ATKACPI` driver (no custom kernel drivers; anti-cheat safe).

---

## Step-by-Step Build Progress

- [x] **Phase 1 — Skeleton, CI & Platform Core**
  - Minimal `Cargo.toml` + static CRT (`+crt-static`) + `PerMonitorV2` `asInvoker` manifest + embedded icon
  - GitHub Actions CI ([build.yml](.github/workflows/build.yml)) & Release ([release.yml](.github/workflows/release.yml))
  - Hardened ring-buffer logger (`src/log.rs`): 30 pinned startup lines + 400-line rolling buffer + 512 KB cap if `file_log` enabled
  - Atomic `AppConfig` (`src/config.rs`): symlink/reparse-point rejection, lenient JSON recovery, `.tmp` atomic replace, `FX506HF` defaults, `ProgramData` admin-ACL mirror
  - Win32 RAII helpers, single-instance lock, power/lid event decoder, Task Scheduler COM startup, ASUS service SCM helpers
- [x] **Phase 2 — `\\.\ATKACPI` IOCTL, Hardware Worker & WMI Events**
  - `src/acpi/constants.rs` & `src/acpi/mod.rs`: Safe `\\.\ATKACPI` IOCTL `0x0022240C` (`DSTS`/`DEVS`/`INIT`), 3x retry, `support_cache`, TUF RGB & battery discharge decoders, trait-based `MockAcpi` tests
  - `src/acpi/wmi_events.rs`: Zero-polling COM `root\wmi` `AsusAtkWmiEvent` listener thread
  - `src/worker.rs`: Serialized `HardwareWorker` with `AtomicU64` generation-token cancellation (rapid mode switches cancel stale delays)
  - `RustHelper.exe --diag`: Safe read-only CLI probe for `FX506HF` temps, fan RPM, Eco flag, battery limit, and fan-curve support
- [x] **Phase 3 — Performance Modes, Battery Limit & Display Refresh (`60/144Hz`)**
  - `src/features/modes.rs`: ACPI Performance Mode (`Silent`/`Balanced`/`Turbo`), `PowrProf` Windows Power Overlay/Plan, i5-11400H CPU Boost (`AC`/`DC`), GPU Thermal Target (`75–87°C`) & Dynamic Boost (`0–15W`), cancellable mode transitions
  - `src/features/battery.rs`: Charge limit (`60–100%`, default `80%`), temporary 100% toggle, `GetSystemPowerStatus` + ACPI & `IOCTL_BATTERY_QUERY_STATUS` native charge/discharge watts, `powercfg /batteryreport`, `"charge"` boot task mode
  - `src/features/display.rs` & `src/features/clamshell.rs`: `QueryDisplayConfig` eDP internal panel detection, `60/144Hz/Auto` refresh switching, PDH `\_TZ.THRM` CPU temperature fallback, and Clamshell lid policy
- [x] **Phase 4 — D3cold-Safe GPU Control (`Eco/Standard/Optimized`) & TUF ACPI RGB**
  - `src/features/nvidia.rs`: Trusted `System32\nvml.dll` dynamic FFI (`temp`, `power`, `VRAM`, `utilization`, `locked clocks`, `running PIDs`) with clean handle shutdown
  - `src/features/gpu.rs`: `Eco`/`Standard`/`Optimized`, CfgMgr32 `DEVPKEY_Device_PowerData` `D3cold` guard (zero idle GPU wakeups!), driver error check, `Stop GPU Apps`
  - `src/features/keyboard.rs` & `src/features/sensors.rs`: TUF ACPI RGB/Brightness/Power flags, `GetLastInputInfo` idle timeout, `GetSystemTimes` CPU%, `GlobalMemoryStatusEx` RAM%, fan RPM formatter (`58/60`)
- [x] **Phase 5 — Tray Icon, Direct2D Main Popup Card & Toast OSD**
  - `src/ui/theme.rs` & `src/ui/d2d.rs`: Dark/Light theme (`AppsUseLightTheme` auto-detect), single-brush Direct2D/DirectWrite renderer, on-demand 60fps cubic ease-out `AnimationEngine` (0% CPU when idle)
  - `src/ui/widgets.rs`: Single-source DPI-scaled layout & hit-testing, battery (`60/65/70/75/80/100`) & backlight (`0–3`) slider snapping
  - `src/ui/tray.rs`, `src/ui/toast.rs` & `src/ui/color_picker.rs`: `Shell_NotifyIconW` tray icon (`RH`) with live hover telemetry tooltip & `Show CPU / GPU Usage (%)` toggle, `WM_TASKBARCREATED` recovery, translucent fading Toast OSD, and native Direct2D Dark Mode RGB Color Picker with live keyboard preview
  - `src/ui/main_window.rs`: `Asus Helper`-style FX506HF Main Popup Card (CPU/GPU % telemetry + toggle, Performance Mode, 3-button GPU Mode, 60/144Hz Screen, TUF Keyboard with Dark RGB picker + Aura Speed + `0–3` Brightness Slider, Battery Slider + live Charging/Discharging watts, Startup with Task Scheduler + `HKCU\Run` fallback, Overlay, Quit — no Updates), `IDC_ARROW`/`IDC_HAND` cursors, on-demand 1000ms sensor timer + working-set trim on hide
- [x] **Phase 6 — Power/GPU Tuning Window, Extra Window & Software `Fn-Lock`**
  - [x] `src/ui/power_window.rs`: `FX506HF` 2-tab (`CPU` + `GPU`) Tuning Window (`Silent/Balanced/Turbo` profiles, `Windows Power Mode`, 7-mode `CPU Boost`, `FX506HF Tuned` summary card, RTX 2050 Thermal Target `75–87°C` & Dynamic Boost `0–15W` sliders, D3cold-safe Core Clock Lock, `Apply Best Defaults` — no Fan Curve)
  - [x] `src/ui/extra_window.rs` & `src/input/mod.rs`: `FN+F2/F3/F4/C/V/NmEnt` keybinds, Keyboard Backlight Awake/Sleep/Boot + idle timeouts, ASPM/Standby/Hibernate/Clamshell/ASUS Services Start-Stop, Software `FN-Lock` & WMI hotkeys, plus `--services-stop` / `--services-start` & GPU PPT `--diag` checks
- [x] **Phase 7 — Click-Through Hardware Overlay, Overlay Settings & On-Demand ETW FPS**
  - [x] `src/ui/etw_fps.rs`: On-demand `Microsoft-Windows-DxgKrnl` real-time ETW FPS counter (`QPC` rolling 1-second frame rate, zero overhead when closed, graceful fallback when non-admin)
  - [x] `src/ui/overlay.rs` & `src/ui/overlay_config.rs`: G-Helper style `Overlay Settings` drawer (`Enable`, `Only in Games`, `Light / Default / Full / Complete` modes, 10 block visibility toggles, `Size` & `Opacity` sliders, Dark RGB CPU/GPU color pickers, `Reset`) + click-through `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE` floating Direct2D HUD (`Ctrl+Shift+O`, `Ctrl+Shift+Drag`, `Ctrl+Shift+Wheel`)

---

## Build on GitHub Actions

This repository compiles automatically on `windows-latest` (`x86_64-pc-windows-msvc`) via `.github/workflows/build.yml`:
1. `cargo fmt --all -- --check`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test --all-targets`
4. `cargo build --release` → uploads `RustHelper-win-x64` (`RustHelper.exe`) artifact.
