//! Lists the USB devices of this PC and gives one to macOS or back to Windows.
//!
//! QEMU can only open a device that has the WinUSB driver of Windows. To give a
//! device to macOS, this puts that driver on the whole device, as Device Manager
//! does with "Let me pick from a list". To give it back, this removes the device
//! from Windows' list and searches again, so Windows picks its normal driver.

#[cfg(not(windows))]
use anyhow::Result;

/// The hidden command that `switch` runs as administrator, with [`TAKE`] or
/// [`GIVE`] and an instance ID.
pub const COMMAND: &str = "usb-driver";
pub const TAKE: &str = "take";
#[cfg_attr(not(windows), allow(dead_code))]
const GIVE: &str = "give";

/// A whole USB device of this PC, never a hub or a part of a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Windows' instance ID, such as `USB\VID_0781&PID_5583\4C530001`.
    pub id: String,
    pub name: String,
    /// Whether it has the WinUSB driver, so macOS can use it and Windows cannot.
    pub taken: bool,
    /// Whether a keyboard or mouse hangs on it, also below it as with Bluetooth.
    pub input: bool,
    /// Whether this is a Bluetooth adapter. Windows does not always show a
    /// keyboard or mouse that is connected to it.
    pub bluetooth: bool,
}

/// The vendor and product number in an instance ID. There are none in the ID of
/// a root hub, of a part of a device (`&MI_`) or in a malformed one.
pub fn model(id: &str) -> Option<(u16, u16)> {
    // Windows allows 200 characters with the zero at the end, and only these.
    if id.len() >= 200 || !id.bytes().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    let mut parts = id.split('\\');
    let (bus, numbers, instance) = (parts.next()?, parts.next()?, parts.next()?);
    if !bus.eq_ignore_ascii_case("USB") || instance.is_empty() || parts.next().is_some() {
        return None;
    }
    let (vendor, product) = numbers.split_once('&')?;
    Some((number(vendor, "VID_")?, number(product, "PID_")?))
}

/// Reads a number such as `VID_0781`.
fn number(text: &str, label: &str) -> Option<u16> {
    let (start, digits) = text.split_at_checked(label.len())?;
    let valid = start.eq_ignore_ascii_case(label)
        && digits.len() == 4
        && digits.bytes().all(|byte| byte.is_ascii_hexdigit());
    valid.then(|| u16::from_str_radix(digits, 16).ok())?
}

/// Makes a name that a device reports safe to show: one line, without characters
/// that control a terminal or turn the text around. `None` if nothing is left.
#[cfg_attr(not(windows), allow(dead_code))]
fn clean(name: &str) -> Option<String> {
    let odd = |letter: &char| {
        letter.is_control()
            || matches!(letter, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{e000}'..='\u{f8ff}'
                | '\u{feff}' | '\u{fff0}'..='\u{ffff}')
    };
    let spaced: String = name
        .chars()
        .map(|letter| if odd(&letter) { ' ' } else { letter })
        .collect();
    let name = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    name.chars().any(char::is_alphanumeric).then_some(name)
}

/// Writes one argument so that a Windows program reads back the same text.
#[cfg_attr(not(windows), allow(dead_code))]
fn quote(argument: &str) -> String {
    let mut quoted = String::from('"');
    let mut backslashes = 0;
    for letter in argument.chars() {
        if letter == '"' {
            // Backslashes only have a special meaning in front of a quote.
            quoted.push_str(&"\\".repeat(backslashes + 1));
        }
        backslashes = if letter == '\\' { backslashes + 1 } else { 0 };
        quoted.push(letter);
    }
    quoted.push_str(&"\\".repeat(backslashes));
    quoted.push('"');
    quoted
}

#[cfg(windows)]
pub use system::{devices, is_taken, run_elevated, switch};

#[cfg(windows)]
mod system {
    use super::{COMMAND, Device, GIVE, TAKE, clean, model, quote};
    use anyhow::{Context, Result, bail};
    use std::{
        mem::{offset_of, size_of},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::{null, null_mut},
        thread::sleep,
        time::Duration,
    };
    use windows_sys::Win32::{
        Devices::{DeviceAndDriverInstallation::*, Properties::*},
        Foundation::{DEVPROPKEY, ERROR_CANCELLED, ERROR_SUCCESS, INVALID_HANDLE_VALUE},
    };

    /// The service of Windows' own driver for programs that talk to USB devices.
    const WINUSB: &str = "WINUSB";

    /// The model in `winusb.inf` that is the plain driver.
    const WINUSB_MODEL: &str = r"USB\MS_COMP_WINUSB";

    /// Under this number programs find a device that this program gave to macOS.
    const INTERFACE: &str = "{3633ea0c-7736-40d8-b1ff-fd6547c14e12}";

    /// Why the elevated program stopped. The number is its exit code.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Failure {
        NotADevice = 10,
        NotPluggedIn,
        Input,
        InUse,
        NoDriver,
        NotAdministrator,
        NotTaken,
        Failed,
        NotRestored,
        Missing,
    }

    impl Failure {
        const ALL: [Self; 10] = [
            Self::NotADevice,
            Self::NotPluggedIn,
            Self::Input,
            Self::InUse,
            Self::NoDriver,
            Self::NotAdministrator,
            Self::NotTaken,
            Self::Failed,
            Self::NotRestored,
            Self::Missing,
        ];

        fn text(self) -> &'static str {
            match self {
                Self::NotADevice => "this is not a USB device that can be switched",
                Self::NotPluggedIn => "the USB device is not plugged in",
                Self::Input => {
                    "a keyboard or mouse hangs on this USB device, so Windows must keep it"
                }
                Self::InUse => {
                    "the USB device is in use, so nothing changed; close the files and programs \
                     that use it (also the VM, if macOS has it), then try again"
                }
                Self::NoDriver => "Windows' WinUSB driver was not found, so nothing changed",
                Self::NotAdministrator => "changing a USB driver needs administrator rights",
                Self::NotTaken => "Windows already has this USB device",
                Self::Failed => {
                    "Windows could not switch the USB device, so it keeps its driver; \
                     the end of setupapi.dev.log in Windows' INF folder tells why"
                }
                Self::NotRestored => {
                    "Windows could not switch the USB device or put its normal driver back; in \
                     Device Manager, uninstall the device, then choose Scan for hardware changes"
                }
                Self::Missing => {
                    "Windows has the USB device back but does not see it yet; \
                     unplug it and plug it in again"
                }
            }
        }
    }

    type Switched = std::result::Result<(), Failure>;

    /// Text the way Windows expects it, with a zero at the end.
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// Text from Windows up to its zero.
    fn narrow(text: &[u16]) -> String {
        let end = text.iter().position(|unit| *unit == 0);
        String::from_utf16_lossy(&text[..end.unwrap_or(text.len())])
    }

    /// The entries of a list that Windows separates with zeros.
    fn list(text: &[u16]) -> Vec<String> {
        text.split(|unit| *unit == 0)
            .filter(|entry| !entry.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    }

    /// The devices that are plugged in, sorted by name.
    pub fn devices() -> Result<Vec<Device>> {
        let mut devices: Vec<Device> = present_ids()?
            .into_iter()
            .filter_map(|id| {
                let numbers = model(&id)?;
                let node = Node::present(&id)?;
                (!node.is_hub(&id)).then(|| Device {
                    name: node.name(numbers),
                    taken: node.is_taken(),
                    input: node.has_input(),
                    bluetooth: node.is_class("Bluetooth"),
                    id,
                })
            })
            .collect();
        devices.sort_by_cached_key(|device| (device.name.to_lowercase(), device.id.clone()));
        Ok(devices)
    }

    /// Whether a device has the WinUSB driver, also while it is not plugged in.
    pub fn is_taken(id: &str) -> bool {
        Node::known(id).is_some_and(Node::is_taken)
    }

    /// The instance IDs of everything on USB that is plugged in.
    fn present_ids() -> Result<Vec<String>> {
        let bus = wide("USB");
        let filter = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
        // The list can grow between the two calls.
        for _ in 0..5 {
            let mut length = 0;
            // SAFETY: the text ends with a zero and `length` outlives the call.
            let result = unsafe { CM_Get_Device_ID_List_SizeW(&mut length, bus.as_ptr(), filter) };
            if result != CR_SUCCESS {
                bail!("cannot list the USB devices (error {result})");
            }
            let mut ids = vec![0; length as usize];
            // SAFETY: Windows writes at most `length` units into the buffer.
            let result =
                unsafe { CM_Get_Device_ID_ListW(bus.as_ptr(), ids.as_mut_ptr(), length, filter) };
            match result {
                CR_SUCCESS => return Ok(list(&ids)),
                CR_BUFFER_SMALL => {}
                _ => bail!("cannot list the USB devices (error {result})"),
            }
        }
        bail!("the list of USB devices keeps changing; try again")
    }

    /// An entry in Windows' tree of devices.
    #[derive(Clone, Copy)]
    struct Node(u32);

    impl Node {
        /// A device that is plugged in.
        fn present(id: &str) -> Option<Self> {
            Self::find(id, CM_LOCATE_DEVNODE_NORMAL)
        }

        /// A device that Windows knows, plugged in or not.
        fn known(id: &str) -> Option<Self> {
            Self::find(id, CM_LOCATE_DEVNODE_PHANTOM)
        }

        fn find(id: &str, flags: u32) -> Option<Self> {
            let id = wide(id);
            let mut node = 0;
            // SAFETY: the ID ends with a zero and `node` outlives the call.
            let result = unsafe { CM_Locate_DevNodeW(&mut node, id.as_ptr(), flags) };
            (result == CR_SUCCESS).then_some(Self(node))
        }

        /// A property that is text or a list of texts. Empty if there is none.
        fn property(self, key: &DEVPROPKEY) -> Vec<u16> {
            let (mut kind, mut size) = (0, 0);
            // SAFETY: without a buffer, Windows only writes the kind and the size.
            unsafe { CM_Get_DevNode_PropertyW(self.0, key, &mut kind, null_mut(), &mut size, 0) };
            if !matches!(kind, DEVPROP_TYPE_STRING | DEVPROP_TYPE_STRING_LIST) {
                return Vec::new();
            }
            let mut text = vec![0u16; (size as usize).div_ceil(2)];
            // SAFETY: the buffer has room for `size` bytes.
            let result = unsafe {
                let buffer = text.as_mut_ptr().cast();
                CM_Get_DevNode_PropertyW(self.0, key, &mut kind, buffer, &mut size, 0)
            };
            if result == CR_SUCCESS {
                text
            } else {
                Vec::new()
            }
        }

        fn name(self, (vendor, product): (u16, u16)) -> String {
            [
                DEVPKEY_Device_BusReportedDeviceDesc,
                DEVPKEY_Device_FriendlyName,
                DEVPKEY_Device_DeviceDesc,
            ]
            .iter()
            .find_map(|key| clean(&narrow(&self.property(key))))
            .unwrap_or_else(|| format!("USB device {vendor:04x}:{product:04x}"))
        }

        fn service(self) -> String {
            narrow(&self.property(&DEVPKEY_Device_Service))
        }

        fn is_taken(self) -> bool {
            self.service().eq_ignore_ascii_case(WINUSB)
        }

        /// Whether this is a hub, or a device that did not even tell its numbers.
        fn is_hub(self, id: &str) -> bool {
            let service = self.service();
            model(id).is_none_or(|(vendor, _)| vendor == 0)
                || ["USBHUB3", "usbhub"]
                    .iter()
                    .any(|hub| service.eq_ignore_ascii_case(hub))
                || list(&self.property(&DEVPKEY_Device_CompatibleIds))
                    .iter()
                    .any(|id| id.to_ascii_uppercase().starts_with(r"USB\CLASS_09"))
        }

        fn is_class(self, class: &str) -> bool {
            narrow(&self.property(&DEVPKEY_Device_Class)).eq_ignore_ascii_case(class)
        }

        /// Whether this or anything below it is a keyboard or mouse.
        fn has_input(self) -> bool {
            let mut left = vec![self];
            while let Some(node) = left.pop() {
                if node.is_class("Keyboard") || node.is_class("Mouse") {
                    return true;
                }
                left.extend(node.children());
            }
            false
        }

        fn children(self) -> Vec<Self> {
            let mut children = Vec::new();
            let mut node = 0;
            // SAFETY: Windows only writes to `node`, here and below.
            let mut result = unsafe { CM_Get_Child(&mut node, self.0, 0) };
            while result == CR_SUCCESS {
                children.push(Self(node));
                result = unsafe { CM_Get_Sibling(&mut node, node, 0) };
            }
            children
        }

        /// Whether the device runs with its driver.
        fn is_started(self) -> bool {
            let (mut status, mut problem) = (0, 0);
            // SAFETY: Windows only writes to the two numbers.
            let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, self.0, 0) };
            result == CR_SUCCESS && status & DN_STARTED != 0 && status & DN_HAS_PROBLEM == 0
        }

        /// Stops the device the safe way: Windows first asks everything that uses
        /// it, then writes what a stick has not saved yet. If anything objects,
        /// the device keeps running as before.
        fn stop(self) -> Switched {
            let mut veto = 0;
            // SAFETY: Windows only writes to `veto`; the name is left out.
            let result = unsafe {
                CM_Query_And_Remove_SubTreeW(self.0, &mut veto, null_mut(), 0, CM_REMOVE_UI_NOT_OK)
            };
            match result {
                CR_SUCCESS => Ok(()),
                CR_REMOVE_VETOED => Err(Failure::InUse),
                _ => Err(Failure::Failed),
            }
        }
    }

    /// Searches for new devices, as Device Manager does.
    fn rescan() {
        let mut root = 0;
        // SAFETY: no ID means the root of the tree; Windows only writes to `root`.
        unsafe {
            if CM_Locate_DevNodeW(&mut root, null(), CM_LOCATE_DEVNODE_NORMAL) == CR_SUCCESS {
                CM_Reenumerate_DevNode(root, CM_REENUMERATE_SYNCHRONOUS);
            }
        }
    }

    /// One device, or none, the way Windows' setup functions want it.
    struct Setup {
        set: HDEVINFO,
        device: Option<SP_DEVINFO_DATA>,
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            // SAFETY: this closes the list that `new` opened, only once.
            unsafe { SetupDiDestroyDeviceInfoList(self.set) };
        }
    }

    impl Setup {
        fn new() -> Option<Self> {
            // SAFETY: both arguments may be left out.
            let set = unsafe { SetupDiCreateDeviceInfoList(null(), null_mut()) };
            (set != INVALID_HANDLE_VALUE as HDEVINFO).then_some(Self { set, device: None })
        }

        fn open(id: &str) -> Option<Self> {
            let mut setup = Self::new()?;
            let id = wide(id);
            let mut device = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            // SAFETY: the ID ends with a zero and `device` has its size set.
            let found = unsafe {
                SetupDiOpenDeviceInfoW(setup.set, id.as_ptr(), null_mut(), 0, &mut device)
            };
            setup.device = (found != 0).then_some(device);
            setup.device.is_some().then_some(setup)
        }

        fn device(&mut self) -> *mut SP_DEVINFO_DATA {
            self.device.as_mut().map_or(null_mut(), |device| device)
        }

        /// Finds the plain WinUSB driver in Windows' `winusb.inf` and in no other
        /// file. A device must have no class for this, or Windows leaves out
        /// drivers of other classes.
        fn winusb(&mut self) -> Option<SP_DRVINFO_DATA_V2_W> {
            let (set, device) = (self.set, self.device());
            let mut options = SP_DEVINSTALL_PARAMS_W {
                cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
                ..Default::default()
            };
            // SAFETY: the structure has its size set and outlives the calls.
            unsafe {
                if SetupDiGetDeviceInstallParamsW(set, device, &mut options) == 0 {
                    return None;
                }
                options.Flags |= DI_ENUMSINGLEINF;
                options.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
                options.DriverPath = winusb_inf()?;
                if SetupDiSetDeviceInstallParamsW(set, device, &options) == 0
                    || SetupDiBuildDriverInfoList(set, device, SPDIT_CLASSDRIVER) == 0
                {
                    return None;
                }
            }
            let mut index = 0;
            while let Some(driver) = self.driver(index) {
                if self.is_plain_winusb(&driver) {
                    return Some(driver);
                }
                index += 1;
            }
            None
        }

        fn driver(&mut self, index: u32) -> Option<SP_DRVINFO_DATA_V2_W> {
            let mut driver = SP_DRVINFO_DATA_V2_W {
                cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
                ..Default::default()
            };
            let (set, device) = (self.set, self.device());
            // SAFETY: the structure has its size set and outlives the call.
            let found = unsafe {
                SetupDiEnumDriverInfoW(set, device, SPDIT_CLASSDRIVER, index, &mut driver)
            };
            (found != 0).then_some(driver)
        }

        /// The names of drivers depend on the language, but the model does not.
        fn is_plain_winusb(&mut self, driver: &SP_DRVINFO_DATA_V2_W) -> bool {
            const MODEL: usize = offset_of!(SP_DRVINFO_DETAIL_DATA_W, HardwareID);
            // The details end with a text of any length. Numbers of this size
            // give the buffer the alignment of the structure.
            let mut buffer = [0u64; 1024];
            let size = size_of_val(&buffer);
            let details: *mut SP_DRVINFO_DETAIL_DATA_W = buffer.as_mut_ptr().cast();
            let (set, device) = (self.set, self.device());
            // SAFETY: the buffer is larger than the structure and aligned for it,
            // Windows writes at most `size` bytes, and zeros are valid values.
            unsafe {
                (*details).cbSize = size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32;
                if SetupDiGetDriverInfoDetailW(
                    set,
                    device,
                    driver,
                    details,
                    size as u32,
                    null_mut(),
                ) == 0
                {
                    return false;
                }
                let model = std::slice::from_raw_parts(
                    details.cast::<u8>().add(MODEL).cast::<u16>(),
                    (size - MODEL) / 2,
                );
                narrow(&(*details).SectionName).eq_ignore_ascii_case(WINUSB)
                    && narrow(model).eq_ignore_ascii_case(WINUSB_MODEL)
            }
        }

        /// Puts a driver on the device, or the one that fits best without one.
        /// This never restarts the PC: Windows only says that it wants to, which
        /// means that the device was in use.
        fn install(&mut self, driver: Option<&SP_DRVINFO_DATA_V2_W>, flags: u32) -> Switched {
            let mut restart = 0;
            let driver = driver.map_or(null(), |driver| driver);
            let (set, device) = (self.set, self.device());
            // SAFETY: the driver comes from the list of this device, and all of
            // them outlive the call.
            let done =
                unsafe { DiInstallDevice(null_mut(), set, device, driver, flags, &mut restart) };
            match (done, restart) {
                (0, _) => Err(Failure::Failed),
                (_, 0) => Ok(()),
                _ => Err(Failure::InUse),
            }
        }

        /// Makes Windows forget the device with its driver and settings.
        fn uninstall(&mut self) -> Switched {
            let mut restart = 0;
            let (set, device) = (self.set, self.device());
            // SAFETY: the list and the device are open and outlive the call.
            let done = unsafe { DiUninstallDevice(null_mut(), set, device, 0, &mut restart) };
            match (done, restart) {
                (0, _) => Err(Failure::Failed),
                (_, 0) => Ok(()),
                _ => Err(Failure::InUse),
            }
        }

        /// Gives the device a number under which programs find it, unless it has
        /// its own. Microsoft asks for one with WinUSB, and libusb also looks for
        /// devices this way. It goes away when Windows forgets the device.
        fn set_interface(&mut self) -> Switched {
            use windows_sys::Win32::System::Registry::{
                REG_MULTI_SZ, RegCloseKey, RegQueryValueExW, RegSetValueExW,
            };
            let names = ["DeviceInterfaceGUIDs", "DeviceInterfaceGUID"].map(wide);
            // A list ends with a second zero.
            let mut value = wide(INTERFACE);
            value.push(0);
            let (set, device) = (self.set, self.device());
            // SAFETY: all texts end with a zero and outlive the calls, and the key
            // is closed once.
            unsafe {
                // This opens the key if there is one already.
                let key = SetupDiCreateDevRegKeyW(
                    set,
                    device,
                    DICS_FLAG_GLOBAL,
                    0,
                    DIREG_DEV,
                    null(),
                    null(),
                );
                if key == INVALID_HANDLE_VALUE {
                    return Err(Failure::Failed);
                }
                let has_own = names.iter().any(|name| {
                    let (kind, data, size) = (null_mut(), null_mut(), null_mut());
                    RegQueryValueExW(key, name.as_ptr(), null(), kind, data, size) == ERROR_SUCCESS
                });
                let written = has_own
                    || RegSetValueExW(
                        key,
                        names[0].as_ptr(),
                        0,
                        REG_MULTI_SZ,
                        value.as_ptr().cast(),
                        size_of_val(value.as_slice()) as u32,
                    ) == ERROR_SUCCESS;
                RegCloseKey(key);
                written.then_some(()).ok_or(Failure::Failed)
            }
        }
    }

    /// The path of Windows' own file. Windows tells its folder itself, because a
    /// user can change the environment variables of an elevated program.
    fn winusb_inf() -> Option<[u16; 260]> {
        use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
        let mut path = [0; 260];
        // SAFETY: Windows writes at most the given number of units.
        let length = unsafe { GetSystemWindowsDirectoryW(path.as_mut_ptr(), path.len() as u32) };
        let file = wide(r"\INF\winusb.inf");
        let rest = path.get_mut(length as usize..)?.get_mut(..file.len())?;
        rest.copy_from_slice(&file);
        (length > 0).then_some(path)
    }

    /// What became of a device.
    #[derive(Debug, PartialEq, Eq)]
    enum State {
        Taken,
        Normal,
        Missing,
    }

    fn runs(id: &str) -> bool {
        Node::present(id).is_some_and(Node::is_started)
    }

    /// Waits up to 30 seconds until the device runs, as Windows looks for its
    /// driver in the background. A device that has no driver at all is normal too.
    fn settle(id: &str) -> State {
        for _ in 0..120 {
            if runs(id) {
                break;
            }
            sleep(Duration::from_millis(250));
        }
        match Node::present(id) {
            None => State::Missing,
            Some(node) if node.is_taken() => State::Taken,
            Some(_) => State::Normal,
        }
    }

    /// What the elevated program does. Returns its exit code.
    pub fn run_elevated(id: &str, take: bool) -> i32 {
        let result = if take { self::take(id) } else { give(id) };
        result.map_or_else(|failure| failure as i32, |()| 0)
    }

    /// Checks what both directions need. The caller of an elevated program is not
    /// to be trusted, so this does not rely on the checks before it.
    fn check(id: &str) -> std::result::Result<Node, Failure> {
        // SAFETY: the call has no arguments.
        if unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() } == 0 {
            return Err(Failure::NotAdministrator);
        }
        if model(id).is_none() {
            return Err(Failure::NotADevice);
        }
        let node = Node::known(id).ok_or(Failure::NotPluggedIn)?;
        if node.is_hub(id) {
            return Err(Failure::NotADevice);
        }
        allow_stopping();
        Ok(node)
    }

    fn take(id: &str) -> Switched {
        check(id)?;
        let node = Node::present(id).ok_or(Failure::NotPluggedIn)?;
        if node.has_input() {
            return Err(Failure::Input);
        }
        if node.is_taken() && node.is_started() {
            return Ok(());
        }
        if Setup::new().and_then(|mut setup| setup.winusb()).is_none() {
            return Err(Failure::NoDriver);
        }
        let worked = node.is_started();
        // Until here nothing changed. A device in use objects to this.
        node.stop()?;
        install_winusb(id).map_err(|failure| {
            let stopped = Node::present(id).is_none_or(|node| node.stop().is_ok());
            match reset(id, true, stopped) {
                Ok(State::Normal) if !worked || runs(id) => failure,
                Ok(State::Missing) => Failure::Missing,
                _ => Failure::NotRestored,
            }
        })
    }

    fn install_winusb(id: &str) -> Switched {
        // First take the old driver off. That also clears the class of the
        // device, which would hide WinUSB from its list of drivers.
        let mut setup = Setup::open(id).ok_or(Failure::Failed)?;
        setup.install(None, DIIDFLAG_INSTALLNULLDRIVER)?;
        drop(setup);
        // Some devices need a moment before they accept the next driver.
        sleep(Duration::from_millis(500));
        let mut setup = Setup::open(id).ok_or(Failure::Failed)?;
        let driver = setup.winusb().ok_or(Failure::Failed)?;
        setup.set_interface()?;
        setup.install(Some(&driver), 0)?;
        let taken = settle(id) == State::Taken && runs(id);
        taken.then_some(()).ok_or(Failure::Failed)
    }

    /// Makes Windows choose the driver of a device afresh. `present` is whether it
    /// was plugged in before it was stopped. Only a device that is stopped can be
    /// forgotten; Windows would wait for a restart otherwise.
    fn reset(id: &str, present: bool, stopped: bool) -> std::result::Result<State, Failure> {
        let forgotten =
            stopped && Setup::open(id).is_some_and(|mut setup| setup.uninstall().is_ok());
        if !present {
            // Windows chooses the driver when the device is plugged in again.
            let gone = forgotten && Node::known(id).is_none_or(|node| !node.is_taken());
            return gone.then_some(State::Missing).ok_or(Failure::Failed);
        }
        if forgotten {
            rescan();
            let state = settle(id);
            if state != State::Taken {
                return Ok(state);
            }
        }
        // Let Windows put the driver that fits best on the device where it is.
        // The check below shows whether that worked.
        if let Some(mut setup) = Setup::open(id) {
            let _ = setup.install(None, 0);
        }
        rescan();
        match settle(id) {
            State::Missing => Ok(State::Missing),
            state if forgotten || (state == State::Normal && runs(id)) => Ok(state),
            _ => Err(Failure::NotRestored),
        }
    }

    fn give(id: &str) -> Switched {
        let node = check(id)?;
        if !node.is_taken() {
            return Err(Failure::NotTaken);
        }
        let present = Node::present(id);
        if let Some(node) = present {
            node.stop()?;
        }
        match reset(id, present.is_some(), true)? {
            // Windows itself chooses WinUSB for some devices.
            State::Normal | State::Taken => Ok(()),
            State::Missing if present.is_none() => Ok(()),
            State::Missing => Err(Failure::Missing),
        }
    }

    /// Turns on the right to stop devices, which administrators have but which is
    /// off at first. Without it `stop` fails before anything changes, so this
    /// does not report errors.
    fn allow_stopping() {
        use windows_sys::Win32::{
            Security::{
                AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW,
                SE_LOAD_DRIVER_NAME, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
                TOKEN_PRIVILEGES,
            },
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        };
        let mut token = null_mut();
        // SAFETY: Windows only writes to `token`, which the guard closes.
        let token = unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) == 0 {
                return;
            }
            OwnedHandle::from_raw_handle(token)
        };
        let mut right = LUID_AND_ATTRIBUTES {
            Attributes: SE_PRIVILEGE_ENABLED,
            ..Default::default()
        };
        // SAFETY: the token is open and the structures outlive the calls.
        unsafe {
            if LookupPrivilegeValueW(null(), SE_LOAD_DRIVER_NAME, &mut right.Luid) != 0 {
                let rights = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [right],
                };
                let handle = token.as_raw_handle();
                AdjustTokenPrivileges(handle, 0, &rights, 0, null_mut(), null_mut());
            }
        }
    }

    /// Gives the device to macOS, or back to Windows. This starts the program
    /// again with administrator rights, so Windows asks the user.
    pub fn switch(id: &str, take: bool) -> Result<()> {
        if model(id).is_none() {
            bail!(Failure::NotADevice.text());
        }
        let action = if take { TAKE } else { GIVE };
        let code = elevate(&format!("{COMMAND} {action} {}", quote(id)))?;
        if code == 0 {
            return Ok(());
        }
        match Failure::ALL.iter().find(|failure| **failure as u32 == code) {
            Some(failure) => bail!(failure.text()),
            None => bail!("the program that switches the USB device failed (code {code})"),
        }
    }

    /// Runs this program as administrator and waits for its exit code.
    fn elevate(arguments: &str) -> Result<u32> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::{
            System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
            UI::{
                Shell::{
                    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
                    SHELLEXECUTEINFOW, ShellExecuteExW,
                },
                WindowsAndMessaging::SW_HIDE,
            },
        };
        let program = std::env::current_exe().context("cannot find this program")?;
        let program: Vec<u16> = program.as_os_str().encode_wide().chain([0]).collect();
        let (verb, arguments) = (wide("runas"), wide(arguments));
        let mut start = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: verb.as_ptr(),
            lpFile: program.as_ptr(),
            lpParameters: arguments.as_ptr(),
            nShow: SW_HIDE,
            ..Default::default()
        };
        // SAFETY: the structure has its size set, and its texts outlive the call.
        if unsafe { ShellExecuteExW(&mut start) } == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                bail!("you did not allow the change, so the USB device stays as it is");
            }
            return Err(error).context("cannot ask for administrator rights");
        }
        if start.hProcess.is_null() {
            bail!("Windows did not start the program that switches the USB device");
        }
        // SAFETY: the handle is open and nothing else closes it.
        let process = unsafe { OwnedHandle::from_raw_handle(start.hProcess) };
        let mut code = 0;
        // SAFETY: the process handle stays open during both calls.
        let known = unsafe {
            WaitForSingleObject(process.as_raw_handle(), INFINITE);
            GetExitCodeProcess(process.as_raw_handle(), &mut code)
        };
        if known == 0 {
            return Err(std::io::Error::last_os_error())
                .context("cannot tell whether the USB device was switched");
        }
        Ok(code)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        // These tests only read. Nothing here may switch a device of this PC.

        #[test]
        fn lists_whole_devices_without_hubs() {
            for device in devices().unwrap() {
                assert!(model(&device.id).is_some());
                assert!(!device.id.to_ascii_uppercase().contains("&MI_"));
                assert!(!device.name.is_empty());
                assert!(!device.name.chars().any(char::is_control));
                if let Some(node) = Node::present(&device.id) {
                    assert!(!node.is_hub(&device.id));
                }
            }
        }

        #[test]
        fn finds_the_winusb_driver_of_windows() {
            let mut setup = Setup::new().unwrap();
            let driver = setup.winusb().unwrap();
            assert_eq!(narrow(&driver.ProviderName), "Microsoft");
        }

        #[test]
        fn exit_codes_are_unique() {
            for (index, failure) in Failure::ALL.iter().enumerate() {
                assert_eq!(*failure as usize, 10 + index);
            }
        }
    }
}

#[cfg(not(windows))]
pub fn devices() -> Result<Vec<Device>> {
    Ok(Vec::new())
}

#[cfg(not(windows))]
pub fn is_taken(_id: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn switch(_id: &str, _take: bool) -> Result<()> {
    anyhow::bail!("USB devices need Windows")
}

#[cfg(not(windows))]
pub fn run_elevated(_id: &str, _take: bool) -> i32 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_model() {
        assert_eq!(
            model(r"USB\VID_0781&PID_5583\4C530001"),
            Some((0x0781, 0x5583))
        );
        assert_eq!(
            model(r"usb\vid_abcd&pid_00ef\5&1&0&2"),
            Some((0xabcd, 0xef))
        );
        for wrong in [
            "",
            r"USB\ROOT_HUB30\4&1&0&0",
            r"USB\VID_0781&PID_5583",
            r"USB\VID_0781&PID_5583\",
            r"USB\VID_0781&PID_5583\1\2",
            r"USB\VID_0781&PID_5583&MI_00\1",
            r"USB\VID_0781&PID_558\1",
            r"USB\VID_+781&PID_5583\1",
            r"USB\VID_0781\1",
            r"HID\VID_0781&PID_5583\1",
            "USB\\VID_0781&PID_5583\\1 2",
            "USB\\VID_0781&PID_5583\\1\n",
            "USB\\VID_0781&PID_5583\\\u{e9}",
            "USB\\VIDé0781&PID_5583\\1",
        ] {
            assert_eq!(model(wrong), None, "{wrong}");
        }
        assert_eq!(
            model(&format!(r"USB\VID_0781&PID_5583\{}", "1".repeat(200))),
            None
        );
    }

    #[test]
    fn cleans_names() {
        let clean = |name| clean(name).unwrap_or_default();
        assert_eq!(clean("  USB   Stick \0"), "USB Stick");
        assert_eq!(clean("Maus für Übung"), "Maus für Übung");
        assert_eq!(clean("a\u{1b}[31mb\r\nc\u{9b}d"), "a [31mb c d");
        assert_eq!(clean("a\u{202e}b\u{fffd}"), "a b");
        assert_eq!(clean("\u{7} - \u{feff}"), "");
    }

    #[test]
    fn quotes_arguments() {
        assert_eq!(quote(r"USB\VID_1&PID_2\3"), r#""USB\VID_1&PID_2\3""#);
        assert_eq!(quote(r#"a" b\"c\"#), r#""a\" b\\\"c\\""#);
    }
}
