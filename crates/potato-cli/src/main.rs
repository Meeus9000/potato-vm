//! `potato`: run a macOS virtual machine from the terminal.

mod tui;

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use potato_core::{
    Vm,
    check::{self, Level},
    components, config, graphics, install, opencore, snapshot, uninstall, vm, wipe,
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
    /// Start the VM
    Start,
    /// Ask macOS to shut down
    Stop {
        /// Turn the VM off at once; unsaved work is lost
        #[arg(long)]
        force: bool,
    },
    /// Switch the macOS window to full screen or back
    Fullscreen,
    /// Show whether the VM is running
    Status,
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
        Action::Status => println!("{}", vm.status()?),
        Action::Snapshot(action) => run_snapshot(vm, action)?,
        Action::Logs { lines } => println!("{}", vm.log_tail(lines)),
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
