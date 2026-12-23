//! A new Mac that deletes itself when it closes.
//!
//! Its disk only holds what differs from the installed macOS, and reads the rest
//! from there without changing it. So it needs no download and little space. The
//! script that wipes macOS then makes it like new.

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};

use crate::{Config, Status, Vm, config, first_start, qemu, vm::in_use, wipe};

pub const FOLDER: &str = "temporary-mac";
pub const NOTICE: &str = "It starts like new, and everything in it is DELETED when you \
    close it. Your own macOS does not change, but dangerous software could still find \
    traces of your files. This takes a few minutes.";

/// Open while the Mac is made, when its VM is off for a moment.
const LOCK: &str = "making.lock";
/// Exists once the Mac is ready to use, so closing it deletes it.
const READY: &str = "ready";

/// Makes a new Mac and starts it. With `automatic`, it has a user already;
/// otherwise Apple's setup asks for one. Returns a message for the user.
pub fn start(vm: &Vm, automatic: bool, progress: &dyn Fn(String)) -> Result<String> {
    ensure!(!is_temporary(&vm.home), "this is a temporary Mac already");
    vm.ensure_stopped()?;
    let disk = vm.disk();
    ensure!(
        disk.exists(),
        "install macOS first; this makes a copy of it"
    );
    ensure!(!in_use(&disk), "{} is in use", disk.display());
    ensure!(
        vm.opencore().is_dir(),
        "this needs OpenCore as a folder, not as a disk image"
    );
    let folder = vm.home.join(FOLDER);
    clean_up(vm);
    ensure!(
        !folder.exists(),
        "cannot delete {}; close other windows of Potato VM",
        folder.display()
    );

    progress("Making a temporary Mac".into());
    let result = make(vm, &folder, automatic, progress);
    if result.is_err() {
        // QEMU needs a moment to let go of the files.
        delete(&folder, 20);
    }
    result?;
    Ok(if automatic {
        format!(
            "Your temporary Mac restarts once, then starts with the user {}, whose password is \
             {}. Closing it deletes it.",
            first_start::USER,
            first_start::PASSWORD
        )
    } else {
        "Your temporary Mac is starting. Set it up when it asks for your country. Closing it \
         deletes it."
            .into()
    })
}

fn make(vm: &Vm, folder: &Path, automatic: bool, progress: &dyn Fn(String)) -> Result<()> {
    fs::create_dir(folder).with_context(|| format!("cannot create {}", folder.display()))?;
    let _lock = fs::File::create(folder.join(LOCK))?;
    let config = settings(vm, automatic);
    config.save(folder)?;
    let new = Vm {
        home: folder.into(),
        config,
    };
    copy_folder(&vm.opencore(), &new.opencore()).context("cannot copy the bootloader")?;
    let disk = std::path::absolute(vm.disk())?;
    new.qemu()?.run_img(&[
        "create".as_ref(),
        "-q".as_ref(),
        "-fqcow2".as_ref(),
        "-F".as_ref(),
        qemu::image_format(&disk)?.as_ref(),
        "-b".as_ref(),
        disk.as_ref(),
        new.disk().as_ref(),
    ])?;
    wipe::empty(
        &new,
        "Making it like new; do not touch its window, it does everything by itself",
        progress,
    )?;
    progress("Starting the temporary Mac".into());
    fs::write(folder.join(READY), "")?;
    new.start()
}

/// The user's settings, without everything that connects macOS to this PC.
fn settings(vm: &Vm, automatic: bool) -> Config {
    let own = Config::default();
    Config {
        name: "Temporary Mac".into(),
        skip_setup: automatic,
        private_network: true,
        shared_folder: false,
        shared_folder_path: own.shared_folder_path,
        shared_clipboard: false,
        microphone: false,
        usb_devices: Vec::new(),
        ssh_port: None,
        extra_args: Vec::new(),
        disk: own.disk,
        opencore: own.opencore,
        firmware_vars: own.firmware_vars,
        qemu_dir: vm.config.qemu_dir.as_ref().map(|dir| vm.home.join(dir)),
        ..vm.config.clone()
    }
}

/// Whether the data folder is one that this module made.
pub(crate) fn is_temporary(home: &Path) -> bool {
    home.file_name().is_some_and(|name| name == FOLDER)
}

/// The temporary Mac of this data folder, if it runs. Both use one control port,
/// so only one of the two can run.
pub fn running(vm: &Vm) -> Option<Vm> {
    let new = Vm::open(vm.home.join(FOLDER)).ok()?;
    let disk = new.disk();
    (disk.exists() && in_use(&disk)).then_some(new)
}

/// Deletes a temporary Mac that stayed, as after a power cut.
pub fn clean_up(vm: &Vm) {
    let folder = vm.home.join(FOLDER);
    let busy = [
        folder.join(LOCK),
        folder.join(config::Config::default().disk),
    ]
    .iter()
    .any(|file| file.exists() && in_use(file));
    if !busy {
        delete(&folder, 1);
    }
}

/// Deletes the Mac when it closed. The process that watches its window runs
/// this, except while the Mac is made, when `ready` is false.
pub(crate) fn delete_when_closed(vm: &Vm, ready: bool) {
    if !ready || !is_temporary(&vm.home) {
        return;
    }
    let disk = vm.disk();
    // It waits for QEMU to let go of the disk, too. An error can pass.
    while !matches!(vm.status(), Ok(Status::Stopped)) || (disk.exists() && in_use(&disk)) {
        thread::sleep(Duration::from_secs(1));
    }
    delete(&vm.home, 60);
}

pub(crate) fn is_ready(home: &Path) -> bool {
    is_temporary(home) && home.join(READY).exists()
}

/// Deletes only a folder that `make` made; its settings come first there and go
/// last here.
fn delete(folder: &Path, tries: u32) {
    let settings = folder.join(config::FILE_NAME);
    if !is_temporary(folder) || !settings.exists() {
        // Empty if `make` stopped right at the start.
        let _ = fs::remove_dir(folder);
        return;
    }
    for attempt in 0..tries {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(500));
        }
        let mut gone = true;
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path != settings {
                // Links are removed, not followed.
                let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                gone &= if is_folder {
                    fs::remove_dir_all(&path).is_ok()
                } else {
                    fs::remove_file(&path).is_ok()
                };
            }
        }
        if gone && fs::remove_dir_all(folder).is_ok() {
            return;
        }
    }
}

fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target: PathBuf = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        } else {
            bail!("{} is a link", entry.path().display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vm(home: &Path) -> Vm {
        let mut vm = Vm::open(home.into()).unwrap();
        // Nothing listens here.
        vm.config.control_port = 1;
        vm
    }

    #[test]
    fn has_no_connection_to_this_pc() {
        let mut vm = vm(Path::new("data"));
        vm.config = Config {
            private_network: false,
            shared_folder: true,
            shared_folder_path: "C:/Users".into(),
            shared_clipboard: true,
            microphone: true,
            usb_devices: vec![r"USB\VID_FFFF&PID_FFFE\1".into()],
            ssh_port: Some(2222),
            extra_args: vec!["-usb".into()],
            disk: "D:/mac.qcow2".into(),
            memory_mb: 6144,
            ..vm.config
        };
        for automatic in [true, false] {
            let config = settings(&vm, automatic);
            let expected = Config {
                name: "Temporary Mac".into(),
                skip_setup: automatic,
                control_port: 1,
                memory_mb: 6144,
                ..Config::default()
            };
            assert_eq!(config, expected);
        }
    }

    #[test]
    fn needs_an_installed_macos() {
        let dir = tempfile::tempdir().unwrap();
        let error = start(&vm(dir.path()), true, &|_| ()).unwrap_err();
        assert!(error.to_string().contains("install macOS first"));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn deletes_only_its_own_files() {
        let dir = tempfile::tempdir().unwrap();
        let vm = vm(dir.path());
        fs::write(vm.disk(), "mine").unwrap();
        let folder = dir.path().join(FOLDER);
        fs::create_dir_all(folder.join("opencore/EFI")).unwrap();
        fs::write(folder.join("macos.qcow2"), "temporary").unwrap();
        // Without the settings, somebody else made the folder.
        clean_up(&vm);
        assert!(folder.join("macos.qcow2").exists());

        vm.config.save(&folder).unwrap();
        assert!(running(&vm).is_none());
        #[cfg(windows)]
        {
            let _open = fs::File::open(folder.join("macos.qcow2")).unwrap();
            assert!(running(&vm).is_some());
            clean_up(&vm);
            assert!(folder.join("opencore/EFI").exists());
        }
        clean_up(&vm);
        assert!(!folder.exists() && vm.disk().exists());
    }

    #[test]
    fn stays_while_it_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let mut vm = vm(dir.path());
        let folder = dir.path().join(FOLDER);
        vm.config.save(&folder).unwrap();
        vm.home = folder.clone();
        assert!(!is_ready(&folder));
        delete_when_closed(&vm, false);
        assert!(folder.exists());
        fs::write(folder.join(READY), "").unwrap();
        assert!(is_ready(&folder));
        delete_when_closed(&vm, true);
        assert!(!folder.exists());
    }
}
