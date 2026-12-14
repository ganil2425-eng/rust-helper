# Rust Helper — Architecture & Design Document (`FX506HF`)

**Date:** 2026-12-14  
**Target Hardware:** ASUS TUF Gaming F15 (`FX506HF` — Intel Core i5-11400H + NVIDIA GeForce RTX 2050 70W, 144Hz/60Hz eDP Display, TUF ACPI RGB Keyboard, CPU + GPU Dual Fans)  
**Target OS:** Windows 10 / Windows 11 (`x86_64-pc-windows-msvc`)  
**Workspace:** `C:\Users\ganil\Downloads\Rust Helper`

---

## 1. Intent & Why

Build a pure-Rust, single-executable (`RustHelper.exe`) replacement for `Asus Helper` specifically tuned for **ASUS TUF F15 (`FX506HF`)**:
- Matches `Asus Helper`'s clean card-based UI and laptop-specific hardware controls.
- **Zero external runtime dependencies:** No `.NET Desktop Runtime`, no `WebView2`, no `Qt`/`GTK`, and static MSVC CRT (`+crt-static`) so it runs standalone on any Windows 10/11 PC.
- **Ultra-lightweight & smooth:** Target **< 8 MB RAM** idle in tray (**< 18 MB** UI open), **0.0% idle CPU**, **zero idle dGPU wakeups**, silky-smooth UI animations, and stutter-free CPU/GPU/Light mode switching.
- Built **step by step** with every module's logic explained before coding, compiled cleanly on **GitHub Actions**.

---

## 2. Minimal Dependency Strategy (Why Each Crate Exists & What We Gain)

Most Rust desktop apps pull 50–150+ crates (`egui`, `winit`, `tray-icon`, `wmi`, `sysinfo`, `tokio`, `reqwest`). We deliberately restrict `Cargo.toml` to **just 3 crates** (`windows`, `serde`, `serde_json`):

| Choice | Why We Use It (Karan) | What We Gain (Kya Hasil Hoga) |
|---|---|---|
| **`windows` crate** (strictly scoped features only) | Official Microsoft Win32/COM/Direct2D/PowrProf/SetupAPI/ETW bindings directly over Windows built-in DLLs. Replaces `winit`, `tray-icon`, `winreg`, `wmi`, `sysinfo`, `tokio` timers. | Smallest binary (~1.5–3 MB), lowest RAM (~4–8 MB tray), native 0%-CPU `GetMessageW` sleep loop, zero extra abstraction bugs. |
| **`serde` + `serde_json`** | Safe, zero-guesswork serialization & deserialization of `config.json` (plus lenient key recovery if file is corrupted). | Prevents hand-rolled JSON escaping/parsing bugs, tiny compile footprint, clean config compatibility. |
| **Dynamic `System32` FFI for `nvml.dll`** (NO Rust NVML crate) | Loaded dynamically via `LoadLibraryExW` *only* when RTX 2050 is awake (never in Eco/D3cold). | Zero runtime crash if NVIDIA driver updates/missing, **zero idle GPU wakeups**, no `nvidia-smi.exe` subprocess lag. |
| **No `tokio` / async runtime** | Standard OS `std::thread` + `std::sync::mpsc` + Win32 `PostMessageW`. | Saves ~500 KB–1 MB binary + thread-pool RAM overhead; deterministic blocking waits with 0% CPU. |
| **No `WebView2` / `egui` / `Slint`** | Direct2D (`ID2D1HwndRenderTarget`) + DirectWrite renders directly to Win32 HWND. | No 40–150 MB RAM tax, no Edge WebView2 dependency, no GPU context waking the RTX 2050. |

---

## 3. Architectural Calls Made (Please Review)

1. **Privilege Model *(Our Call)*:** `asInvoker` manifest (starts smoothly with no UAC popup on every click). When "Run on Startup" is enabled, registers an elevated Windows Task Scheduler task (`RustHelper`) if admin is granted; includes `%PROGRAMDATA%\RustHelper\config.json` admin-ACL-verified mirror for `SYSTEM` `"charge"` boot tasks and token de-elevation when launching user apps from an elevated instance.
   - *Why & Gain:* Smooth daily startup without UAC annoyance while still supporting full admin features (service stop, ETW FPS, clock lock).
2. **Scope vs. `Asus Helper` *(Our Call)*:**
   - **Included:** Main Popup Card, Power Window, Extra Window, Toast OSD, In-Game Hardware Overlay + `OverlayConfig` (final phase), `ASUS Services` Start/Stop, `Hibernate After`, `Disable Standby Networking`, `TopMost`, `Clear Cache`, Keyboard timeouts & power flags, Keybinds, Software `Fn-Lock` (`F1–F11`) + WMI `AsusAtkWmiEvent` handler (so Fn keys still work even if `ASUSOptimization` service is stopped).
   - **Excluded (Dropped for Lightness & Stability):**
     - `Updates` window (drops WinHTTP networking + ROG HTML/JSON scraping — keeps binary pure-offline and lean).
     - `Debug ACPI Scan/Send` dev tool (unused in daily laptop management).
     - Private undocumented `nvapi64.dll` ordinals & `nvidia-smi.exe` spawns (replaced by documented `nvml.dll` + ASUS ACPI `PPT_GPUC2`/`PPT_GPUC0`, eliminating fragile driver-version breaks; stock RTX 2050 clocks are already recommended by `Asus Helper`'s `FX506HF` best defaults).
     - All non-`FX506HF` hardware paths: MUX/Ultimate, XG Mobile, AMD/Ryzen/SMU, ROG HID `0xFF31` (`KeyboardListener`/`Aura` USB/`MKey`), Audio Visualizer (`NAudio`/`FFT`), Mid Fan, MiniLED, Overdrive, ELMB, HDR ACPI, Dynamic Lighting, Ambient Light, NumberPad, Camera Shutter, `PawnIO`/IntelMSR, and 24-language `.resx` bundles.
3. **Power Window & Fan Curves *(Our Call)*:** Build the clean `FX506HF` Power layout (Mode selector, Windows Power Mode, CPU Boost, GPU Thermal Target/Dynamic Boost/Clock Ceiling, `FX506HF` Summary Card, "Apply Best Defaults"). Probe `DevsCPUFanCurve` once at startup — show the 8-point interactive fan chart *only* if `FX506HF` BIOS reports support, otherwise keep the clean "Power" layout (`ApplyFanCurveVisibility(false)`).
4. **Config Isolation *(Our Call)*:** Store settings separately at `%APPDATA%\RustHelper\config.json` (plus portable `config.json` beside `.exe` if present).
   - *Why & Gain:* You can run/test `Rust Helper` safely alongside `Asus Helper` without overwriting each other's settings or scheduled tasks.
5. **Overlay CPU Wattage *(Our Call)*:** Read optional Windows PDH `"Energy Meter"` (`RAPL_Package0_PKG`) only when the Overlay Power block is enabled; if absent on i5-11400H, hide CPU wattage gracefully rather than loading `PawnIO` kernel drivers.

---

## 4. System Architecture & Smoothness Design

### 4.1 Threading & Zero-Stutter Switching Model
```text
+------------------------------------------------------------------------+
| Thread 1: UI / Message Thread (Win32 GetMessageW — 0% CPU when idle)   |
|  - Tray Icon (Shell_NotifyIconW) + Context Menu + WM_TASKBARCREATED    |
|  - Power/Lid/Resume/Display notifications (WM_POWERBROADCAST)          |
|  - Direct2D UI (Main Card, Power, Extra, Toast, OverlayConfig, Overlay)|
|  - On-demand 60fps Animation Timer (runs ONLY during 150-250ms anims!) |
|  - Optimistic UI update + async dispatch -> Hardware Worker            |
+------------------------------------------------------------------------+
              | HwCommand (mpsc)                    ^ PostMessageW(WM_APP)
              v                                     |
+------------------------------------------------------------------------+
| Thread 2: Hardware Worker (Serialized ACPI/Power/GPU/Display/KB)       |
|  - Owns \\.\ATKACPI handle (single-writer -> zero race conditions)     |
|  - Generation counter (AtomicU64) cancels stale rapid clicks           |
|  - Runs PowrProf, SetupAPI, NVML, Display, ACPI off the UI thread      |
+------------------------------------------------------------------------+

+------------------------------------------------------------------------+
| Event-Driven Listeners (0% CPU until OS/Hardware triggers them)        |
|  - WMI Event Thread: root\wmi AsusAtkWmiEvent (Fn keys / M4 / Lid)     |
|  - Sensor Timer (1000ms): runs ONLY while Main/Power/Overlay visible   |
|  - KB Timeout Timer: runs ONLY if kb_timeout > 0                       |
|  - ETW DXGI FPS Thread: runs ONLY when Overlay + FPS block active      |
+------------------------------------------------------------------------+
```

### 4.2 How Smoothness Is Achieved (Reason & Result)
1. **Smooth UI Animations (Without Burning CPU):**
   - When you hover a button, drag the Battery slider, switch cards, or pop up a Toast OSD, a `16ms` (~60Hz) `SetTimer` animates color/position/opacity using cubic ease-out (`150ms–200ms`).
   - The instant all active animations finish (`t >= 1.0`), `KillTimer` stops the timer -> **0% CPU** at rest!
2. **Smooth Mode / GPU / Light Switching (No UI Freeze):**
   - Clicking `Eco` / `Standard`, `Silent` / `Balanced` / `Turbo`, or dragging RGB/brightness updates the UI immediately at 60fps while sending the command over `mpsc` to the Hardware Worker.
   - Rapid clicks increment an `AtomicU64` generation token: if you click `Silent -> Balanced -> Turbo` quickly, `Silent` and `Balanced` settle delays abort immediately so only `Turbo` applies cleanly without lag or conflicting ACPI states.
   - Changing TUF Keyboard RGB/Brightness debounces rapid slider drags (`30–50ms`) so ACPI isn't flooded while sliding colors smoothly.
3. **Zero Idle dGPU Wakeups (RTX 2050 D3cold Guard):**
   - Before touching `nvml.dll`, check `gpu_mode != Eco` AND check PCI device power state via SetupAPI/CfgMgr32 (`DEVPKEY_Device_PowerData`).
   - If RTX 2050 is `D3cold` / `Asleep`, NVML is skipped completely and GPU temp falls back to EC `AsusACPI::Temp_GPU (0x00120097)`.
   - Switching to `Eco` unloads/clears cached NVML device handles first so no open driver handle blocks GPU sleep.
4. **Low RAM Footprint:**
   - Direct2D render targets for closed windows are released on hide, and `SetProcessWorkingSetSizeEx(-1, -1)` trims unused working-set pages when minimizing to tray.
   - Logging uses a fixed 400-line in-memory ring buffer (zero continuous disk writes).

---

## 5. Module Breakdown (`src/`)

```text
src/
├── main.rs                  # Single-instance mutex, CLI ("charge"), System32 DLL hardening, startup
├── config.rs                # %APPDATA%\RustHelper\config.json (+ ProgramData mirror), atomic write, recovery
├── log.rs                   # 400-line in-memory ring buffer + optional file_log
├── platform/
│   ├── win32.rs             # RAII guards (OwnedHandle, OwnedRegKey, OwnedIcon, ComPtr)
│   ├── power_events.rs      # RegisterPowerSettingNotification (AC/DC, Lid, Suspend/Resume)
│   ├── startup.rs           # Task Scheduler COM (ITaskService) + elevation/de-elevation helpers
│   ├── services.rs          # SCM Start/Stop for AsusOptimization / ArmouryCrate services
│   └── memory.rs            # Working set trim + hibernate/ASPM/standby-networking power helpers
├── acpi/
│   ├── mod.rs               # \\.\ATKACPI IOCTL 0x0022240C (INIT, DSTS, DEVS, WDOG) + retry + support cache
│   ├── constants.rs         # FX506HF ACPI IDs & limits (MaxTotal=90, DefaultTotal=45, MaxGPUBoost=15)
│   └── wmi_events.rs        # Native COM IWbemServices subscription to AsusAtkWmiEvent
├── features/
│   ├── modes.rs             # PerformanceMode (0/1/2), PowrProf overlay/plan, CPU Boost, FX506HF defaults
│   ├── gpu.rs               # Eco/Standard/Optimized, SetupAPI D3cold & error check, Stop GPU Apps
│   ├── nvidia.rs            # Dynamic System32 nvml.dll wrapper (temp, power, VRAM, locked clocks)
│   ├── display.rs           # QueryDisplayConfig eDP panel detection, 60/144Hz/Auto, WMI/DXVA brightness
│   ├── battery.rs           # BatteryLimit (60-100%, default 80%), charge_full, status, battery-report
│   ├── keyboard.rs          # TUF_KB_BRIGHTNESS, TUF_KB/TUF_KB2 RGB, TUF_KB_STATE, idle timeout
│   ├── clamshell.rs         # External display + lid closed -> prevent sleep cleanly
│   └── sensors.rs           # CPU/GPU temp, CPU/GPU fan RPM (58/60 max), CPU%, RAM, battery rate
├── input/
│   └── mod.rs               # Hotkeys, Software Fn-Lock (F1-F11), WMI Fn-key & M4 dispatch
└── ui/
    ├── theme.rs             # Dark/Light theme matching Asus Helper (Eco/Standard/Turbo/Custom accents)
    ├── d2d.rs               # Direct2D/DirectWrite renderer + 60fps on-demand animation engine
    ├── widgets.rs           # Button, BadgeButton, Slider (60/65/70/75/80/100 snap), CheckBox, Combo, ColorPicker
    ├── tray.rs              # Shell_NotifyIconW, dynamic icon, context menu, WM_TASKBARCREATED
    ├── main_window.rs       # Main popup card (Perf, GPU, Screen, Keyboard, Battery, Footer)
    ├── power_window.rs      # Power/GPU tuning window + FX506HF Summary Card + Best Defaults
    ├── extra_window.rs      # Keybinds, TUF KB flags/timeouts, ASUS Services, Clamshell, TopMost, Clear Cache
    ├── toast.rs             # Smooth fading layered Toast OSD
    └── overlay/
        ├── mod.rs           # Layered click-through Overlay + OverlayConfig window
        └── etw_fps.rs       # On-demand ETW DxgKrnl FPS monitor + optional PDH Energy Meter
```

---

## 6. GitHub Actions Compilation & Quality Gates

- **`.github/workflows/build.yml`:** Runs on `windows-latest` (`x86_64-pc-windows-msvc`): `cargo fmt --check` -> `cargo clippy --all-targets -- -D warnings` -> `cargo test` -> `cargo build --release` (LTO, stripped, static CRT) -> uploads `RustHelper.exe` artifact.
- **`.github/workflows/release.yml`:** Publishes `RustHelper.exe` + `RustHelper.zip` + SHA256 checksum on release tags.

---

## 7. Mitigations for Architectural Limitations

1. **Custom Direct2D UI Reliability:** Single-source layout engine (`widgets.rs` computes each widget's DPI-scaled `RectF` once for both drawing and hit-testing), native Win32 `HMENU` for Tray/Combo popups, and pure-Rust `cargo test` unit tests for layout, slider snapping, and animation easing.
2. **GPU Controls Without Private `nvapi64.dll`:** Use documented `nvml.dll` (`nvmlDeviceSetGpuLockedClocks`, `nvmlDeviceGetGraphicsRunningProcesses_v3`) + Restart Manager / module inspection fallback for Stop GPU Apps, and ASUS ACPI (`PPT_GPUC2`, `PPT_GPUC0`) for Thermal Target & Dynamic Boost.
3. **CPU Wattage Without `PawnIO`:** Read Windows PDH `"Energy Meter"` (`RAPL_Package0_PKG`) when exposed by the OS; gracefully hide the CPU Watt field (`None`) when unavailable rather than loading kernel drivers.
4. **Fn Keys Without `ASUSOptimization`:** Combine WMI `AsusAtkWmiEvent`, `\\.\ATKACPI` `ATK4001` fallback, and `RegisterHotKey` (`Fn-Lock`), verified via a safe read-only `--diag` check on `FX506HF`.
5. **Overlay Over Games (Anti-Cheat Safe):** Use event-driven `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` to keep the `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` HWND on top over Borderless / Windows 11 Flip-Model games without DLL injection.
6. **Hardware-Free CI Verification:** Abstract `AcpiBackend` / `NvmlBackend` behind traits so GitHub Actions `cargo test` verifies all byte packets, state machines, and D3cold guards using mocks, paired with a quick `--diag` & step-by-step smoke check on `FX506HF`.

---

## 8. Step-by-Step Incremental Build Roadmap

1. **Step 1 — Skeleton, CI & Platform Core:** `Cargo.toml`, static CRT, GitHub Actions CI, single-instance lock, ring-buffer logger, atomic `config.json`, RAII Win32 helpers.
2. **Step 2 — ACPI IOCTL & WMI Event Engine:** `\\.\ATKACPI` wrapper (`DSTS`/`DEVS`/`INIT`), `FX506HF` constants, startup retry, WMI `AsusAtkWmiEvent` listener.
3. **Step 3 — Power, Battery & Display Engines:** Performance Modes + PowrProf overlay/CPU boost + `FX506HF` defaults, Battery Limit + status/report, Screen `60/144Hz/Auto` + Clamshell + Brightness.
4. **Step 4 — GPU & TUF Keyboard Engines:** `Eco`/`Standard`/`Optimized` + SetupAPI D3cold guard + dynamic `nvml.dll`, Stop GPU Apps, TUF ACPI RGB/Brightness/Timeout.
5. **Step 5 — Tray Icon, Direct2D UI & Toast OSD:** Tray + context menu, Direct2D widget & on-demand animation engine, Main Settings Popup Card, Toast OSD, on-demand Sensor timer + memory trim.
6. **Step 6 — Power Window, Extra Window & Fn-Lock:** Power/GPU tuning window + Summary Card, Extra window (ASUS Services, KB flags, Keybinds, ASPM, Startup, Clear Cache), Software `Fn-Lock`.
7. **Step 7 — In-Game Hardware Overlay & ETW FPS:** Layered click-through Overlay, `OverlayConfig` window, and on-demand ETW FPS monitor.
