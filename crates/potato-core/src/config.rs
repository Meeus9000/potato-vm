//! User settings, stored as `potato.toml` in the data folder.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{graphics, network, usb};

pub const FILE_NAME: &str = "potato.toml";
pub const HOME_VAR: &str = "POTATO_VM_HOME";
/// Lets the app choose a value that fits the display.
pub const AUTO: &str = "auto";
pub const MIN_MEMORY_MB: u32 = 4096;
/// Screen sizes that QEMU's UEFI firmware offers, smallest first.
pub const RESOLUTIONS: [&str; 11] = [
    "1280x720",
    "1280x800",
    "1360x768",
    "1440x900",
    "1600x900",
    "1680x1050",
    "1920x1080",
    "1920x1200",
    "2560x1440",
    "2560x1600",
    "3840x2160",
];

/// The most that reims-vgpu can show.
pub const MAX_DISPLAYS: u32 = 4;
/// The USB ports of the VM, minus those of the keyboard and the tablet, and one
/// that QEMU turns into a slow hub when more devices need it.
pub const MAX_USB_DEVICES: usize = 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Name shown in the title of the macOS window.
    pub name: String,
    pub memory_mb: u32,
    pub cpu_cores: u32,
    /// Value passed to QEMU's `-cpu`, or `auto`.
    pub cpu_model: String,
    /// QEMU accelerator, such as `whpx` or `tcg`, or `auto`.
    pub accelerator: String,
    /// `reims-vgpu` for acceleration, or a QEMU display device.
    pub graphics: String,
    /// Screen size of macOS, one of [`RESOLUTIONS`].
    pub resolution: String,
    /// How many screens macOS has, each in its own window. More than one needs
    /// reims-vgpu.
    pub displays: u32,
    /// Start with the macOS window in full screen.
    pub full_screen: bool,
    /// Skip the boot menu, and show only `name` in the title of the window.
    pub clean_start: bool,
    /// Make a user when macOS is installed or wiped, instead of Apple's setup.
    pub skip_setup: bool,
    /// Keep macOS away from this PC and other devices; the internet still works.
    pub private_network: bool,
    /// Let macOS read and change the files in `shared_folder_path`.
    pub shared_folder: bool,
    /// A folder on this PC, seen from the data folder when it has no drive.
    pub shared_folder_path: PathBuf,
    /// Share copied text while the macOS window is in front.
    pub shared_clipboard: bool,
    /// Play the sound of macOS on this PC.
    pub sound: bool,
    /// Let macOS record with the microphone of this PC. Needs `sound`.
    pub microphone: bool,
    /// Windows instance IDs of the USB devices that macOS uses, such as
    /// `USB\VID_0781&PID_5583\4C530001`. QEMU finds a device by its model, so
    /// there can be only one of each.
    pub usb_devices: Vec<String>,
    /// Ask GitHub for a newer Potato VM when the menu opens.
    pub check_updates: bool,
    /// QEMU window type, such as `sdl` or `gtk`.
    pub display: String,
    /// macOS disk image (qcow2 or raw).
    pub disk: PathBuf,
    /// OpenCore disk image, or a folder that contains `EFI`.
    pub opencore: PathBuf,
    /// Writable UEFI variables. Created from QEMU's template when missing.
    pub firmware_vars: PathBuf,
    /// Folder with the QEMU programs. Found automatically when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qemu_dir: Option<PathBuf>,
    /// Local port used to control the VM.
    pub control_port: u16,
    /// Forwards this local port to SSH in macOS when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    /// Extra arguments appended to the QEMU command.
    pub extra_args: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: "Potato VM".into(),
            memory_mb: 8192,
            cpu_cores: 4,
            cpu_model: AUTO.into(),
            accelerator: AUTO.into(),
            graphics: graphics::REIMS_VGPU.into(),
            resolution: "1920x1080".into(),
            displays: 1,
            full_screen: false,
            clean_start: true,
            skip_setup: false,
            private_network: true,
            shared_folder: false,
            shared_folder_path: "Shared".into(),
            shared_clipboard: false,
            usb_devices: Vec::new(),
            sound: true,
            microphone: false,
            check_updates: true,
            display: "sdl".into(),
            disk: "macos.qcow2".into(),
            opencore: "opencore".into(),
            firmware_vars: "firmware-vars.fd".into(),
            qemu_dir: None,
            control_port: 4455,
            ssh_port: None,
            extra_args: Vec::new(),
        }
    }
}

impl Config {
    /// Whether the VM uses reims-vgpu.
    pub fn accelerated(&self) -> bool {
        self.graphics == graphics::REIMS_VGPU
    }

    pub fn load(home: &Path) -> Result<Self> {
        let path = home.join(FILE_NAME);
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let config: Self =
            toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        self.validate()?;
        fs::create_dir_all(home).with_context(|| format!("cannot create {}", home.display()))?;
        let path = home.join(FILE_NAME);
        fs::write(&path, toml::to_string_pretty(self)?)
            .with_context(|| format!("cannot write {}", path.display()))
    }

    pub fn validate(&self) -> Result<()> {
        if self.memory_mb < MIN_MEMORY_MB {
            bail!("memory_mb must be at least {MIN_MEMORY_MB}");
        }
        if self.cpu_cores == 0 {
            bail!("cpu_cores must be at least 1");
        }
        if !RESOLUTIONS.contains(&self.resolution.as_str()) {
            bail!("resolution must be one of {}", RESOLUTIONS.join(", "));
        }
        if !(1..=MAX_DISPLAYS).contains(&self.displays) {
            bail!("displays must be 1 to {MAX_DISPLAYS}");
        }
        if self.control_port == 0 || self.ssh_port == Some(0) {
            bail!("ports must not be 0");
        }
        if self.private_network {
            if self.control_port > u16::MAX - 2 {
                bail!("control_port must be at most {}", u16::MAX - 2);
            }
            if network::ports(self.control_port)
                .map(Some)
                .contains(&self.ssh_port)
            {
                bail!("the private network uses the two ports after control_port");
            }
        }
        if self.ssh_port == Some(self.control_port) {
            bail!("ssh_port and control_port must be different");
        }
        self.validate_usb_devices()
    }

    fn validate_usb_devices(&self) -> Result<()> {
        if self.usb_devices.len() > MAX_USB_DEVICES {
            bail!("macOS can use at most {MAX_USB_DEVICES} USB devices");
        }
        let mut models = Vec::new();
        for id in &self.usb_devices {
            // For QEMU, zero means any number, so it could take the keyboard.
            let Some(model) =
                usb::model(id).filter(|(vendor, product)| *vendor != 0 && *product != 0)
            else {
                bail!("usb_devices has an entry that macOS cannot use: {id}");
            };
            if models.contains(&model) {
                bail!("macOS can use only one USB device of the same model: {id}");
            }
            models.push(model);
        }
        Ok(())
    }
}

/// The data folder: `POTATO_VM_HOME`, or `PotatoVM` in the user's home folder.
pub fn default_home() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(HOME_VAR).filter(|p| !p.is_empty()) {
        return Ok(std::path::absolute(path)?);
    }
    let base = std::env::home_dir().context("cannot find your home folder; set POTATO_VM_HOME")?;
    Ok(base.join("PotatoVM"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            memory_mb: 6144,
            ssh_port: Some(2222),
            usb_devices: vec![r"USB\VID_FFFF&PID_FFFE\5&1&0&3".into()],
            ..Config::default()
        };
        config.save(dir.path()).unwrap();
        assert_eq!(Config::load(dir.path()).unwrap(), config);
    }

    #[test]
    fn missing_file_uses_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Config::load(dir.path()).unwrap(), Config::default());
    }

    #[test]
    fn rejects_typos_and_bad_values() {
        let dir = tempfile::tempdir().unwrap();
        for text in [
            "memry_mb = 8192",
            "memory_mb = 512",
            "cpu_cores = 0",
            "ssh_port = 4455",
            "ssh_port = 4457",
            "control_port = 65535",
            "resolution = '1000x1000'",
            "displays = 0",
            "displays = 5",
            "usb_devices = ['keyboard']",
            r"usb_devices = ['USB\VID_FFFF&PID_FFFE&MI_00\1']",
            r"usb_devices = ['USB\VID_0000&PID_FFFE\1']",
            r"usb_devices = ['USB\VID_FFFF&PID_0000\1']",
            r"usb_devices = ['USB\VID_FFFF&PID_FFFE\1', 'USB\VID_FFFF&PID_FFFE\2']",
        ] {
            fs::write(dir.path().join(FILE_NAME), text).unwrap();
            assert!(Config::load(dir.path()).is_err(), "accepted: {text}");
        }
    }

    #[test]
    fn limits_the_usb_devices() {
        let mut config = Config::default();
        for product in 1..=MAX_USB_DEVICES {
            let id = format!(r"USB\VID_FFFF&PID_{product:04X}\1");
            config.usb_devices.push(id);
        }
        config.validate().unwrap();
        config.usb_devices.push(r"USB\VID_FFFF&PID_FFFE\1".into());
        assert!(config.validate().is_err());
    }
}
