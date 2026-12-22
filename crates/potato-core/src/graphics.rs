//! Optional graphics acceleration through reims-vgpu, a separate project:
//! <https://github.com/steelbrain/reims-vgpu>.
//!
//! Its release archive holds a QEMU build with a virtual graphics card, and
//! the macOS drivers for that card. OpenCore loads the drivers at each start.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{
    archive,
    qemu::{Files, Qemu},
};

/// The `graphics` setting that turns acceleration on.
pub const REIMS_VGPU: &str = "reims-vgpu";
/// QEMU's plain display, which works everywhere but is slow.
pub const BASIC: &str = "vmware-svga";

pub(crate) const FOLDER: &str = "graphics";
/// The files get this name until they are complete.
pub(crate) const PARTIAL: &str = "graphics.partial";
const DRIVERS: &str = "guest/prebuilt";
const DRIVER_LIST: &str = "set.toml";
const ROM: &str = "firmware/prebuilt/ReimsGraphics.rom";
/// Files for other processors, which would triple the size.
const OTHER_MACHINES: [&str; 5] = ["aarch64", "arm64", "loongarch", "riscv", "hexagon"];

/// An installed copy of reims-vgpu.
#[derive(Debug, Clone)]
pub struct Graphics {
    folder: PathBuf,
}

/// A macOS driver, in the order that OpenCore must load them.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Driver {
    pub bundle_path: String,
    pub executable_path: String,
}

#[derive(Deserialize)]
struct DriverList {
    kext: Vec<Driver>,
}

impl Graphics {
    /// Opens the copy in the data folder and checks that it is complete.
    pub fn open(home: &Path) -> Result<Self> {
        let folder = home.join(FOLDER);
        if !folder.is_dir() {
            bail!(
                "{REIMS_VGPU} is not installed; use `potato graphics install` to download it, \
                or `potato graphics off` for the slow basic display"
            );
        }
        Self::check(folder)
    }

    fn check(folder: PathBuf) -> Result<Self> {
        let graphics = Self { folder };
        graphics.qemu()?;
        graphics.drivers()?;
        if !graphics.rom().is_file() {
            bail!("{} is missing", graphics.rom().display());
        }
        Ok(graphics)
    }

    pub fn qemu(&self) -> Result<Qemu> {
        Qemu::find(Some(&self.folder.join("qemu/bin")))
    }

    pub fn rom(&self) -> PathBuf {
        self.folder.join(ROM)
    }

    /// The folder that holds the driver bundles.
    pub fn driver_folder(&self) -> PathBuf {
        self.folder.join(DRIVERS)
    }

    pub fn drivers(&self) -> Result<Vec<Driver>> {
        let folder = self.driver_folder();
        let path = folder.join(DRIVER_LIST);
        let text =
            fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let list: DriverList =
            toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        for driver in &list.kext {
            // Both become paths, so they must stay inside their folders.
            if Path::new(&driver.bundle_path).components().count() != 1
                || !is_inside(&driver.bundle_path)
                || !is_inside(&driver.executable_path)
            {
                bail!("{} names an unexpected file", path.display());
            }
            let program = folder
                .join(&driver.bundle_path)
                .join(&driver.executable_path);
            if !program.is_file() {
                bail!("{} is missing", program.display());
            }
        }
        Ok(list.kext)
    }

    /// QEMU arguments for the machine that the virtual graphics card needs.
    pub(crate) fn machine(memory_mb: u32) -> [(&'static str, String); 2] {
        [
            // The card needs 1 GB of addresses below 4 GB.
            (
                "-machine",
                "q35,memory-backend=ram,max-ram-below-4g=1G".into(),
            ),
            (
                "-object",
                format!("memory-backend-ram,id=ram,size={memory_mb}M,share=on"),
            ),
        ]
    }
}

fn is_inside(path: &str) -> bool {
    Path::new(path)
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
}

/// Unpacks a release archive into the data folder. Replaces an older copy
/// only after the new one is complete.
pub fn install(path: &Path, home: &Path) -> Result<Graphics> {
    let target = home.join(FOLDER);
    let partial = home.join(PARTIAL);
    if partial.exists() {
        fs::remove_dir_all(&partial).context("cannot remove an unfinished folder")?;
    }
    archive::unpack(path, &partial, wanted)?;
    if let Err(error) = Graphics::check(partial.clone()) {
        let _ = fs::remove_dir_all(&partial);
        return Err(error).context("this is not a Windows release archive of reims-vgpu");
    }
    if target.exists() {
        fs::remove_dir_all(&target).context("cannot remove the older copy; is the VM off?")?;
    }
    fs::rename(&partial, &target).context("cannot finish the graphics folder")?;
    Graphics::open(home)
}

/// Picks the needed files. Archive paths start with a folder named after the
/// release, which is left out.
fn wanted(path: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    parts.next()?;
    let path = parts.as_path();
    let text = path.to_str()?.replace('\\', "/");
    let useful = [
        "qemu/",
        "guest/prebuilt/",
        "firmware/",
        "third-party/",
        "LICENSES/",
    ]
    .iter()
    .any(|folder| text.starts_with(folder))
        || (!text.contains('/') && !text.is_empty());
    let other = OTHER_MACHINES.iter().any(|name| text.contains(name));
    (useful && !other && !text.ends_with("w.exe")).then(|| path.to_path_buf())
}

/// What `qemu::arguments` needs to know about the display.
#[derive(Debug, Clone)]
pub enum Display {
    Basic,
    Accelerated { rom: PathBuf },
}

impl Files {
    pub(crate) fn accelerated(&self) -> bool {
        matches!(self.display, Display::Accelerated { .. })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{fs::File, io::Write};
    use zip::{ZipWriter, write::SimpleFileOptions};

    const LIST: &str = r#"
        format = 1
        [[kext]]
        BundlePath = "First.kext"
        ExecutablePath = "Contents/MacOS/First"
        [[kext]]
        BundlePath = "Second.kext"
        ExecutablePath = "Contents/MacOS/Second"
    "#;

    /// Installs a small stand-in for the real archive.
    pub(crate) fn installed(home: &Path) -> Graphics {
        let path = home.join("release.zip");
        write_archive(&path, LIST);
        install(&path, home).unwrap()
    }

    fn write_archive(path: &Path, list: &str) {
        let exe = std::env::consts::EXE_SUFFIX;
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        for (name, data) in [
            (format!("qemu/bin/qemu-system-x86_64{exe}"), "qemu"),
            (format!("qemu/bin/qemu-img{exe}"), "img"),
            ("qemu/bin/qemu-system-aarch64.exe".into(), "other"),
            ("qemu/share/edk2-x86_64-code.fd".into(), "code"),
            ("bin/reims-ctl.exe".into(), "tool"),
            ("firmware/prebuilt/ReimsGraphics.rom".into(), "rom"),
            ("guest/prebuilt/set.toml".into(), list),
            ("guest/prebuilt/First.kext/Contents/MacOS/First".into(), "1"),
            (
                "guest/prebuilt/Second.kext/Contents/MacOS/Second".into(),
                "2",
            ),
            ("LICENSE".into(), "license"),
        ] {
            zip.start_file(format!("release-1/{name}"), SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn installs_only_the_needed_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Graphics::open(dir.path()).is_err());
        let graphics = installed(dir.path());
        let names: Vec<_> = graphics
            .drivers()
            .unwrap()
            .into_iter()
            .map(|driver| driver.bundle_path)
            .collect();
        assert_eq!(names, ["First.kext", "Second.kext"]);
        assert!(graphics.qemu().unwrap().firmware_code().is_ok());
        assert!(dir.path().join("graphics/LICENSE").is_file());
        assert!(!dir.path().join("graphics/bin").exists());
        assert!(
            !dir.path()
                .join("graphics/qemu/bin/qemu-system-aarch64.exe")
                .exists()
        );
        installed(dir.path());
    }

    #[test]
    fn a_wrong_archive_keeps_the_old_copy() {
        let dir = tempfile::tempdir().unwrap();
        installed(dir.path());
        let path = dir.path().join("bad.zip");
        write_archive(&path, &LIST.replace("Second.kext", "../Second.kext"));
        assert!(install(&path, dir.path()).is_err());
        assert!(Graphics::open(dir.path()).is_ok());
        assert!(!dir.path().join("graphics.partial").exists());
    }
}
