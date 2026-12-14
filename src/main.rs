#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod acpi;
mod config;
mod log;
mod platform;
mod worker;

use std::sync::Arc;

use acpi::constants::{BATTERY_LIMIT, DEVS_CPU_FAN_CURVE, GPU_ECO_ROG, TEMP_CPU, TEMP_GPU};
use acpi::{AcpiBackend, AtkAcpi, FanChannel};
use config::AppConfig;
use platform::win32::{self, InstanceState};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

fn main() {
    win32::enable_trusted_dll_search();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version") {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
        println!("RustHelper {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.iter().any(|a| a == "--diag") {
        run_diag();
        return;
    }

    let _guard = match win32::try_acquire_single_instance() {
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
    }

    let _worker = worker::HardwareWorker::spawn(acpi);
    win32::trim_working_set();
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
    println!("CPU Temp: {} C", acpi.device_get(TEMP_CPU));
    println!("GPU Temp (EC): {} C", acpi.device_get(TEMP_GPU));
    println!("CPU Fan: {} (x100 RPM)", acpi.get_fan(FanChannel::Cpu));
    println!("GPU Fan: {} (x100 RPM)", acpi.get_fan(FanChannel::Gpu));
    println!("GPU Eco Flag: {}", acpi.device_get(GPU_ECO_ROG));
    println!("Battery Limit: {}", acpi.device_get(BATTERY_LIMIT));
    println!(
        "Battery Discharge: {:?}",
        acpi.get_battery_discharge()
    );
    println!(
        "Fan Curve Supported: {}",
        acpi.is_supported(DEVS_CPU_FAN_CURVE)
    );
}
