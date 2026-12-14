#![allow(dead_code)] // Full command set consumed in Phases 5-6

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::acpi::AcpiBackend;
use crate::config::AppConfig;
use crate::features::gpu::{self, DgpuPowerState, GpuMode};
use crate::features::nvidia::NvmlBackend;
use crate::features::{battery, display, keyboard, modes};

#[derive(Debug, Clone)]
pub enum HwCommand {
    ApplyMode { mode: i32, generation: u64 },
    ApplyPowerLimits { mode: i32 },
    ApplyWindowsPower { mode: i32, boost: u32 },
    ApplyGpuClocks { max_mhz: u32 },
    SetBatteryLimit { limit: i64 },
    ToggleChargeFull,
    AutoScreen,
    SetRefreshRate { hz: u32 },
    SetGpuMode { mode: GpuMode },
    AutoGpuMode,
    StopGpuApps,
    SetTufBrightness { level: u8 },
    ApplyTufRgb,
    ApplyTufPowerFlags,
    Ping(Sender<()>),
    Shutdown,
}

pub struct HardwareWorker {
    tx: Sender<HwCommand>,
    generation: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl HardwareWorker {
    pub fn spawn(acpi: Arc<dyn AcpiBackend>, nvml: Arc<dyn NvmlBackend>) -> Self {
        let (tx, rx) = mpsc::channel::<HwCommand>();
        let generation = Arc::new(AtomicU64::new(0));
        let gen_ref = Arc::clone(&generation);

        let handle = thread::Builder::new()
            .name("hw-worker".to_string())
            .spawn(move || {
                for cmd in rx {
                    match cmd {
                        HwCommand::Shutdown => break,
                        HwCommand::Ping(done) => {
                            let _ = done.send(());
                        }
                        HwCommand::ApplyMode { mode, generation } => {
                            if !is_gen_current(&gen_ref, generation) {
                                continue;
                            }
                            modes::apply_performance_mode(
                                acpi.as_ref(),
                                mode,
                                &gen_ref,
                                generation,
                            );
                            let max_mhz = AppConfig::global()
                                .lock()
                                .map(|c| c.get_i64(&format!("gpu_clock_limit_{mode}"), 0) as u32)
                                .unwrap_or(0);
                            if gpu::read_gpu_mode(acpi.as_ref()) == GpuMode::Standard
                                && gpu::read_dgpu_power_state() == DgpuPowerState::ActiveD0
                            {
                                if max_mhz > 0 {
                                    let _ = nvml.set_locked_clocks(210, max_mhz);
                                } else {
                                    let _ = nvml.reset_locked_clocks();
                                }
                            }
                        }
                        HwCommand::ApplyPowerLimits { mode } => {
                            modes::apply_power_limits(acpi.as_ref(), mode);
                        }
                        HwCommand::ApplyWindowsPower { mode, boost } => {
                            modes::set_power_overlay(mode);
                            modes::set_cpu_boost(boost);
                        }
                        HwCommand::ApplyGpuClocks { max_mhz } => {
                            if gpu::read_gpu_mode(acpi.as_ref()) == GpuMode::Standard
                                && gpu::read_dgpu_power_state() == DgpuPowerState::ActiveD0
                            {
                                if max_mhz > 0 {
                                    let _ = nvml.set_locked_clocks(210, max_mhz);
                                } else {
                                    let _ = nvml.reset_locked_clocks();
                                }
                            }
                        }
                        HwCommand::SetBatteryLimit { limit } => {
                            let _ = battery::set_charge_limit(acpi.as_ref(), Some(limit));
                        }
                        HwCommand::ToggleChargeFull => {
                            let _ = battery::toggle_charge_full(acpi.as_ref());
                        }
                        HwCommand::AutoScreen => {
                            display::auto_screen();
                        }
                        HwCommand::SetRefreshRate { hz } => {
                            if let Some(panel) = display::find_laptop_screen() {
                                let _ = display::set_refresh_rate(&panel, hz);
                            }
                        }
                        HwCommand::SetGpuMode { mode } => {
                            let _ = gpu::set_gpu_mode(acpi.as_ref(), nvml.as_ref(), mode);
                        }
                        HwCommand::AutoGpuMode => {
                            let _ = gpu::auto_gpu_mode(acpi.as_ref(), nvml.as_ref());
                        }
                        HwCommand::StopGpuApps => {
                            let _ = gpu::stop_gpu_apps(nvml.as_ref());
                        }
                        HwCommand::SetTufBrightness { level } => {
                            let _ = keyboard::set_brightness(acpi.as_ref(), level);
                        }
                        HwCommand::ApplyTufRgb => {
                            keyboard::apply_rgb_from_config(acpi.as_ref());
                        }
                        HwCommand::ApplyTufPowerFlags => {
                            keyboard::apply_power_flags_from_config(acpi.as_ref());
                        }
                    }
                }
            })
            .expect("failed to spawn hardware worker thread");

        Self {
            tx,
            generation,
            handle: Some(handle),
        }
    }

    pub fn generation_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.generation)
    }

    pub fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn send(&self, cmd: HwCommand) {
        let _ = self.tx.send(cmd);
    }

    pub fn sender(&self) -> Sender<HwCommand> {
        self.tx.clone()
    }

    pub fn send_mode(&self, mode: i32) -> u64 {
        let generation = self.next_generation();
        self.send(HwCommand::ApplyMode { mode, generation });
        generation
    }

    pub fn wait_idle(&self) {
        let (done_tx, done_rx) = mpsc::channel();
        if self.tx.send(HwCommand::Ping(done_tx)).is_ok() {
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        }
    }
}

impl Drop for HardwareWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(HwCommand::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn is_gen_current(counter: &AtomicU64, my_gen: u64) -> bool {
    counter.load(Ordering::SeqCst) == my_gen
}

pub fn cancellable_sleep_ms(total_ms: u64, counter: &AtomicU64, my_gen: u64) -> bool {
    let mut elapsed = 0u64;
    while elapsed < total_ms {
        if !is_gen_current(counter, my_gen) {
            return false;
        }
        let step = (total_ms - elapsed).min(20);
        thread::sleep(Duration::from_millis(step));
        elapsed += step;
    }
    is_gen_current(counter, my_gen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acpi::constants::{PERFORMANCE_MODE, PPT_GPU_C0};
    use crate::acpi::mock::MockAcpi;
    use crate::features::nvidia::mock::MockNvml;

    #[test]
    fn newer_mode_command_cancels_pending_generation() {
        let gen_counter = Arc::new(AtomicU64::new(0));
        let g1 = gen_counter.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(is_gen_current(&gen_counter, g1));
        let g2 = gen_counter.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(!is_gen_current(&gen_counter, g1));
        assert!(is_gen_current(&gen_counter, g2));
        assert!(!cancellable_sleep_ms(50, &gen_counter, g1));
    }

    #[test]
    fn worker_executes_latest_mode_and_skips_stale_ones() {
        let mock = Arc::new(MockAcpi::with_devs_response(PERFORMANCE_MODE, 1));
        let nvml = Arc::new(MockNvml::new_counting());
        let worker = HardwareWorker::spawn(
            Arc::clone(&mock) as Arc<dyn AcpiBackend>,
            nvml as Arc<dyn NvmlBackend>,
        );
        let _ = worker.send_mode(2);
        let _ = worker.send_mode(0);
        let _ = worker.send_mode(1);
        worker.wait_idle();

        let recorded = mock.recorded_devs();
        let perf_calls: Vec<_> = recorded
            .iter()
            .filter(|(id, _)| *id == PERFORMANCE_MODE)
            .map(|(_, data)| data.clone())
            .collect();
        assert_eq!(perf_calls.last(), Some(&1u32.to_le_bytes().to_vec()));
        let gpu_boost_calls = recorded.iter().filter(|(id, _)| *id == PPT_GPU_C0).count();
        assert_eq!(gpu_boost_calls, 1);
    }
}
