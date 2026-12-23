//! Makes an installed macOS like new, without installing it again.
//!
//! macOS keeps its own files on a sealed volume, and everything else on a Data
//! volume. A script in Apple's recovery system empties the Data volume and fills
//! it from the template that macOS brings for new Macs. The volumes themselves
//! stay, as macOS links them to each other.

use std::{
    fs, thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail, ensure};

use crate::{
    Status, Vm, first_start, install, qemu::Installer, sharing::guest, snapshot, vm::in_use,
};

pub const WARNING: &str = "This DELETES all your files, apps, accounts and settings in macOS, \
    and all snapshots. It cannot be undone.";

/// What to expect after `wipe`.
pub fn done(vm: &Vm) -> String {
    if vm.config.skip_setup {
        format!(
            "macOS is like new. It restarts once, then starts with the user {}, whose password is {}.",
            first_start::USER,
            first_start::PASSWORD
        )
    } else {
        "macOS is like new. When it asks for your country, set it up again.".into()
    }
}

const TIMEOUT: Duration = Duration::from_secs(20 * 60);
const POLL: Duration = Duration::from_secs(2);

/// Wipes macOS and starts it again. The caller must have the user's agreement.
pub fn wipe(vm: &Vm, progress: &dyn Fn(String)) -> Result<()> {
    empty(
        vm,
        "Wiping macOS; do not touch its window, it does everything by itself",
        progress,
    )?;
    // `start` also removes the variables that ask for the recovery system.
    progress("Starting macOS".into());
    vm.start()
}

/// Makes macOS like new and leaves the VM off. `message` tells the user what
/// happens in the window.
pub(crate) fn empty(vm: &Vm, message: &str, progress: &dyn Fn(String)) -> Result<()> {
    ensure!(vm.status()? == Status::Stopped, "shut down the VM first");
    let disk = vm.disk();
    ensure!(disk.exists(), "macOS is not installed");
    ensure!(!in_use(&disk), "{} is in use", disk.display());
    ensure!(
        vm.opencore().is_dir(),
        "this needs OpenCore as a folder, not as a disk image"
    );

    let installer = Installer {
        recovery: None,
        script: install::write_script(vm, &script())?,
    };
    // Old variables can name macOS as the system to start.
    let _ = fs::remove_file(vm.firmware_vars());
    progress("Starting the recovery system of macOS".into());
    vm.start_with(Some(installer))?;
    install::run_script(vm, progress)?;

    progress(message.into());
    let deadline = Instant::now() + TIMEOUT;
    let mut wiped = false;
    while vm.status()? != Status::Stopped {
        // At the end, the script writes to its own disk. The changes are not kept.
        // The VM can turn off at any moment, so an error only means "not now".
        wiped |= install::written(vm, "script").is_ok_and(|bytes| bytes > install::SCRIPT_WRITES);
        if Instant::now() >= deadline {
            bail!("wiping macOS takes too long; look at the macOS window");
        }
        thread::sleep(POLL);
    }
    ensure!(
        wiped,
        "the VM was turned off before macOS was wiped; wipe it again"
    );

    // Snapshots still hold the old files.
    if snapshot::supported(vm)? {
        for old in snapshot::list(vm)? {
            snapshot::delete(vm, &old.name)?;
        }
    }
    Ok(())
}

/// Recovery has few tools, so this uses little more than the shell itself.
const PREPARE_AND_WIPE: &str = r#"# Started by Potato VM in macOS Recovery.
mkdir /tmp/potato 2>/dev/null || exit 0
stop() { echo; echo "Potato VM did not wipe macOS: $1"; exit 1; }
group() {
    diskutil info "$1" 2>/dev/null | while read -r line; do
        case "$line" in "APFS Volume Group:"*) echo "${line##* }" ;; esac
    done
}
for number in 0 1 2 3 4 5 6 7 8 9 10 11 12; do
    diskutil mountDisk disk$number >/dev/null 2>&1
done
template=System/Library/Templates/Data
for volume in /Volumes/*; do
    [ -d "$volume/$template" ] && [ -n "$(group "$volume")" ] && system=$volume
done
[ -n "$system" ] || stop "it cannot find macOS."
for volume in /Volumes/*; do
    [ "$volume" != "$system" ] && [ "$(group "$volume")" = "$(group "$system")" ] && data=$volume
done
[ -d "$data/private/var/db" ] || stop "it cannot open the disk with your files."
echo "Wiping $data. The VM turns off when this is done."
# Potato VM sees this much writing, and knows that the script runs.
dd if=/dev/zero of="$data/potato" bs=1048576 count=128 2>/dev/null
sync
chflags -R 0 "$data" 2>/dev/null
for item in "$data"/* "$data"/.[!.]*; do
    rm -rf "$item" 2>/dev/null
done
ditto "$system/$template" "$data" || stop "it cannot copy Apple's template."
[ -d "$data/private/var/db" ] || stop "Apple's template is not complete."
[ -e "$data/private/var/db/.AppleSetupDone" ] && stop "old files are still there."
for old in "$data/Users"/*; do
    case "$old" in */Shared | */Guest | */\*) ;; *) stop "old files are still there." ;; esac
done
"#;

const FINISH: &str = r#"diskutil apfs updatePreboot "$system" >/dev/null 2>&1
sync
# This tells Potato VM that all went well. It looks every few seconds.
dd if=/dev/zero of="${0%/*}/done" bs=1048576 count=8 2>/dev/null
sync
sleep 10
shutdown -h now
"#;

fn script() -> String {
    [PREPARE_AND_WIPE, first_start::COPY, guest::COPY, FINISH].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_checks_before_it_deletes() {
        let script = script();
        let delete = script.find("rm -rf").unwrap();
        assert_eq!(script.matches("rm -rf").count(), 1);
        assert!(script.find("cannot find macOS").unwrap() < delete);
        assert!(script.find("cannot open the disk").unwrap() < delete);
        assert!(script.find("${0%/*}/done").unwrap() > delete);
        assert!(!script.contains('\r'));
    }

    #[test]
    fn needs_an_installed_macos() {
        let dir = tempfile::tempdir().unwrap();
        let mut vm = Vm::open(dir.path().into()).unwrap();
        vm.config.control_port = 1;
        let error = wipe(&vm, &|_| ()).unwrap_err();
        assert!(error.to_string().contains("not installed"));
    }
}
