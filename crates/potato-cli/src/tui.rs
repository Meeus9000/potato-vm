//! The interactive menu.

use std::{
    io,
    path::PathBuf,
    process::Command,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

use crate::{
    Place, UsbDevice,
    live::{self, Live},
};
use anyhow::Result;
use potato_core::{
    Status, Vm,
    capture::{self, Recording},
    check::{self, Check, Level},
    config::{Config, MAX_DISPLAYS, MIN_MEMORY_MB, RESOLUTIONS},
    graphics::{BASIC, REIMS_VGPU},
    install,
    presets::{Pc, Preset, Share},
    sharing,
    snapshot::{self, Snapshot},
    space,
    stats::{Monitor, Stats},
    temporary, uninstall,
    update::{self, Version},
    wipe,
};
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Clear, List, ListState, Paragraph, Wrap},
};

const MENU: [&str; 14] = [
    "Start",
    PAUSE,
    "Shut down",
    "Force stop",
    "Full screen",
    "Screenshot or video",
    "USB devices",
    "Snapshots",
    "Free up space",
    "Settings",
    "Install, wipe or uninstall",
    "Check setup",
    "View log",
    UPDATE,
];
const UPDATE: &str = "Update";
const PAUSE: &str = "Pause";
/// The settings screen, by category.
const SETTINGS: [(&str, &[Setting]); 8] = [
    (
        "Performance",
        &[
            Setting::Presets,
            Setting::Memory,
            Setting::Cores,
            Setting::Graphics,
        ],
    ),
    (
        "Display",
        &[
            Setting::Displays,
            Setting::Resolution,
            Setting::FullScreen,
            Setting::CleanStart,
        ],
    ),
    ("Network", &[Setting::Network]),
    (
        "Sharing with Windows",
        &[Setting::SharedFolder, Setting::SharedClipboard],
    ),
    ("Security", &[Setting::TemporaryMac]),
    ("Sound", &[Setting::Sound, Setting::Microphone]),
    ("New macOS", &[Setting::SkipSetup]),
    ("Potato VM", &[Setting::CheckUpdates]),
];
const UNINSTALL_ALL: &str = "Uninstall macOS and Potato VM";
const TEMPORARY: [&str; 3] = [
    "Ready to use: the account is made for you",
    "Set it up myself: Apple's normal setup",
    "Cancel",
];
const MEMORY_STEP: u32 = 1024;
const SAVED: &str = "Saved. Changes apply the next time the VM starts.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Setting {
    /// Opens a screen, instead of changing something.
    Presets,
    Memory,
    Cores,
    Graphics,
    Displays,
    Resolution,
    FullScreen,
    CleanStart,
    Network,
    SharedFolder,
    SharedClipboard,
    /// Opens a screen, instead of changing something.
    TemporaryMac,
    Sound,
    Microphone,
    SkipSetup,
    CheckUpdates,
}

impl Setting {
    /// All settings, in the order of the screen.
    fn all() -> impl Iterator<Item = Self> {
        SETTINGS
            .iter()
            .flat_map(|(_, settings)| settings.iter().copied())
    }

    fn line(self, config: &Config) -> String {
        if self == Self::TemporaryMac {
            return "Temporary Mac          press Enter   a new Mac that deletes itself".into();
        }
        if self == Self::Presets {
            let now = Pc::this().current(config).map_or("your own", Preset::name);
            return format!("Presets                press Enter   now: {now}");
        }
        let switch = |on: bool| String::from(if on { "on" } else { "off" });
        let (name, value, hint) = match self {
            Self::Memory => ("Memory", format!("{} MB", config.memory_mb), ""),
            Self::Cores => ("Cores", config.cpu_cores.to_string(), ""),
            Self::Graphics => ("Graphics", config.graphics.clone(), ""),
            Self::Displays => (
                "Displays",
                config.displays.to_string(),
                match (config.displays, config.accelerated()) {
                    (1, _) => "",
                    (_, true) => "one window for each",
                    (_, false) => "works only with reims-vgpu",
                },
            ),
            Self::Resolution => ("Resolution", config.resolution.clone(), ""),
            Self::FullScreen => ("Start in full screen", switch(config.full_screen), ""),
            Self::CleanStart => (
                "Clean start",
                switch(config.clean_start),
                "no boot menu, own title",
            ),
            Self::Network if config.private_network => (
                "Connection",
                "PotatoVM".into(),
                "internet only, this PC is hidden",
            ),
            Self::Network => (
                "Connection",
                "shared".into(),
                "internet, this PC and its network",
            ),
            Self::SharedFolder => (
                "Shared folder",
                switch(config.shared_folder),
                if config.shared_folder {
                    "macOS can read and change its files"
                } else {
                    "macOS cannot see it"
                },
            ),
            Self::SharedClipboard => (
                "Shared clipboard",
                switch(config.shared_clipboard),
                if config.shared_clipboard {
                    "copied text goes both ways"
                } else {
                    "copied text stays apart"
                },
            ),
            Self::Sound => ("Play sound", switch(config.sound), ""),
            Self::Microphone => (
                "Microphone",
                switch(config.microphone),
                match (config.microphone, config.sound) {
                    (true, true) => "macOS can listen",
                    (true, false) => "works only with Play sound on",
                    (false, _) => "macOS cannot listen",
                },
            ),
            Self::SkipSetup if config.skip_setup => {
                ("Skip setup", "on".into(), "makes the user PotatoVM for you")
            }
            Self::SkipSetup => ("Skip setup", "off".into(), "you set up macOS yourself"),
            Self::Presets | Self::TemporaryMac => unreachable!("they have no value"),
            Self::CheckUpdates => (
                "Look for updates",
                switch(config.check_updates),
                "when this menu opens",
            ),
        };
        format!("{name:<22} < {value} >  {hint}")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Menu,
    Capture,
    Usb,
    Snapshots,
    Settings,
    Presets,
    Temporary,
    MacOs,
    Checks,
    Log,
}

/// Work that can take a while, so it runs on its own thread.
#[derive(Clone)]
enum Task {
    Start,
    Pause,
    Resume,
    ShutDown,
    ForceStop,
    FullScreen,
    /// Of one screen, or of all.
    Screenshot(Option<usize>),
    OpenCaptures,
    Temporary {
        automatic: bool,
    },
    Install,
    Wipe,
    Uninstall,
    UninstallAll,
    ListUsb,
    /// Gives a device to macOS, or back to Windows.
    MoveUsb {
        device: String,
        to_macos: bool,
    },
    /// Asks before `FreeSpace`, if there is anything to free.
    MeasureSpace,
    FreeSpace,
    ListSnapshots,
    CreateSnapshot(String),
    RestoreSnapshot(String),
    DeleteSnapshot(String),
    Check,
    Update,
}

enum Update {
    Status(Result<Status, String>),
    Stats(Stats),
    /// The devices to show, and those that the settings name now.
    Usb(Vec<UsbDevice>, Vec<String>),
    Snapshots(Vec<Snapshot>),
    Checks(Vec<Check>),
    /// Asks whether to start a task.
    Question(String, Task),
    /// What a long task does now.
    Progress(String),
    /// Potato VM is gone, with a message to show after the menu closes.
    Uninstalled(String),
    /// GitHub has a newer version.
    NewVersion(Version),
    /// Another version is in place, so the menu opens again with this program.
    Restart(PathBuf),
    /// The task ended, with a message to show.
    Done(Result<String, String>),
}

enum Dialog {
    Confirm { question: String, task: Task },
    SnapshotName(String),
}

struct App {
    vm: Vm,
    screen: Screen,
    selected: ListState,
    status: Result<Status, String>,
    live: Live,
    recording: Option<Recording>,
    /// How many screens macOS shows, and which one to capture. 0 is all.
    screens: usize,
    capture: usize,
    /// The message stays when the status changes, as at the end of a video.
    keep_message: bool,
    usb: Vec<UsbDevice>,
    snapshots: Vec<Snapshot>,
    checks: Vec<Check>,
    log: String,
    dialog: Option<Dialog>,
    message: Result<String, String>,
    busy: bool,
    /// A USB device changes its driver. Closing the menu now would leave it in
    /// between.
    /// Why the menu cannot close now.
    wait: Option<&'static str>,
    quit: bool,
    /// What to print after the menu closes.
    farewell: Option<String>,
    new_version: Option<Version>,
    /// What to start after the menu closes.
    restart: Option<PathBuf>,
    sender: Sender<Update>,
}

pub fn run(vm: Vm) -> io::Result<()> {
    let (sender, receiver) = mpsc::channel();
    watch_status(vm.clone(), sender.clone());
    update::delete_old();
    temporary::clean_up(&vm);
    space::clean_up(&vm);
    if vm.config.check_updates {
        look_for_updates(sender.clone());
    }
    let mut app = App::new(vm, sender);
    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal, &receiver);
    ratatui::restore();
    // A video needs its last part to play.
    if let Some(recording) = app.recording.take() {
        recording.stop();
        match recording.wait() {
            Ok(text) => println!("{text}"),
            Err(error) => println!("{error:#}"),
        }
    }
    if let Some(text) = app.farewell {
        println!("{text}");
    }
    if let Some(program) = app.restart {
        // The thread that watches the VM ends when nobody listens.
        drop(receiver);
        Command::new(program)
            .arg("--home")
            .arg(&app.vm.home)
            .status()?;
    }
    result
}

/// Without internet, the menu just does not mention a new version.
fn look_for_updates(sender: Sender<Update>) {
    thread::spawn(move || {
        if let Ok(Some(version)) = update::newer() {
            let _ = sender.send(Update::NewVersion(version));
        }
    });
}

fn watch_status(vm: Vm, sender: Sender<Update>) {
    thread::spawn(move || {
        let mut monitor = Monitor::default();
        loop {
            let status = vm.status().map_err(|error| format!("{error:#}"));
            let on = status.as_ref().is_ok_and(|it| *it != Status::Stopped);
            let _ = sender.send(Update::Status(status));
            if sender
                .send(Update::Stats(monitor.measure(&vm, on)))
                .is_err()
            {
                return;
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

impl App {
    fn new(vm: Vm, sender: Sender<Update>) -> Self {
        Self {
            vm,
            screen: Screen::Menu,
            selected: ListState::default().with_selected(Some(0)),
            status: Ok(Status::Stopped),
            live: Live::default(),
            recording: None,
            screens: 0,
            capture: 0,
            keep_message: false,
            usb: Vec::new(),
            snapshots: Vec::new(),
            checks: Vec::new(),
            log: String::new(),
            dialog: None,
            message: Ok(String::new()),
            busy: false,
            wait: None,
            quit: false,
            farewell: None,
            new_version: None,
            restart: None,
            sender,
        }
    }

    fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        updates: &Receiver<Update>,
    ) -> io::Result<()> {
        while !self.quit {
            for update in updates.try_iter() {
                self.apply(update);
            }
            self.look_after_recording();
            terminal.draw(|frame| self.draw(frame))?;
            if event::poll(Duration::from_millis(100))?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.close();
                } else {
                    self.key(key.code);
                }
            }
        }
        Ok(())
    }

    fn apply(&mut self, update: Update) {
        match update {
            Update::Status(status) => {
                // The last message described the old status.
                if status != self.status && !self.busy && !std::mem::take(&mut self.keep_message) {
                    self.message = Ok(String::new());
                }
                if self.screen == Screen::Capture && self.recording.is_none() {
                    self.count_screens();
                }
                self.status = status;
            }
            Update::Stats(stats) => self.live.add(stats),
            Update::Usb(devices, known) => {
                self.usb = devices;
                self.vm.config.usb_devices = known;
                // Drawing the empty list before took the selection away.
                if self.screen == Screen::Usb && self.selected.selected().is_none() {
                    self.selected.select(Some(0));
                }
            }
            Update::Snapshots(snapshots) => {
                self.snapshots = snapshots;
                if self.screen == Screen::Snapshots {
                    self.selected.select(Some(0));
                }
            }
            Update::Checks(checks) => self.checks = checks,
            Update::Question(question, task) => {
                self.dialog = Some(Dialog::Confirm { question, task });
            }
            Update::Progress(text) => self.message = Ok(text),
            Update::Uninstalled(text) => {
                self.farewell = Some(text);
                self.quit = true;
            }
            Update::NewVersion(version) => self.new_version = Some(version),
            Update::Restart(program) => {
                self.restart = Some(program);
                self.quit = true;
            }
            Update::Done(message) => {
                self.busy = false;
                self.wait = None;
                self.message = message;
            }
        }
    }

    fn spawn(&mut self, task: Task) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.wait = match task {
            Task::MoveUsb { .. } => {
                Some("Wait until the USB device has moved, and answer Windows' question.")
            }
            Task::FreeSpace => Some("Wait until the space is free. Your macOS disk is safe."),
            _ => None,
        };
        self.message = Ok("Working...".into());
        let (vm, sender) = (self.vm.clone(), self.sender.clone());
        thread::spawn(move || {
            let result = perform(&vm, task, &sender).map_err(|error| format!("{error:#}"));
            let _ = sender.send(Update::Done(result));
        });
    }

    fn key(&mut self, key: KeyCode) {
        if let Some(dialog) = self.dialog.take() {
            self.dialog_key(dialog, key);
            return;
        }
        match key {
            KeyCode::Char('q') => self.close(),
            KeyCode::Esc if self.screen == Screen::Menu => self.close(),
            KeyCode::Esc if matches!(self.screen, Screen::Presets | Screen::Temporary) => {
                self.open(Screen::Settings);
            }
            KeyCode::Esc => self.open(Screen::Menu),
            KeyCode::Up | KeyCode::Char('k') => self.selected.select_previous(),
            KeyCode::Down | KeyCode::Char('j') => self.selected.select_next(),
            _ => match self.screen {
                Screen::Menu if key == KeyCode::Enter => self.choose(),
                Screen::Capture => self.capture_key(key),
                Screen::Usb => self.usb_key(key),
                Screen::Snapshots => self.snapshot_key(key),
                Screen::Settings => self.settings_key(key),
                Screen::Presets if key == KeyCode::Enter => self.choose_preset(),
                Screen::Temporary if key == KeyCode::Enter => self.choose_temporary(),
                Screen::MacOs if key == KeyCode::Enter => self.choose_macos(),
                _ => {}
            },
        }
    }

    fn close(&mut self) {
        if let Some(reason) = self.wait {
            self.message = Ok(reason.into());
        } else {
            self.quit = true;
        }
    }

    fn dialog_key(&mut self, dialog: Dialog, key: KeyCode) {
        match (dialog, key) {
            (_, KeyCode::Esc) => {}
            (Dialog::Confirm { task, .. }, KeyCode::Char('y')) => self.spawn(task),
            (Dialog::Confirm { .. }, KeyCode::Char('n')) => {}
            (Dialog::SnapshotName(name), KeyCode::Enter) => match snapshot::check_name(&name) {
                Ok(()) => self.spawn(Task::CreateSnapshot(name)),
                Err(error) => {
                    self.message = Err(error.to_string());
                    self.dialog = Some(Dialog::SnapshotName(name));
                }
            },
            (Dialog::SnapshotName(mut name), key) => {
                match key {
                    KeyCode::Char(c) => name.push(c),
                    KeyCode::Backspace => drop(name.pop()),
                    _ => {}
                }
                self.dialog = Some(Dialog::SnapshotName(name));
            }
            (dialog, _) => self.dialog = Some(dialog),
        }
    }

    fn open(&mut self, screen: Screen) {
        self.screen = screen;
        self.selected.select(Some(0));
        self.message = Ok(String::new());
    }

    fn choose(&mut self) {
        match self.selected.selected() {
            Some(0) => self.spawn(Task::Start),
            Some(1) if self.status == Ok(Status::Paused) => self.spawn(Task::Resume),
            Some(1) => self.spawn(Task::Pause),
            Some(2) => self.spawn(Task::ShutDown),
            Some(3) => {
                self.dialog = Some(Dialog::Confirm {
                    question: "Turn the VM off now? Unsaved work is lost.".into(),
                    task: Task::ForceStop,
                });
            }
            Some(4) => self.spawn(Task::FullScreen),
            Some(5) => {
                self.open(Screen::Capture);
                self.count_screens();
            }
            Some(6) => {
                self.open(Screen::Usb);
                self.spawn(Task::ListUsb);
            }
            Some(7) => {
                self.open(Screen::Snapshots);
                self.snapshots.clear();
                self.spawn(Task::ListSnapshots);
            }
            Some(8) => self.spawn(Task::MeasureSpace),
            Some(9) => self.open(Screen::Settings),
            Some(10) => self.open(Screen::MacOs),
            Some(11) => {
                self.open(Screen::Checks);
                self.checks.clear();
                self.spawn(Task::Check);
            }
            Some(12) => {
                self.open(Screen::Log);
                let temporary = temporary::running(&self.vm);
                self.log = temporary.as_ref().unwrap_or(&self.vm).log_tail(200);
            }
            Some(13) => self.spawn(Task::Update),
            _ => {}
        }
    }

    /// What the macOS screen offers. The last line is Cancel.
    fn macos_actions(&self) -> &'static [&'static str] {
        if self.vm.disk().exists() {
            &["Wipe macOS", "Uninstall macOS", UNINSTALL_ALL, "Cancel"]
        } else {
            &["Install macOS", UNINSTALL_ALL, "Cancel"]
        }
    }

    fn choose_macos(&mut self) {
        let row = self.selected.selected().unwrap_or(0);
        let action = self.macos_actions().get(row).copied();
        self.dialog = Some(match action {
            Some("Wipe macOS") => Dialog::Confirm {
                question: format!("{} macOS itself stays. Wipe it?", wipe::WARNING),
                task: Task::Wipe,
            },
            Some("Uninstall macOS") => Dialog::Confirm {
                question: "This DELETES macOS with all your files, apps and snapshots in it. \
                    It cannot be undone. Uninstall?"
                    .into(),
                task: Task::Uninstall,
            },
            Some(UNINSTALL_ALL) => Dialog::Confirm {
                question: format!("{} Uninstall?", uninstall::WARNING),
                task: Task::UninstallAll,
            },
            Some("Install macOS") => Dialog::Confirm {
                question: format!("{} Install?", install::question(&self.vm)),
                task: Task::Install,
            },
            _ => {
                self.open(Screen::Menu);
                return;
            }
        });
    }

    /// macOS can turn on or off while the capture screen is open.
    fn count_screens(&mut self) {
        self.screens = capture::count(&self.vm);
        if self.capture > self.screens || self.screens == 1 {
            self.capture = 0;
        }
    }

    fn capture_key(&mut self, key: KeyCode) {
        self.count_screens();
        let screen = (self.capture > 0).then_some(self.capture);
        match (self.selected.selected(), key) {
            (Some(0), KeyCode::Enter) => self.spawn(Task::Screenshot(screen)),
            (Some(1), KeyCode::Enter) => match &self.recording {
                Some(recording) => recording.stop(),
                None => match Recording::start(&self.vm, screen) {
                    Ok(recording) => {
                        self.recording = Some(recording);
                        self.message = Ok("Recording. You can use macOS and this menu.".into());
                    }
                    Err(error) => self.message = Err(format!("{error:#}")),
                },
            },
            (Some(2), KeyCode::Left) => self.capture = self.capture.saturating_sub(1),
            (Some(2), KeyCode::Right) if self.screens > 1 => {
                self.capture = (self.capture + 1).min(self.screens);
            }
            (Some(3), KeyCode::Enter) => self.spawn(Task::OpenCaptures),
            _ => {}
        }
    }

    /// Shows where the video is once it ended, also by itself.
    fn look_after_recording(&mut self) {
        if let Some(recording) = self.recording.take_if(|it| it.is_finished()) {
            self.message = recording.wait().map_err(|error| format!("{error:#}"));
            self.keep_message = true;
        }
    }

    fn capture_lines(&self) -> Vec<Line<'static>> {
        let video = match &self.recording {
            None => Line::from("Record a video"),
            Some(recording) => Line::from(vec![
                Span::from("Stop recording         "),
                Span::from(format!("● {}", clock(recording.time()))).red(),
            ]),
        };
        let screen = match (self.capture, self.screens) {
            (_, 0) => "macOS is off".into(),
            (_, 1) => "macOS has one".into(),
            (0, count) => format!("< all {count} >  a file for each"),
            (screen, count) => format!("< {screen} of {count} >  counted from the left"),
        };
        vec![
            Line::from("Take a screenshot"),
            video,
            Line::from(format!("{:<22} {screen}", "Screen")),
            Line::from("Open the folder"),
        ]
    }

    fn usb_key(&mut self, key: KeyCode) {
        let selected = self.selected.selected().and_then(|row| self.usb.get(row));
        match (key, selected) {
            (KeyCode::Char('r'), _) => self.spawn(Task::ListUsb),
            (KeyCode::Enter | KeyCode::Char('w'), Some(device)) if device.place == Place::Input => {
                self.message = Err(crate::INPUT.into());
            }
            (KeyCode::Enter | KeyCode::Char('w'), Some(device)) => {
                let to_macos = key == KeyCode::Enter && device.place != Place::MacOs;
                if !to_macos && device.place == Place::Windows {
                    self.message = Ok("Windows already has it.".into());
                    return;
                }
                let question = if to_macos && device.bluetooth {
                    format!(
                        "Give {} to macOS? Bluetooth then STOPS in Windows. Do not do this \
                        if your keyboard or mouse uses Bluetooth.",
                        device.name
                    )
                } else if to_macos {
                    format!(
                        "Give {} to macOS? Close its files first. Windows cannot use it \
                        until you give it back here. Windows asks for permission next.",
                        device.name
                    )
                } else {
                    format!(
                        "Give {} back to Windows? Eject it in macOS first. Windows asks \
                        for permission next.",
                        device.name
                    )
                };
                self.dialog = Some(Dialog::Confirm {
                    question,
                    task: Task::MoveUsb {
                        device: device.id.clone(),
                        to_macos,
                    },
                });
            }
            _ => {}
        }
    }

    fn snapshot_key(&mut self, key: KeyCode) {
        let selected = self
            .selected
            .selected()
            .and_then(|index| self.snapshots.get(index))
            .map(|snapshot| snapshot.name.clone());
        self.dialog = match (key, selected) {
            (KeyCode::Char('n'), _) => Some(Dialog::SnapshotName(String::new())),
            (KeyCode::Char('r'), Some(name)) => Some(Dialog::Confirm {
                question: format!("Go back to {name}? Later changes are lost."),
                task: Task::RestoreSnapshot(name),
            }),
            (KeyCode::Char('d'), Some(name)) => Some(Dialog::Confirm {
                question: format!("Delete {name}? This cannot be undone."),
                task: Task::DeleteSnapshot(name),
            }),
            _ => None,
        };
    }

    fn choose_preset(&mut self) {
        let row = self.selected.selected().unwrap_or(0);
        self.open(Screen::Settings);
        let Some((name, share)) = presets().get(row).copied() else {
            return;
        };
        let mut config = self.vm.config.clone();
        share.apply(&mut config);
        self.message = match self.vm.save_settings(config) {
            Ok(()) => Ok(format!("{name}: {share}. {SAVED}")),
            Err(error) => Err(format!("{error:#}")),
        };
    }

    fn choose_temporary(&mut self) {
        let automatic = match self.selected.selected() {
            Some(0) => true,
            Some(1) => false,
            _ => return self.open(Screen::Settings),
        };
        self.dialog = Some(Dialog::Confirm {
            question: format!("{} Start it?", temporary::NOTICE),
            task: Task::Temporary { automatic },
        });
    }

    fn settings_key(&mut self, key: KeyCode) {
        let Some(setting) = Setting::all().nth(self.selected.selected().unwrap_or(0)) else {
            return;
        };
        let screen = match setting {
            Setting::Presets => Some(Screen::Presets),
            Setting::TemporaryMac => Some(Screen::Temporary),
            _ => None,
        };
        if let Some(screen) = screen {
            if key == KeyCode::Enter {
                self.open(screen);
            }
            return;
        }
        let increase = match key {
            KeyCode::Left => false,
            KeyCode::Right => true,
            _ => return,
        };
        let mut config = self.vm.config.clone();
        match setting {
            Setting::Memory if increase => {
                config.memory_mb = config.memory_mb.saturating_add(MEMORY_STEP)
            }
            Setting::Memory => {
                config.memory_mb = config
                    .memory_mb
                    .saturating_sub(MEMORY_STEP)
                    .max(MIN_MEMORY_MB);
            }
            Setting::Cores if increase => {
                let most = check::host_threads().max(config.cpu_cores);
                config.cpu_cores = (config.cpu_cores + 1).min(most);
            }
            Setting::Cores => config.cpu_cores = config.cpu_cores.saturating_sub(1).max(1),
            Setting::Displays if increase => {
                config.displays = (config.displays + 1).min(MAX_DISPLAYS);
            }
            Setting::Displays => config.displays = config.displays.saturating_sub(1).max(1),
            Setting::Resolution => {
                let now = RESOLUTIONS
                    .iter()
                    .position(|size| *size == config.resolution)
                    .unwrap_or(0);
                let next = if increase {
                    (now + 1).min(RESOLUTIONS.len() - 1)
                } else {
                    now.saturating_sub(1)
                };
                config.resolution = RESOLUTIONS[next].into();
            }
            Setting::Graphics => {
                let graphics = if config.accelerated() {
                    BASIC
                } else {
                    REIMS_VGPU
                };
                self.message = match self.vm.set_graphics(graphics) {
                    Ok(()) => Ok(SAVED.into()),
                    Err(error) => Err(format!("{error:#}")),
                };
                return;
            }
            Setting::Presets | Setting::TemporaryMac => return,
            Setting::FullScreen => config.full_screen = !config.full_screen,
            Setting::CleanStart => config.clean_start = !config.clean_start,
            Setting::Network => config.private_network = !config.private_network,
            Setting::SharedFolder => config.shared_folder = !config.shared_folder,
            Setting::SharedClipboard => config.shared_clipboard = !config.shared_clipboard,
            Setting::Sound => config.sound = !config.sound,
            Setting::Microphone => config.microphone = !config.microphone,
            Setting::SkipSetup => config.skip_setup = !config.skip_setup,
            Setting::CheckUpdates => config.check_updates = !config.check_updates,
        }
        self.message = match self.vm.save_settings(config) {
            Ok(()) => Ok(self.saved(setting)),
            Err(error) => Err(format!("{error:#}")),
        };
    }

    /// What to know after a setting changed.
    fn saved(&self, setting: Setting) -> String {
        let config = &self.vm.config;
        let on = match setting {
            Setting::SharedFolder => config.shared_folder,
            Setting::SharedClipboard => config.shared_clipboard,
            Setting::CheckUpdates => return "Saved.".into(),
            _ => return SAVED.into(),
        };
        if !on {
            return "Off now. macOS cannot reach it any more.".into();
        }
        let what = if setting == Setting::SharedFolder {
            self.vm.shared_folder().display().to_string()
        } else {
            "On now".into()
        };
        format!(
            "{what}. If nothing happens in macOS, type this in its Terminal once: {}",
            sharing::setup_command(config)
        )
    }

    fn draw(&mut self, frame: &mut Frame) {
        // The list of settings is long, and needs the room more.
        let message_lines = if self.screen == Screen::Settings {
            2
        } else {
            3
        };
        let [header, body, message, help] = Layout::vertical([
            Constraint::Length(4),
            Constraint::Min(3),
            Constraint::Length(message_lines),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        self.draw_header(frame, header);
        match self.screen {
            Screen::Menu => {
                let items = MENU.map(|item| self.menu_line(item)).into();
                let (menu, live) = live::areas(body);
                self.draw_list(frame, menu, "Menu", items);
                if let Some(area) = live {
                    self.live.draw(frame, area);
                }
            }
            Screen::Capture => {
                let items = self.capture_lines();
                self.draw_list(frame, body, "Screenshot or video", items);
            }
            Screen::Usb => {
                let items = self
                    .usb
                    .iter()
                    .map(|device| {
                        let color = match device.place {
                            Place::MacOs => Color::Green,
                            _ => Color::DarkGray,
                        };
                        Line::from(vec![
                            Span::from(format!("{:<36} ", device.name)),
                            Span::from(device.place()).fg(color),
                        ])
                    })
                    .collect();
                self.draw_list(frame, body, "USB devices", items);
            }
            Screen::Snapshots => {
                let items = self
                    .snapshots
                    .iter()
                    .map(|snapshot| Line::from(snapshot.name.clone()))
                    .collect();
                self.draw_list(frame, body, "Snapshots", items);
            }
            Screen::Settings => self.draw_settings(frame, body),
            Screen::Presets => {
                let items = presets()
                    .iter()
                    .map(|(name, share)| Line::from(format!("{name:<27} {share}")))
                    .chain([Line::from("Cancel")])
                    .collect();
                self.draw_list(frame, body, "Presets", items);
            }
            Screen::Temporary => {
                let items = TEMPORARY.map(Line::from).into();
                self.draw_list(frame, body, "Temporary Mac", items);
            }
            Screen::MacOs => {
                let title = if self.vm.disk().exists() {
                    "macOS: Already installed"
                } else {
                    "macOS: Not installed"
                };
                let items = self
                    .macos_actions()
                    .iter()
                    .copied()
                    .map(Line::from)
                    .collect();
                self.draw_list(frame, body, title, items);
            }
            Screen::Checks => {
                let lines: Vec<_> = self.checks.iter().map(check_line).collect();
                draw_text(frame, body, "Check setup", lines);
            }
            Screen::Log => {
                // Show the newest lines that fit inside the border.
                let height = usize::from(body.height.saturating_sub(2));
                let lines: Vec<_> = self.log.lines().map(Line::from).collect();
                let start = lines.len().saturating_sub(height);
                draw_text(frame, body, "QEMU log", lines[start..].to_vec());
            }
        }

        let text = match &self.message {
            Ok(text) => Line::from(text.as_str()),
            Err(text) => Line::from(text.as_str()).red(),
        };
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), message);
        let keys = match self.screen {
            Screen::Menu => "↑↓ move   Enter select   Q quit",
            Screen::Capture => "↑↓ move   Enter select   ←→ choose the screen   Esc back",
            Screen::Usb => {
                "↑↓ move   Enter give or take back   W back to Windows   R look again   Esc back"
            }
            Screen::Snapshots => "↑↓ move   N new   R restore   D delete   Esc back",
            Screen::Settings => "↑↓ move   ←→ change   Esc back",
            Screen::Presets | Screen::Temporary | Screen::MacOs => {
                "↑↓ move   Enter select   Esc back"
            }
            Screen::Checks | Screen::Log => "Esc back",
        };
        frame.render_widget(Line::from(keys).dim(), help);
        self.draw_dialog(frame);
    }

    fn menu_line(&self, item: &'static str) -> Line<'static> {
        match self.new_version {
            Some(version) if item == UPDATE => Line::from(vec![
                Span::from(item),
                Span::from(format!("   version {version} is ready")).green(),
            ]),
            _ if item == PAUSE && self.status == Ok(Status::Paused) => Line::from("Resume"),
            _ => Line::from(item),
        }
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let (color, status) = match &self.status {
            Ok(Status::Running) => (Color::Green, "Running".to_owned()),
            Ok(Status::Paused) => (Color::Yellow, "Paused".to_owned()),
            Ok(Status::Stopped) => (Color::DarkGray, "Stopped".to_owned()),
            Ok(other) => (Color::Yellow, other.to_string()),
            Err(_) => (Color::Red, "Not responding".to_owned()),
        };
        let config = &self.vm.config;
        let mut first = vec![Span::from("● ").fg(color), Span::from(status)];
        if let Some(recording) = &self.recording {
            first.push(Span::from(format!("   ● Recording {}", clock(recording.time()))).red());
        }
        let lines = vec![
            Line::from(first),
            Line::from(format!(
                "{} MB memory   {} cores   {}   {}",
                config.memory_mb,
                config.cpu_cores,
                config.resolution,
                self.vm.home.display()
            ))
            .dim(),
        ];
        let block = Block::bordered().title(format!(" {} ", config.name).bold());
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    /// Like `draw_list`, with a title above each category. `selected` counts
    /// only the settings, so the titles cannot be chosen.
    fn draw_settings(&mut self, frame: &mut Frame, area: Rect) {
        let last = Setting::all().count() - 1;
        let selected = self.selected.selected().unwrap_or(0).min(last);
        self.selected.select(Some(selected));

        let mut items = Vec::new();
        let mut row = ListState::default();
        let mut count = 0;
        for (category, settings) in SETTINGS {
            items.push(Line::from(category).bold().cyan());
            for setting in settings {
                if count == selected {
                    row.select(Some(items.len()));
                }
                items.push(Line::from(format!("  {}", setting.line(&self.vm.config))));
                count += 1;
            }
        }
        frame.render_stateful_widget(list("Settings", items), area, &mut row);
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect, title: &str, items: Vec<Line<'static>>) {
        frame.render_stateful_widget(list(title, items), area, &mut self.selected);
    }

    fn draw_dialog(&self, frame: &mut Frame) {
        let (title, text, keys) = match &self.dialog {
            None => return,
            Some(Dialog::Confirm { question, .. }) => {
                (" Confirm ", question.clone(), "Y yes   N cancel")
            }
            Some(Dialog::SnapshotName(name)) => (
                " Snapshot name ",
                format!("{name}_"),
                "Enter save   Esc cancel",
            ),
        };
        let area = frame
            .area()
            .centered(Constraint::Max(60), Constraint::Length(9));
        let lines = vec![Line::from(text), Line::from(keys).dim()];
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: true })
                .block(Block::bordered().title(title)),
            area,
        );
    }
}

/// Minutes and seconds, as on a video player.
fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// What the presets screen offers. The first line picks for the user.
fn presets() -> [(&'static str, Share); 4] {
    let pc = Pc::this();
    let [light, balanced, max] = Preset::ALL.map(|preset| (preset.name(), pc.share(preset)));
    let best = match pc.best() {
        Preset::Light => "Best for this PC (Light)",
        Preset::Balanced => "Best for this PC (Balanced)",
        Preset::Max => "Best for this PC (Max)",
    };
    [(best, pc.share(pc.best())), light, balanced, max]
}

fn list(title: &str, items: Vec<Line<'static>>) -> List<'static> {
    List::new(items)
        .block(Block::bordered().title(format!(" {title} ")))
        .highlight_symbol("> ")
        .highlight_style(Style::new().add_modifier(Modifier::BOLD).fg(Color::Yellow))
}

fn perform(vm: &Vm, task: Task, sender: &Sender<Update>) -> Result<String> {
    let message = match task {
        Task::Start => {
            return crate::start(vm);
        }
        Task::Pause => {
            vm.pause()?;
            // Before the message, which a new status would clear.
            let _ = sender.send(Update::Status(Ok(Status::Paused)));
            return Ok(crate::PAUSED.into());
        }
        Task::Resume => {
            vm.resume()?;
            let _ = sender.send(Update::Status(Ok(Status::Running)));
            return Ok(crate::RESUMED.into());
        }
        Task::ShutDown => {
            vm.shut_down()?;
            return Ok("Asked macOS to shut down. Apps may ask you to save first.".into());
        }
        Task::ForceStop => {
            vm.force_stop()?;
            return Ok("The VM is off.".into());
        }
        Task::Temporary { automatic } => {
            return temporary::start(vm, automatic, &|text| {
                let _ = sender.send(Update::Progress(text));
            });
        }
        Task::Install => {
            install::install(vm, &|text| {
                let _ = sender.send(Update::Progress(text));
            })?;
            return Ok(install::started(vm));
        }
        Task::Wipe => {
            wipe::wipe(vm, &|text| {
                let _ = sender.send(Update::Progress(text));
            })?;
            return Ok(wipe::done(vm));
        }
        Task::Uninstall => {
            install::uninstall(vm)?;
            return Ok("macOS is uninstalled.".into());
        }
        Task::UninstallAll => {
            let _ = sender.send(Update::Uninstalled(crate::uninstall_everything(vm)?));
            return Ok(String::new());
        }
        Task::FullScreen => {
            return Ok(if vm.toggle_full_screen()? {
                "Full screen is on.".into()
            } else {
                "Full screen is off.".into()
            });
        }
        Task::Screenshot(screen) => return capture::screenshot(vm, screen),
        Task::OpenCaptures => return capture::open_folder(),
        Task::Check => {
            let checks = check::run(vm);
            let ready = checks.iter().all(|check| check.level != Level::Error);
            let _ = sender.send(Update::Checks(checks));
            return Ok(if ready {
                "Ready to start.".into()
            } else {
                "Fix the errors before you start the VM.".into()
            });
        }
        Task::Update => {
            let Some(version) = update::newer()? else {
                return Ok(crate::latest());
            };
            let program = update::install(version, &|text| {
                let _ = sender.send(Update::Progress(text));
            })?;
            let _ = sender.send(Update::Restart(program));
            return Ok(String::new());
        }
        Task::ListUsb => {
            list_usb(vm, sender)?;
            return Ok(String::new());
        }
        Task::MoveUsb { device, to_macos } => {
            let result = crate::move_usb(&vm.home, &device, to_macos);
            let listed = list_usb(vm, sender);
            return result.and_then(|text| listed.map(|()| text));
        }
        Task::MeasureSpace => {
            let space = space::measure(vm)?;
            if !space.is_worth_it() {
                return Ok(space.nothing());
            }
            let question = format!("{} Free it up?", space.question());
            let _ = sender.send(Update::Question(question, Task::FreeSpace));
            return Ok(String::new());
        }
        Task::FreeSpace => {
            return space::free_up(vm, &|text| {
                let _ = sender.send(Update::Progress(text));
            });
        }
        Task::ListSnapshots => String::new(),
        Task::CreateSnapshot(name) => {
            snapshot::create(vm, &name)?;
            format!("Created {name}.")
        }
        Task::RestoreSnapshot(name) => {
            snapshot::restore(vm, &name)?;
            format!("Restored {name}.")
        }
        Task::DeleteSnapshot(name) => {
            snapshot::delete(vm, &name)?;
            format!("Deleted {name}.")
        }
    };
    let _ = sender.send(Update::Snapshots(snapshot::list(vm)?));
    Ok(message)
}

fn list_usb(vm: &Vm, sender: &Sender<Update>) -> Result<()> {
    let vm = Vm::open(vm.home.clone())?;
    let devices = crate::usb_devices(&vm)?;
    let _ = sender.send(Update::Usb(devices, vm.config.usb_devices));
    Ok(())
}

fn check_line(check: &Check) -> Line<'static> {
    let (mark, color) = match check.level {
        Level::Ok => ("ok     ", Color::Green),
        Level::Warning => ("warning", Color::Yellow),
        Level::Error => ("error  ", Color::Red),
    };
    Line::from(vec![
        Span::from(mark).fg(color),
        Span::from(format!("  {:<13} {}", check.name, check.detail)),
    ])
}

fn draw_text(frame: &mut Frame, area: Rect, title: &str, lines: Vec<Line<'_>>) {
    let block = Block::bordered().title(format!(" {title} "));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use potato_core::Config;
    use ratatui::{Terminal, backend::TestBackend};

    fn app(home: &std::path::Path) -> App {
        let vm = Vm {
            home: home.into(),
            config: Config::default(),
        };
        App::new(vm, mpsc::channel().0)
    }

    fn screen(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn shows_the_menu() {
        let text = screen(&mut app(std::path::Path::new("data")));
        for item in MENU {
            assert!(text.contains(item), "missing {item}");
        }
        assert!(text.contains("> Start"));
        assert!(text.contains("Stopped"));
    }

    #[test]
    fn a_new_status_clears_the_old_message() {
        let mut app = app(std::path::Path::new("data"));
        app.apply(Update::Status(Ok(Status::Running)));
        app.apply(Update::Done(Ok("The VM is running.".into())));
        app.apply(Update::Status(Ok(Status::Running)));
        assert!(screen(&mut app).contains("The VM is running."));
        app.apply(Update::Status(Ok(Status::Stopped)));
        assert!(!screen(&mut app).contains("The VM is running."));
    }

    #[test]
    fn pause_turns_into_resume() {
        let mut app = app(std::path::Path::new("data"));
        app.selected.select(Some(1));
        app.apply(Update::Status(Ok(Status::Running)));
        assert!(screen(&mut app).contains("> Pause"));
        app.apply(Update::Status(Ok(Status::Paused)));
        let text = screen(&mut app);
        assert!(
            text.contains("> Resume") && text.contains("● Paused"),
            "{text}"
        );
    }

    #[test]
    fn force_stop_asks_first() {
        let mut app = app(std::path::Path::new("data"));
        app.selected.select(Some(3));
        app.key(KeyCode::Enter);
        assert!(!app.busy);
        assert!(screen(&mut app).contains("Unsaved work is lost"));
        app.key(KeyCode::Char('n'));
        assert!(app.dialog.is_none() && !app.busy);
    }

    #[test]
    fn offers_to_install_wipe_or_uninstall() {
        let dir = std::env::temp_dir().join(format!("potato-install-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = app(&dir);
        for (title, warning) in [
            ("Not installed", "license"),
            ("Already installed", "DELETES"),
        ] {
            app.open(Screen::Menu);
            app.selected.select(Some(10));
            app.key(KeyCode::Enter);
            let text = screen(&mut app);
            assert!(text.contains(title) && text.contains("Cancel"), "{text}");
            let cancel = app.macos_actions().len() - 1;
            for row in 0..cancel {
                let everything = app.macos_actions()[row] == UNINSTALL_ALL;
                let warning = if everything { "DELETES" } else { warning };
                app.selected.select(Some(row));
                app.key(KeyCode::Enter);
                let text = screen(&mut app);
                assert!(text.contains(warning), "{text}");
                app.key(KeyCode::Char('n'));
                assert!(app.dialog.is_none() && !app.busy);
            }

            app.selected.select(Some(cancel));
            app.key(KeyCode::Enter);
            assert!(app.screen == Screen::Menu && app.dialog.is_none());
            std::fs::write(app.vm.disk(), b"QFI").unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn freeing_space_asks_first_and_keeps_the_menu_open() {
        let mut app = app(std::path::Path::new("data"));
        app.selected.select(Some(8));
        assert!(screen(&mut app).contains("> Free up space"));
        app.apply(Update::Question("Free it up?".into(), Task::FreeSpace));
        assert!(screen(&mut app).contains("Free it up?"));
        app.key(KeyCode::Char('n'));
        assert!(app.dialog.is_none() && !app.busy);

        app.spawn(Task::FreeSpace);
        app.key(KeyCode::Char('q'));
        assert!(!app.quit && screen(&mut app).contains("Your macOS disk is safe"));
        app.apply(Update::Done(Ok("Freed up 12.5 GB!".into())));
        assert!(screen(&mut app).contains("Freed up 12.5 GB!"));
        app.key(KeyCode::Char('q'));
        assert!(app.quit);
    }

    #[test]
    fn uninstalling_everything_closes_the_menu() {
        let mut app = app(std::path::Path::new("data"));
        app.busy = true;
        app.apply(Update::Done(Err("it is in use".into())));
        assert!(!app.quit && screen(&mut app).contains("it is in use"));
        app.apply(Update::Uninstalled("Gone.".into()));
        assert!(app.quit && app.farewell.as_deref() == Some("Gone."));
    }

    #[test]
    fn usb_devices_move_after_a_question() {
        let mut app = app(std::path::Path::new("data"));
        app.open(Screen::Usb);
        screen(&mut app);
        let device = |name: &str, place| UsbDevice {
            id: r"USB\VID_1234&PID_5678\1".into(),
            name: name.into(),
            place,
            bluetooth: name == "Adapter",
            waiting: name == "Phone",
        };
        app.apply(Update::Usb(
            vec![
                device("Stick", Place::Windows),
                device("Phone", Place::MacOs),
                device("Adapter", Place::Windows),
                device("Mouse", Place::Input),
            ],
            Vec::new(),
        ));
        assert!(screen(&mut app).contains("> Stick"));
        for (row, answer) in [
            "Give Stick to macOS?",
            "Give Phone back",
            "Bluetooth then STOPS",
            "stay in Windows",
        ]
        .iter()
        .enumerate()
        {
            app.selected.select(Some(row));
            app.key(KeyCode::Enter);
            let text = screen(&mut app);
            assert!(text.contains(answer), "{text}");
            assert_eq!(app.dialog.is_some(), row < 3);
            app.key(KeyCode::Char('n'));
            assert!(!app.busy);
        }
        app.wait = Some("Wait until it is done.");
        app.key(KeyCode::Char('q'));
        assert!(!app.quit && screen(&mut app).contains("Wait until"));
        app.apply(Update::Done(Ok(String::new())));
        app.key(KeyCode::Char('q'));
        assert!(app.quit);
    }

    #[test]
    fn offers_a_new_version_and_restarts() {
        let mut app = app(std::path::Path::new("data"));
        assert!(!screen(&mut app).contains("is ready"));
        app.apply(Update::NewVersion(Version::current()));
        let ready = format!("Update   version {} is ready", Version::current());
        assert!(screen(&mut app).contains(&ready));
        app.apply(Update::Restart("potato.exe".into()));
        assert!(app.quit && app.restart.is_some());
    }

    #[test]
    fn settings_are_saved_and_limited() {
        let dir = std::env::temp_dir().join(format!("potato-tui-{}", std::process::id()));
        let mut app = app(&dir);
        app.open(Screen::Settings);
        app.key(KeyCode::Down);
        app.key(KeyCode::Right);
        assert_eq!(Config::load(&dir).unwrap().memory_mb, 9216);
        for _ in 0..20 {
            app.key(KeyCode::Left);
        }
        assert_eq!(Config::load(&dir).unwrap().memory_mb, MIN_MEMORY_MB);
        let choose = |app: &mut App, setting| {
            app.selected
                .select(Setting::all().position(|other| other == setting));
        };
        choose(&mut app, Setting::Displays);
        for (key, displays) in [
            (KeyCode::Right, 2),
            (KeyCode::Right, 3),
            (KeyCode::Right, 4),
            (KeyCode::Right, 4),
            (KeyCode::Left, 3),
            (KeyCode::Left, 2),
            (KeyCode::Left, 1),
            (KeyCode::Left, 1),
        ] {
            app.key(key);
            assert_eq!(Config::load(&dir).unwrap().displays, displays);
        }
        choose(&mut app, Setting::Resolution);
        app.key(KeyCode::Right);
        assert_eq!(Config::load(&dir).unwrap().resolution, "1920x1200");
        for _ in 0..20 {
            app.key(KeyCode::Right);
        }
        assert!(screen(&mut app).contains(">   Resolution             < 3840x2160 >"));
        choose(&mut app, Setting::Graphics);
        assert!(app.vm.config.accelerated());
        app.key(KeyCode::Right);
        assert!(!app.vm.config.accelerated());
        // Without the files, it cannot go back.
        app.key(KeyCode::Right);
        assert!(screen(&mut app).contains("not installed"));
        assert!(!Config::load(&dir).unwrap().accelerated());
        for on in [true, false] {
            for setting in [
                Setting::FullScreen,
                Setting::CleanStart,
                Setting::Network,
                Setting::SharedFolder,
                Setting::SharedClipboard,
                Setting::Sound,
                Setting::Microphone,
                Setting::SkipSetup,
                Setting::CheckUpdates,
            ] {
                choose(&mut app, setting);
                app.key(KeyCode::Right);
            }
            let config = Config::load(&dir).unwrap();
            assert_eq!(
                (
                    config.full_screen,
                    config.clean_start,
                    config.private_network,
                    config.shared_folder,
                    config.shared_clipboard,
                    config.sound,
                    config.microphone,
                    config.skip_setup,
                    config.check_updates
                ),
                (on, !on, !on, on, on, !on, on, on, !on)
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn presets_change_memory_and_cores() {
        let dir = std::env::temp_dir().join(format!("potato-presets-{}", std::process::id()));
        let mut app = app(&dir);
        app.vm.config.memory_mb = MIN_MEMORY_MB + 1;
        app.vm.config.sound = false;
        app.open(Screen::Settings);
        assert!(screen(&mut app).contains("now: your own"));
        app.key(KeyCode::Right);
        assert!(app.screen == Screen::Settings);
        for (row, (name, share)) in presets().into_iter().enumerate() {
            app.key(KeyCode::Enter);
            let text = screen(&mut app);
            assert!(text.contains(name) && text.contains("Cancel"), "{text}");
            app.selected.select(Some(row));
            app.key(KeyCode::Enter);
            let text = screen(&mut app);
            assert!(text.contains(&format!("{name}: {share}")), "{text}");
            assert!(!text.contains("your own"), "{text}");
            let config = Config::load(&dir).unwrap();
            assert_eq!(
                (config.memory_mb, config.cpu_cores, config.sound),
                (share.memory_mb, share.cpu_cores, false)
            );
        }
        // Neither Cancel nor Esc changes anything.
        let before = app.vm.config.clone();
        for key in [KeyCode::Enter, KeyCode::Esc] {
            app.key(KeyCode::Enter);
            app.selected.select(Some(5));
            app.key(key);
            assert!(app.screen == Screen::Settings);
            assert_eq!(app.vm.config, before);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn captures_the_chosen_screen() {
        let mut app = app(std::path::Path::new("data"));
        app.selected.select(Some(5));
        app.key(KeyCode::Enter);
        assert!(app.screen == Screen::Capture);
        let text = screen(&mut app);
        assert!(text.contains("Take a screenshot") && text.contains("macOS is off"));
        // There is nothing to record yet.
        app.key(KeyCode::Down);
        app.key(KeyCode::Enter);
        assert!(app.recording.is_none());
        assert!(screen(&mut app).contains("nothing to see"));
        for (capture, screens, expected) in [
            (0, 1, "macOS has one"),
            (0, 3, "< all 3 >"),
            (2, 3, "< 2 of 3 >"),
        ] {
            (app.capture, app.screens) = (capture, screens);
            assert!(screen(&mut app).contains(expected));
        }
        // The chosen screen is gone.
        app.count_screens();
        assert_eq!(app.capture, 0);
        assert_eq!(clock(Duration::from_secs(605)), "10:05");
    }

    #[test]
    fn a_temporary_mac_starts_after_a_question() {
        let mut app = app(std::path::Path::new("data"));
        app.open(Screen::Settings);
        app.selected
            .select(Setting::all().position(|it| it == Setting::TemporaryMac));
        assert!(screen(&mut app).contains("Temporary Mac"));
        app.key(KeyCode::Right);
        assert!(app.screen == Screen::Settings);
        for row in 0..2 {
            app.open(Screen::Settings);
            app.selected
                .select(Setting::all().position(|it| it == Setting::TemporaryMac));
            app.key(KeyCode::Enter);
            assert!(screen(&mut app).contains("Ready to use"));
            app.selected.select(Some(row));
            app.key(KeyCode::Enter);
            assert!(screen(&mut app).contains("is DELETED"));
            assert!(matches!(
                app.dialog,
                Some(Dialog::Confirm { task: Task::Temporary { automatic }, .. })
                    if automatic == (row == 0)
            ));
            app.key(KeyCode::Char('n'));
            assert!(!app.busy);
        }
        app.key(KeyCode::Esc);
        assert!(app.screen == Screen::Settings);
    }

    #[test]
    fn settings_scroll_by_category() {
        let mut app = app(std::path::Path::new("data"));
        app.open(Screen::Settings);
        let start = screen(&mut app);
        for _ in 0..20 {
            app.key(KeyCode::Down);
        }
        let text = screen(&mut app);
        for (category, _) in SETTINGS {
            let shown = start.contains(category) || text.contains(category);
            assert!(shown, "{start}{text}");
        }
        assert!(start.contains(">   Presets"), "{start}");
        assert!(text.contains(">   Look for updates"), "{text}");
        app.key(KeyCode::Up);
        assert!(screen(&mut app).contains(">   Skip setup"));
    }

    #[test]
    fn typing_q_in_a_name_does_not_quit() {
        let mut app = app(std::path::Path::new("data"));
        app.open(Screen::Snapshots);
        app.key(KeyCode::Char('n'));
        app.key(KeyCode::Char('q'));
        assert!(!app.quit);
        assert!(matches!(&app.dialog, Some(Dialog::SnapshotName(name)) if name == "q"));
    }
}
