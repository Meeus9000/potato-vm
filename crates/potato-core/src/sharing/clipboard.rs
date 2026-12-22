//! Text on the clipboard of Windows.

/// Longer texts stay where they are.
pub const LONGEST: usize = 1024 * 1024;

/// Changes whenever something is copied.
#[cfg(windows)]
pub fn version() -> u32 {
    // SAFETY: the call has no conditions.
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(windows)]
const TEXT: u32 = 13; // CF_UNICODETEXT

/// Closes the clipboard again, which only one program can have open.
#[cfg(windows)]
struct Open;

#[cfg(windows)]
impl Open {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::DataExchange::OpenClipboard;
        for _ in 0..10 {
            // SAFETY: no window is needed to use the clipboard.
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Some(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        None
    }
}

#[cfg(windows)]
impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: this program opened it.
        unsafe { windows_sys::Win32::System::DataExchange::CloseClipboard() };
    }
}

/// The text, unless there is none or its program asks to keep it private, as
/// password managers do.
#[cfg(windows)]
pub fn read() -> Option<String> {
    let _open = Open::new()?;
    let private = data(format("ExcludeClipboardContentFromMonitorProcessing")).is_some()
        || data(format("Clipboard Viewer Ignore")).is_some()
        || data(format("CanIncludeInClipboardHistory"))
            .is_some_and(|bytes| bytes.starts_with(&[0, 0, 0, 0]));
    if private {
        return None;
    }
    let units: Vec<_> = data(TEXT)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .take_while(|unit| *unit != 0)
        .collect();
    let text = String::from_utf16_lossy(&units).replace("\r\n", "\n");
    (!text.is_empty() && text.len() <= LONGEST).then_some(text)
}

#[cfg(windows)]
fn format(name: &str) -> u32 {
    use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the name ends with a zero.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

/// A copy of the data in one format. The clipboard must be open.
#[cfg(windows)]
fn data(format: u32) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::{
        DataExchange::GetClipboardData,
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    };
    // SAFETY: the memory belongs to the clipboard and stays while it is open.
    // It is locked while this reads no more than its size.
    unsafe {
        let memory = GetClipboardData(format);
        if memory.is_null() {
            return None;
        }
        let start = GlobalLock(memory).cast::<u8>();
        if start.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(start, GlobalSize(memory)).to_vec();
        GlobalUnlock(memory);
        Some(bytes)
    }
}

/// Replaces what is on the clipboard. Returns whether it worked.
#[cfg(windows)]
pub fn write(text: &str) -> bool {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::{
            DataExchange::{EmptyClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };
    let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let units: Vec<u16> = text
        .encode_utf16()
        .filter(|unit| *unit != 0)
        .chain([0])
        .collect();
    let Some(_open) = Open::new() else {
        return false;
    };
    // SAFETY: the new memory has room for all units. The clipboard owns it once
    // SetClipboardData worked, and this frees it otherwise.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
        if memory.is_null() {
            return false;
        }
        let start = GlobalLock(memory).cast::<u16>();
        if !start.is_null() {
            start.copy_from_nonoverlapping(units.as_ptr(), units.len());
            GlobalUnlock(memory);
            EmptyClipboard();
            if !SetClipboardData(TEXT, memory).is_null() {
                return true;
            }
        }
        GlobalFree(memory);
        false
    }
}

#[cfg(not(windows))]
pub fn version() -> u32 {
    0
}

#[cfg(not(windows))]
pub fn read() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn write(_text: &str) -> bool {
    false
}
