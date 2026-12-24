//! `potato`: run a macOS virtual machine from the terminal.

mod live;
mod tui;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use potato_core::{
    Status, Vm,
    capture::{self, Recording},
    check::{self, Level},
    components, config, graphics, install, opencore, snapshot, space, temporary, uninstall,
    update::{self, Version},
    usb, vm, wipe,
};

#[derive(Parser)]
#[command(
    name = "potato",
    version,
    about = "Run a macOS virtual machine on Windows"
)]
struct Cli {
    /// Folder with the VM's disk and settings
    #[arg(long, global = true, env = config::HOME_VAR)]
    home: Option<PathBuf>,
    /// Opens the menu when left out
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Create the data folder and a settings file
    Init,
    /// Download macOS from Apple and install it
    Install {
        /// Agree to Apple's macOS license, https://www.apple.com/legal/sla
        #[arg(long)]
        accept_license: bool,
    },
    /// Make macOS like new: delete all files, apps, accounts and settings in it
    Wipe {
        /// Confirm that it cannot be undone
        #[arg(long)]
        yes: bool,
    },
    /// Delete macOS with everything in it, snapshots too
    Uninstall {
        /// Also delete the settings, all downloaded files and Potato VM itself
        #[arg(long)]
        everything: bool,
        /// Confirm that it cannot be undone
        #[arg(long)]
        yes: bool,
    },
    /// Copy an existing macOS disk image into the data folder
    Import { disk: PathBuf },
    /// Build the bootloader folder; downloads the parts unless you name them
    Opencore {
        /// OpenCore release archive
        #[arg(long, requires_all = ["lilu", "virtualsmc"])]
        opencore: Option<PathBuf>,
        /// Lilu release archive
        #[arg(long, requires_all = ["opencore", "virtualsmc"])]
        lilu: Option<PathBuf>,
        /// VirtualSMC release archive
        #[arg(long, requires_all = ["opencore", "lilu"])]
        virtualsmc: Option<PathBuf>,
        /// Arguments for the macOS kernel
        #[arg(long, default_value = opencore::BOOT_ARGS, allow_hyphen_values = true)]
        boot_args: String,
    },
    /// Turn graphics acceleration on or off
    #[command(subcommand)]
    Graphics(GraphicsAction),
    /// Check that the VM can start
    Check,
    /// Replace this program with the latest release
    Update,
    /// Start the VM
    Start,
    /// Start a new Mac that is deleted when you close it
    Temporary {
        /// Set it up yourself, instead of starting with a ready user
        #[arg(long)]
        manual: bool,
    },
    /// Freeze macOS as it is, so it uses no processor time
    Pause,
    /// Let a paused macOS go on
    Resume,
    /// Ask macOS to shut down
    Stop {
        /// Turn the VM off at once; unsaved work is lost
        #[arg(long)]
        force: bool,
    },
    /// Switch the macOS window to full screen or back
    Fullscreen,
    /// Save a picture of the macOS screens in your Videos folder
    Screenshot {
        /// Only this screen, counted from the left; all of them when left out
        #[arg(long)]
        screen: Option<usize>,
    },
    /// Record a video of the macOS screens until you press Ctrl+C
    Record {
        /// Only this screen, counted from the left; all of them when left out
        #[arg(long)]
        screen: Option<usize>,
        /// Stop by itself after this time
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// Use USB devices of this PC in macOS
    #[command(subcommand)]
    Usb(UsbAction),
    /// Changes the driver of a USB device; `usb` runs this as administrator
    #[command(hide = true, name = usb::COMMAND)]
    UsbDriver { direction: String, device: String },
    /// Show whether the VM is running
    Status,
    /// Make the macOS disk file smaller, without its empty parts
    FreeSpace,
    /// Manage disk snapshots
    #[command(subcommand)]
    Snapshot(SnapshotAction),
    /// Show the end of the QEMU log
    Logs {
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
    },
    /// Print the QEMU command without running it
    Command,
    /// Look after the window and the network of a running VM; `start` runs this
    #[command(hide = true, name = vm::WATCH)]
    Watch,
}

#[derive(Subcommand)]
enum GraphicsAction {
    /// Install reims-vgpu and turn it on
    Install {
        /// A Windows release archive; downloads one when left out
        archive: Option<PathBuf>,
    },
    /// Use the installed reims-vgpu
    On,
    /// Use the basic display, which is slow but needs no GPU
    Off,
}

#[derive(Subcommand)]
enum UsbAction {
    /// List the USB devices of this PC
    List,
    /// Give a device to macOS; Windows cannot use it until you give it back
    Give {
        /// Its number in the list, such as 1234:abcd
        device: String,
    },
    /// Give a device back to Windows
    Return {
        /// Its number in the list, such as 1234:abcd
        device: String,
    },
}

#[derive(Subcommand)]
enum SnapshotAction {
    /// List snapshots
    List,
    /// Save the current disk contents
    Create { name: String },
    /// Replace the current disk contents with a snapshot
    Restore {
        name: String,
        /// Confirm that changes since the snapshot can be lost
        #[arg(long)]
        yes: bool,
    },
    /// Delete a snapshot
    Delete { name: String },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // This runs as administrator, so it does nothing else.
    if let Some(Action::UsbDriver { direction, device }) = &cli.command {
        std::process::exit(usb::run_elevated(device, direction == usb::TAKE));
    }
    // Settings that this version cannot read must not stop the next one.
    if let Some(Action::Update) = cli.command {
        return update();
    }
    let home = match cli.home {
        Some(home) => std::path::absolute(home)?,
        None => config::default_home()?,
    };
    let mut vm = Vm::open(home)?;
    match cli.command {
        None => tui::run(vm)?,
        Some(action) => run(&mut vm, action)?,
    }
    Ok(())
}

const PAUSED: &str = "macOS is paused. It keeps its memory. Choose Resume to go on.";
const RESUMED: &str = "macOS goes on where it was.";
const INPUT: &str = "keyboards and mice stay in Windows; macOS gets their input anyway";

fn print(text: String) {
    println!("{text}");
}

/// Starts the VM. Returns a message for the user.
fn start(vm: &Vm) -> Result<String> {
    vm.start()?;
    let mut message = String::from("The VM is running.");
    if vm.config.accelerated() {
        message += " Press Ctrl+Alt+Win to give the keyboard back to Windows.";
    }
    Ok(message)
}

/// USB devices for the user to choose from: those that are plugged in, and those
/// of macOS that are not.
fn usb_devices(vm: &Vm) -> Result<Vec<UsbDevice>> {
    // A temporary Mac gets no USB devices.
    let waiting = temporary::running(vm).is_some();
    let mut devices: Vec<_> = usb::devices()?
        .into_iter()
        .map(|device| UsbDevice {
            place: if vm.config.usb_devices.contains(&device.id) {
                Place::MacOs
            } else if device.taken {
                Place::Free
            } else if device.input {
                Place::Input
            } else {
                Place::Windows
            },
            name: device.name,
            id: device.id,
            bluetooth: device.bluetooth,
            waiting,
        })
        .collect();
    for id in &vm.config.usb_devices {
        if !devices.iter().any(|device| device.id == *id) {
            let (vendor, product) = usb::model(id).unwrap_or_default();
            devices.push(UsbDevice {
                id: id.clone(),
                name: format!("Not plugged in, {vendor:04x}:{product:04x}"),
                place: Place::MacOs,
                bluetooth: false,
                waiting,
            });
        }
    }
    Ok(devices)
}

struct UsbDevice {
    id: String,
    name: String,
    place: Place,
    bluetooth: bool,
    /// Another macOS runs, so the user's own one cannot use it now.
    waiting: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Windows,
    MacOs,
    /// It has the driver that macOS needs, but macOS does not have it.
    Free,
    /// A keyboard or a mouse stays in Windows. macOS gets their input anyway.
    Input,
}

impl UsbDevice {
    /// The number that commands take, such as `1234:abcd`.
    fn number(&self) -> String {
        let (vendor, product) = usb::model(&self.id).unwrap_or_default();
        format!("{vendor:04x}:{product:04x}")
    }

    fn place(&self) -> &'static str {
        match self.place {
            Place::Windows => "in Windows",
            Place::MacOs if self.waiting => "waits for your own macOS",
            Place::MacOs => "in macOS",
            Place::Free => "ready for macOS",
            Place::Input => "keyboard or mouse, stays in Windows",
        }
    }
}

fn find_usb(vm: &Vm, number: &str) -> Result<UsbDevice> {
    let mut found: Vec<_> = usb_devices(vm)?
        .into_iter()
        .filter(|device| {
            device.number().eq_ignore_ascii_case(number) || device.id.eq_ignore_ascii_case(number)
        })
        .collect();
    ensure!(
        found.len() < 2,
        "several devices have this number; use the menu"
    );
    found
        .pop()
        .with_context(|| format!("no device has the number {number}; see: potato usb list"))
}

/// Gives a USB device to macOS, or back to Windows. Returns a message for the
/// user.
fn move_usb(home: &Path, device: &str, to_macos: bool) -> Result<String> {
    if to_macos {
        Vm::open(home.into())?.can_give_usb(device)?;
        usb::switch(device, true)?;
        // The question of Windows can stay open for long, so the settings may
        // have changed.
        let mut vm = Vm::open(home.into())?;
        if let Err(error) = vm.give_usb(device) {
            return Err(match usb::switch(device, false) {
                Ok(()) => error,
                Err(second) => error.context(format!(
                    "macOS did not get the device, and Windows does not have it back: {second:#}"
                )),
            });
        }
        return Ok(if matches!(vm.status(), Ok(Status::Stopped)) {
            "macOS gets the device the next time it starts.".into()
        } else {
            "macOS gets the device now. If it does not appear, plug it in again.".into()
        });
    }
    // macOS lets go of it first.
    let mut vm = Vm::open(home.into())?;
    let known = vm.config.usb_devices.iter().any(|id| id == device);
    vm.take_back_usb(device)?;
    if let Err(error) = usb::switch(device, false) {
        // Some errors come after Windows took the device back.
        if known && usb::is_taken(device) {
            Vm::open(home.into())?.give_usb(device)?;
        }
        return Err(error);
    }
    Ok("Windows has the device again.".into())
}

fn update() -> Result<()> {
    match update::newer()? {
        Some(version) => {
            update::install(version, &print)?;
            println!("Potato VM is now version {version}");
        }
        None => println!("{}", latest()),
    }
    Ok(())
}

fn latest() -> String {
    format!(
        "You already have the latest version, {}.",
        Version::current()
    )
}

/// Deletes macOS, all files of Potato VM and, once it ends, this program.
/// Returns a message for the user.
fn uninstall_everything(vm: &Vm) -> Result<String> {
    let left = uninstall::delete_files(vm)?;
    uninstall::delete_program()?;
    Ok(uninstall::done(&left))
}

fn run(vm: &mut Vm, action: Action) -> Result<()> {
    match action {
        Action::Init => {
            let path = vm.home.join(config::FILE_NAME);
            if path.exists() {
                bail!("{} already exists", path.display());
            }
            vm.config.save(&vm.home)?;
            println!("Created {}", path.display());
        }
        Action::Install { accept_license } => {
            if !accept_license {
                bail!(
                    "{}\nAdd --accept-license if you agree to it",
                    install::question(vm)
                );
            }
            install::install(vm, &print)?;
            println!("{}", install::started(vm));
        }
        Action::Wipe { yes } => {
            if !yes {
                bail!("{}\nAdd --yes to continue", wipe::WARNING);
            }
            wipe::wipe(vm, &print)?;
            println!("{}", wipe::done(vm));
        }
        Action::Uninstall {
            everything: true,
            yes,
        } => {
            if !yes {
                bail!("{}\nAdd --yes to continue", uninstall::WARNING);
            }
            println!("{}", uninstall_everything(vm)?);
        }
        Action::Uninstall { yes, .. } => {
            if !yes {
                bail!(
                    "this deletes macOS with all files, apps and snapshots in it; add --yes to continue"
                );
            }
            install::uninstall(vm)?;
            println!("macOS is uninstalled");
        }
        Action::Import { disk } => {
            println!("Copying the disk. This can take a few minutes.");
            println!("Created {}", vm.import(&disk)?.display());
            components::set_up(vm, &print)?;
        }
        Action::Opencore {
            opencore,
            lilu,
            virtualsmc,
            boot_args,
        } => {
            if let (Some(opencore), Some(lilu), Some(virtualsmc)) = (&opencore, &lilu, &virtualsmc)
            {
                let archives = opencore::Archives {
                    opencore,
                    lilu,
                    virtualsmc,
                };
                opencore::build(&archives, &vm.opencore(), &boot_args)?;
            } else {
                components::build_opencore(vm, &boot_args, &print)?;
            }
            println!("Created {}", vm.opencore().display());
        }
        Action::Graphics(action) => {
            match action {
                GraphicsAction::Install {
                    archive: Some(archive),
                } => vm.install_graphics(&archive)?,
                GraphicsAction::Install { archive: None } => {
                    components::install_graphics(vm, &print)?;
                    vm.set_graphics(graphics::REIMS_VGPU)?;
                }
                GraphicsAction::On => vm.set_graphics(graphics::REIMS_VGPU)?,
                GraphicsAction::Off => vm.set_graphics(graphics::BASIC)?,
            }
            println!("The VM uses {} the next time it starts", vm.config.graphics);
        }
        Action::Check => {
            let checks = check::run(vm);
            for check in &checks {
                let mark = match check.level {
                    Level::Ok => "ok",
                    Level::Warning => "warning",
                    Level::Error => "error",
                };
                println!("{mark:<8} {:<13} {}", check.name, check.detail);
            }
            if checks.iter().any(|check| check.level == Level::Error) {
                bail!("the VM cannot start yet");
            }
        }
        Action::Start => println!("{}", start(vm)?),
        Action::Watch => vm.watch()?,
        Action::Temporary { manual } => {
            println!("{}", temporary::start(vm, !manual, &print)?);
        }
        Action::Pause => {
            vm.pause()?;
            println!("macOS is paused. It keeps its memory. To go on: potato resume");
        }
        Action::Resume => {
            vm.resume()?;
            println!("{RESUMED}");
        }
        Action::Stop { force: true } => {
            vm.force_stop()?;
            println!("The VM is off");
        }
        Action::Stop { force: false } => {
            vm.shut_down()?;
            println!("Asked macOS to shut down. Apps may ask you to save first.");
        }
        Action::Fullscreen => {
            let on = vm.toggle_full_screen()?;
            println!("Full screen is {}", if on { "on" } else { "off" });
        }
        Action::Screenshot { screen } => println!("{}", capture::screenshot(vm, screen)?),
        Action::Record { screen, seconds } => {
            let recording = Recording::start(vm, screen)?;
            println!("Recording. Press Ctrl+C to stop.");
            while !recording.is_finished() {
                if seconds.is_some_and(|most| recording.time().as_secs() >= most) {
                    recording.stop();
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            println!("{}", recording.wait()?);
        }
        Action::Usb(action) => match action {
            UsbAction::List => {
                for device in usb_devices(vm)? {
                    println!("{}  {} ({})", device.number(), device.name, device.place());
                }
            }
            UsbAction::Give { device } => {
                let device = find_usb(vm, &device)?;
                ensure!(device.place != Place::Input, "{INPUT}");
                ensure!(device.place != Place::MacOs, "macOS already has it");
                if device.bluetooth {
                    println!(
                        "Bluetooth stops in Windows. Answer No if your keyboard or mouse uses it."
                    );
                }
                println!("Windows now asks for permission to change the driver.");
                println!("{}", move_usb(&vm.home, &device.id, true)?);
            }
            UsbAction::Return { device } => {
                let device = find_usb(vm, &device)?;
                ensure!(
                    matches!(device.place, Place::MacOs | Place::Free),
                    "Windows already has it"
                );
                println!("Windows now asks for permission to change the driver.");
                println!("{}", move_usb(&vm.home, &device.id, false)?);
            }
        },
        Action::Update | Action::UsbDriver { .. } => unreachable!("main handles it"),
        Action::Status => println!("{}", vm.status()?),
        Action::FreeSpace => println!("{}", space::free_up(vm, &print)?),
        Action::Snapshot(action) => run_snapshot(vm, action)?,
        Action::Logs { lines } => println!(
            "{}",
            temporary::running(vm)
                .as_ref()
                .unwrap_or(vm)
                .log_tail(lines)
        ),
        Action::Command => {
            let (program, args) = vm.command()?;
            println!("{}", program.display());
            for arg in args {
                println!("  {}", arg.display());
            }
        }
    }
    Ok(())
}

fn run_snapshot(vm: &Vm, action: SnapshotAction) -> Result<()> {
    match action {
        SnapshotAction::List => {
            for snapshot in snapshot::list(vm)? {
                println!("{}", snapshot.name);
            }
        }
        SnapshotAction::Create { name } => {
            snapshot::create(vm, &name)?;
            println!("Created {name}");
        }
        SnapshotAction::Restore { name, yes } => {
            if !yes {
                bail!("this replaces the current disk contents; add --yes to continue");
            }
            snapshot::restore(vm, &name)?;
            println!("Restored {name}");
        }
        SnapshotAction::Delete { name } => {
            snapshot::delete(vm, &name)?;
            println!("Deleted {name}");
        }
    }
    Ok(())
}
