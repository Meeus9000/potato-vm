//! Makes the disk file smaller.
//!
//! The file grows when macOS writes, but it keeps its size when macOS deletes.
//! A new file that leaves out the empty parts takes its place, after a check that
//! macOS finds the same data in both.

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::{Vm, host, qemu::Qemu, snapshot, vm::in_use};

const GB: u64 = 1 << 30;
/// Less than this is not worth the time.
const LEAST: u64 = GB / 2;
/// Stays free on the drive while both files are there.
const SPARE_GB: u64 = 3;

/// Sizes of the disk file, in bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Space {
    pub now: u64,
    /// The size without the empty parts.
    pub after: u64,
}

impl Space {
    pub fn is_worth_it(self) -> bool {
        self.saved() >= LEAST
    }

    fn saved(self) -> u64 {
        self.now.saturating_sub(self.after)
    }

    pub fn question(self) -> String {
        format!(
            "The macOS disk takes {}, and about {} of it is empty. Your files in macOS stay. \
             This can take a few minutes, and needs {} of free space until it is done.",
            gb(self.now),
            gb(self.saved()),
            gb(self.after + SPARE_GB * GB)
        )
    }

    pub fn nothing(self) -> String {
        format!(
            "There is nothing to free up. The macOS disk takes {}, and macOS uses almost all of it.",
            gb(self.now)
        )
    }

    fn done(self) -> String {
        format!(
            "Freed up {}! The macOS disk took {} and now takes {}.",
            gb(self.saved()),
            gb(self.now),
            gb(self.after)
        )
    }
}

/// Counts like Windows, where 1 GB is 1024 MB.
fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GB as f64)
}

#[derive(Deserialize)]
struct Measured {
    required: u64,
}

#[derive(Deserialize)]
struct Info {
    #[serde(rename = "backing-filename")]
    base: Option<String>,
}

/// Finds out how small the disk file can get, and changes nothing.
pub fn measure(vm: &Vm) -> Result<Space> {
    let disk = disk(vm)?;
    let qemu = vm.qemu()?;
    let info = qemu.run_img(&["info".as_ref(), "--output=json".as_ref(), disk.as_ref()])?;
    let info: Info = parse(&info.stdout)?;
    ensure!(
        info.base.is_none(),
        "this disk needs another disk file, so it cannot be made smaller"
    );
    let old = snapshot::list(vm)?.len();
    ensure!(
        old == 0,
        "snapshots would be lost; delete them first (there are {old})"
    );
    let output = qemu.run_img(&[
        "measure".as_ref(),
        "--output=json".as_ref(),
        "-Oqcow2".as_ref(),
        disk.as_ref(),
    ])?;
    let measured: Measured = parse(&output.stdout)?;
    Ok(Space {
        now: fs::metadata(&disk)?.len(),
        after: measured.required,
    })
}

/// Makes the disk file smaller. Returns a message that says how much it freed.
pub fn free_up(vm: &Vm, progress: &dyn Fn(String)) -> Result<String> {
    let space = measure(vm)?;
    if !space.is_worth_it() {
        return Ok(space.nothing());
    }
    let disk = disk(vm)?;
    if let Some(free) = disk.parent().and_then(host::free_disk_gb) {
        let needed = space.after.div_ceil(GB) + SPARE_GB;
        ensure!(
            free >= needed,
            "this needs {needed} GB of free space until it is done, but only {free} GB is free"
        );
    }
    let new = partial(&disk);
    ensure!(
        !new.exists() || fs::remove_file(&new).is_ok(),
        "{} is in use; close other windows of Potato VM",
        new.display()
    );
    let result = replace(&vm.qemu()?, &disk, &new, progress);
    if result.is_err() {
        let _ = fs::remove_file(&new);
    }
    let after = result?;
    Ok(Space { after, ..space }.done())
}

fn replace(qemu: &Qemu, disk: &Path, new: &Path, progress: &dyn Fn(String)) -> Result<u64> {
    // Nothing can write to the disk now, so macOS cannot start either.
    let lock = lock(disk).with_context(|| format!("{} is in use", disk.display()))?;
    run(
        qemu,
        &["convert", "-p", "-fqcow2", "-Oqcow2"],
        [disk, new],
        &|percent| {
            progress(format!(
                "Step 1 of 2: copying without the empty parts, {percent}%"
            ));
        },
    )?;
    File::options().write(true).open(new)?.sync_all()?;
    run(
        qemu,
        &["compare", "-p", "-fqcow2", "-Fqcow2"],
        [disk, new],
        &|percent| {
            progress(format!(
                "Step 2 of 2: checking that nothing is missing, {percent}%"
            ))
        },
    )
    .context("the smaller disk is not the same, so yours was not changed")?;
    let after = fs::metadata(new)?.len();
    drop(lock);
    // This fails when something opened the disk just now, and then it stays.
    ensure!(!in_use(disk), "{} is in use", disk.display());
    fs::rename(new, disk).context("cannot replace the disk, so it was not changed")?;
    Ok(after)
}

/// Deletes a file that stayed when the PC or Potato VM was turned off.
pub fn clean_up(vm: &Vm) {
    let new = partial(&vm.disk());
    // Without the disk, this could be the only copy of something.
    if vm.disk().exists() && new.is_file() && !in_use(&new) {
        let _ = fs::remove_file(new);
    }
}

fn disk(vm: &Vm) -> Result<PathBuf> {
    vm.ensure_stopped()?;
    let disk = std::path::absolute(vm.disk())?;
    ensure!(disk.exists(), "macOS is not installed");
    ensure!(
        !disk.is_symlink(),
        "{} is a link; set `disk` to the file itself",
        disk.display()
    );
    ensure!(!in_use(&disk), "{} is in use", disk.display());
    ensure!(
        snapshot::supported(vm)?,
        "only qcow2 disks can be made smaller"
    );
    Ok(disk)
}

/// The name of a disk file that is not complete yet.
pub(crate) fn partial(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".partial");
    name.into()
}

/// While the file is open, others can read it, but not change or delete it.
fn lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

fn parse<'a, T: Deserialize<'a>>(json: &'a [u8]) -> Result<T> {
    serde_json::from_slice(json).context("unexpected output from qemu-img")
}

/// Runs `qemu-img` and reports each tenth of the way.
fn run(qemu: &Qemu, args: &[&str], files: [&Path; 2], report: &dyn Fn(u32)) -> Result<()> {
    let mut child = Command::new(qemu.img())
        .args(args.iter().map(OsStr::new))
        .args(files)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot run qemu-img")?;
    let mut output = child.stdout.take().context("no output from qemu-img")?;
    let (mut text, mut buffer, mut last) = (String::new(), [0; 256], None);
    loop {
        let size = output.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        text.push_str(&String::from_utf8_lossy(&buffer[..size]));
        let now = percent(&text).map(|percent| percent / 10 * 10);
        if now.is_some() && now != last {
            last = now;
            report(now.unwrap_or_default());
        }
        // Keeps the start of a number that is not complete yet.
        if let Some(end) = text.rfind('\r') {
            text.drain(..=end);
        }
    }
    let result = child.wait_with_output()?;
    if !result.status.success() {
        let error = String::from_utf8_lossy(&result.stderr);
        bail!("{} {}", text.trim(), error.trim());
    }
    Ok(())
}

/// Reads the last complete `(12.34/100%)`.
fn percent(text: &str) -> Option<u32> {
    let (before, _) = text.rsplit_once("/100%)")?;
    let (_, number) = before.rsplit_once('(')?;
    number.split('.').next()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_how_much_it_freed() {
        let space = Space {
            now: 37 * GB,
            after: 24 * GB + GB / 2,
        };
        assert!(space.is_worth_it());
        assert!(space.question().contains("about 12.5 GB of it is empty"));
        assert_eq!(
            space.done(),
            "Freed up 12.5 GB! The macOS disk took 37.0 GB and now takes 24.5 GB."
        );
        // The estimate can be a little larger than the file.
        let full = Space {
            now: GB,
            after: GB + 1,
        };
        assert!(!full.is_worth_it());
        assert!(full.nothing().contains("1.0 GB"));
    }

    #[test]
    fn reads_the_progress() {
        assert_eq!(percent("    (0.00/100%)\r    (45.67/100%)\r"), Some(45));
        assert_eq!(percent("    (100.00/100%)\r"), Some(100));
        assert_eq!(percent("    (45.6"), None);
        assert_eq!(percent("Images are identical."), None);
        let info: Info = parse(br#"{"format":"qcow2"}"#).unwrap();
        assert!(info.base.is_none());
        let measured: Measured = parse(br#"{"required":5,"fully-allocated":9}"#).unwrap();
        assert_eq!(measured.required, 5);
    }

    fn vm(home: &Path) -> Vm {
        let mut vm = Vm::open(home.into()).unwrap();
        // Nothing listens here.
        vm.config.control_port = 1;
        vm
    }

    #[test]
    fn needs_a_free_qcow2_disk() {
        let dir = tempfile::tempdir().unwrap();
        let vm = vm(dir.path());
        let error = |vm: &Vm| disk(vm).unwrap_err().to_string();
        assert!(error(&vm).contains("not installed"));
        fs::write(vm.disk(), "raw disk").unwrap();
        assert!(error(&vm).contains("only qcow2"));
        fs::write(vm.disk(), b"QFI\xfb").unwrap();
        assert!(disk(&vm).is_ok());
        #[cfg(windows)]
        {
            let lock = lock(&vm.disk()).unwrap();
            assert!(disk(&vm).is_err());
            assert!(File::options().write(true).open(vm.disk()).is_err());
            assert!(fs::remove_file(vm.disk()).is_err());
            drop(lock);
            assert!(disk(&vm).is_ok());
        }
    }

    #[test]
    fn deletes_only_what_stayed_of_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let vm = vm(dir.path());
        let new = partial(&vm.disk());
        fs::write(&new, "copy").unwrap();
        clean_up(&vm);
        assert!(new.exists());
        fs::write(vm.disk(), "disk").unwrap();
        clean_up(&vm);
        assert!(!new.exists() && vm.disk().exists());
    }
}
