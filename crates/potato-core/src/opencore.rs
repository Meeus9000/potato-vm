//! Builds an OpenCore folder for the VM from the official release archives.

use std::{
    fs::{self, File},
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use plist::{Dictionary, Value};
use zip::ZipArchive;

use crate::{
    archive::{self, open},
    graphics::{Driver, Graphics},
    host,
};

/// Arguments for the macOS kernel, unless the user gives others.
pub const BOOT_ARGS: &str = "keepsyms=1";

const CONFIG: &str = "EFI/OC/config.plist";
/// A Mac model that recent Intel versions of macOS support.
const MODEL: &str = "iMac20,1";
const DRIVERS: [&str; 3] = ["OpenRuntime.efi", "OpenHfsPlus.efi", "ResetNvramEntry.efi"];
/// Kernel extensions in load order: VirtualSMC needs Lilu.
const KEXTS: [&str; 2] = ["Lilu", "VirtualSMC"];
/// Scan policy: any device, but only APFS and HFS+ volumes. This keeps
/// OpenCore's own FAT disk out of the boot menu.
const MAC_FILE_SYSTEMS: i32 = 0x1 | 0x100 | 0x200;
/// Marks the drivers that `prepare` adds and removes.
const GRAPHICS_DRIVER: &str = "Graphics driver";
/// Starts the names of the patches from `amd_patches`.
const AMD_PATCH: &str = "AMD: ";
const NVRAM_APPLE: &str = "7C436110-AB2A-4BBB-A880-FE41995C9F82";

/// Release archives from <https://github.com/acidanthera>.
pub struct Archives<'a> {
    pub opencore: &'a Path,
    pub lilu: &'a Path,
    pub virtualsmc: &'a Path,
}

/// Creates `target` with an `EFI` folder inside. Never replaces a folder.
pub fn build(archives: &Archives, target: &Path, boot_args: &str) -> Result<()> {
    if target.exists() {
        bail!("{} already exists", target.display());
    }
    let mut partial = target.to_path_buf().into_os_string();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    if partial.exists() {
        fs::remove_dir_all(&partial).context("cannot remove an unfinished folder")?;
    }
    write(archives, &partial, boot_args)?;
    fs::rename(&partial, target).context("cannot finish the OpenCore folder")
}

fn write(archives: &Archives, root: &Path, boot_args: &str) -> Result<()> {
    let oc = root.join("EFI/OC");
    for folder in ["ACPI", "Drivers", "Kexts", "Resources", "Tools"] {
        fs::create_dir_all(oc.join(folder))?;
    }

    let mut opencore = open(archives.opencore)?;
    let mut copy = |from: &str, to: PathBuf| extract(&mut opencore, from, &to);
    copy(
        "X64/EFI/BOOT/BOOTx64.efi",
        root.join("EFI/BOOT/BOOTx64.efi"),
    )?;
    copy("X64/EFI/OC/OpenCore.efi", oc.join("OpenCore.efi"))?;
    for driver in DRIVERS {
        copy(
            &format!("X64/EFI/OC/Drivers/{driver}"),
            oc.join("Drivers").join(driver),
        )?;
    }
    let mut sample = Vec::new();
    opencore
        .by_name("Docs/Sample.plist")
        .context("the OpenCore archive has no Sample.plist")?
        .read_to_end(&mut sample)?;

    extract_kext(archives.lilu, "Lilu.kext/", &oc.join("Kexts/Lilu.kext"))?;
    extract_kext(
        archives.virtualsmc,
        "Kexts/VirtualSMC.kext/",
        &oc.join("Kexts/VirtualSMC.kext"),
    )?;

    let mut settings = Value::from_reader(Cursor::new(sample)).context("invalid Sample.plist")?;
    configure(&mut settings, boot_args)?;
    settings.to_file_xml(oc.join("config.plist"))?;
    Ok(())
}

/// Turns OpenCore's sample into settings for a QEMU virtual machine.
fn configure(settings: &mut Value, boot_args: &str) -> Result<()> {
    let patches = if host::has_amd_processor() {
        amd_patches()
    } else {
        Vec::new()
    };
    let id = uuid::Uuid::new_v4();
    let mut rom = id.as_bytes()[..6].to_vec();
    rom[0] = rom[0] & 0xfc | 0x02; // a locally administered address

    let empty = || Value::Array(Vec::new());
    let changes: Vec<(&str, Value)> = vec![
        // The sample lists files for many machines. This VM needs few of them.
        ("ACPI/Add", empty()),
        ("ACPI/Delete", empty()),
        ("ACPI/Patch", empty()),
        ("Booter/MmioWhitelist", empty()),
        ("Booter/Patch", empty()),
        ("DeviceProperties/Add", Dictionary::new().into()),
        ("Kernel/Add", KEXTS.map(kext).to_vec().into()),
        ("Kernel/Block", empty()),
        ("Kernel/Force", empty()),
        ("Kernel/Patch", patches.into()),
        ("Misc/BlessOverride", empty()),
        ("Misc/Entries", empty()),
        ("Misc/Tools", empty()),
        ("UEFI/Drivers", DRIVERS.map(driver).to_vec().into()),
        ("UEFI/ReservedMemory", empty()),
        // QEMU's firmware describes memory permissions itself.
        ("Booter/Quirks/EnableWriteUnprotector", false.into()),
        ("Booter/Quirks/RebuildAppleMemoryMap", true.into()),
        ("Booter/Quirks/SyncRuntimePermissions", true.into()),
        // The host's power management and clock differ from a real Mac's.
        ("Kernel/Emulate/DummyPowerManagement", true.into()),
        ("Kernel/Quirks/AppleXcpmCfgLock", true.into()),
        ("Kernel/Quirks/PanicNoKextDump", true.into()),
        ("Kernel/Quirks/ProvideCurrentCpuInfo", true.into()),
        ("Misc/Debug/Target", 0.into()),
        ("Misc/Security/ScanPolicy", MAC_FILE_SYSTEMS.into()),
        ("Misc/Security/SecureBootModel", "Disabled".into()),
        ("Misc/Security/Vault", "Optional".into()),
        ("PlatformInfo/Generic/ROM", Value::Data(rom)),
        ("PlatformInfo/Generic/SystemProductName", MODEL.into()),
        (
            "PlatformInfo/Generic/SystemUUID",
            id.to_string().to_uppercase().into(),
        ),
        ("UEFI/APFS/MinDate", (-1).into()),
        ("UEFI/APFS/MinVersion", (-1).into()),
    ];
    for (path, value) in changes {
        set(settings, path, value)?;
    }
    let nvram = format!("NVRAM/Add/{NVRAM_APPLE}");
    set(settings, &format!("{nvram}/boot-args"), boot_args.into())?;
    set(
        settings,
        &format!("{nvram}/prev-lang:kbd"),
        Value::Data(b"en-US:0".to_vec()),
    )
}

/// Prepares the bootloader for a start: the screen size, the boot menu, and the
/// drivers and kernel patches that fit the display. Undoes what an earlier
/// start set.
pub fn prepare(
    folder: &Path,
    resolution: &str,
    show_menu: bool,
    graphics: Option<&Graphics>,
) -> Result<()> {
    let path = folder.join(CONFIG);
    let mut settings = read(&path)?;
    let before = settings.clone();
    set(&mut settings, "UEFI/Output/Resolution", resolution.into())?;
    set(&mut settings, "Misc/Boot/ShowPicker", show_menu.into())?;
    // Any key stops the countdown of the boot menu, so OpenCore's usual five
    // seconds let a stray key hold up a start. Another value is the user's own.
    if let Ok(seconds) = find(&mut settings, "Misc/Boot/Timeout")
        && seconds.as_unsigned_integer() == Some(5)
    {
        *seconds = 1.into();
    }

    let kexts = list(&mut settings, "Kernel/Add")?;
    kexts.retain(|entry| text(entry, "Comment") != GRAPHICS_DRIVER);
    if let Some(graphics) = graphics {
        for driver in graphics.drivers()? {
            copy_folder(
                &graphics.driver_folder().join(&driver.bundle_path),
                &folder.join("EFI/OC/Kexts").join(&driver.bundle_path),
            )?;
            kexts.push(driver_kext(&driver));
        }
    }
    // The QEMU that comes with the graphics card handles AMD processors
    // itself, and macOS stops when both do.
    for patch in list(&mut settings, "Kernel/Patch")? {
        if text(patch, "Comment").starts_with(AMD_PATCH) {
            set(patch, "Enabled", graphics.is_none().into())?;
        }
    }

    if settings == before {
        return Ok(());
    }
    replace(&path, &settings)
}

/// macOS has the same variable for a restart into its recovery system.
const RECOVERY: &str = "recovery-boot-mode";

/// Makes OpenCore start the recovery system on the macOS disk, or macOS itself.
pub fn set_recovery(folder: &Path, on: bool) -> Result<()> {
    if starts_recovery(folder)? == on {
        return Ok(());
    }
    let path = folder.join(CONFIG);
    let mut settings = read(&path)?;
    let variables = find(&mut settings, &format!("NVRAM/Add/{NVRAM_APPLE}"))?
        .as_dictionary_mut()
        .context("OpenCore's variables are not a dictionary")?;
    if on {
        variables.insert(RECOVERY.into(), Value::Data(b"unused".into()));
    } else {
        variables.remove(RECOVERY);
    }
    replace(&path, &settings)
}

pub fn starts_recovery(folder: &Path) -> Result<bool> {
    let mut settings = read(&folder.join(CONFIG))?;
    Ok(find(&mut settings, &format!("NVRAM/Add/{NVRAM_APPLE}"))
        .ok()
        .and_then(|variables| variables.as_dictionary())
        .is_some_and(|variables| variables.contains_key(RECOVERY)))
}

/// Replaces the file in one step, so a failure cannot leave half of it.
fn replace(path: &Path, settings: &Value) -> Result<()> {
    let partial = path.with_extension("plist.partial");
    settings
        .to_file_xml(&partial)
        .with_context(|| format!("cannot write {}", partial.display()))?;
    fs::rename(&partial, path).with_context(|| format!("cannot replace {}", path.display()))
}

fn read(path: &Path) -> Result<Value> {
    Value::from_file(path).with_context(|| format!("cannot read {}", path.display()))
}

fn driver_kext(driver: &Driver) -> Value {
    dictionary([
        ("Arch", "x86_64".into()),
        ("BundlePath", driver.bundle_path.as_str().into()),
        ("Comment", GRAPHICS_DRIVER.into()),
        ("Enabled", true.into()),
        ("ExecutablePath", driver.executable_path.as_str().into()),
        ("MaxKernel", "".into()),
        ("MinKernel", "20.0.0".into()),
        ("PlistPath", "Contents/Info.plist".into()),
    ])
}

fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from).with_context(|| format!("cannot read {}", from.display()))? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)
                .with_context(|| format!("cannot write {}", target.display()))?;
        }
    }
    Ok(())
}

fn list<'a>(settings: &'a mut Value, path: &str) -> Result<&'a mut Vec<Value>> {
    find(settings, path)?
        .as_array_mut()
        .with_context(|| format!("{path} is not a list"))
}

fn text<'a>(entry: &'a Value, key: &str) -> &'a str {
    entry
        .as_dictionary()
        .and_then(|entry| entry.get(key))
        .and_then(Value::as_string)
        .unwrap_or_default()
}

/// Replaces an existing setting, so a renamed one is reported.
fn set(settings: &mut Value, path: &str, value: Value) -> Result<()> {
    *find(settings, path)? = value;
    Ok(())
}

fn find<'a>(settings: &'a mut Value, path: &str) -> Result<&'a mut Value> {
    path.split('/').try_fold(settings, |current, key| {
        current
            .as_dictionary_mut()
            .and_then(|dictionary| dictionary.get_mut(key))
            .with_context(|| format!("this OpenCore version has no setting {path}"))
    })
}

fn kext(name: &str) -> Value {
    dictionary([
        ("Arch", "x86_64".into()),
        ("BundlePath", format!("{name}.kext").into()),
        ("Comment", "".into()),
        ("Enabled", true.into()),
        ("ExecutablePath", format!("Contents/MacOS/{name}").into()),
        ("MaxKernel", "".into()),
        ("MinKernel", "".into()),
        ("PlistPath", "Contents/Info.plist".into()),
    ])
}

/// Kernel patches for processors that lack Intel features macOS needs.
fn amd_patches() -> Vec<Value> {
    // SYSENTER registers, which only 32-bit programs used. AMD processors
    // reject the 64-bit addresses that macOS writes to them.
    // shr rdx, 32; mov ecx, 0x1xx; wrmsr  ->  the same without wrmsr
    let sysenter = |msr: u8| {
        let start = [0x48, 0xc1, 0xea, 0x20, 0xb9, msr, 0x01, 0x00, 0x00];
        kernel_patch(
            &format!("{AMD_PATCH}skip SYSENTER register 0x1{msr:x}"),
            &[&start[..], &[0x0f, 0x30]].concat(),
            &[&start[..], &[0x66, 0x90]].concat(),
        )
    };
    // The cache table. AMD uses Intel's format, but another CPUID leaf.
    // mov eax, 4; mov ecx, r14d; mov edx, r12d; cpuid  ->  mov eax, 0x8000001d
    let rest = [0x44, 0x89, 0xf1, 0x44, 0x89, 0xe2, 0x0f, 0xa2];
    let cache = kernel_patch(
        &format!("{AMD_PATCH}read the cache table"),
        &[&[0xb8, 0x04, 0x00, 0x00, 0x00], &rest[..]].concat(),
        &[&[0xb8, 0x1d, 0x00, 0x00, 0x80], &rest[..]].concat(),
    );
    vec![sysenter(0x75), sysenter(0x76), cache]
}

fn kernel_patch(comment: &str, find: &[u8], replace: &[u8]) -> Value {
    dictionary([
        ("Arch", "x86_64".into()),
        ("Base", "".into()),
        ("Comment", comment.into()),
        ("Count", 0.into()),
        ("Enabled", true.into()),
        ("Find", Value::Data(find.into())),
        ("Identifier", "kernel".into()),
        ("Limit", 0.into()),
        ("Mask", Value::Data(Vec::new())),
        ("MaxKernel", "".into()),
        ("MinKernel", "20.0.0".into()),
        ("Replace", Value::Data(replace.into())),
        ("ReplaceMask", Value::Data(Vec::new())),
        ("Skip", 0.into()),
    ])
}

fn driver(name: &str) -> Value {
    dictionary([
        ("Arguments", "".into()),
        ("Comment", "".into()),
        ("Enabled", true.into()),
        ("HideVerbose", false.into()),
        ("LoadEarly", false.into()),
        ("Path", name.into()),
    ])
}

fn dictionary<const N: usize>(entries: [(&str, Value); N]) -> Value {
    let mut dictionary = Dictionary::new();
    for (key, value) in entries {
        dictionary.insert(key.into(), value);
    }
    dictionary.into()
}

fn extract(archive: &mut ZipArchive<File>, from: &str, to: &Path) -> Result<()> {
    let mut source = archive
        .by_name(from)
        .with_context(|| format!("the archive has no {from}"))?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    io::copy(&mut source, &mut File::create(to)?)?;
    Ok(())
}

fn extract_kext(path: &Path, prefix: &str, target: &Path) -> Result<()> {
    archive::unpack(path, target, |name| {
        name.strip_prefix(prefix).ok().map(PathBuf::from)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn replaces_only_known_settings() {
        let mut settings = dictionary([("A", dictionary([("B", 1.into())]))]);
        set(&mut settings, "A/B", 2.into()).unwrap();
        let value = &settings.as_dictionary().unwrap()["A"];
        assert_eq!(value.as_dictionary().unwrap()["B"], 2.into());
        assert!(set(&mut settings, "A/C", 2.into()).is_err());
    }

    #[test]
    fn graphics_can_be_turned_on_and_off() {
        let dir = tempfile::tempdir().unwrap();
        let graphics = crate::graphics::tests::installed(dir.path());
        let folder = dir.path().join("opencore");
        fs::create_dir_all(folder.join("EFI/OC")).unwrap();
        let path = folder.join("EFI/OC/config.plist");
        let settings = |size: &str| {
            let output = dictionary([("Resolution", size.into())]);
            let kernel = dictionary([
                ("Add", KEXTS.map(kext).to_vec().into()),
                ("Patch", amd_patches().into()),
            ]);
            dictionary([
                ("Kernel", kernel),
                (
                    "Misc",
                    dictionary([("Boot", dictionary([("ShowPicker", true.into())]))]),
                ),
                ("UEFI", dictionary([("Output", output)])),
            ])
        };
        settings("Max").to_file_xml(&path).unwrap();

        // Twice, because every start does this.
        for _ in 0..2 {
            prepare(&folder, "1280x800", false, Some(&graphics)).unwrap();
        }
        let mut on = Value::from_file(&path).unwrap();
        let menu = find(&mut on, "Misc/Boot/ShowPicker").unwrap();
        assert_eq!(*menu, false.into());
        let names: Vec<_> = list(&mut on, "Kernel/Add")
            .unwrap()
            .iter()
            .map(|entry| text(entry, "BundlePath").to_owned())
            .collect();
        let expected = ["Lilu.kext", "VirtualSMC.kext", "First.kext", "Second.kext"];
        assert_eq!(names, expected);
        for patch in list(&mut on, "Kernel/Patch").unwrap() {
            assert_eq!(patch.as_dictionary().unwrap()["Enabled"], false.into());
        }
        let driver = folder.join("EFI/OC/Kexts/First.kext/Contents/MacOS/First");
        assert!(driver.is_file());

        prepare(&folder, "1920x1080", true, None).unwrap();
        assert_eq!(Value::from_file(&path).unwrap(), settings("1920x1080"));
    }

    #[test]
    fn switches_to_recovery_and_back() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("EFI/OC")).unwrap();
        let path = dir.path().join(CONFIG);
        let variables = dictionary([("boot-args", "keepsyms=1".into())]);
        let add = dictionary([(NVRAM_APPLE, variables)]);
        let before = dictionary([("NVRAM", dictionary([("Add", add)]))]);
        before.to_file_xml(&path).unwrap();
        for on in [true, false] {
            set_recovery(dir.path(), on).unwrap();
            assert_eq!(starts_recovery(dir.path()).unwrap(), on);
        }
        assert_eq!(Value::from_file(&path).unwrap(), before);
    }

    #[test]
    fn extracts_one_kext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kexts.zip");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        for name in ["Lilu.kext/Contents/Info.plist", "Lilu.kext.dSYM/other"] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(b"data").unwrap();
        }
        zip.finish().unwrap();

        let target = dir.path().join("Lilu.kext");
        extract_kext(&path, "Lilu.kext/", &target).unwrap();
        assert!(target.join("Contents/Info.plist").is_file());
        assert!(!target.join("other").exists());
        assert!(extract_kext(&path, "Missing.kext/", &target).is_err());
    }
}
