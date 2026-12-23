//! Starts, stops and watches the virtual machine.

use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use crate::{
    Config,
    check::{self, Level},
    graphics::{self, Display, Graphics},
    install, network, opencore,
    qemu::{self, Files, Installer, Qemu},
    qmp::Qmp,
    sharing::{self, Switches},
    window::{Close, Window},
};

const START_TIMEOUT: Duration = Duration::from_secs(15);
const WINDOW_TIMEOUT: Duration = Duration::from_secs(10);
/// The windows of all displays open right after each other.
const MORE_WINDOWS_TIMEOUT: Duration = Duration::from_secs(3);
const MENU_CLOSES: Duration = Duration::from_millis(700);
const POLL: Duration = Duration::from_millis(200);
/// Longer than this app ever keeps the connection, which is while it types.
const BUSY_TIMEOUT: Duration = Duration::from_secs(12);
/// The hidden command that an app must have to run [`Vm::watch`].
pub const WATCH: &str = "watch";
/// Short, so reims-vgpu's question is gone before the user can read it.
const WINDOW_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Stopped,
    Running,
    /// Paused, shutting down or another state that QEMU reports.
    Other(String),
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Stopped => "Stopped",
            Self::Running => "Running",
            Self::Other(state) => state,
        })
    }
}

/// A virtual machine and the folder that holds its files.
#[derive(Debug, Clone)]
pub struct Vm {
    pub home: PathBuf,
    pub config: Config,
}

impl Vm {
    pub fn open(home: PathBuf) -> Result<Self> {
        let config = Config::load(&home)?;
        Ok(Self { home, config })
    }

    pub fn disk(&self) -> PathBuf {
        self.home.join(&self.config.disk)
    }

    pub fn opencore(&self) -> PathBuf {
        self.home.join(&self.config.opencore)
    }

    /// The folder on this PC that macOS can use while `shared_folder` is on.
    pub fn shared_folder(&self) -> PathBuf {
        sharing::folder(&self.home, &self.config)
    }

    /// The graphics card, when the settings turn it on.
    pub fn graphics(&self) -> Result<Option<Graphics>> {
        if !self.config.accelerated() {
            return Ok(None);
        }
        Graphics::open(&self.home).map(Some)
    }

    /// The QEMU that runs this VM. Accelerated graphics brings its own.
    pub fn qemu(&self) -> Result<Qemu> {
        match self.graphics()? {
            Some(graphics) => graphics.qemu(),
            None => Qemu::find(self.config.qemu_dir.as_deref()),
        }
    }

    /// Unpacks a reims-vgpu release archive and turns it on.
    pub fn install_graphics(&mut self, archive: &Path) -> Result<()> {
        self.ensure_stopped()?;
        graphics::install(archive, &self.home)?;
        self.set_graphics(graphics::REIMS_VGPU)
    }

    pub fn set_graphics(&mut self, graphics: &str) -> Result<()> {
        let mut config = self.config.clone();
        config.graphics = graphics.into();
        if config.accelerated() {
            Graphics::open(&self.home)?;
        }
        config.save(&self.home)?;
        self.config = config;
        Ok(())
    }

    pub(crate) fn ensure_stopped(&self) -> Result<()> {
        if self.status()? != Status::Stopped {
            bail!("shut down the VM first");
        }
        Ok(())
    }

    pub fn log(&self) -> PathBuf {
        self.home.join("qemu.log")
    }

    fn process_file(&self) -> PathBuf {
        self.home.join("qemu.pid")
    }

    pub(crate) fn firmware_vars(&self) -> PathBuf {
        self.home.join(&self.config.firmware_vars)
    }

    pub fn status(&self) -> Result<Status> {
        self.query_status().or_else(|_| {
            // The connection breaks when the VM turns off during the question.
            thread::sleep(POLL);
            self.query_status()
        })
    }

    fn query_status(&self) -> Result<Status> {
        let Some(mut qmp) = self.try_connect()? else {
            return Ok(Status::Stopped);
        };
        let reply = qmp.execute("query-status")?;
        Ok(match reply["status"].as_str() {
            Some("running") => Status::Running,
            state => Status::Other(state.unwrap_or("unknown").into()),
        })
    }

    /// The program and arguments that `start` runs.
    pub fn command(&self) -> Result<(PathBuf, Vec<OsString>)> {
        self.command_with(None)
    }

    fn command_with(&self, installer: Option<Installer>) -> Result<(PathBuf, Vec<OsString>)> {
        let qemu = self.qemu()?;
        let display = match self.graphics()? {
            Some(graphics) => Display::Accelerated {
                rom: graphics.rom(),
            },
            None => Display::Basic,
        };
        let files = Files {
            firmware_code: qemu.firmware_code()?,
            firmware_vars: self.firmware_vars(),
            opencore: self.opencore(),
            disk: self.disk(),
            process: self.process_file(),
            display,
            installer,
        };
        Ok((qemu.system(), qemu::arguments(&self.config, &files)?))
    }

    pub fn start(&self) -> Result<()> {
        self.start_with(None)
    }

    pub(crate) fn start_with(&self, installer: Option<Installer>) -> Result<()> {
        let with_script = installer.is_some();
        let installing = installer.as_ref().is_some_and(|it| it.recovery.is_some());
        let built_in_recovery = with_script && !installing;
        if self.status()? != Status::Stopped {
            bail!("the VM is already running");
        }
        if let Some(problem) = check::run(self)
            .into_iter()
            .find(|check| check.level == Level::Error)
        {
            bail!("{}: {}", problem.name, problem.detail);
        }

        let (program, args) = self.command_with(installer)?;
        // A disk image keeps its own settings.
        if self.opencore().is_dir() {
            if !built_in_recovery && opencore::starts_recovery(&self.opencore())? {
                // Wiping stopped halfway, and the variables still ask for recovery.
                let _ = fs::remove_file(self.firmware_vars());
            }
            opencore::prepare(
                &self.opencore(),
                &self.config.resolution,
                // An installation restarts into different systems, so it keeps the menu.
                installing || !self.config.clean_start,
                self.graphics()?.as_ref(),
            )?;
            opencore::set_recovery(&self.opencore(), built_in_recovery)?;
        }
        self.prepare_firmware()?;
        // Left behind when QEMU was killed; its number may be another program's now.
        let _ = fs::remove_file(self.process_file());
        let log = File::create(self.log()).context("cannot create the log file")?;
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&self.home)
            // Keeps the graphics card's progress reports out of the log.
            .env("REIMS_VGPU_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        detach(&mut command);
        let mut child = command.spawn().context("cannot start QEMU")?;

        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(exit) = child.try_wait()? {
                bail!("QEMU stopped ({exit}): {}", self.log_tail(5));
            }
            if matches!(self.status(), Ok(status) if status != Status::Stopped) {
                break;
            }
            if Instant::now() >= deadline {
                bail!(
                    "QEMU started, but does not answer; see {}",
                    self.log().display()
                );
            }
            thread::sleep(POLL);
        }
        if !with_script {
            install::clean_up(&self.home);
        }
        self.start_watching()
            .context("the VM runs, but its window and network have no helper")?;
        let more_displays = self.config.displays > 1 && !with_script;
        if self.config.accelerated() && (self.config.full_screen || more_displays) {
            // The VM runs either way, so a window problem is not a failed start.
            let _ = self.windows().and_then(|windows| {
                Window::fan_out(&windows);
                if self.config.full_screen {
                    Window::set_all_full_screen(&windows, true)?;
                }
                Ok(())
            });
        }
        Ok(())
    }

    /// Switches the macOS windows to full screen or back. Returns whether it is
    /// in full screen now.
    pub fn toggle_full_screen(&self) -> Result<bool> {
        if self.status()? == Status::Stopped {
            bail!("the VM is not running");
        }
        if !self.config.accelerated() {
            bail!("press Ctrl+Alt+F in the macOS window");
        }
        let windows = self.windows()?;
        let on = !windows.iter().any(Window::is_full_screen);
        Window::set_all_full_screen(&windows, on)?;
        Ok(on)
    }

    /// Runs this app again in the background, as it may close at any time.
    fn start_watching(&self) -> Result<()> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("--home")
            .arg(&self.home)
            .arg(WATCH)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        detach(&mut command);
        command.spawn()?;
        Ok(())
    }

    /// Looks after a VM that just started, until it is off.
    pub fn watch(&self) -> Result<()> {
        let ports = network::ports(self.config.control_port);
        let switches = Arc::new(Switches::default());
        let (vm, process, shared) = (self.clone(), self.process(), switches.clone());
        thread::spawn(move || {
            sharing::run(&vm, shared, || process.is_some_and(Window::is_in_front));
        });
        let shared_port = sharing::port(self.config.control_port);
        let network = self
            .config
            .private_network
            .then(|| thread::spawn(move || network::run(ports, shared_port, &switches)));
        let window = self.watch_window();
        // macOS is offline without this, so it outlives the window.
        match network.map(thread::JoinHandle::join) {
            Some(Ok(result)) => result.and(window),
            _ => window,
        }
    }

    /// Looks after the macOS window until it closes: asks what its close button
    /// should do, and keeps the VM's name as its title. QEMU sets its own title
    /// whenever it takes or releases the keyboard.
    fn watch_window(&self) -> Result<()> {
        self.windows()?;
        let process = self.process().context("the VM is not running")?;
        let asking = Arc::new(AtomicBool::new(false));
        let mut seen = Instant::now();
        while seen.elapsed() < WINDOW_TIMEOUT {
            let mut windows = Window::all_of_process(process);
            if self.config.clean_start {
                for window in &windows {
                    window.set_title(&self.config.name);
                }
            }
            if !windows.is_empty() {
                seen = Instant::now();
                // The one in front, which is the one that the user closed.
                let window = windows.swap_remove(0);
                if Window::cancel_question(process) && !asking.swap(true, Ordering::Relaxed) {
                    let (vm, asking) = (self.clone(), asking.clone());
                    thread::spawn(move || {
                        vm.close(&window);
                        asking.store(false, Ordering::Relaxed);
                    });
                }
            }
            thread::sleep(WINDOW_POLL);
        }
        Ok(())
    }

    fn close(&self, window: &Window) {
        let result = match window.ask_to_close(&self.config.name) {
            Close::ShutDown => self.shut_down(),
            Close::Force => self.force_stop(),
            Close::Cancel => Ok(()),
        };
        if let Err(error) = result {
            window.show_error(&self.config.name, &format!("{error:#}"));
        }
    }

    /// The number of the QEMU process.
    fn process(&self) -> Option<u32> {
        let text = fs::read_to_string(self.process_file()).ok()?;
        text.trim().parse().ok()
    }

    /// The macOS windows, front to back. They open shortly after QEMU starts,
    /// and there are fewer than the settings say when those changed since.
    fn windows(&self) -> Result<Vec<Window>> {
        let start = Instant::now();
        loop {
            let windows = self
                .process()
                .map(Window::all_of_process)
                .unwrap_or_default();
            if windows.len() >= self.config.displays as usize
                || !windows.is_empty() && start.elapsed() >= MORE_WINDOWS_TIMEOUT
            {
                return Ok(windows);
            }
            if start.elapsed() >= WINDOW_TIMEOUT {
                bail!("cannot find the macOS window");
            }
            thread::sleep(POLL);
        }
    }

    /// Asks macOS to quit all apps and shut down. Apps can ask to save first.
    pub fn shut_down(&self) -> Result<()> {
        // macOS ignores QEMU's power button, but not its own shortcut.
        let mut qmp = self.connect()?;
        // An open menu would swallow the shortcut, so close it first.
        qmp.press(&["esc"])?;
        thread::sleep(MENU_CLOSES);
        qmp.press(&["ctrl", "alt", "meta_l", "power"])
    }

    /// Ends the VM at once. Unsaved work is lost.
    pub fn force_stop(&self) -> Result<()> {
        self.connect()?.execute("quit").map(drop)
    }

    pub(crate) fn connect(&self) -> Result<Qmp> {
        self.try_connect()?.context("the VM is not running")
    }

    /// Returns `None` when the VM is off. QEMU answers one program at a time
    /// and lets only one more wait, so a refusal can also mean that it is busy.
    /// Its disk is open then.
    fn try_connect(&self) -> Result<Option<Qmp>> {
        let deadline = Instant::now() + BUSY_TIMEOUT;
        loop {
            match Qmp::connect(self.config.control_port) {
                Ok(Some(qmp)) => return Ok(Some(qmp)),
                Ok(None) if !self.disk().exists() || !in_use(&self.disk()) => return Ok(None),
                Ok(None) if Instant::now() >= deadline => return Ok(None),
                Err(error) if Instant::now() >= deadline => return Err(error),
                _ => thread::sleep(POLL),
            }
        }
    }

    /// The last lines of the QEMU log.
    pub fn log_tail(&self, lines: usize) -> String {
        let bytes = fs::read(self.log()).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let all: Vec<_> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }

    /// Copies an existing macOS disk into the data folder.
    pub fn import(&self, source: &Path) -> Result<PathBuf> {
        let target = self.disk();
        if target.exists() {
            bail!("{} already exists", target.display());
        }
        if !source.is_file() {
            bail!("{} is not a file", source.display());
        }
        if in_use(source) {
            bail!("{} is in use; shut down its VM first", source.display());
        }
        qemu::image_format(source)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        // A copy that is cut short must not look like a finished disk.
        let mut partial = target.clone().into_os_string();
        partial.push(".partial");
        let result = fs::copy(source, &partial).and_then(|_| fs::rename(&partial, &target));
        if let Err(error) = result {
            let _ = fs::remove_file(&partial);
            return Err(error).context("cannot copy the disk");
        }
        Ok(target)
    }

    fn prepare_firmware(&self) -> Result<()> {
        let vars = self.firmware_vars();
        if !vars.exists() {
            let qemu = self.qemu()?;
            fs::write(&vars, qemu.new_firmware_vars()?)
                .context("cannot create the firmware variables")?;
        }
        Ok(())
    }
}

/// Whether another program has the file open. QEMU does not lock disks on
/// Windows, and two VMs that write to one disk destroy it.
pub fn in_use(path: &Path) -> bool {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    options.open(path).is_err()
}

/// Lets a program keep running after the terminal closes.
fn detach(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vm(home: &Path) -> Vm {
        Vm {
            home: home.into(),
            config: Config::default(),
        }
    }

    #[test]
    fn imports_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.qcow2");
        fs::write(&source, b"QFI\xfb data").unwrap();
        let vm = vm(&dir.path().join("home"));
        let target = vm.import(&source).unwrap();
        assert_eq!(fs::read(&target).unwrap(), fs::read(&source).unwrap());
        assert!(vm.import(&source).is_err(), "must not overwrite a disk");
    }

    #[cfg(windows)]
    #[test]
    fn refuses_a_disk_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.qcow2");
        fs::write(&source, b"QFI\xfb data").unwrap();
        let _open = File::open(&source).unwrap();
        assert!(in_use(&source));
        assert!(vm(&dir.path().join("home")).import(&source).is_err());
    }

    #[test]
    fn a_vm_that_just_turned_off_is_stopped() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut vm = vm(Path::new("data"));
        vm.config.control_port = listener.local_addr().unwrap().port();
        thread::spawn(move || drop(listener.accept()));
        assert_eq!(vm.status().unwrap(), Status::Stopped);
    }

    #[test]
    fn log_tail_keeps_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let vm = vm(dir.path());
        assert_eq!(vm.log_tail(2), "");
        fs::write(vm.log(), "a\nb\nc\n").unwrap();
        assert_eq!(vm.log_tail(2), "b\nc");
    }
}
