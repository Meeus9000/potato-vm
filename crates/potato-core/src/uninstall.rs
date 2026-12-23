//! Removes macOS and Potato VM itself from this PC.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};

use crate::{
    Config, Status, Vm, components, config, graphics, install, temporary, update, vm::in_use,
};

pub const WARNING: &str = "This DELETES macOS with everything in it, all snapshots and \
    settings, and Potato VM itself. It cannot be undone. Files in the shared folder stay.";

/// Deletes all files that Potato VM made for this VM. Returns the folders that
/// stay, as they hold files of the user.
pub fn delete_files(vm: &Vm) -> Result<Vec<PathBuf>> {
    ensure!(vm.status()? == Status::Stopped, "shut down the VM first");
    // Without Potato VM, Windows could not use them any more.
    let config = Config::load(&vm.home).unwrap_or_else(|_| vm.config.clone());
    ensure!(
        config.usb_devices.is_empty(),
        "give your USB devices back to Windows first, under USB devices in the menu"
    );
    let disk = vm.disk();
    ensure!(
        !disk.exists() || !in_use(&disk),
        "{} is in use",
        disk.display()
    );
    // The folder can hold other files, so this names each one. The largest and
    // most private file comes first, and the settings that name it come last.
    for file in [disk.clone(), partial(&disk), vm.firmware_vars()] {
        // Wrong settings must not delete a whole folder.
        if !file.is_dir() {
            delete(&file).with_context(|| format!("cannot delete {}", file.display()))?;
        }
    }
    let mut files = Vec::new();
    let opencore = vm.opencore();
    // A bootloader from somewhere else belongs to the user.
    if is_inside(&opencore, &vm.home) {
        files.extend([partial(&opencore), opencore]);
    }
    files.extend(
        [
            install::FOLDER,
            components::FOLDER,
            graphics::FOLDER,
            graphics::PARTIAL,
            temporary::FOLDER,
            "screen.ppm",
            "qemu.log",
            "qemu.pid",
            config::FILE_NAME,
        ]
        .map(|name| vm.home.join(name)),
    );
    for file in files {
        delete(&file).with_context(|| format!("cannot delete {}", file.display()))?;
    }

    // These work only for empty folders.
    let shared = vm.shared_folder();
    if is_inside(&shared, &vm.home) {
        let _ = fs::remove_dir(&shared);
    }
    let _ = fs::remove_dir(&vm.home);
    let mut left = vec![vm.home.clone()];
    if !is_inside(&shared, &vm.home) {
        left.push(shared);
    }
    left.retain(|folder| folder.exists());
    Ok(left)
}

/// What to tell the user at the end.
pub fn done(left: &[PathBuf]) -> String {
    let mut text = String::from("Potato VM and macOS are uninstalled.");
    for folder in left {
        text += &format!(
            "\nYour own files are still in {}. Delete the folder yourself if you do not need it.",
            folder.display()
        );
    }
    text
}

fn partial(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".partial");
    name.into()
}

/// Whether the path is below the folder, by its name alone.
fn is_inside(path: &Path, folder: &Path) -> bool {
    path != folder
        && path.starts_with(folder)
        && !path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
}

/// Deletes a file or a folder with its contents. Does not follow links.
fn delete(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(details) if details.is_dir() => fs::remove_dir_all(path),
        // A link to a folder.
        Ok(details) if details.is_symlink() => {
            fs::remove_file(path).or_else(|_| fs::remove_dir(path))
        }
        Ok(_) => fs::remove_file(path),
    }
}

/// Deletes this program as soon as it ends.
pub fn delete_program() -> Result<()> {
    delete_later(&std::env::current_exe()?)
}

/// Whether the folder is only for this program, as `install.ps1` makes it. An
/// update leaves the versions that it replaced.
fn is_own_folder(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|mut entries| {
        entries.all(|entry| {
            entry.is_ok_and(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name == "potato.exe" || update::is_left_over(name))
            })
        })
    })
}

/// Windows cannot delete a program that runs, so its command line waits for the
/// end, for up to two minutes. After an update, an old version can run too.
#[cfg(windows)]
fn delete_later(program: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let system = PathBuf::from(std::env::var_os("SystemRoot").context("SystemRoot is not set")?)
        .join("System32");
    let mut command = Command::new(system.join("cmd.exe"));
    let folder = program.parent().unwrap_or(program);
    // Cargo keeps a list of the programs that it installed.
    let cargo = folder.parent().filter(|root| {
        fs::read_to_string(root.join(".crates.toml")).is_ok_and(|list| list.contains("potato-cli "))
    });
    let (mut uninstall, mut clean_up) = ("", "");
    let mut old = "potato.old.exe";
    if let Some(root) = cargo {
        command.env("POTATO_ROOT", root);
        uninstall = r#"& cargo uninstall --root "%POTATO_ROOT%" potato-cli >nul 2>nul "#;
    } else if is_own_folder(folder) {
        remove_from_path(folder, &system);
        old = "potato.old*.exe";
        command
            .env("POTATO_FOLDER", folder)
            .env("POTATO_NEW", folder.join("potato.new.exe*"));
        // This deletes the folder only if it is empty.
        clean_up = r#" & del /f /q "%POTATO_NEW%" >nul 2>nul & rmdir "%POTATO_FOLDER%" >nul 2>nul"#;
    }
    // The paths are in variables, so no character in them can end the quotes.
    command
        .raw_arg(format!(
            r#"/d /v:off /s /c "(for /l %i in (1,1,120) do @if exist "%POTATO_PROGRAM%" (ping -n 2 127.0.0.1 >nul {uninstall}& del /f /q "%POTATO_PROGRAM%" >nul 2>nul)) & (for /l %i in (1,1,120) do @if exist "%POTATO_OLD%" (del /f /q "%POTATO_OLD%" >nul 2>nul & if exist "%POTATO_OLD%" ping -n 2 127.0.0.1 >nul)){clean_up}""#
        ))
        .env("POTATO_PROGRAM", program)
        .env("POTATO_OLD", folder.join(old))
        .env("NoDefaultCurrentDirectoryInExePath", "1")
        .current_dir(system)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot delete {}", program.display()))?;
    Ok(())
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Takes a folder out of the user's PATH, where `install.ps1` put it. An entry
/// that stays does no harm, so this does not report errors.
#[cfg(windows)]
fn remove_from_path(folder: &Path, system: &Path) {
    use std::os::windows::process::CommandExt;
    // Entries such as %USERPROFILE%\bin stay as they are. The last line tells
    // other programs that PATH changed.
    const SCRIPT: &str = r"
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
$path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
$left = @($path -split ';' | Where-Object {
    [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ne $env:POTATO_FOLDER
}) -join ';'
if ($left -ne $path) {
    $key.SetValue('Path', $left, $key.GetValueKind('Path'))
    [Environment]::SetEnvironmentVariable('POTATO_VM_INSTALLER', $null, 'User')
}";
    let _ = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("POTATO_FOLDER", folder)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(windows))]
fn delete_later(program: &Path) -> Result<()> {
    fs::remove_file(program).with_context(|| format!("cannot delete {}", program.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files as they are after some use.
    fn installed(home: &Path) -> Vm {
        let mut vm = Vm::open(home.into()).unwrap();
        // Nothing listens here, while a real VM may use the usual port.
        vm.config.control_port = 1;
        vm.config.save(home).unwrap();
        for folder in [
            "opencore/EFI",
            "graphics/qemu",
            "graphics.partial",
            "installer/script",
            "Shared",
        ] {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        fs::create_dir_all(home.join(components::FOLDER)).unwrap();
        for file in [
            "macos.qcow2",
            "firmware-vars.fd",
            "opencore/EFI/config.plist",
            "graphics/qemu/qemu.exe",
            "qemu.log",
            "qemu.pid",
        ] {
            fs::write(home.join(file), b"QFI").unwrap();
        }
        vm
    }

    #[test]
    fn nothing_stays() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("PotatoVM");
        let vm = installed(&home);
        assert!(delete_files(&vm).unwrap().is_empty());
        assert!(!home.exists());
        // Also when there is nothing to delete.
        assert!(delete_files(&vm).unwrap().is_empty());
    }

    #[test]
    fn usb_devices_go_back_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut vm = installed(dir.path());
        vm.config.usb_devices = vec![r"USB\VID_1234&PID_5678\1".into()];
        vm.config.save(dir.path()).unwrap();
        vm.config.usb_devices.clear();
        assert!(delete_files(&vm).is_err() && vm.disk().exists());
    }

    #[test]
    fn files_of_the_user_stay() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("PotatoVM");
        let mut vm = installed(&home);
        fs::write(home.join("Shared/photo.jpg"), "photo").unwrap();
        fs::write(home.join("notes.txt"), "notes").unwrap();
        // Another bootloader and shared folder, next to the data folder.
        for folder in ["mine", "share"] {
            fs::create_dir(dir.path().join(folder)).unwrap();
            fs::write(dir.path().join(folder).join("file"), "file").unwrap();
        }
        vm.config.opencore = dir.path().join("mine");
        assert_eq!(delete_files(&vm).unwrap(), std::slice::from_ref(&home));
        assert!(home.join("Shared/photo.jpg").exists() && home.join("notes.txt").exists());
        // The bootloader that the settings do not name, and the two files.
        assert_eq!(fs::read_dir(&home).unwrap().count(), 3);

        vm.config.opencore = home.join("../mine");
        vm.config.shared_folder_path = dir.path().join("share");
        assert_eq!(delete_files(&vm).unwrap(), [home, dir.path().join("share")]);
        for folder in ["mine", "share"] {
            assert!(dir.path().join(folder).join("file").exists());
        }
    }

    #[test]
    #[cfg(windows)]
    fn links_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("PotatoVM");
        let vm = installed(&home);
        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("file"), "file").unwrap();
        fs::remove_dir_all(home.join("graphics")).unwrap();
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/j"])
            .args([home.join("graphics"), other.clone()])
            .output()
            .unwrap();
        assert!(made.status.success());
        assert!(delete_files(&vm).unwrap().is_empty());
        assert!(other.join("file").exists());
    }

    #[test]
    fn knows_a_folder_that_is_only_for_the_program() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "potato.exe",
            "potato.old.exe",
            "potato.old2.exe",
            "potato.new.exe",
        ] {
            fs::write(dir.path().join(name), "program").unwrap();
            assert!(is_own_folder(dir.path()));
        }
        fs::write(dir.path().join("other.exe"), "other").unwrap();
        assert!(!is_own_folder(dir.path()));
    }

    #[test]
    #[cfg(windows)]
    fn the_program_goes_away() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a & b (100%) ^ ü");
        fs::create_dir(&folder).unwrap();
        let program = folder.join("potato.exe");
        fs::write(&program, "program").unwrap();
        fs::write(folder.join("other.exe"), "other").unwrap();
        // An old version that still runs for a moment.
        let old = folder.join("potato.old.exe");
        fs::write(&old, "old").unwrap();
        let running = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&old)
            .unwrap();
        delete_later(&program).unwrap();
        for _ in 0..100 {
            if !program.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        drop(running);
        for _ in 0..100 {
            if !old.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(!program.exists() && !old.exists());
        assert!(folder.join("other.exe").exists());
    }
}
