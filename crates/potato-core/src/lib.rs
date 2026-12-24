//! Core of Potato VM: configuration, host checks and QEMU control.
//!
//! This crate has no user interface, so other front ends can reuse it.

mod archive;
pub mod capture;
pub mod check;
pub mod components;
pub mod config;
mod first_start;
pub mod graphics;
mod host;
pub mod install;
pub mod network;
pub mod opencore;
pub mod presets;
pub mod qemu;
pub mod qmp;
mod recovery;
mod screen;
pub mod sharing;
pub mod snapshot;
pub mod space;
pub mod stats;
pub mod temporary;
pub mod uninstall;
pub mod update;
pub mod usb;
pub mod vm;
mod window;
pub mod wipe;

pub use config::Config;
pub use host::modern_terminal;
pub use vm::{Status, Vm};
