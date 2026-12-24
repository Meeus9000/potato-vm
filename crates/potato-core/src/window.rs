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

/// A visible main window of a process.
#[cfg(windows)]
pub struct Window(windows_sys::Win32::Foundation::HWND);

// SAFETY: Windows accepts a window handle on every thread.
#[cfg(windows)]
unsafe impl Send for Window {}
// SAFETY: as above, and the handle never changes.
#[cfg(windows)]
unsafe impl Sync for Window {}

#[cfg(windows)]
impl Window {
    /// The visible windows of a process without its dialogs, front to back.
    pub fn all_of_process(process: u32) -> Vec<Self> {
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

    /// Finds the main windows of a process, or the dialogs that it shows.
    fn find(process: u32, dialog: bool) -> Vec<Self> {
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
            windows: Vec<Window>,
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
                    search.windows.push(Window(window));
                }
            }
            1
        }
        let mut search = Search {
            process,
            dialog,
            windows: Vec::new(),
        };
        // SAFETY: EnumWindows only uses the callback and the struct until it returns.
        unsafe { EnumWindows(Some(visit), &raw mut search as LPARAM) };
        search.windows
    }

    pub fn handle(&self) -> *mut std::ffi::c_void {
        self.0
    }

    pub fn exists(&self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;
        // SAFETY: the call accepts any window handle, also of a closed window.
        unsafe { IsWindow(self.0) != 0 }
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
        let Some(dialog) = Self::find(process, true)
            .into_iter()
            .find(|dialog| dialog.title() == QUESTION)
        else {
            return false;
        };
        // SAFETY: the call accepts any window handle.
        unsafe { PostMessageW(dialog.0, WM_CLOSE, 0, 0) };
        true
    }

    /// Asks the user what closing the window should do. A temporary Mac is deleted
    /// then, so there is nothing to save.
    pub fn ask_to_close(&self, name: &str, temporary: bool) -> Close {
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
        let question = wide(if temporary {
            "Close this temporary Mac?"
        } else {
            "Close macOS?"
        });
        // The text after the line break is smaller, and explains the button.
        let shut_down = wide("Shut down\nmacOS closes your apps and lets you save your work.");
        let force = wide(if temporary {
            "Close and delete\nEverything in this Mac is gone for good."
        } else {
            "Force close\nTurns the VM off at once. Unsaved work is lost."
        });
        let buttons =
            [(SHUT_DOWN, &shut_down), (FORCE, &force)].map(|(id, text)| TASKDIALOG_BUTTON {
                nButtonID: id,
                pszButtonText: text.as_ptr(),
            });
        let buttons = &buttons[usize::from(temporary)..];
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
            nDefaultButton: buttons[0].nButtonID,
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
            _ if temporary => {
                let text = "Close and delete this temporary Mac?";
                match self.message(name, text, MB_OKCANCEL | MB_ICONQUESTION) {
                    IDOK => Close::Force,
                    _ => Close::Cancel,
                }
            }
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

    /// Moves apart windows that hide each other completely, given front to back.
    pub fn fan_out(windows: &[Self]) {
        let corners: Vec<_> = windows.iter().map(Self::corner).collect();
        for (window, (corner, steps)) in windows.iter().zip(corners.iter().zip(steps(&corners))) {
            if steps > 0 {
                window.put_at(corner.0 + steps * STEP, corner.1 + steps * STEP);
            }
        }
    }

    /// The top left corner of the window.
    pub fn corner(&self) -> (i32, i32) {
        use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::GetWindowRect};
        let mut place = RECT::default();
        // SAFETY: the call accepts any window handle, and only fills `place`.
        unsafe { GetWindowRect(self.0, &mut place) };
        (place.left, place.top)
    }

    fn put_at(&self, x: i32, y: i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
        };
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: the call accepts any window handle.
        unsafe { SetWindowPos(self.0, std::ptr::null_mut(), x, y, 0, 0, flags) };
    }

    /// Switches windows, given front to back, to full screen or back. Each one
    /// gets a screen of its own; when there are too few, the rest stay windows.
    pub fn set_all_full_screen(windows: &[Self], on: bool) -> Result<()> {
        if !on {
            return windows.iter().try_for_each(|it| it.set_full_screen(false));
        }
        let screens = screens();
        let now: Vec<_> = windows.iter().map(Self::screen).collect();
        // Back to front, so the front window keeps the keyboard.
        for (window, place) in windows.iter().zip(places(&now, &screens)).rev() {
            match place {
                Place::Here => window.set_full_screen(true)?,
                Place::On(screen) => {
                    window.move_to(screen);
                    window.set_full_screen(true)?;
                }
                Place::Nowhere => {}
            }
        }
        Ok(())
    }

    /// The screen that shows most of the window.
    fn screen(&self) -> Screen {
        use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
        // SAFETY: the call accepts any window handle.
        unsafe { MonitorFromWindow(self.0, MONITOR_DEFAULTTONEAREST) as Screen }
    }

    fn move_to(&self, screen: Screen) {
        use windows_sys::Win32::{
            Graphics::Gdi::{GetMonitorInfoW, MONITORINFO},
            UI::WindowsAndMessaging::{SW_RESTORE, ShowWindow},
        };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: the calls accept any handle, and `info` says its own size.
        unsafe {
            if GetMonitorInfoW(screen as _, &mut info) != 0 {
                // A maximized window would stay where it is.
                ShowWindow(self.0, SW_RESTORE);
                self.put_at(info.rcWork.left, info.rcWork.top);
            }
        }
    }

    fn set_full_screen(&self, on: bool) -> Result<()> {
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

/// How far apart windows are that opened in the same place. It leaves the title
/// of each one visible.
#[cfg(windows)]
const STEP: i32 = 40;

/// How many steps down and to the right each window goes, given the corners of
/// the windows front to back. The one in front goes furthest, so it hides the
/// others the least.
fn steps(corners: &[(i32, i32)]) -> Vec<i32> {
    corners
        .iter()
        .enumerate()
        .map(|(index, corner)| {
            let behind = &corners[index + 1..];
            behind.iter().filter(|other| *other == corner).count() as i32
        })
        .collect()
}

/// The handle of a screen of this PC.
type Screen = isize;

/// Where a window goes to full screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Here,
    On(Screen),
    Nowhere,
}

/// Gives each window a screen of its own, given the screens they are on now.
/// The first window on a screen stays there.
fn places(now: &[Screen], screens: &[Screen]) -> Vec<Place> {
    let mut free = screens.iter().filter(|screen| !now.contains(screen));
    now.iter()
        .enumerate()
        .map(|(index, screen)| {
            if !now[..index].contains(screen) {
                Place::Here
            } else {
                free.next().map_or(Place::Nowhere, |free| Place::On(*free))
            }
        })
        .collect()
}

#[cfg(windows)]
fn screens() -> Vec<Screen> {
    use windows_sys::{
        Win32::{
            Foundation::{LPARAM, RECT},
            Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR},
        },
        core::BOOL,
    };
    unsafe extern "system" fn visit(
        screen: HMONITOR,
        _: HDC,
        _: *mut RECT,
        screens: LPARAM,
    ) -> BOOL {
        // SAFETY: `screens` points to the list below, which outlives the call.
        unsafe { (*(screens as *mut Vec<Screen>)).push(screen as Screen) };
        1
    }
    let mut screens: Vec<Screen> = Vec::new();
    // SAFETY: the call only uses the callback and the list until it returns.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(visit),
            &raw mut screens as LPARAM,
        )
    };
    screens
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
    pub fn all_of_process(_process: u32) -> Vec<Self> {
        Vec::new()
    }

    pub fn corner(&self) -> (i32, i32) {
        (0, 0)
    }

    pub fn exists(&self) -> bool {
        false
    }

    pub fn is_in_front(_process: u32) -> bool {
        false
    }

    pub fn is_full_screen(&self) -> bool {
        false
    }

    pub fn fan_out(_windows: &[Self]) {}

    pub fn set_all_full_screen(_windows: &[Self], _on: bool) -> Result<()> {
        anyhow::bail!("full screen needs Windows")
    }

    pub fn set_title(&self, _title: &str) {}

    pub fn cancel_question(_process: u32) -> bool {
        false
    }

    pub fn ask_to_close(&self, _name: &str, _temporary: bool) -> Close {
        Close::Cancel
    }

    pub fn show_error(&self, _name: &str, _text: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_do_not_hide_each_other() {
        assert_eq!(steps(&[(5, 5)]), [0]);
        assert_eq!(steps(&[(5, 5), (5, 5), (-9, 5), (5, 5)]), [2, 1, 0, 0]);
    }

    #[test]
    fn each_window_gets_its_own_screen() {
        use Place::{Here, Nowhere, On};
        assert_eq!(places(&[1], &[1, 2]), [Here]);
        assert_eq!(places(&[1, 2], &[1, 2]), [Here, Here]);
        assert_eq!(places(&[2, 2], &[1, 2]), [Here, On(1)]);
        assert_eq!(places(&[1, 1], &[1]), [Here, Nowhere]);
        assert_eq!(
            places(&[1, 1, 2, 1], &[1, 2, 3]),
            [Here, On(3), Here, Nowhere]
        );
    }
}
