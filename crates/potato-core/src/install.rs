//! Installs macOS on a new disk, without any help from the user.
//!
//! The VM starts Apple's recovery system. Its Terminal then runs a script from
//! a small extra disk, which erases the empty macOS disk and starts Apple's own
//! installer. That installer downloads macOS from Apple.

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    Status, Vm, check, components, first_start, host,
    qemu::Installer,
    qmp::Qmp,
    recovery,
    screen::Screen,
    sharing::{self, guest},
    vm::in_use,
};

pub const LICENSE: &str = "Installing macOS means that you accept Apple's license, \
    https://www.apple.com/legal/sla. It allows macOS only on Apple computers.";
/// What the user has to agree to before `install`.
pub fn question(vm: &Vm) -> String {
    match components::notice(vm) {
        Some(notice) => format!("{LICENSE} {notice}"),
        None => LICENSE.into(),
    }
}

const STARTED: &str = "Apple's installer is running. It downloads about 18 GB and restarts \
    the VM by itself.";
/// What to expect once the installer runs.
pub fn started(vm: &Vm) -> String {
    if vm.config.skip_setup {
        format!(
            "{STARTED} It then starts with the user {}, whose password is {}.",
            first_start::USER,
            first_start::PASSWORD
        )
    } else {
        format!("{STARTED} When it asks for your country, macOS is ready to set up.")
    }
}

/// The disk file starts small and grows up to this size.
const DISK_GB: u64 = 128;
/// Room for the download, the unpacked system and some of the user's files.
const LEAST_FREE_GB: u64 = 60;
pub(crate) const FOLDER: &str = "installer";
const SCRIPT: &str = "potato.sh";
const RECOVERY_STARTS: Duration = Duration::from_secs(30);
const TERMINAL_OPENS: Duration = Duration::from_secs(4);
const SCREEN_SETTLES: Duration = Duration::from_secs(1);
const SCRIPT_STARTS: Duration = Duration::from_secs(12);
/// The scripts write more than this at once. macOS itself writes less to a disk
/// that it only opens.
pub(crate) const SCRIPT_WRITES: u64 = 1 << 20;
const START_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Downloads macOS from Apple and starts to install it. The caller must have
/// the user's agreement to Apple's license. Returns when Apple's installer
/// runs in the VM.
pub fn install(vm: &Vm, progress: &dyn Fn(String)) -> Result<()> {
    ensure!(vm.status()? == Status::Stopped, "shut down the VM first");
    let disk = vm.disk();
    ensure!(
        !disk.exists(),
        "macOS is already installed; uninstall it first"
    );
    check::host_is_ready(vm)?;
    fs::create_dir_all(&vm.home)?;
    if let Some(free) = host::free_disk_gb(&vm.home) {
        ensure!(
            free >= LEAST_FREE_GB,
            "macOS needs {LEAST_FREE_GB} GB of free space, but only {free} GB is left"
        );
    }

    components::set_up(vm, progress)?;
    // Without acceleration, the user has to install QEMU.
    let qemu = vm.qemu()?;
    let installer = prepare(vm, progress)?;
    // Old variables can name an earlier system as the one to start.
    let _ = fs::remove_file(vm.firmware_vars());
    qemu.run_img(&[
        "create".as_ref(),
        "-q".as_ref(),
        "-fqcow2".as_ref(),
        disk.as_ref(),
        format!("{DISK_GB}G").as_ref(),
    ])?;

    progress("Starting Apple's recovery system".into());
    if let Err(error) = vm.start_with(Some(installer)) {
        // The disk is still empty, and would look like an installed macOS.
        let _ = fs::remove_file(&disk);
        return Err(error);
    }
    run_script(vm, progress)
}

/// Deletes macOS with everything in it. The settings, the bootloader and the
/// graphics files stay, so macOS can be installed again.
pub fn uninstall(vm: &Vm) -> Result<()> {
    ensure!(vm.status()? == Status::Stopped, "shut down the VM first");
    let disk = vm.disk();
    ensure!(disk.exists(), "macOS is not installed");
    ensure!(!in_use(&disk), "{} is in use", disk.display());
    fs::remove_file(&disk).with_context(|| format!("cannot delete {}", disk.display()))?;
    let _ = fs::remove_file(vm.firmware_vars());
    clean_up(&vm.home);
    Ok(())
}

/// Deletes the installer's files once the VM starts without them.
pub fn clean_up(home: &Path) {
    let _ = fs::remove_dir_all(home.join(FOLDER));
}

/// Puts the script in a folder that becomes a small disk.
pub(crate) fn write_script(vm: &Vm, script: &str) -> Result<PathBuf> {
    let folder = vm.home.join(FOLDER).join("script");
    fs::create_dir_all(&folder).with_context(|| format!("cannot create {}", folder.display()))?;
    fs::write(folder.join(SCRIPT), script)?;
    first_start::write(&folder, vm.config.skip_setup)?;
    guest::write(&folder, sharing::port(vm.config.control_port))?;
    Ok(folder)
}

fn prepare(vm: &Vm, progress: &dyn Fn(String)) -> Result<Installer> {
    let folder = vm.home.join(FOLDER);
    let recovery = folder.join("recovery.qcow2");
    let installer = Installer {
        recovery: Some(recovery.clone()),
        script: write_script(vm, &script())?,
    };
    // Left from an installation that did not finish.
    if recovery.is_file() {
        return Ok(installer);
    }

    let download = folder.join("BaseSystem.dmg");
    recovery::download(&download, progress)?;
    progress("Unpacking the installer".into());
    let partial = folder.join("recovery.partial");
    vm.qemu()?.run_img(&[
        "convert".as_ref(),
        "-fdmg".as_ref(),
        "-Oqcow2".as_ref(),
        download.as_ref(),
        partial.as_ref(),
    ])?;
    fs::rename(&partial, &recovery)?;
    let _ = fs::remove_file(download);
    Ok(installer)
}

/// The size picks out the macOS disk, so nothing else can be erased.
fn script() -> String {
    let bytes = DISK_GB << 30;
    let copy_helpers = [first_start::COPY, guest::COPY].concat();
    format!(
        r#"# Started by Potato VM in macOS Recovery.
mkdir /tmp/potato 2>/dev/null || exit 0
for number in 0 1 2 3 4 5 6 7 8 9; do
    case "$(diskutil info disk$number 2>/dev/null)" in
        *"({bytes} Bytes)"*) disk=disk$number; break ;;
    esac
done
if [ -z "$disk" ]; then
    echo "Potato VM cannot find the empty disk."
    exit 1
fi
diskutil eraseDisk APFS "Macintosh HD" $disk || exit 1
data="/Volumes/Macintosh HD"
{copy_helpers}echo
echo "Installing macOS. This takes a while, and the VM restarts by itself."
"/Install macOS "*.app/Contents/Resources/startosinstall \
    --agreetolicense --nointeraction --volume "/Volumes/Macintosh HD"
echo "The installation stopped. Try again, or read the messages above."
rmdir /tmp/potato
"#
    )
}

/// Opens Terminal in Recovery and types the command, until the macOS disk
/// shows that the script runs. Space and Enter press buttons in any other
/// window, so a few letters without a meaning have to show up as text first.
pub(crate) fn run_script(vm: &Vm, progress: &dyn Fn(String)) -> Result<()> {
    let deadline = Instant::now() + START_TIMEOUT;
    thread::sleep(RECOVERY_STARTS);
    progress(
        "Starting the script; do not touch the macOS window, it does everything by itself".into(),
    );
    // Recovery writes a little to an installed macOS by itself.
    let before = written(vm, "macos")?;
    while Instant::now() < deadline {
        if vm.status()? == Status::Stopped {
            bail!("the VM was turned off before the script started");
        }
        vm.connect()?.press(&["shift", "meta_l", "t"])?;
        thread::sleep(TERMINAL_OPENS);
        let empty = Screen::of(vm)?;
        type_text(&mut vm.connect()?, "zzzzzzzzzzzz")?;
        thread::sleep(SCREEN_SETTLES);
        let is_terminal = Screen::of(vm)?.has_new_line_of_text(&empty);
        // Removes the letters again.
        vm.connect()?.press(&["ctrl", "u"])?;
        if !is_terminal {
            continue;
        }
        type_text(&mut vm.connect()?, &format!("sh /Volumes/*/{SCRIPT}"))?;
        vm.connect()?.press(&["ret"])?;
        thread::sleep(SCRIPT_STARTS);
        if written(vm, "macos")? > before + SCRIPT_WRITES {
            return Ok(());
        }
    }
    bail!("the script did not start; look at the macOS window")
}

/// Bytes written to one of the disks since the VM started.
pub(crate) fn written(vm: &Vm, disk: &str) -> Result<u64> {
    let reply = vm.connect()?.execute("query-blockstats")?;
    reply
        .as_array()
        .into_iter()
        .flatten()
        .find(|drive| drive["device"] == disk)
        .and_then(|drive| drive["stats"]["wr_bytes"].as_u64())
        .with_context(|| format!("QEMU has no disk named {disk}"))
}

fn type_text(qmp: &mut Qmp, text: &str) -> Result<()> {
    const KEY_TIME: Duration = Duration::from_millis(120);
    for letter in text.chars() {
        let upper = letter.is_ascii_uppercase();
        let key = match letter {
            ' ' => "spc".into(),
            '.' => "dot".into(),
            '/' => "slash".into(),
            '*' => "8".into(),
            other => other.to_ascii_lowercase().to_string(),
        };
        if upper || letter == '*' {
            qmp.press(&["shift", &key])?;
        } else {
            qmp.press(&[&key])?;
        }
        thread::sleep(KEY_TIME);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_erases_only_the_new_disk() {
        let script = script();
        assert!(script.contains(r#"*"(137438953472 Bytes)"*"#));
        assert_eq!(script.matches("eraseDisk").count(), 1);
        assert!(!script.contains('\r'));
    }

    #[test]
    fn installing_keeps_a_disk_and_uninstalling_deletes_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut vm = Vm::open(dir.path().into()).unwrap();
        // Nothing listens here, while a real VM may use the usual port.
        vm.config.control_port = 1;
        fs::write(vm.disk(), b"QFI\xfb data").unwrap();
        assert!(install(&vm, &|_| ()).is_err());
        assert!(vm.disk().exists());

        uninstall(&vm).unwrap();
        assert!(!vm.disk().exists());
        assert!(uninstall(&vm).is_err());
    }
}
