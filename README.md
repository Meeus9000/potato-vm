# Potato VM

A small terminal app, written in Rust, that runs a macOS virtual machine on Windows.

![macOS Tahoe in a Potato VM window, with About This Mac open](docs/images/macos.webp)

> **Early development.** It is meant for any 64-bit Intel or AMD PC, but has only been tested with macOS Tahoe 26 on Windows 11 with an AMD processor and an NVIDIA GPU. Reports from other PCs are welcome.

![The Potato VM menu in a terminal](docs/images/menu.png)

## Features

- Download macOS from Apple and install it, wipe it like new, or uninstall it, with or without Potato VM itself
- Download and set up the bootloader and the graphics files by itself
- Skip Apple's setup and start with a ready user, if you like
- Start, pause, shut down and force stop the VM from a menu or with commands
- Check QEMU, acceleration, memory, disks and free space before starting
- See live how much of your processor, memory and disk macOS uses
- Create, restore and delete disk snapshots
- Give the space that macOS no longer uses back to your PC
- Refuse to start or copy a disk that another program is using
- Build the OpenCore bootloader folder, with the fixes that AMD processors need
- Use your GPU to speed up macOS, through [reims-vgpu](https://github.com/steelbrain/reims-vgpu)
- Pick how much of your PC macOS gets with a preset, or let the app choose the best one
- Choose the screen resolution, and switch to full screen at any time
- Give macOS up to four displays
- Take screenshots of macOS and record videos of it with sound, of one display or all of them
- Give macOS a private network that reaches the internet, but not your PC or home network
- Share a folder and copied text with macOS, and turn each off at once when you test software that you do not trust
- Hear macOS through your PC's speakers, and let it use your microphone if you want
- Start a temporary Mac that is like new and deletes itself when you close it
- Use USB devices of your PC in macOS
- Update itself from the menu
- Keep all settings in one readable file

## Requirements

- Windows 10 or 11 on a 64-bit Intel or AMD PC
- Virtualization turned on in the BIOS, and **Windows Hypervisor Platform** turned on in Windows Features
- About 60 GB of free space and an internet connection to install macOS, or your own macOS disk image in qcow2 or raw format

For graphics acceleration, which is on by default:

- An NVIDIA, AMD or Intel GPU with a current driver that supports Vulkan
- macOS 26.4 or newer

Without it, macOS is slow, and you need [QEMU for Windows](https://www.qemu.org/download/#windows). Run `potato graphics off` before you install macOS.

## Get started

Open PowerShell and run this:

```powershell
irm https://raw.githubusercontent.com/Meeus9000/potato-vm/main/install.ps1 | iex
```

It downloads the [latest release](https://github.com/Meeus9000/potato-vm/releases/latest) into your user folder, without administrator rights. Choose **Update** in the menu to get a newer version later. You can read [the script](install.ps1) first.

Then type `potato` to open the menu. Choose **Install, wipe or uninstall** and **Install macOS**. Potato VM downloads and sets up everything it needs, and starts Apple's installer.

To use a macOS disk that you already have, run `potato import path\to\macos.qcow2` instead.

To build the app yourself instead, install [Rust](https://rustup.rs) 1.88 or newer with Microsoft's C++ build tools, and run `cargo install --path crates/potato-cli` in the project folder.

See [docs/configuration.md](docs/configuration.md) for commands, settings and file locations.

## Project layout

| Path | Purpose |
| --- | --- |
| `crates/potato-core` | Settings, checks, snapshots and QEMU control, with no interface |
| `crates/potato-cli` | The `potato` command and its menu |

## Limits

- Without graphics acceleration, all of macOS feels slow, because the processor draws everything.
- reims-vgpu is in beta. See its [known issues](https://github.com/steelbrain/reims-vgpu/blob/master/docs/known-issues.md), such as bugs with 4K video on Windows.
- The bootloader uses placeholder serial numbers, so Apple services such as iMessage may not work.
- Software made only for Apple silicon does not run.
- The macOS disk grows as it fills. The app checks free space when it starts the VM, not while it runs.
- Snapshots need a qcow2 disk and a VM that is off.

## Legal

This repository contains no Apple software. **Install macOS** downloads it from Apple's own servers, after you accept Apple's license. Apple's license allows macOS to run only on Apple hardware. You are responsible for following the licenses that apply to you.

Potato VM is not affiliated with Apple. macOS is a trademark of Apple Inc.

## License

[MIT](LICENSE). reims-vgpu, QEMU, OpenCore and the other programs that you download are separate projects with their own licenses.
