//! Disk snapshots, stored inside the qcow2 image. The VM must be off.

use std::{ffi::OsStr, process::Output};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{Vm, qemu, vm::in_use};

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Snapshot {
    pub name: String,
    /// Creation time in seconds since 1970.
    #[serde(rename = "date-sec")]
    pub created: u64,
}

#[derive(Deserialize)]
struct Info {
    #[serde(default)]
    snapshots: Vec<Snapshot>,
}

/// Only qcow2 images can have snapshots.
pub(crate) fn supported(vm: &Vm) -> Result<bool> {
    Ok(qemu::image_format(&vm.disk())? == "qcow2")
}

pub fn list(vm: &Vm) -> Result<Vec<Snapshot>> {
    ensure_free(vm)?;
    let output = img(vm, &["info", "--output=json"])?;
    parse(&output.stdout)
}

fn parse(json: &[u8]) -> Result<Vec<Snapshot>> {
    let info: Info = serde_json::from_slice(json).context("unexpected output from qemu-img")?;
    Ok(info.snapshots)
}

pub fn create(vm: &Vm, name: &str) -> Result<()> {
    check_name(name)?;
    if list(vm)?.iter().any(|snapshot| snapshot.name == name) {
        bail!("a snapshot named {name} already exists");
    }
    img(vm, &["snapshot", "-c", name]).map(drop)
}

/// Replaces the current disk contents with the snapshot.
pub fn restore(vm: &Vm, name: &str) -> Result<()> {
    ensure_exists(vm, name)?;
    img(vm, &["snapshot", "-a", name]).map(drop)
}

pub fn delete(vm: &Vm, name: &str) -> Result<()> {
    ensure_exists(vm, name)?;
    img(vm, &["snapshot", "-d", name]).map(drop)
}

fn ensure_exists(vm: &Vm, name: &str) -> Result<()> {
    if !list(vm)?.iter().any(|snapshot| snapshot.name == name) {
        bail!("there is no snapshot named {name}");
    }
    Ok(())
}

fn ensure_free(vm: &Vm) -> Result<()> {
    let disk = vm.disk();
    if !disk.is_file() {
        bail!("{} is missing", disk.display());
    }
    if in_use(&disk) {
        bail!("shut down the VM before you use snapshots");
    }
    Ok(())
}

/// Names cannot look like options, or like the numeric IDs QEMU also accepts.
pub fn check_name(name: &str) -> Result<()> {
    let valid = name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if !valid {
        bail!("start the name with a letter, then use letters, numbers, dots, - or _");
    }
    Ok(())
}

fn img(vm: &Vm, args: &[&str]) -> Result<Output> {
    let disk = vm.disk();
    let args: Vec<_> = args.iter().map(OsStr::new).chain([disk.as_ref()]).collect();
    vm.qemu()?.run_img(&args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_snapshot_lists() {
        assert!(parse(br#"{"format":"qcow2"}"#).unwrap().is_empty());
        let list = parse(br#"{"snapshots":[{"id":"1","name":"clean","date-sec":5}]}"#).unwrap();
        assert_eq!(list[0].name, "clean");
        assert_eq!(list[0].created, 5);
    }

    #[test]
    fn limits_names() {
        for name in ["clean", "before-update_1.2"] {
            assert!(check_name(name).is_ok(), "{name}");
        }
        for name in ["", "-a", "1", "two words"] {
            assert!(check_name(name).is_err(), "{name}");
        }
    }
}
