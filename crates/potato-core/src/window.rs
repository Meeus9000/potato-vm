//! Changes the window of a running VM: full screen, the title and what its
//! close button does.

use anyhow::Result;

/// What to do when the user closes the macOS window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Close {
    ShutDown,
    Force,
    Cancel,
}

/// The question that reims-vgpu asks when its window is closed. Its only other
/// answer than Cancel cuts the VM's power.
#[cfg(windows)]
const QUESTION: &str = "Turn off the VM?";

/// The visible main window of a process.
#[cfg(windows)]
pub struct Window(windows_sys::Win32::Foundation::HWND);

// SAFETY: Windows accepts a window handle on every thread.
#[cfg(windows)]
unsafe impl Send for Window {}

#[cfg(windows)]
impl Window {
    pub fn of_process(process: u32) -> Option<Self> {
        Self::find(process, false)
    }

    /// Whether the user works in a window of the process.
    pub fn is_in_front(process: u32) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        let mut owner = 0;
        // SAFETY: the call accepts any window handle, also none.
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut owner) };
        owner == process
    }

    /// Finds the main window of a process, or a dialog that it shows.
    fn find(process: u32, dialog: bool) -> Option<Self> {
        use windows_sys::{
            Win32::{
                Foundation::{HWND, LPARAM},
                UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible},
            },
            core::BOOL,
        };
        struct Search {
            process: u32,
            dialog: bool,
            window: HWND,
        }
        unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> BOOL {
            // SAFETY: `search` points to the struct below, which outlives the call.
            unsafe {
                let search = &mut *(search as *mut Search);
                let mut owner = 0;
                GetWindowThreadProcessId(window, &mut owner);
                if owner == search.process
                    && IsWindowVisible(window) != 0
                    && Window(window).is_dialog() == search.dialog
                {
                    search.window = window;
                    return 0;
                }
            }
            1
        }
        let mut search = Search {
            process,
            dialog,
            window: std::ptr::null_mut(),
        };
        // SAFETY: EnumWindows only uses the callback and the struct until it returns.
        unsafe { EnumWindows(Some(visit), &raw mut search as LPARAM) };
        (!search.window.is_null()).then_some(Self(search.window))
    }

    fn is_dialog(&self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;
        let mut name = [0; 16];
        // SAFETY: the call accepts any window handle, and the buffer has the given size.
        let length = unsafe { GetClassNameW(self.0, name.as_mut_ptr(), name.len() as i32) };
        String::from_utf16_lossy(&name[..length as usize]) == "#32770"
    }

    /// Answers reims-vgpu's own question with Cancel. Returns whether it was open.
    pub fn cancel_question(process: u32) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
        let Some(dialog) = Self::find(process, true).filter(|dialog| dialog.title() == QUESTION)
        else {
            return false;
        };
        // SAFETY: the call accepts any window handle.
        unsafe { PostMessageW(dialog.0, WM_CLOSE, 0, 0) };
        true
    }

    /// Asks the user what closing the window should do.
    pub fn ask_to_close(&self, name: &str) -> Close {
        use windows_sys::{
            Win32::{
                System::LibraryLoader::{GetProcAddress, LoadLibraryW},
                UI::{
                    Controls::{
                        TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TDCBF_CANCEL_BUTTON,
                        TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW,
                        TDF_USE_COMMAND_LINKS,
                    },
                    WindowsAndMessaging::{IDOK, MB_ICONQUESTION, MB_OKCANCEL},
                },
            },
            core::{BOOL, HRESULT},
        };
        type Show = unsafe extern "system" fn(
            *const TASKDIALOGCONFIG,
            *mut i32,
            *mut i32,
            *mut BOOL,
        ) -> HRESULT;
        const SHUT_DOWN: i32 = 100;
        const FORCE: i32 = 101;

        let title = wide(name);
        let question = wide("Close macOS?");
        // The text after the line break is smaller, and explains the button.
        let shut_down = wide("Shut down\nmacOS closes your apps and lets you save your work.");
        let force = wide("Force close\nTurns the VM off at once. Unsaved work is lost.");
        let buttons =
            [(SHUT_DOWN, &shut_down), (FORCE, &force)].map(|(id, text)| TASKDIALOG_BUTTON {
                nButtonID: id,
                pszButtonText: text.as_ptr(),
            });
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: self.0,
            dwFlags: TDF_USE_COMMAND_LINKS
                | TDF_ALLOW_DIALOG_CANCELLATION
                | TDF_POSITION_RELATIVE_TO_WINDOW,
            dwCommonButtons: TDCBF_CANCEL_BUTTON,
            pszWindowTitle: title.as_ptr(),
            pszMainInstruction: question.as_ptr(),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: SHUT_DOWN,
            ..Default::default()
        };
        let mut chosen = 0;
        // Only a program with the right manifest has this function, so it is
        // looked up instead of linked.
        // SAFETY: the function has this signature, and all texts and buttons
        // that `config` points to live until it returns.
        let shown = unsafe {
            let library = LoadLibraryW(wide("comctl32.dll").as_ptr());
            GetProcAddress(library, c"TaskDialogIndirect".as_ptr().cast()).is_some_and(|show| {
                let show: Show = std::mem::transmute(show);
                show(
                    &config,
                    &mut chosen,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) >= 0
            })
        };
        match chosen {
            SHUT_DOWN => Close::ShutDown,
            FORCE => Close::Force,
            _ if shown => Close::Cancel,
            _ if self.message(name, "Shut down macOS?", MB_OKCANCEL | MB_ICONQUESTION) == IDOK => {
                Close::ShutDown
            }
            _ => Close::Cancel,
        }
    }

    pub fn show_error(&self, name: &str, text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK};
        self.message(name, text, MB_OK | MB_ICONERROR);
    }

    fn message(&self, title: &str, text: &str, style: u32) -> i32 {
        use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;
        // SAFETY: both texts end with a zero and live until the call returns.
        unsafe { MessageBoxW(self.0, wide(text).as_ptr(), wide(title).as_ptr(), style) }
    }

    pub fn is_full_screen(&self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::WS_CAPTION;
        self.style() & WS_CAPTION != WS_CAPTION
    }

    pub fn set_full_screen(&self, on: bool) -> Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, SW_MAXIMIZE, SW_RESTORE, SetForegroundWindow, SetWindowLongW, ShowWindow,
            WS_CAPTION, WS_THICKFRAME,
        };
        if self.is_full_screen() == on {
            return Ok(());
        }
        let frame = WS_CAPTION | WS_THICKFRAME;
        // Windows remembers the normal size of a maximized window, and lets one
        // without a frame cover the taskbar. The new style counts from the next
        // ShowWindow on, so the window never has an in-between size.
        // SAFETY: these calls accept any window handle, and fail for one that is gone.
        unsafe {
            if on {
                ShowWindow(self.0, SW_RESTORE);
                SetWindowLongW(self.0, GWL_STYLE, (self.style() & !frame) as i32);
                ShowWindow(self.0, SW_MAXIMIZE);
            } else {
                SetWindowLongW(self.0, GWL_STYLE, (self.style() | frame) as i32);
                ShowWindow(self.0, SW_RESTORE);
            }
            SetForegroundWindow(self.0);
        }
        if self.is_full_screen() != on {
            anyhow::bail!("Windows could not change the window");
        }
        Ok(())
    }

    pub fn set_title(&self, title: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW;
        if self.title() != title {
            // SAFETY: the call accepts any window handle, and the title ends with a zero.
            unsafe { SetWindowTextW(self.0, wide(title).as_ptr()) };
        }
    }

    fn title(&self) -> String {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW;
        let mut text = [0; 256];
        // SAFETY: the call accepts any window handle, and the buffer has the given size.
        let length = unsafe { GetWindowTextW(self.0, text.as_mut_ptr(), text.len() as i32) };
        String::from_utf16_lossy(&text[..length as usize])
    }

    fn style(&self) -> u32 {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongW};
        // SAFETY: the call accepts any window handle.
        unsafe { GetWindowLongW(self.0, GWL_STYLE) as u32 }
    }
}

/// Text the way Windows expects it, with a zero at the end.
#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(not(windows))]
pub struct Window;

#[cfg(not(windows))]
impl Window {
    pub fn of_process(_process: u32) -> Option<Self> {
        None
    }

    pub fn is_in_front(_process: u32) -> bool {
        false
    }

    pub fn is_full_screen(&self) -> bool {
        false
    }

    pub fn set_full_screen(&self, _on: bool) -> Result<()> {
        anyhow::bail!("full screen needs Windows")
    }

    pub fn set_title(&self, _title: &str) {}

    pub fn cancel_question(_process: u32) -> bool {
        false
    }

    pub fn ask_to_close(&self, _name: &str) -> Close {
        Close::Cancel
    }

    pub fn show_error(&self, _name: &str, _text: &str) {}
}
