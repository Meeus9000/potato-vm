//! Screenshots and videos of the macOS windows, each of which is one screen.

#[cfg(windows)]
mod grab;
#[cfg(windows)]
mod sound;
#[cfg(windows)]
mod video;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};

use crate::{Vm, host, temporary, window::Window};

/// Recording stops before the drive is full.
const LEAST_FREE_GB: u64 = 3;
/// How long Windows lets a program run on after its terminal closed.
#[cfg(windows)]
const TIME_TO_CLOSE: Duration = Duration::from_millis(4500);

/// Set when the terminal closes, because a video needs its last part to play.
static STOP_ALL: AtomicBool = AtomicBool::new(false);
static RECORDERS: AtomicUsize = AtomicUsize::new(0);

/// How many screens macOS shows now.
pub fn count(vm: &Vm) -> usize {
    find(vm).map_or(0, |(_, windows)| windows.len())
}

/// The process of the VM and its windows, from left to right.
fn find(vm: &Vm) -> Option<(u32, Vec<Window>)> {
    let temporary = temporary::running(vm);
    let process = temporary.as_ref().unwrap_or(vm).process()?;
    let mut windows = Window::all_of_process(process);
    windows.sort_by_key(Window::corner);
    Some((process, windows))
}

/// The chosen windows with their numbers. Without a number, all of them.
fn choose(vm: &Vm, screen: Option<usize>) -> Result<(u32, Vec<(usize, Window)>)> {
    let (process, windows) = find(vm)
        .filter(|(_, windows)| !windows.is_empty())
        .context("macOS is off, so there is nothing to see")?;
    let count = windows.len();
    let chosen: Vec<_> = (1..)
        .zip(windows)
        .filter(|(number, _)| screen.is_none_or(|screen| screen == *number))
        .collect();
    ensure!(
        !chosen.is_empty(),
        "macOS has no such screen; the last one is {count}"
    );
    Ok((process, chosen))
}

/// Saves a picture of each chosen screen. Returns a message for the user.
pub fn screenshot(vm: &Vm, screen: Option<usize>) -> Result<String> {
    let (_, windows) = choose(vm, screen)?;
    let files = files(&folder()?, windows.iter().map(|(number, _)| *number), "png");
    for ((_, window), file) in windows.iter().zip(&files) {
        picture(window, file)?;
    }
    Ok(saved(&files))
}

/// A video of each chosen screen, until it is stopped or macOS turns off.
pub struct Recording {
    /// When the first picture was taken. The encoder needs a moment before that.
    start: Arc<OnceLock<Instant>>,
    stop: Arc<AtomicBool>,
    recorders: Vec<JoinHandle<Result<PathBuf>>>,
}

impl Recording {
    pub fn start(vm: &Vm, screen: Option<usize>) -> Result<Self> {
        finish_when_the_terminal_closes();
        let (process, windows) = choose(vm, screen)?;
        let folder = folder()?;
        ensure!(has_space(&folder), "the drive is almost full");
        let files = files(&folder, windows.iter().map(|(number, _)| *number), "mp4");
        let stop = Arc::new(AtomicBool::new(false));
        let start = Arc::new(OnceLock::new());
        let recorders = windows
            .into_iter()
            .zip(files)
            .map(|((_, window), file)| {
                let (start, stop) = (start.clone(), stop.clone());
                RECORDERS.fetch_add(1, Ordering::SeqCst);
                thread::spawn(move || {
                    let _count = Count;
                    let go_on = || {
                        start.get_or_init(Instant::now);
                        !stop.load(Ordering::Relaxed)
                            && !STOP_ALL.load(Ordering::Relaxed)
                            && window.exists()
                    };
                    let result = record(&window, process, &file, &go_on);
                    if result.is_err() {
                        let _ = fs::remove_file(&file);
                    }
                    result.map(|()| file)
                })
            })
            .collect();
        Ok(Self {
            start,
            stop,
            recorders,
        })
    }

    pub fn time(&self) -> Duration {
        self.start.get().map_or(Duration::ZERO, Instant::elapsed)
    }

    /// Asks the recording to end, which takes a moment.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn is_finished(&self) -> bool {
        self.recorders.iter().all(JoinHandle::is_finished)
    }

    /// Waits for the end. Returns a message for the user.
    pub fn wait(self) -> Result<String> {
        let mut files = Vec::new();
        let mut problem = None;
        for recorder in self.recorders {
            match recorder.join() {
                Ok(Ok(file)) => files.push(file),
                Ok(Err(error)) => problem = Some(error),
                Err(_) => problem = Some(anyhow!("the recording stopped by accident")),
            }
        }
        match problem {
            Some(error) if files.is_empty() => Err(error.context("cannot record a video")),
            Some(error) => Err(error.context(format!("{} But one failed", saved(&files)))),
            None => Ok(saved(&files)),
        }
    }
}

/// Counts a recorder until its thread ends, however that happens.
struct Count;

impl Drop for Count {
    fn drop(&mut self) {
        RECORDERS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn has_space(folder: &Path) -> bool {
    host::free_disk_gb(folder).is_none_or(|free| free >= LEAST_FREE_GB)
}

fn saved(files: &[PathBuf]) -> String {
    match files {
        [] => String::from("Saved nothing."),
        [file] => format!("Saved {}.", file.display()),
        [file, ..] => {
            let folder = file.parent().unwrap_or(file);
            format!("Saved {} files in {}.", files.len(), folder.display())
        }
    }
}

/// Names files after the time. With more than one, each gets its number.
fn files(folder: &Path, screens: impl Iterator<Item = usize>, kind: &str) -> Vec<PathBuf> {
    let screens: Vec<_> = screens.collect();
    let time = host::local_time();
    let named = |more: &str| -> Vec<_> {
        screens
            .iter()
            .map(|number| {
                let screen = match screens.len() {
                    1 => String::new(),
                    _ => format!(" screen {number}"),
                };
                folder.join(format!("macOS {time}{screen}{more}.{kind}"))
            })
            .collect()
    };
    let free = |files: &Vec<PathBuf>| !files.iter().any(|file| file.exists());
    let first = Some(named("")).filter(free);
    first.unwrap_or_else(|| {
        (2..)
            .map(|copy| named(&format!(" ({copy})")))
            .find(free)
            .expect("some name is free")
    })
}

/// Where the files go. It is made when it is missing.
pub fn folder() -> Result<PathBuf> {
    let folder = host::videos().context("cannot find your Videos folder")?;
    let folder = folder.join("Potato VM");
    fs::create_dir_all(&folder).with_context(|| format!("cannot create {}", folder.display()))?;
    Ok(folder)
}

pub fn open_folder() -> Result<String> {
    let folder = folder()?;
    // Explorer returns an error code even when it works.
    std::process::Command::new("explorer")
        .arg(&folder)
        .spawn()?;
    Ok(format!("Opened {}.", folder.display()))
}

/// Ends recordings properly when the user closes the terminal or presses Ctrl+C.
#[cfg(windows)]
fn finish_when_the_terminal_closes() {
    use windows_sys::{
        Win32::System::Console::{CTRL_C_EVENT, SetConsoleCtrlHandler},
        core::BOOL,
    };
    unsafe extern "system" fn end(event: u32) -> BOOL {
        STOP_ALL.store(true, Ordering::Relaxed);
        if event == CTRL_C_EVENT {
            // Whoever started the recording waits for it.
            return i32::from(RECORDERS.load(Ordering::SeqCst) > 0);
        }
        // Windows ends the program when this returns.
        let start = Instant::now();
        while RECORDERS.load(Ordering::SeqCst) > 0 && start.elapsed() < TIME_TO_CLOSE {
            thread::sleep(Duration::from_millis(20));
        }
        0
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the function stays valid as long as the program.
    ONCE.call_once(|| unsafe {
        SetConsoleCtrlHandler(Some(end), 1);
    });
}

#[cfg(not(windows))]
fn finish_when_the_terminal_closes() {}

#[cfg(windows)]
fn picture(window: &Window, file: &Path) -> Result<()> {
    grab::on_own_thread(|| grab::Grabber::new(window, false)?.picture()?.save(file))
}

#[cfg(windows)]
fn record(window: &Window, process: u32, file: &Path, go_on: &dyn Fn() -> bool) -> Result<()> {
    grab::prepare_thread()?;
    video::record(window, process, file, go_on)
}

#[cfg(not(windows))]
fn picture(_: &Window, _: &Path) -> Result<()> {
    anyhow::bail!("this works only on Windows")
}

#[cfg(not(windows))]
fn record(_: &Window, _: u32, _: &Path, _: &dyn Fn() -> bool) -> Result<()> {
    anyhow::bail!("this works only on Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_files_after_time_and_screen() {
        let dir = tempfile::tempdir().unwrap();
        let name = |file: &PathBuf| file.file_name().unwrap().to_string_lossy().into_owned();
        let one = files(dir.path(), [2].into_iter(), "png");
        assert!(name(&one[0]).starts_with("macOS 2") && !name(&one[0]).contains("screen"));
        let two = files(dir.path(), [1, 2].into_iter(), "mp4");
        assert!(name(&two[0]).ends_with(" screen 1.mp4"), "{two:?}");
        assert!(name(&two[1]).ends_with(" screen 2.mp4"), "{two:?}");
        assert!(saved(&two).starts_with("Saved 2 files in "));
        assert!(saved(&one).contains(&name(&one[0])));
    }

    #[test]
    fn never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut seen = Vec::new();
        for _ in 0..3 {
            let file = files(dir.path(), [1].into_iter(), "png").remove(0);
            assert!(!seen.contains(&file));
            fs::write(&file, "").unwrap();
            seen.push(file);
        }
    }

    #[test]
    fn says_when_macos_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let vm = Vm::open(dir.path().into()).unwrap();
        assert_eq!(count(&vm), 0);
        for error in [
            screenshot(&vm, None).unwrap_err(),
            Recording::start(&vm, Some(1)).err().unwrap(),
        ] {
            assert!(error.to_string().contains("macOS is off"), "{error}");
        }
    }
}
