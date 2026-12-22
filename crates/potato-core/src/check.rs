//! Checks that run before the VM starts.

use anyhow::{Result, ensure};

use crate::{Vm, graphics::REIMS_VGPU, host, qemu, vm::in_use};

/// The macOS disk grows as it fills, so the VM needs spare room to run.
const LEAST_DISK_GB: u64 = 10;
const LOW_DISK_GB: u64 = 30;

const NO_HYPERVISOR: &str =
    "turn on Windows Hypervisor Platform in Windows Features, and virtualization in the BIOS";
const NO_VULKAN: &str =
    "no Vulkan driver; update the GPU driver, or use `potato graphics off` for the basic display";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warning,
    /// The VM cannot start.
    Error,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub level: Level,
    pub name: &'static str,
    pub detail: String,
}

pub fn run(vm: &Vm) -> Vec<Check> {
    let mut checks = Vec::new();
    let mut add = |level, name, detail: String| {
        checks.push(Check {
            level,
            name,
            detail,
        });
    };

    match vm.qemu() {
        Ok(qemu) => add(Level::Ok, "QEMU", qemu.system().display().to_string()),
        Err(error) => add(Level::Error, "QEMU", format!("{error:#}")),
    }

    if vm.config.accelerated() {
        let (level, detail) = accelerated_graphics(vm);
        add(level, "Graphics", detail);
    } else {
        let detail = "no acceleration; see `potato graphics --help`";
        add(Level::Warning, "Graphics", detail.into());
    }

    let accelerator = qemu::accelerator(&vm.config);
    if !accelerator.starts_with("whpx") {
        add(
            Level::Warning,
            "Acceleration",
            format!("using {accelerator}, which can be very slow"),
        );
    } else if host::hypervisor_available() {
        add(
            Level::Ok,
            "Acceleration",
            "Windows Hypervisor Platform".into(),
        );
    } else {
        add(Level::Error, "Acceleration", NO_HYPERVISOR.into());
    }

    let disk = vm.disk();
    if !disk.is_file() {
        add(
            Level::Error,
            "macOS disk",
            format!("{} is missing; install macOS from the menu", disk.display()),
        );
    } else if in_use(&disk) {
        add(
            Level::Error,
            "macOS disk",
            format!("{} is in use by another program", disk.display()),
        );
    } else {
        add(Level::Ok, "macOS disk", disk.display().to_string());
    }

    let opencore = vm.opencore();
    if opencore.is_file() || opencore.join("EFI/BOOT/BOOTx64.efi").is_file() {
        add(Level::Ok, "OpenCore", opencore.display().to_string());
    } else {
        add(
            Level::Error,
            "OpenCore",
            format!(
                "no bootloader at {}; `potato opencore` makes one",
                opencore.display()
            ),
        );
    }

    if let Some(free) = disk.parent().and_then(host::free_disk_gb) {
        let (level, detail) = disk_space(free);
        add(level, "Free space", detail);
    }

    let wanted = u64::from(vm.config.memory_mb);
    match host::free_memory_mb() {
        Some(free) if free < wanted => add(
            Level::Warning,
            "Memory",
            format!("the VM uses {wanted} MB, but only {free} MB is free"),
        ),
        Some(free) => add(Level::Ok, "Memory", format!("{free} MB free")),
        None => add(Level::Warning, "Memory", "free memory is unknown".into()),
    }

    let threads = host_threads();
    if vm.config.cpu_cores > threads {
        add(
            Level::Warning,
            "Processor",
            format!(
                "the VM uses {} cores, but this PC has {threads}",
                vm.config.cpu_cores
            ),
        );
    }
    checks
}

/// Stops early when this PC cannot run the VM, whatever is downloaded.
pub(crate) fn host_is_ready(vm: &Vm) -> Result<()> {
    let whpx = qemu::accelerator(&vm.config).starts_with("whpx");
    ensure!(!whpx || host::hypervisor_available(), NO_HYPERVISOR);
    ensure!(!vm.config.accelerated() || host::has_vulkan(), NO_VULKAN);
    Ok(())
}

fn accelerated_graphics(vm: &Vm) -> (Level, String) {
    if let Err(error) = vm.graphics() {
        return (Level::Error, format!("{error:#}"));
    }
    if !vm.opencore().is_dir() {
        let detail = format!("{REIMS_VGPU} needs an OpenCore folder, not a disk image");
        return (Level::Error, detail);
    }
    if !host::has_vulkan() {
        return (Level::Error, NO_VULKAN.into());
    }
    (Level::Ok, REIMS_VGPU.into())
}

fn disk_space(free: u64) -> (Level, String) {
    match free {
        ..LEAST_DISK_GB => (
            Level::Error,
            format!("only {free} GB left; free up at least {LEAST_DISK_GB} GB"),
        ),
        LEAST_DISK_GB..LOW_DISK_GB => (
            Level::Warning,
            format!("{free} GB left; the macOS disk can fill the drive"),
        ),
        _ => (Level::Ok, format!("{free} GB left")),
    }
}

pub fn host_threads() -> u32 {
    std::thread::available_parallelism().map_or(1, |count| count.get() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_before_the_drive_is_full() {
        assert_eq!(disk_space(9).0, Level::Error);
        assert_eq!(disk_space(10).0, Level::Warning);
        assert_eq!(disk_space(30).0, Level::Ok);
    }
}
