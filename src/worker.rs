#![allow(dead_code)] // Full command set consumed in Phases 4-6

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::acpi::AcpiBackend;
use crate::acpi::constants::GPU_ECO_ROG;
use crate::features::{battery, display, modes};

#[derive(Debug, Clone)]
pub enum HwCommand {
    ApplyMode { mode: i32, generation: u64 },
    SetBatteryLimit { limit: i64 },
    ToggleChargeFull,
    AutoScreen,
    SetRefreshRate { hz: u32 },
    SetGpuEco { eco: u8 },
    SetTufBrightness { level: u8 },
    SetTufRgb { mode: u8, rgb: [u8; 3], speed: u8 },
    Ping(Sender<()>),
    Shutdown,
}

pub struct HardwareWorker {
    tx: Sender<HwCommand>,
    generation: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl HardwareWorker {
    pub fn spawn(acpi: Arc<dyn AcpiBackend>) -> Self {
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
                        HwCommand::SetGpuEco { eco } => {
                            let _ = acpi.device_set(GPU_ECO_ROG, u32::from(eco), Some("GPUEco"));
                        }
                        HwCommand::SetTufBrightness { level } => {
                            let _ = acpi.tuf_kb_brightness(level.min(3));
                        }
                        HwCommand::SetTufRgb { mode, rgb, speed } => {
                            let _ = acpi.tuf_kb_rgb(mode, rgb, speed);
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

    pub fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn send(&self, cmd: HwCommand) {
        let _ = self.tx.send(cmd);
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
    use crate::acpi::constants::PERFORMANCE_MODE;
    use crate::acpi::mock::MockAcpi;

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
        let worker = HardwareWorker::spawn(Arc::clone(&mock) as Arc<dyn AcpiBackend>);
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
        let gpu_boost_calls = recorded
            .iter()
            .filter(|(id, _)| *id == crate::acpi::constants::PPT_GPU_C0)
            .count();
        assert_eq!(gpu_boost_calls, 1);
    }
}
