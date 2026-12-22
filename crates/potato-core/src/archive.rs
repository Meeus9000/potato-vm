//! Reads release archives in zip format.

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use zip::ZipArchive;

pub fn open(path: &Path) -> Result<ZipArchive<File>> {
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    ZipArchive::new(file).with_context(|| format!("{} is not a zip archive", path.display()))
}

/// Unpacks the files that `place` gives a path inside `target`.
pub fn unpack(path: &Path, target: &Path, place: impl Fn(&Path) -> Option<PathBuf>) -> Result<()> {
    let mut archive = open(path)?;
    let mut found = false;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        // `enclosed_name` rejects paths that would leave the target folder.
        let Some(relative) = entry.enclosed_name().and_then(|name| place(&name)) else {
            continue;
        };
        let file = target.join(relative);
        fs::create_dir_all(file.parent().unwrap_or(target))?;
        io::copy(&mut entry, &mut File::create(&file)?)
            .with_context(|| format!("cannot write {}", file.display()))?;
        found = true;
    }
    if !found {
        bail!("{} does not have the expected files", path.display());
    }
    Ok(())
}
