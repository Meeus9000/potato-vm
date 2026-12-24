# Configuration

## Install and update Potato VM

This installs the latest release. Run it in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Meeus9000/potato-vm/main/install.ps1 | iex
```

In Command Prompt, use `powershell -c "irm https://raw.githubusercontent.com/Meeus9000/potato-vm/main/install.ps1 | iex"`, and open a new window afterwards.

The program goes to `%LOCALAPPDATA%\Programs\PotatoVM`, and that folder is added to your `PATH`. To use another folder, set `$env:POTATO_INSTALL_DIR` first.

To update, choose **Update** in the menu, or run `potato update`. It downloads the latest release from GitHub, checks it, replaces the program and opens the menu again. An update keeps macOS and your settings, and works while macOS runs. The command above updates too, but may ask you to shut down macOS first. The old version stays next to the new one as `potato.old.exe` until the menu opens again.

The menu asks GitHub for the latest version number when it opens, and shows it next to **Update** when there is a new one. It installs nothing by itself. Turn off **Look for updates** in the settings if you do not want this.

The program is not signed, so some antivirus programs may warn about it.

## Data folder

Potato VM keeps its files in `PotatoVM` inside your user folder. Set `POTATO_VM_HOME` or pass `--home` to use another folder. Choose a folder that is not synced to the cloud, and an SSD if you can.

| File | Purpose |
| --- | --- |
| `potato.toml` | Settings |
| `macos.qcow2` | macOS disk |
| `opencore` | Folder that contains OpenCore's `EFI` folder |
| `graphics` | reims-vgpu, if you installed it |
| `installer` | Apple's recovery system, while macOS is being installed |
| `firmware-vars.fd` | UEFI variables, created on first start |
| `qemu.log` | Output of the last start |
| `temporary-mac` | A [temporary Mac](#temporary-mac), until you close it |
| `qemu.pid` | Process number of QEMU while the VM runs |

## Settings

`potato init` creates `potato.toml`. Relative paths start at the data folder.

| Setting | Default | Meaning |
| --- | --- | --- |
| `name` | `Potato VM` | Title of the macOS window |
| `memory_mb` | `8192` | Memory for macOS, at least 4096 |
| `cpu_cores` | `4` | Processor cores for macOS |
| `cpu_model` | `auto` | Value for QEMU's `-cpu` |
| `accelerator` | `auto` | Value for QEMU's `-accel`; `auto` uses `whpx`, and `tcg` works without virtualization but is very slow |
| `graphics` | `reims-vgpu` | `reims-vgpu` for acceleration, `vmware-svga` for the slow basic display, or another QEMU display device |
| `resolution` | `1920x1080` | Screen size of macOS; see below |
| `displays` | `1` | Screens of macOS, 1 to 4; more than one needs `reims-vgpu` |
| `full_screen` | `false` | Start in full screen |
| `clean_start` | `true` | Skip the boot menu, and show only `name` in the title of the window |
| `skip_setup` | `false` | Make a user when macOS is installed or wiped, instead of Apple's setup |
| `private_network` | `true` | Give macOS only the internet, and hide this PC and its network |
| `shared_folder` | `false` | Let macOS read and change the files in `shared_folder_path` |
| `shared_folder_path` | `Shared` | Folder on this PC that macOS can use |
| `shared_clipboard` | `false` | Share copied text between Windows and macOS |
| `sound` | `true` | Play the sound of macOS on this PC |
| `microphone` | `false` | Let macOS record with the microphone of this PC; needs `sound` |
| `usb_devices` | none | USB devices that macOS uses; change them in the menu |
| `check_updates` | `true` | Ask GitHub for a newer version when the menu opens |
| `display` | `sdl` | QEMU window type; not used with `reims-vgpu` |
| `disk` | `macos.qcow2` | macOS disk |
| `opencore` | `opencore` | OpenCore folder or disk image |
| `firmware_vars` | `firmware-vars.fd` | UEFI variables |
| `qemu_dir` | found automatically | Folder with the QEMU programs; not used with `reims-vgpu` |
| `control_port` | `4455` | Local port used to control the VM |
| `ssh_port` | off | Local port forwarded to SSH in macOS |
| `extra_args` | none | More arguments for QEMU |

`resolution` can be `1280x720`, `1280x800`, `1360x768`, `1440x900`, `1600x900`, `1680x1050`, `1920x1080`, `1920x1200`, `2560x1440`, `2560x1600` or `3840x2160`. It applies the next time the VM starts, and cannot be changed inside macOS. Each start writes it to `config.plist` in the OpenCore folder. If `opencore` is a disk image, set the resolution there yourself.

**Clean start** in the settings, or `clean_start`, goes straight to the Apple logo and hides the title that QEMU gives its window. Turn it off to see OpenCore's boot menu, for example to start macOS Recovery. The menu always appears while macOS is being installed. If `opencore` is a disk image, set `ShowPicker` in its `config.plist` yourself.

## Presets

**Presets** in the settings chooses the memory and the cores for you:

| Preset | Memory | Cores |
| --- | --- | --- |
| **Light** | a quarter of this PC's memory, at most 6 GB | 2 |
| **Balanced** | three eighths, at most 16 GB | about half of the processor's cores, at most 6 |
| **Max** | half, at most 32 GB | all cores if each has two threads, otherwise three quarters of them; at most 8 |

macOS always gets at least 4 GB and two cores, so some presets are the same on a small PC. **Best for this PC** picks Max with at least 24 GB of memory and 6 cores, Balanced with at least 16 GB and 4 cores, and Light otherwise. The screen shows the numbers for your PC.

A preset changes nothing else, and you can still change **Memory** and **Cores** yourself afterwards. The change applies the next time the VM starts.

## Close the macOS window

The X of the macOS window asks what to do:

- **Shut down** asks macOS to close all apps and shut down. Apps can ask to save first.
- **Force close** turns the VM off at once. Unsaved work is lost.
- **Cancel** keeps macOS running.

This works with `reims-vgpu`. With the basic display, the X does nothing, so it cannot cut the VM's power; use the menu instead.

While the VM runs, a small `potato` process looks after the window. It closes a few seconds after the VM.

## Install macOS

**Install, wipe or uninstall** in the menu, or `potato install --accept-license`, does this:

1. It downloads the bootloader and the graphics files if they are missing. See [Downloaded files](#downloaded-files).
2. It downloads macOS Recovery from Apple, about 1 GB, and checks Apple's signature.
3. It creates an empty disk that can grow to 128 GB.
4. It starts Recovery, opens Terminal and types a command that starts Apple's installer. Leave the macOS window alone until the installer runs.

Apple's installer then downloads macOS, about 18 GB, and restarts the VM by itself. The time depends mostly on your internet connection. Set up your country, language and account in the macOS window at the end.

Apple chooses the version: the newest one for the Mac model that the bootloader reports, which is a 2020 iMac.

The next normal start deletes the `installer` folder.

If the boot menu waits because a key was pressed, press Tab until neither Shutdown nor Restart is selected, then press the number of **macOS Installer** or **Macintosh HD**. Each start shortens OpenCore's countdown from 5 seconds to 1; any other `Timeout` in `config.plist` stays as it is.

## Downloaded files

Besides macOS, the VM needs four files, 362 MB in total. Potato VM downloads them from the projects that make them:

| File | Purpose |
| --- | --- |
| [OpenCore](https://github.com/acidanthera/OpenCorePkg/releases) | The bootloader |
| [Lilu](https://github.com/acidanthera/Lilu/releases), [VirtualSMC](https://github.com/acidanthera/VirtualSMC/releases) | Let macOS run on hardware that is not a Mac |
| [reims-vgpu](https://github.com/steelbrain/reims-vgpu/releases) | Graphics acceleration; not downloaded when it is off |

The app always takes the versions that it was tested with, and refuses a file whose checksum is wrong. It keeps files that are already there. `crates/potato-core/src/components.rs` lists the versions.

To use your own release archives, for example on a PC without internet, run:

```powershell
potato opencore --opencore OpenCore-RELEASE.zip --lilu Lilu-RELEASE.zip --virtualsmc VirtualSMC-RELEASE.zip
potato graphics install reims-vgpu-windows-x86_64.zip
```

## Live stats

The panel next to the menu shows what macOS uses of this PC, once a second. It needs a terminal that is at least 76 characters wide and 20 lines high.

- **CPU** is the share of all processor cores of this PC, as in Task Manager. The graph turns yellow at 50% and red at 80%.
- **Memory** is the part of this PC's memory that the VM takes. It soon reaches the amount in your settings, because macOS uses free memory to be faster, and goes a little above it, because the graphics card needs some too. Windows gets it back when macOS shuts down.
- **Read** and **Write** show how fast the VM reads and writes files on this PC.

## Pause

**Pause** in the menu freezes macOS as it is, for example while you play a game on this PC. macOS then uses no processor time, but it keeps its memory. **Resume** lets it go on where it was. The title of the macOS window says when it is paused.

Downloads and calls in macOS can break off during a long pause. A pause is not saved: if you turn off the PC, unsaved work in macOS is lost.

## Screenshots and videos

**Screenshot or video** in the menu saves what macOS shows, without the frame of its window:

- **Take a screenshot** saves a PNG picture.
- **Record a video** saves an MP4 video with the sound of macOS, at 30 pictures a second. Choose **Stop recording** to end it. You can use macOS and the rest of the menu in the meantime. Your microphone and the sound of other programs are not in it.
- **Screen** is for a macOS with more than one. Take all of them, with a file for each, or only one. They are counted from the left, as their windows are on your desktop.
- **Open the folder** shows the files. They are in `Potato VM` in your Videos folder.

`potato screenshot` and `potato record` do the same; add `--screen 2` for only the second screen. Press Ctrl+C to stop recording, or add `--seconds 30`.

Other windows can cover the macOS window, but it must not be minimized: a screenshot does not work then, and a video shows the last picture until you open the window again. The files are as large as the window, so use full screen for the best quality. If you change the size of the window while it records, the video keeps its first size.

An hour of video can take several GB. The recording ends by itself when macOS turns off, when you close the menu, and when the drive has less than 3 GB left. A video cannot be played if the PC loses power while it records. Recording sound needs Windows 10 version 2004 or newer.

## Free up space

The disk file grows when macOS writes, but it keeps its size when you delete something in macOS. To make it smaller:

1. In macOS, empty the Trash, then shut macOS down.
2. Choose **Free up space** in the menu. It shows how much of the file is empty, and asks before it starts.
3. When it is done, it shows how much it freed. `potato free-space` does the same.

Your files in macOS stay. Potato VM copies the disk without the empty parts, checks that macOS finds the same data in the copy, and only then replaces the old file. Until then, both files are there, so the drive needs enough free space for the smaller one. If something goes wrong, the old file stays as it was. macOS cannot start in the meantime.

Delete your snapshots first, because they would be lost. Only qcow2 disks can be made smaller.

## Uninstall

When there is a macOS disk, the same menu entry shows **Already installed** and offers this:

- **Wipe macOS** makes macOS like new. This deletes all files, apps, accounts and settings in it, and all snapshots. macOS itself stays, so nothing is downloaded, and it takes minutes instead of an hour. The macOS window opens Apple's recovery system, does the work by itself and closes. Then macOS starts and asks for your country, as on a new Mac, unless **Skip setup** is on. `potato wipe --yes` does the same.
- **Uninstall macOS** deletes macOS with everything in it. Your settings, the bootloader and the graphics files stay, so you can install macOS again. `potato uninstall --yes` does the same.
- **Uninstall macOS and Potato VM** also deletes the settings, the downloaded files and the `potato` program, and closes the menu. The program goes away a few seconds later; close other windows of Potato VM first. It is also there when macOS is not installed. `potato uninstall --everything --yes` does the same.

The last one deletes only what Potato VM made. The shared folder stays if there are files in it, and so does everything else that you put into the data folder. If the installation script put the program on this PC, its folder and its entry in `PATH` go away too. Rust, a QEMU that you installed yourself and the project folder stay too.

None of this can be undone. Sign out of your Apple Account in macOS first if you used one. Wiping needs OpenCore as a folder, and does not work when the macOS disk is encrypted with FileVault. The deleted files are gone for macOS, but the disk file on this PC only shrinks when you [free up space](#free-up-space), and special tools might still find parts of them in it. Uninstall macOS to remove the file itself.

## Skip Apple's setup

After an installation or a wipe, macOS normally asks for a country, an account and more. Turn on **Skip setup** in the settings, or set `skip_setup`, before you install or wipe macOS to go straight to the desktop. macOS then restarts once more, and starts with an administrator named `PotatoVM` (account name `potatovm`).

The password of this user is **`potato`**. macOS logs in by itself, but asks for the password when you install some apps, change important settings, or come back after the screen locked. Everybody knows this password, so change it in System Settings > Users & Groups if other people can use this PC. The picture of the user is a potato. macOS starts in English with a U.S. keyboard and Pacific time; change these in System Settings too. Location Services stay off, and nobody is signed in to an Apple Account.

Skipping the setup also skips the page with Apple's license, https://www.apple.com/legal/sla, so turn the setting on only if you accept it. A small helper on the macOS disk does the work when macOS first starts, and then deletes itself. If it cannot make the user, Apple's setup appears as usual. The setting changes nothing in a macOS that is already set up.

## Graphics acceleration

`potato graphics install` downloads reims-vgpu, unpacks it into the data folder, about 400 MB, and turns it on. Installing macOS does this too when it is missing. To use another version, add the path of its Windows release archive. Potato VM uses reims-vgpu by default, and does not start without it. If your PC cannot run it, use `potato graphics off`.

Each start with acceleration uses the QEMU from that archive, and adds the macOS drivers for the virtual graphics card to the OpenCore folder. After `potato graphics off`, the next start removes them from OpenCore's settings. OpenCore must be a folder, not a disk image.

macOS runs in a window of the graphics card. While it has the keyboard, shortcuts such as Alt+Tab go to macOS; press Ctrl+Alt+Win to give them back to Windows. The Windows key is the Command key. If the chosen resolution does not fit on the screen, the window and macOS use a smaller size. You can resize the window.

## More displays

Set **Displays** in the settings, or set `displays`, to give macOS up to four screens. Each opens a window of its own, which you can put on another monitor. Drag apps from one screen to another, and arrange the screens in System Settings > Displays. All start with the same `resolution`; resize a window to change its own. More displays are more work for your PC. macOS always has one display while it is installed or wiped.

In full screen, each window fills a monitor of its own. When there are more displays than monitors, the rest stay windows, behind the ones in full screen. This needs `reims-vgpu`.

## Full screen

Choose **Full screen** in the menu, or run `potato fullscreen`, to switch while macOS runs. Set `full_screen` to start that way. To leave full screen, press Ctrl+Alt+Win, switch to Potato VM with Alt+Tab, and choose **Full screen** again.

With `reims-vgpu`, macOS takes the size of the screen, whatever `resolution` says. The basic display keeps `resolution` and stretches the picture; press Ctrl+Alt+F in its window to switch.

## Sound and microphone

macOS plays through the default speakers of Windows. The microphone is off at first, and macOS then has none at all. Turn on **Microphone** in the settings, or set `microphone`, to give it the default microphone of Windows. It needs **Play sound**, and applies the next time the VM starts.

macOS asks before an app may use the microphone, and shows an orange dot while one does. With `reims-vgpu`, the VM listens only while something in macOS records. With the basic display, it also listens while macOS plays a sound. Windows may not list the VM among the apps that use the microphone.

If macOS records only silence, choose the right microphone in Windows under Settings > System > Sound > Input, and allow desktop apps under Privacy & security > Microphone.

## Network

macOS uses the internet connection of this PC. It sees a network cable, not Wi-Fi. **Connection** under **Network** in the settings, or `private_network`, chooses between two kinds:

- **PotatoVM** (`true`) gives macOS the internet, but blocks this PC, its programs and other devices around it, such as printers and shared folders. It uses only IPv4. macOS shows `PotatoVM` as the search domain of the network.
- **Shared** (`false`) also lets macOS reach this PC and its network. Software in macOS can then use every local program, the control port included, and through that port take over the VM's process on this PC. Choose it only when you trust everything in macOS.

The private network checks where each packet goes in a small `potato` process, which `potato start` runs. Without that process macOS is offline. It does not protect against errors in QEMU or reims-vgpu, and devices with a public address stay reachable.

## Share files and copied text

Both switches are under **Sharing with Windows** in the settings. They are off at first, and work at once, also while macOS runs.

- **Shared folder** shows the folder `Shared` from the data folder as `PotatoVM` in Finder. Set `shared_folder_path` to use another folder. macOS can then read, change and delete everything in it, so choose a folder just for this. When you turn it off during a copy, the copy stops, and an empty file can stay behind.
- **Shared clipboard** passes on text that you copy, in both directions, up to 1 MB. It works only while the macOS window is in front, and leaves out what password managers mark as private. Pictures and files stay where they are.

### Set up the helper

A small helper inside macOS opens the shared folder in Finder and passes copied text on. Potato VM runs on Windows and cannot add it to a macOS that is already installed, so you do that once:

1. Turn on **Shared folder** or **Shared clipboard**.
2. Open Terminal in macOS and type this. If you changed `control_port`, use the number that is 3 higher than yours instead of 4458:

   ```sh
   curl 10.0.2.2:4458/setup | sh
   ```

3. Enter your macOS password in the window that opens. It is called `osascript`.

After that, the helper starts by itself with macOS, and you only need the switches. When Potato VM installs or wipes macOS, it adds the helper for you, so you can skip these steps.

### Open the shared folder

- **In Windows**, open `Shared` in the data folder, or the folder in `shared_folder_path`. Potato VM creates it when macOS connects for the first time.
- **In macOS**, press Cmd+Shift+G in Finder and enter `/Volumes/PotatoVM`. The Windows key works as Cmd. Press Ctrl+Cmd+T to keep the folder in the sidebar.

Finder can take a few seconds to show new files. If macOS says that the folder does not exist, check that **Shared folder** is on, then set up the helper as above.

### Test software that you do not trust

1. Turn off **Shared folder** and **Shared clipboard**. The server for them then stops, and nothing in macOS can start it again.
2. Set **Connection** to **PotatoVM**, and restart the VM. With **Shared**, software in macOS can reach this PC no matter what the switches say.
3. Shut macOS down and create a snapshot. Restore it when you are done.

While the folder is on, macOS cannot leave it, and cannot put files there that Windows opens by itself, such as shortcuts. Windows treats files from macOS like downloads and warns before it runs a program. It does not check them for viruses in a special way, so be careful with files that untrusted software could have changed.

## Temporary Mac

A temporary Mac starts like new and deletes itself when you close its window or shut it down. Use it to try software without touching your own macOS. Shut down your own macOS, open the settings, go to **Temporary Mac** under **Security**, press Enter and choose:

- **Ready to use** starts with the user `PotatoVM`, whose password is `potato`. See [Skip Apple's setup](#skip-apples-setup).
- **Set it up myself** starts Apple's normal setup.

`potato temporary` and `potato temporary --manual` do the same. It takes a few minutes and downloads nothing. Leave the macOS window alone until it closed once and opened again.

The temporary Mac reads macOS from your own disk and keeps its changes in the folder `temporary-mac` of the data folder. It never writes to your own disk. The shared folder, shared clipboard, microphone, USB devices and `extra_args` are off, and it uses the private network, whatever your settings say. If the PC turns off, the folder is deleted the next time the menu opens. Only one of the two Macs can run at a time.

Your files are not in a temporary Mac, but it can read the disk that they are on. Software with full rights in it could look for them there, although it cannot change them. For software that you really do not trust, use a macOS that never had your files. The disk must not be encrypted with FileVault.

## USB devices

**USB devices** in the menu lists what is plugged into this PC. Choose a device and press Enter to give it to macOS, and again to give it back to Windows. It works while macOS runs or is off.

- Windows cannot use a device while macOS has it. Close files on a USB stick before you give it away, and eject it in macOS before you take it back.
- Windows asks for permission each time, because the device gets another driver: WinUSB, which is a part of Windows. Nothing is downloaded or installed. Giving the device back restores its normal driver.
- The device stays with macOS when you unplug it or restart the PC. Without a serial number, it counts as another device in another USB port.
- Keyboards and mice stay in Windows, so you cannot lock yourself out. The same goes for a Bluetooth adapter that a keyboard or mouse uses. macOS gets their input through its window anyway.
- macOS can have up to four devices, but not two of the same model. It gets none while it is being installed or wiped.
- Give all devices back before you uninstall Potato VM.

If a device still does not work in Windows, open Device Manager, right-click it under **Universal Serial Bus devices**, choose **Uninstall device**, and plug it in again.

## Ports

All ports accept connections only from the same PC. Any program running on that PC can use the control port. The private network uses the two ports after it, 4456 and 4457 by default. The shared folder and clipboard use the next one, 4458, and only while one of them is on.

## Commands

| Command | Action |
| --- | --- |
| `potato` | Open the menu |
| `potato init` | Create the settings file |
| `potato install --accept-license` | Download macOS from Apple and install it |
| `potato wipe --yes` | Make macOS like new, without installing it again |
| `potato uninstall --yes` | Delete macOS with everything in it |
| `potato uninstall --everything --yes` | Delete macOS, all files of Potato VM and the program itself |
| `potato import <disk>` | Copy a macOS disk into the data folder, and download what is missing |
| `potato opencore` | Download the bootloader and build its folder |
| `potato graphics install` | Download reims-vgpu and turn it on |
| `potato graphics on` | Use the installed reims-vgpu |
| `potato graphics off` | Use the basic display |
| `potato check` | Check the setup |
| `potato update` | Replace Potato VM with the latest release |
| `potato start` | Start the VM |
| `potato temporary` | Start a new Mac that deletes itself when you close it |
| `potato temporary --manual` | The same, with Apple's normal setup |
| `potato pause` | Freeze macOS, so it uses no processor time |
| `potato resume` | Let a paused macOS go on |
| `potato stop` | Ask macOS to shut down |
| `potato stop --force` | Turn the VM off at once |
| `potato fullscreen` | Switch the macOS window to full screen or back |
| `potato screenshot` | Save a picture of the macOS screens |
| `potato record` | Record a video of the macOS screens until you press Ctrl+C |
| `potato usb list` | List the USB devices of this PC |
| `potato usb give <number>` | Give a USB device to macOS |
| `potato usb return <number>` | Give it back to Windows |
| `potato status` | Show whether the VM is running |
| `potato free-space` | Make the macOS disk file smaller |
| `potato snapshot list` | List snapshots |
| `potato snapshot create <name>` | Create a snapshot |
| `potato snapshot restore <name> --yes` | Go back to a snapshot |
| `potato snapshot delete <name>` | Delete a snapshot |
| `potato logs` | Show the QEMU log |
| `potato command` | Print the QEMU command |
