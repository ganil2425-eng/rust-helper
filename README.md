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
  - `src/features/battery.rs`: Charge limit (`60–100%`, default `80%`), temporary 100% toggle, `GetSystemPowerStatus` + ACPI discharge rate, `powercfg /batteryreport`, `"charge"` boot task mode
  - `src/features/display.rs` & `src/features/clamshell.rs`: `QueryDisplayConfig` eDP internal panel detection, `60/144Hz/Auto` refresh switching, PDH `\_TZ.THRM` CPU temperature fallback, and Clamshell lid policy
- [x] **Phase 4 — D3cold-Safe GPU Control (`Eco/Standard/Optimized`) & TUF ACPI RGB**
  - `src/features/nvidia.rs`: Trusted `System32\nvml.dll` dynamic FFI (`temp`, `power`, `VRAM`, `utilization`, `locked clocks`, `running PIDs`) with clean handle shutdown
  - `src/features/gpu.rs`: `Eco`/`Standard`/`Optimized`, CfgMgr32 `DEVPKEY_Device_PowerData` `D3cold` guard (zero idle GPU wakeups!), driver error check, `Stop GPU Apps`
  - `src/features/keyboard.rs` & `src/features/sensors.rs`: TUF ACPI RGB/Brightness/Power flags, `GetLastInputInfo` idle timeout, `GetSystemTimes` CPU%, `GlobalMemoryStatusEx` RAM%, fan RPM formatter (`58/60`)
- [x] **Phase 5 — Tray Icon, Direct2D Main Popup Card & Toast OSD**
  - `src/ui/theme.rs` & `src/ui/d2d.rs`: Dark/Light theme (`AppsUseLightTheme` auto-detect), single-brush Direct2D/DirectWrite renderer, on-demand 60fps cubic ease-out `AnimationEngine` (0% CPU when idle)
  - `src/ui/widgets.rs`: Single-source DPI-scaled layout & hit-testing, battery slider snapping (`60/65/70/75/80/100`)
  - `src/ui/tray.rs` & `src/ui/toast.rs`: `Shell_NotifyIconW` tray icon (`RH`), `WM_TASKBARCREATED` recovery, native `HMENU` context menu, translucent fading Toast OSD pill
  - `src/ui/main_window.rs`: `Asus Helper`-style FX506HF Main Popup Card (CPU/GPU % telemetry, Performance Mode, 3-button GPU Mode, 60/144Hz Screen, TUF Keyboard with `ChooseColorW` RGB picker + Aura Speed + `Off/Low/Med/High` brightness, Battery Slider, Startup with Task Scheduler + `HKCU\Run` fallback, Overlay, Quit — no Updates), on-demand 1000ms sensor timer + working-set trim on hide
- [ ] **Phase 6 — Power/GPU Tuning Window, Extra Window & Software `Fn-Lock`**
- [ ] **Phase 7 — Click-Through Hardware Overlay & On-Demand ETW FPS**

---

## Build on GitHub Actions

This repository compiles automatically on `windows-latest` (`x86_64-pc-windows-msvc`) via `.github/workflows/build.yml`:
1. `cargo fmt --all -- --check`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test --all-targets`
4. `cargo build --release` → uploads `RustHelper-win-x64` (`RustHelper.exe`) artifact.
