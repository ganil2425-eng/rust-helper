#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod acpi;
mod config;
mod features;
mod input;
mod log;
mod platform;
mod ui;
mod worker;

use std::sync::Arc;

use acpi::constants::{
    BATTERY_LIMIT, DEVS_CPU_FAN_CURVE, GPU_ECO_ROG, PPT_GPU_C0, PPT_GPU_C2, TEMP_CPU, TEMP_GPU,
};
use acpi::{AcpiBackend, AtkAcpi, FanChannel};
use config::AppConfig;
use features::nvidia::{NvmlBackend, SystemNvml};
use features::{battery, display, gpu, modes, sensors};
use platform::win32::{self, InstanceState};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
use windows::core::w;

fn main() {
    win32::enable_trusted_dll_search();
    install_panic_hook();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version") {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
        println!("RustHelper {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.iter().any(|a| a == "charge") {
        let acpi = AtkAcpi::connect_with_retry(3, 1500);
        if acpi.is_connected() {
            let _ = battery::set_charge_limit(&acpi, None);
        }
        return;
    }

    if args.iter().any(|a| a == "--diag") {
        run_diag();
        return;
    }

    if args.iter().any(|a| a == "--services-stop") {
        let stopped = platform::services::set_asus_services_enabled(false);
        log::write_line(&format!("Stopped {stopped} ASUS services via CLI"));
        return;
    }

    if args.iter().any(|a| a == "--services-start") {
        let started = platform::services::set_asus_services_enabled(true);
        log::write_line(&format!("Started {started} ASUS services via CLI"));
        return;
    }

    log::configure_file_logging(true, Some(log::default_log_path()));

    let guard = match win32::try_acquire_single_instance() {
        InstanceState::Primary(guard) => guard,
        InstanceState::AlreadyRunning => return,
    };

    log::write_line(&format!(
        "RustHelper {} launched (elevated={})",
        env!("CARGO_PKG_VERSION"),
        win32::is_elevated()
    ));

    if let Ok(mut cfg) = AppConfig::global().lock() {
        cfg.apply_fx506hf_defaults(false);
        if cfg.is_dirty() {
            let _ = cfg.flush();
        }
    }

    let acpi: Arc<dyn AcpiBackend> = Arc::new(AtkAcpi::connect_with_retry(3, 1500));
    if acpi.is_connected() {
        let _ = acpi.device_init();
        log::write_line("ATKACPI connected and initialized");
    } else {
        log::write_line("ATKACPI not connected");
        unsafe {
            let _ = MessageBoxW(
                None,
                w!(
                    "ASUS ACPI interface (\\\\.\\ATKACPI) was not found. Ensure ASUS System Control Interface v3 is installed."
                ),
                w!("Rust Helper"),
                MB_OK | MB_ICONWARNING,
            );
        }
        return;
    }

    let nvml: Arc<dyn NvmlBackend> = Arc::new(SystemNvml::new());
    let hw_worker = worker::HardwareWorker::spawn(Arc::clone(&acpi), Arc::clone(&nvml));
    let start_minimized = args.iter().any(|a| a == "--minimized");

    ui::main_window::run_gui(guard, acpi, nvml, hw_worker, start_minimized);
    win32::trim_working_set();
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("PANIC: {info}");
        log::write_line(&msg);
        let wide = win32::to_wide_null(&msg);
        unsafe {
            let _ = MessageBoxW(
                None,
                windows::core::PCWSTR(wide.as_ptr()),
                w!("Rust Helper Error"),
                MB_OK | MB_ICONWARNING,
            );
        }
    }));
}

fn run_diag() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    println!("=== RustHelper FX506HF Diagnostics ===");
    println!("Version: {}", env!("CARGO_PKG_VERSION"));
    println!("Elevated: {}", win32::is_elevated());

    let acpi = AtkAcpi::connect_with_retry(2, 500);
    println!("ATKACPI Connected: {}", acpi.is_connected());
    if !acpi.is_connected() {
        println!("Error: Unable to open \\\\.\\ATKACPI");
        return;
    }

    let _ = acpi.device_init();
    let ec_cpu = acpi.device_get(TEMP_CPU);
    let tz_cpu = display::read_thermal_zone_cpu_c();
    println!("CPU Temp: EC={ec_cpu}, ThermalZone={tz_cpu:?}");

    let gpu_mode = gpu::read_gpu_mode(&acpi);
    let pstate = gpu::read_dgpu_power_state();
    let nvml = SystemNvml::new();
    let ec_gpu = acpi.device_get(TEMP_GPU);
    let gpu_tele = gpu::read_gpu_telemetry(gpu_mode, pstate, &nvml, ec_gpu);
    println!("GPU Mode: {gpu_mode:?} | D-State: {pstate:?}");
    println!("GPU Telemetry (D3cold-safe): {gpu_tele:?}");
    println!("GPU Driver Error: {:?}", gpu::read_gpu_error());

    println!("CPU Fan: {} (x100 RPM)", acpi.get_fan(FanChannel::Cpu));
    println!("GPU Fan: {} (x100 RPM)", acpi.get_fan(FanChannel::Gpu));
    println!("GPU Eco Flag: {}", acpi.device_get(GPU_ECO_ROG));
    println!(
        "Battery ACPI Supported: {}",
        acpi.device_get(BATTERY_LIMIT) >= 0
    );
    println!("Battery Status: {:?}", battery::read_battery_status(&acpi));
    println!("RAM: {:?}", sensors::read_ram_info());
    println!(
        "CPU Boost (AC/DC): {:?} / {:?}",
        modes::get_cpu_boost(true),
        modes::get_cpu_boost(false)
    );
    let panel = display::find_laptop_screen();
    let cur_hz = display::get_refresh_rate(panel.as_deref());
    let max_hz = display::get_max_refresh_rate(panel.as_deref());
    println!(
        "Internal Display: {:?} | Refresh={cur_hz:?}Hz (Max={max_hz:?}Hz) | External={}",
        panel,
        display::is_external_display_connected()
    );
    println!(
        "Fan Curve Supported: {}",
        acpi.is_supported(DEVS_CPU_FAN_CURVE)
    );
    println!(
        "GPU Dynamic Boost / Thermal Supported: {} / {}",
        acpi.is_supported(PPT_GPU_C0),
        acpi.is_supported(PPT_GPU_C2)
    );
}
