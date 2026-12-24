//! Questions about the host PC that need operating system calls.

use std::path::Path;

/// Physical memory that is free right now, in MB.
pub fn free_memory_mb() -> Option<u64> {
    memory().map(|(free, _)| free / (1024 * 1024))
}

/// Free and total physical memory, in bytes.
#[cfg(windows)]
pub fn memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the struct is plain data, and dwLength is set as the API requires.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut status) != 0)
            .then_some((status.ullAvailPhys, status.ullTotalPhys))
    }
}

#[cfg(not(windows))]
pub fn memory() -> Option<(u64, u64)> {
    None
}

/// Processor cores, without the extra threads that some of them have.
#[cfg(windows)]
pub fn processor_cores() -> Option<u32> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformation, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
    };
    let size = size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
    let mut bytes = 0;
    // SAFETY: the first call only asks for the length, and the buffer of the
    // second one has at least that many bytes.
    let entries = unsafe {
        GetLogicalProcessorInformation(std::ptr::null_mut(), &mut bytes);
        let mut entries: Vec<SYSTEM_LOGICAL_PROCESSOR_INFORMATION> =
            vec![std::mem::zeroed(); (bytes as usize).div_ceil(size)];
        if GetLogicalProcessorInformation(entries.as_mut_ptr(), &mut bytes) == 0 {
            return None;
        }
        entries.truncate(bytes as usize / size);
        entries
    };
    let cores = entries
        .iter()
        .filter(|entry| entry.Relationship == RelationProcessorCore)
        .count();
    (cores > 0).then_some(cores as u32)
}

#[cfg(not(windows))]
pub fn processor_cores() -> Option<u32> {
    None
}

/// Free space on the drive that holds a folder, in GB.
#[cfg(windows)]
pub fn free_disk_gb(folder: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: the path ends with a zero, and unused results may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free / (1024 * 1024 * 1024))
}

#[cfg(not(windows))]
pub fn free_disk_gb(_folder: &Path) -> Option<u64> {
    None
}

/// The time on the clock of this PC, in a form that sorts and fits a file name.
#[cfg(windows)]
pub fn local_time() -> String {
    use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};
    let mut now = SYSTEMTIME::default();
    // SAFETY: the call only fills the struct.
    unsafe { GetLocalTime(&mut now) };
    format!(
        "{}-{:02}-{:02} {:02}.{:02}.{:02}",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
    )
}

#[cfg(not(windows))]
pub fn local_time() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.unwrap_or_default().as_secs().to_string()
}

/// The user's Videos folder, wherever they moved it.
#[cfg(windows)]
pub fn videos() -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_Videos, KF_FLAG_CREATE, SHGetKnownFolderPath},
    };
    let mut text = std::ptr::null_mut();
    // SAFETY: on success, `text` ends with a zero. It must be freed in any case.
    unsafe {
        let flags = KF_FLAG_CREATE as u32;
        let result = SHGetKnownFolderPath(&FOLDERID_Videos, flags, std::ptr::null_mut(), &mut text);
        let path = (result >= 0).then(|| {
            let length = (0..).take_while(|at| *text.add(*at) != 0).count();
            std::ffi::OsString::from_wide(std::slice::from_raw_parts(text, length)).into()
        });
        CoTaskMemFree(text.cast());
        path
    }
}

#[cfg(not(windows))]
pub fn videos() -> Option<std::path::PathBuf> {
    std::env::home_dir().map(|home| home.join("Videos"))
}

/// Whether this runs in a terminal such as Windows Terminal, which has all block
/// characters. The older console window lacks some of them.
#[cfg(windows)]
pub fn modern_terminal() -> bool {
    use windows_sys::Win32::{
        System::Console::GetConsoleWindow, UI::WindowsAndMessaging::GetClassNameW,
    };
    let mut name = [0; 64];
    // SAFETY: the length is that of the buffer, and a missing window has no name.
    let length = unsafe { GetClassNameW(GetConsoleWindow(), name.as_mut_ptr(), name.len() as i32) };
    // Windows gives programs in another terminal a hidden window of this kind.
    String::from_utf16_lossy(&name[..length.max(0) as usize]) == "PseudoConsoleWindow"
}

#[cfg(not(windows))]
pub fn modern_terminal() -> bool {
    true
}

/// Whether Windows Hypervisor Platform is installed and running.
#[cfg(windows)]
pub fn hypervisor_available() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    type GetCapability = unsafe extern "system" fn(i32, *mut u8, u32, *mut u32) -> i32;
    const HYPERVISOR_PRESENT: i32 = 0;

    let name: Vec<u16> = "WinHvPlatform.dll\0".encode_utf16().collect();
    // SAFETY: the DLL is only loaded from System32, the signature matches
    // WHvGetCapability, and the buffer is larger than the 4-byte BOOL returned.
    unsafe {
        let library = LoadLibraryExW(
            name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if library.is_null() {
            return false;
        }
        let Some(function) = GetProcAddress(library, c"WHvGetCapability".as_ptr().cast()) else {
            return false;
        };
        let get_capability: GetCapability = std::mem::transmute(function);
        let mut buffer = [0u64; 32];
        let mut written = 0;
        let result = get_capability(
            HYPERVISOR_PRESENT,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut written,
        );
        result == 0 && buffer[0] as u32 != 0
    }
}

#[cfg(not(windows))]
pub fn hypervisor_available() -> bool {
    false
}

/// Whether a GPU driver with Vulkan is installed.
pub fn has_vulkan() -> bool {
    // Every GPU maker's driver installs the same loader.
    std::env::var_os("SystemRoot")
        .is_some_and(|root| Path::new(&root).join("System32/vulkan-1.dll").is_file())
}

/// Whether the host processor is made by AMD, or Hygon with an AMD design.
pub fn has_amd_processor() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let id = std::arch::x86_64::__cpuid(0);
        let vendor = [id.ebx, id.edx, id.ecx].map(u32::to_le_bytes).concat();
        vendor == b"AuthenticAMD" || vendor == b"HygonGenuine"
    }
    #[cfg(not(target_arch = "x86_64"))]
    false
}
