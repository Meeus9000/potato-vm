//! Finds QEMU and builds its command line.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context, Result, bail};

use crate::{
    Config,
    config::AUTO,
    graphics::{self, Display, Graphics},
    network, qmp, usb,
};

const SYSTEM: &str = "qemu-system-x86_64";
const IMG: &str = "qemu-img";
/// Enough for one 3840x2160 image. The device's own default is 16 MB.
const VIDEO_MEMORY_MB: u32 = 64;
const FLASH_SIZE: u64 = 4 * 1024 * 1024;
/// Ports of each kind, USB 2 and USB 3. QEMU's default is 4, and macOS uses at
/// most 15 ports of a controller. See `config::MAX_USB_DEVICES`.
const USB_PORTS: u32 = 7;

/// A QEMU installation.
#[derive(Debug, Clone)]
pub struct Qemu {
    dir: PathBuf,
}

impl Qemu {
    /// Looks in the configured folder, or in `PATH` and Program Files.
    pub fn find(configured: Option<&Path>) -> Result<Self> {
        if let Some(dir) = configured {
            return Self::in_dir(dir)
                .with_context(|| format!("QEMU was not found in {}", dir.display()));
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path)
            .chain(std::env::var_os("ProgramFiles").map(|dir| PathBuf::from(dir).join("qemu")))
            .find_map(|dir| Self::in_dir(&dir))
            .context("QEMU was not found; install it or set qemu_dir")
    }

    fn in_dir(dir: &Path) -> Option<Self> {
        let qemu = Self { dir: dir.into() };
        (qemu.system().is_file() && qemu.img().is_file()).then_some(qemu)
    }

    pub fn system(&self) -> PathBuf {
        self.program(SYSTEM)
    }

    pub fn img(&self) -> PathBuf {
        self.program(IMG)
    }

    /// Runs `qemu-img`, and turns its messages into an error when it fails.
    pub fn run_img(&self, args: &[&OsStr]) -> Result<Output> {
        let output = Command::new(self.img())
            .args(args)
            .output()
            .context("cannot run qemu-img")?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(output)
    }

    fn program(&self, name: &str) -> PathBuf {
        self.dir
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    /// Read-only UEFI code that ships with QEMU.
    pub fn firmware_code(&self) -> Result<PathBuf> {
        self.shared("edk2-x86_64-code.fd")
    }

    /// Contents of a new UEFI variables file.
    pub fn new_firmware_vars(&self) -> Result<Vec<u8>> {
        if let Ok(template) = self.shared("edk2-i386-vars.fd") {
            return Ok(fs::read(template)?);
        }
        // Some Windows builds leave the template out. The firmware formats
        // zeroed flash by itself; code and variables share 4 MB.
        let code = fs::metadata(self.firmware_code()?)?.len();
        let size = FLASH_SIZE
            .checked_sub(code)
            .filter(|size| *size > 0)
            .context("the UEFI firmware has an unexpected size")?;
        Ok(vec![0; size as usize])
    }

    fn shared(&self, name: &str) -> Result<PathBuf> {
        ["share", "../share", "../share/qemu"]
            .into_iter()
            .map(|dir| self.dir.join(dir).join(name))
            .find(|file| file.is_file())
            .with_context(|| format!("{name} is missing from the QEMU installation"))
    }
}

/// Files that a VM starts from, as absolute paths.
#[derive(Debug, Clone)]
pub struct Files {
    pub firmware_code: PathBuf,
    pub firmware_vars: PathBuf,
    pub opencore: PathBuf,
    pub disk: PathBuf,
    /// Where QEMU writes its process number.
    pub process: PathBuf,
    pub display: Display,
    /// Added while macOS is being installed or wiped.
    pub installer: Option<Installer>,
}

/// Disks for work in Apple's recovery system.
#[derive(Debug, Clone)]
pub struct Installer {
    /// The recovery system, unless the one on the macOS disk is used.
    pub recovery: Option<PathBuf>,
    /// Folder with the script that runs in it.
    pub script: PathBuf,
}

/// The `-accel` value.
pub fn accelerator(config: &Config) -> &str {
    match config.accelerator.as_str() {
        AUTO if config.accelerated() => "whpx,nested-virt=off",
        // With `hyperv=off`, macOS can read the clock speed.
        AUTO => "whpx,hyperv=off",
        other => other,
    }
}

/// The `-cpu` value. macOS expects an Intel processor on every host.
fn cpu_model(config: &Config) -> &str {
    match config.cpu_model.as_str() {
        AUTO if config.accelerated() => {
            "Skylake-Client-noTSX-IBRS,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on"
        }
        // Without `erms`, macOS leaves alone a register that AMD processors
        // lack; the other features are missing under WHPX.
        AUTO => {
            "Skylake-Client-noTSX-IBRS,vendor=GenuineIntel,+invtsc,\
             -erms,-pcid,-tsc-deadline,-spec-ctrl,-arat"
        }
        other => other,
    }
}

/// The arguments for `qemu-system-x86_64`.
pub fn arguments(config: &Config, files: &Files) -> Result<Vec<OsString>> {
    let opencore = if files.opencore.is_dir() {
        // QEMU presents the folder as a FAT disk and discards writes to it.
        format!(
            "format=raw,snapshot=on,file=fat:{}",
            escape(&files.opencore)?
        )
    } else {
        format!(
            "format={},file={}",
            image_format(&files.opencore)?,
            escape(&files.opencore)?
        )
    };
    let mut args: Vec<OsString> = Vec::new();
    let mut add = |flag: &str, value: String| args.extend([flag.into(), value.into()]);

    add("-name", config.name.replace(',', ",,"));
    let cores = config.cpu_cores;
    let layout = if files.accelerated() {
        for (flag, value) in Graphics::machine(config.memory_mb) {
            add(flag, value);
        }
        format!("{cores},sockets=1,cores={cores},threads=1")
    } else {
        add("-machine", "q35".into());
        // One core per socket: AMD hosts report no core count in the way macOS
        // reads it, and macOS stops when the numbers do not match.
        format!("{cores},sockets={cores},cores=1,threads=1")
    };
    add("-accel", accelerator(config).into());
    add("-cpu", cpu_model(config).into());
    add("-smp", layout);
    add("-m", format!("{}M", config.memory_mb));
    add("-smbios", "type=2".into());

    add(
        "-drive",
        format!(
            "if=pflash,format=raw,readonly=on,file={}",
            escape(&files.firmware_code)?
        ),
    );
    add(
        "-drive",
        format!(
            "if=pflash,format=raw,file={}",
            escape(&files.firmware_vars)?
        ),
    );
    add("-drive", format!("id=boot,if=none,{opencore}"));
    add("-device", "ide-hd,bus=ide.0,drive=boot,bootindex=1".into());
    add(
        "-drive",
        format!(
            "id=macos,if=none,format={},discard=unmap,file={}",
            image_format(&files.disk)?,
            escape(&files.disk)?
        ),
    );
    add("-device", "virtio-blk-pci,drive=macos".into());

    for network in networks(config) {
        add("-netdev", network);
    }
    add("-device", "virtio-net-pci,netdev=net0".into());
    add(
        "-device",
        format!("qemu-xhci,id=usb,p2={USB_PORTS},p3={USB_PORTS}"),
    );
    add("-device", "usb-kbd,bus=usb.0".into());
    add("-device", "usb-tablet,bus=usb.0".into());
    // The scripts that install and wipe macOS must not see the user's drives.
    if files.installer.is_none() {
        // QEMU waits for a device that is not plugged in, and takes it later.
        for (vendor, product) in config.usb_devices.iter().filter_map(|id| usb::model(id)) {
            let id = qmp::usb_id(vendor, product);
            add(
                "-device",
                format!(
                    "usb-host,id={id},bus=usb.0,vendorid={vendor:#06x},productid={product:#06x}"
                ),
            );
        }
    }
    add("-vga", "none".into());
    match &files.display {
        Display::Accelerated { rom } => {
            let mut device = format!(
                "reims-graphics-pci,romfile={},resolution={}",
                escape(rom)?,
                config.resolution
            );
            // An installation is a single window, also for the scripts that run in it.
            if config.displays > 1 && files.installer.is_none() {
                device += &format!(",displays={}", config.displays);
            }
            add("-device", device);
            // The card opens its own window.
            add("-display", "none".into());
        }
        Display::Basic => {
            let mut device = config.graphics.clone();
            if device == graphics::BASIC {
                device += &format!(",vgamem_mb={VIDEO_MEMORY_MB}");
            }
            add("-device", device);
            // Closing the window would cut the VM's power without a question.
            let close = match config.display.as_str() {
                "sdl" | "gtk" => ",window-close=off",
                _ => "",
            };
            add("-display", format!("{}{close}", config.display));
        }
    }
    if config.sound {
        // Each works on PCs without a microphone, which the other's QEMU needs
        // for DirectSound or does not include.
        let output = if files.accelerated() { "dsound" } else { "sdl" };
        add("-audiodev", format!("{output},id=sound"));
        // The first stream of a device plays and the second one records.
        // Without the second, macOS has no microphone at all.
        const DEVICE: &str = "virtio-sound-pci,audiodev=sound";
        match (config.microphone, files.accelerated()) {
            (false, _) => add("-device", format!("{DEVICE},streams=1")),
            // macOS starts all streams of a device together, so it would listen
            // whenever it plays a sound. A device of its own prevents that.
            (true, true) => {
                add("-device", format!("{DEVICE},streams=1"));
                add("-device", format!("{DEVICE},streams=1,input-streams=1"));
            }
            // The official QEMU cannot make a device that only records.
            (true, false) => add("-device", format!("{DEVICE},streams=2")),
        }
    }
    add(
        "-qmp",
        format!("tcp:127.0.0.1:{},server=on,wait=off", config.control_port),
    );
    // These come last, so the other devices keep their places without them.
    if let Some(installer) = &files.installer {
        if let Some(recovery) = &installer.recovery {
            args.extend([
                "-drive".into(),
                format!(
                    "id=recovery,if=none,format=qcow2,snapshot=on,file={}",
                    escape(recovery)?
                )
                .into(),
                "-device".into(),
                "virtio-blk-pci,drive=recovery".into(),
            ]);
        }
        for (flag, value) in [
            (
                "-drive",
                format!(
                    "id=script,if=none,format=raw,snapshot=on,file=fat:{}",
                    escape(&installer.script)?
                ),
            ),
            ("-device", "ide-hd,bus=ide.1,drive=script".into()),
        ] {
            args.extend([flag.into(), value.into()]);
        }
    }
    args.extend(["-pidfile".into(), files.process.clone().into()]);
    // The graphics card's window has no option for this; `Vm` switches it.
    if config.full_screen && !files.accelerated() {
        args.push("-full-screen".into());
    }
    args.extend(config.extra_args.iter().map(OsString::from));
    Ok(args)
}

/// The network that macOS uses, `net0`. The private one is only a connection to
/// the filter in [`network`], and the filter has another one to QEMU's network.
fn networks(config: &Config) -> Vec<String> {
    let forward = config
        .ssh_port
        .map(|port| format!(",hostfwd=tcp:127.0.0.1:{port}-:22"))
        .unwrap_or_default();
    if !config.private_network {
        return vec![format!("user,id=net0{forward}")];
    }
    let [card, uplink] = network::ports(config.control_port);
    let filter = |id: &str, port: u16| {
        format!("stream,id={id},server=on,addr.type=inet,addr.host=127.0.0.1,addr.port={port}")
    };
    vec![
        filter("net0", card),
        filter("uplink", uplink),
        // The filter knows only IPv4.
        format!("user,id=nat,ipv6=off,domainname={}{forward}", network::NAME),
        "hubport,id=hub-uplink,hubid=0,netdev=uplink".into(),
        "hubport,id=hub-nat,hubid=0,netdev=nat".into(),
    ]
}

/// QEMU separates options with commas, so a comma in a path is doubled.
fn escape(path: &Path) -> Result<String> {
    match path.to_str() {
        Some(text) => Ok(text.replace(',', ",,")),
        None => bail!("{} is not valid Unicode", path.display()),
    }
}

pub fn image_format(path: &Path) -> Result<&'static str> {
    let mut magic = [0; 4];
    let mut file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    match file.read_exact(&mut magic) {
        Ok(()) if &magic == b"QFI\xfb" => Ok("qcow2"),
        Ok(()) => Ok("raw"),
        Err(_) => bail!("{} is not a disk image", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(config: &Config) -> (tempfile::TempDir, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("my,disk.qcow2");
        fs::write(&disk, b"QFI\xfb rest").unwrap();
        let opencore = dir.path().join("opencore");
        fs::create_dir(&opencore).unwrap();
        let files = Files {
            firmware_code: "code.fd".into(),
            firmware_vars: "vars.fd".into(),
            opencore,
            disk,
            process: "qemu.pid".into(),
            display: if config.accelerated() {
                Display::Accelerated {
                    rom: "card.rom".into(),
                }
            } else {
                Display::Basic
            },
            installer: None,
        };
        let args = arguments(config, &files).unwrap();
        let args = args.into_iter().map(|a| a.into_string().unwrap()).collect();
        (dir, args)
    }

    #[test]
    fn creates_blank_firmware_variables() {
        let dir = tempfile::tempdir().unwrap();
        let share = dir.path().join("share");
        fs::create_dir(&share).unwrap();
        fs::write(share.join("edk2-x86_64-code.fd"), vec![0; 3_653_632]).unwrap();
        let qemu = Qemu {
            dir: dir.path().into(),
        };
        assert_eq!(qemu.new_firmware_vars().unwrap(), vec![0; 540_672]);
        fs::write(share.join("edk2-i386-vars.fd"), b"template").unwrap();
        assert_eq!(qemu.new_firmware_vars().unwrap(), b"template");
    }

    #[test]
    fn describes_the_vm() {
        let (_dir, args) = build(&Config {
            graphics: graphics::BASIC.into(),
            ..Config::default()
        });
        let text = args.join(" ");
        assert!(text.contains("-m 8192M"));
        assert!(text.contains("-smp 4,sockets=4,cores=1,threads=1"));
        assert!(text.contains("format=qcow2,discard=unmap"));
        assert!(text.contains("my,,disk.qcow2"));
        assert!(text.contains("snapshot=on,file=fat:"));
        assert!(text.contains("vmware-svga,vgamem_mb=64"));
        assert!(!text.contains("hostfwd"));
    }

    #[test]
    fn describes_the_graphics_card() {
        let (_dir, args) = build(&Config::default());
        let text = args.join(" ");
        assert!(text.contains("max-ram-below-4g=1G"));
        assert!(text.contains("id=ram,size=8192M,share=on"));
        assert!(text.contains("reims-graphics-pci,romfile=card.rom,resolution=1920x1080"));
        assert!(text.contains("-smp 4,sockets=1,cores=4,threads=1"));
        assert!(text.contains("-display none"));
        assert!(!text.contains("vmware-svga"));
        assert!(!text.contains("displays="));
    }

    #[test]
    fn adds_more_displays() {
        let config = Config {
            displays: 4,
            ..Config::default()
        };
        assert!(
            build(&config)
                .1
                .join(" ")
                .contains("resolution=1920x1080,displays=4")
        );
        let basic = Config {
            graphics: graphics::BASIC.into(),
            ..config
        };
        assert!(!build(&basic).1.join(" ").contains("displays="));
    }

    #[test]
    fn adds_usb_devices() {
        let (_dir, args) = build(&Config::default());
        assert!(args.contains(&"qemu-xhci,id=usb,p2=7,p3=7".into()));
        assert!(!args.join(" ").contains("usb-host"));

        let (_dir, args) = build(&Config {
            usb_devices: vec![
                r"USB\VID_FFFF&PID_FFFE\my,serial".into(),
                r"USB\VID_FFFF&PID_000A\5&1&0&3".into(),
            ],
            ..Config::default()
        });
        let devices: Vec<_> = args.iter().filter(|a| a.starts_with("usb-host")).collect();
        assert_eq!(
            devices,
            [
                "usb-host,id=usb-ffff-fffe,bus=usb.0,vendorid=0xffff,productid=0xfffe",
                "usb-host,id=usb-ffff-000a,bus=usb.0,vendorid=0xffff,productid=0x000a",
            ]
        );
    }

    #[test]
    fn records_only_when_allowed() {
        for (graphics, sound, microphone, expected) in [
            (graphics::REIMS_VGPU, true, false, vec!["streams=1"]),
            (
                graphics::REIMS_VGPU,
                true,
                true,
                vec!["streams=1", "streams=1,input-streams=1"],
            ),
            (graphics::REIMS_VGPU, false, true, vec![]),
            (graphics::BASIC, true, false, vec!["streams=1"]),
            (graphics::BASIC, true, true, vec!["streams=2"]),
        ] {
            let (_dir, args) = build(&Config {
                graphics: graphics.into(),
                sound,
                microphone,
                ..Config::default()
            });
            let devices: Vec<_> = args
                .iter()
                .filter_map(|arg| arg.strip_prefix("virtio-sound-pci,audiodev=sound,"))
                .collect();
            assert_eq!(devices, expected);
        }
    }

    #[test]
    fn plays_sound_unless_turned_off() {
        let (_dir, args) = build(&Config {
            graphics: graphics::BASIC.into(),
            ..Config::default()
        });
        assert!(args.join(" ").contains("-audiodev sdl,id=sound"));
        let (_dir, args) = build(&Config::default());
        assert!(args.join(" ").contains("-audiodev dsound,id=sound"));
        let (_dir, args) = build(&Config {
            sound: false,
            ..Config::default()
        });
        assert!(!args.join(" ").contains("sound"));
    }

    #[test]
    fn only_the_basic_display_gets_the_full_screen_option() {
        for (graphics, expected) in [(graphics::BASIC, true), (graphics::REIMS_VGPU, false)] {
            let (_dir, args) = build(&Config {
                graphics: graphics.into(),
                full_screen: true,
                ..Config::default()
            });
            assert_eq!(args.contains(&"-full-screen".into()), expected);
        }
    }

    #[test]
    fn the_installer_comes_after_the_other_disks() {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("disk");
        fs::write(&disk, b"QFI\xfb").unwrap();
        let mut files = Files {
            firmware_code: "code.fd".into(),
            firmware_vars: "vars.fd".into(),
            opencore: disk.clone(),
            disk,
            process: "qemu.pid".into(),
            display: Display::Basic,
            installer: None,
        };
        let mut config = Config::default();
        let without = arguments(&config, &files).unwrap();
        files.installer = Some(Installer {
            recovery: Some("recovery.qcow2".into()),
            script: "script".into(),
        });
        let with = arguments(&config, &files).unwrap();
        let same = without.iter().zip(&with).take_while(|(a, b)| a == b);
        assert_eq!(without[same.count()], "-pidfile");
        assert!(with.contains(&"virtio-blk-pci,drive=recovery".into()));

        config.usb_devices = vec![r"USB\VID_FFFF&PID_FFFE\1".into()];
        assert_eq!(arguments(&config, &files).unwrap(), with);
    }

    #[test]
    fn own_processor_settings_win() {
        let (_dir, args) = build(&Config {
            cpu_model: "max".into(),
            accelerator: "tcg".into(),
            ..Config::default()
        });
        assert!(args.join(" ").contains("-accel tcg -cpu max"));
    }

    #[test]
    fn network_ports_stay_local() {
        let (_dir, args) = build(&Config {
            ssh_port: Some(2222),
            ..Config::default()
        });
        let text = args.join(" ");
        assert!(text.contains("hostfwd=tcp:127.0.0.1:2222-:22"));
        assert!(text.contains("-qmp tcp:127.0.0.1:4455,"));
    }

    #[test]
    fn the_private_network_goes_through_the_filter() {
        for private_network in [true, false] {
            let (_dir, args) = build(&Config {
                private_network,
                ..Config::default()
            });
            let text = args.join(" ");
            assert_eq!(text.contains("-netdev user,id=net0"), !private_network);
            assert_eq!(text.contains("-netdev stream,id=net0,"), private_network);
            assert!(!private_network || text.contains("addr.host=127.0.0.1,addr.port=4456"));
        }
    }

    #[test]
    fn extra_arguments_come_last() {
        let (_dir, args) = build(&Config {
            extra_args: vec!["-snapshot".into()],
            ..Config::default()
        });
        assert_eq!(args.last().unwrap(), "-snapshot");
    }

    #[test]
    fn detects_image_formats() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("image");
        fs::write(&file, b"QFI\xfb").unwrap();
        assert_eq!(image_format(&file).unwrap(), "qcow2");
        fs::write(&file, [0; 512]).unwrap();
        assert_eq!(image_format(&file).unwrap(), "raw");
        fs::write(&file, b"").unwrap();
        assert!(image_format(&file).is_err());
    }
}
