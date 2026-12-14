#![allow(dead_code)] // Full FX506HF constant table consumed across Phases 2-6

pub const ATKACPI_PATH: &str = r"\\.\ATKACPI";
pub const CONTROL_CODE: u32 = 0x0022_240C;

// ACPI method IDs (ASCII FourCC little-endian)
pub const DSTS: u32 = 0x5354_5344;
pub const DEVS: u32 = 0x5356_4544;
pub const INIT: u32 = 0x5449_4E49;
pub const WDOG: u32 = 0x474F_4457;

// Universal control keys
pub const UNIVERSAL_CONTROL: u32 = 0x0010_0021;
pub const KEY_AIRPLANE: u32 = 0x88;
pub const KEY_BRIGHTNESS_DOWN: u32 = 0x10;
pub const KEY_BRIGHTNESS_UP: u32 = 0x20;

// Fans & thermal sensors
pub const CPU_FAN: u32 = 0x0011_0013;
pub const GPU_FAN: u32 = 0x0011_0014;
pub const DEVS_CPU_FAN_CURVE: u32 = 0x0011_0024;
pub const DEVS_GPU_FAN_CURVE: u32 = 0x0011_0025;
pub const DEVS_CPU_FAN: u32 = 0x0011_0022;
pub const DEVS_GPU_FAN: u32 = 0x0011_0023;
pub const TEMP_CPU: u32 = 0x0012_0094;
pub const TEMP_GPU: u32 = 0x0012_0097;

// Performance & GPU modes
pub const PERFORMANCE_MODE: u32 = 0x0012_0075;
pub const PERF_BALANCED: u32 = 0;
pub const PERF_TURBO: u32 = 1;
pub const PERF_SILENT: u32 = 2;
pub const PERF_MANUAL: u32 = 4;

pub const GPU_ECO_ROG: u32 = 0x0009_0020;
pub const GPU_DISPLAY_CONNECT: u32 = 0x0009_0030;

// Battery
pub const BATTERY_LIMIT: u32 = 0x0012_0057;
pub const BATTERY_DISCHARGE: u32 = 0x0012_005A;

// Power limits (CPU + RTX 2050)
pub const PPT_APU_A0: u32 = 0x0012_00A0; // PL2 / sPPT
pub const PPT_APU_A3: u32 = 0x0012_00A3; // PL1 / SPL
pub const PPT_APU_C1: u32 = 0x0012_00C1; // fPPT
pub const PPT_GPU_C0: u32 = 0x0012_00C0; // Dynamic Boost (0-15W)
pub const PPT_GPU_C2: u32 = 0x0012_00C2; // NVIDIA GPU Temp Target (75-87C)

// TUF Keyboard ACPI RGB & Backlight
pub const TUF_KB_BRIGHTNESS: u32 = 0x0005_0021;
pub const TUF_KB: u32 = 0x0010_0056;
pub const TUF_KB2: u32 = 0x0010_005A;
pub const TUF_KB_STATE: u32 = 0x0010_0057;

// FX506HF tuned bounds
pub const FX506HF_MAX_TOTAL_WATTS: i32 = 90;
pub const FX506HF_DEFAULT_TOTAL_WATTS: i32 = 45;
pub const FX506HF_MIN_TOTAL_WATTS: i32 = 5;
pub const FX506HF_MAX_GPU_BOOST: i32 = 15;
pub const FX506HF_MAX_GPU_POWER: i32 = 70;
pub const FX506HF_MIN_GPU_TEMP: i32 = 75;
pub const FX506HF_MAX_GPU_TEMP: i32 = 87;
pub const FX506HF_FAN_MAX_CPU: i32 = 58;
pub const FX506HF_FAN_MAX_GPU: i32 = 60;
pub const FX506HF_FAN_MIN: i32 = 18;
pub const INADEQUATE_FAN_MAX: i32 = 104;
