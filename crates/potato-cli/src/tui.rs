//! The interactive menu.

use std::{
    io,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

use anyhow::Result;
use potato_core::{
    Status, Vm,
    check::{self, Check, Level},
    config::{Config, MAX_DISPLAYS, MIN_MEMORY_MB, RESOLUTIONS},
    graphics::{BASIC, REIMS_VGPU},
    install, sharing,
    snapshot::{self, Snapshot},
    uninstall, wipe,
};
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Clear, List, ListState, Paragraph, Wrap},
};

const MENU: [&str; 9] = [
    "Start",
    "Shut down",
    "Force stop",
    "Full screen",
    "Snapshots",
    "Settings",
    "Install, wipe or uninstall",
    "Check setup",
    "View log",
];
/// The settings screen, by category.
const SETTINGS: [(&str, &[Setting]); 6] = [
    (
        "Performance",
        &[Setting::Memory, Setting::Cores, Setting::Graphics],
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
    ("Sound", &[Setting::Sound, Setting::Microphone]),
    ("New macOS", &[Setting::SkipSetup]),
];
const UNINSTALL_ALL: &str = "Uninstall macOS and Potato VM";
const MEMORY_STEP: u32 = 1024;
const SAVED: &str = "Saved. Changes apply the next time the VM starts.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Setting {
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
    Sound,
    Microphone,
    SkipSetup,
}

impl Setting {
    /// All settings, in the order of the screen.
    fn all() -> impl Iterator<Item = Self> {
        SETTINGS
            .iter()
            .flat_map(|(_, settings)| settings.iter().copied())
    }

    fn line(self, config: &Config) -> String {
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
        };
        format!("{name:<22} < {value} >  {hint}")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Menu,
    Snapshots,
    Settings,
    MacOs,
    Checks,
    Log,
}

/// Work that can take a while, so it runs on its own thread.
#[derive(Clone)]
enum Task {
    Start,
    ShutDown,
    ForceStop,
    FullScreen,
    Install,
    Wipe,
    Uninstall,
    UninstallAll,
    ListSnapshots,
    CreateSnapshot(String),
    RestoreSnapshot(String),
    DeleteSnapshot(String),
    Check,
}

enum Update {
    Status(Result<Status, String>),
    Snapshots(Vec<Snapshot>),
    Checks(Vec<Check>),
    /// What a long task does now.
    Progress(String),
    /// Potato VM is gone, with a message to show after the menu closes.
    Uninstalled(String),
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
    snapshots: Vec<Snapshot>,
    checks: Vec<Check>,
    log: String,
    dialog: Option<Dialog>,
    message: Result<String, String>,
    busy: bool,
    quit: bool,
    /// What to print after the menu closes.
    farewell: Option<String>,
    sender: Sender<Update>,
}

pub fn run(vm: Vm) -> io::Result<()> {
    let (sender, receiver) = mpsc::channel();
    watch_status(vm.clone(), sender.clone());
    let mut app = App::new(vm, sender);
    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal, &receiver);
    ratatui::restore();
    if let Some(text) = app.farewell {
        println!("{text}");
    }
    result
}

fn watch_status(vm: Vm, sender: Sender<Update>) {
    thread::spawn(move || {
        loop {
            let status = vm.status().map_err(|error| format!("{error:#}"));
            if sender.send(Update::Status(status)).is_err() {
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
            snapshots: Vec::new(),
            checks: Vec::new(),
            log: String::new(),
            dialog: None,
            message: Ok(String::new()),
            busy: false,
            quit: false,
            farewell: None,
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
            terminal.draw(|frame| self.draw(frame))?;
            if event::poll(Duration::from_millis(100))?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.quit = true;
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
                if status != self.status && !self.busy {
                    self.message = Ok(String::new());
                }
                self.status = status;
            }
            Update::Snapshots(snapshots) => {
                self.snapshots = snapshots;
                if self.screen == Screen::Snapshots {
                    self.selected.select(Some(0));
                }
            }
            Update::Checks(checks) => self.checks = checks,
            Update::Progress(text) => self.message = Ok(text),
            Update::Uninstalled(text) => {
                self.farewell = Some(text);
                self.quit = true;
            }
            Update::Done(message) => {
                self.busy = false;
                self.message = message;
            }
        }
    }

    fn spawn(&mut self, task: Task) {
        if self.busy {
            return;
        }
        self.busy = true;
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
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc if self.screen == Screen::Menu => self.quit = true,
            KeyCode::Esc => self.open(Screen::Menu),
            KeyCode::Up | KeyCode::Char('k') => self.selected.select_previous(),
            KeyCode::Down | KeyCode::Char('j') => self.selected.select_next(),
            _ => match self.screen {
                Screen::Menu if key == KeyCode::Enter => self.choose(),
                Screen::Snapshots => self.snapshot_key(key),
                Screen::Settings => self.settings_key(key),
                Screen::MacOs if key == KeyCode::Enter => self.choose_macos(),
                _ => {}
            },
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
            Some(1) => self.spawn(Task::ShutDown),
            Some(2) => {
                self.dialog = Some(Dialog::Confirm {
                    question: "Turn the VM off now? Unsaved work is lost.".into(),
                    task: Task::ForceStop,
                });
            }
            Some(3) => self.spawn(Task::FullScreen),
            Some(4) => {
                self.open(Screen::Snapshots);
                self.snapshots.clear();
                self.spawn(Task::ListSnapshots);
            }
            Some(5) => self.open(Screen::Settings),
            Some(6) => self.open(Screen::MacOs),
            Some(7) => {
                self.open(Screen::Checks);
                self.checks.clear();
                self.spawn(Task::Check);
            }
            Some(8) => {
                self.open(Screen::Log);
                self.log = self.vm.log_tail(200);
            }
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

    fn settings_key(&mut self, key: KeyCode) {
        let increase = match key {
            KeyCode::Left => false,
            KeyCode::Right => true,
            _ => return,
        };
        let Some(setting) = Setting::all().nth(self.selected.selected().unwrap_or(0)) else {
            return;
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
            Setting::FullScreen => config.full_screen = !config.full_screen,
            Setting::CleanStart => config.clean_start = !config.clean_start,
            Setting::Network => config.private_network = !config.private_network,
            Setting::SharedFolder => config.shared_folder = !config.shared_folder,
            Setting::SharedClipboard => config.shared_clipboard = !config.shared_clipboard,
            Setting::Sound => config.sound = !config.sound,
            Setting::Microphone => config.microphone = !config.microphone,
            Setting::SkipSetup => config.skip_setup = !config.skip_setup,
        }
        self.message = match config.save(&self.vm.home) {
            Ok(()) => {
                self.vm.config = config;
                Ok(self.saved(setting))
            }
            Err(error) => Err(format!("{error:#}")),
        };
    }

    /// What to know after a setting changed.
    fn saved(&self, setting: Setting) -> String {
        let config = &self.vm.config;
        let on = match setting {
            Setting::SharedFolder => config.shared_folder,
            Setting::SharedClipboard => config.shared_clipboard,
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
            Screen::Menu => self.draw_list(frame, body, "Menu", MENU.map(Line::from).into()),
            Screen::Snapshots => {
                let items = self
                    .snapshots
                    .iter()
                    .map(|snapshot| Line::from(snapshot.name.clone()))
                    .collect();
                self.draw_list(frame, body, "Snapshots", items);
            }
            Screen::Settings => self.draw_settings(frame, body),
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
            Screen::Snapshots => "↑↓ move   N new   R restore   D delete   Esc back",
            Screen::Settings => "↑↓ move   ←→ change   Esc back",
            Screen::MacOs => "↑↓ move   Enter select   Esc back",
            Screen::Checks | Screen::Log => "Esc back",
        };
        frame.render_widget(Line::from(keys).dim(), help);
        self.draw_dialog(frame);
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let (color, status) = match &self.status {
            Ok(Status::Running) => (Color::Green, "Running".to_owned()),
            Ok(Status::Stopped) => (Color::DarkGray, "Stopped".to_owned()),
            Ok(other) => (Color::Yellow, other.to_string()),
            Err(_) => (Color::Red, "Not responding".to_owned()),
        };
        let config = &self.vm.config;
        let lines = vec![
            Line::from(vec![Span::from("● ").fg(color), Span::from(status)]),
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
        Task::ShutDown => {
            vm.shut_down()?;
            return Ok("Asked macOS to shut down. Apps may ask you to save first.".into());
        }
        Task::ForceStop => {
            vm.force_stop()?;
            return Ok("The VM is off.".into());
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
    fn force_stop_asks_first() {
        let mut app = app(std::path::Path::new("data"));
        app.selected.select(Some(2));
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
            app.selected.select(Some(6));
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
    fn uninstalling_everything_closes_the_menu() {
        let mut app = app(std::path::Path::new("data"));
        app.busy = true;
        app.apply(Update::Done(Err("it is in use".into())));
        assert!(!app.quit && screen(&mut app).contains("it is in use"));
        app.apply(Update::Uninstalled("Gone.".into()));
        assert!(app.quit && app.farewell.as_deref() == Some("Gone."));
    }

    #[test]
    fn settings_are_saved_and_limited() {
        let dir = std::env::temp_dir().join(format!("potato-tui-{}", std::process::id()));
        let mut app = app(&dir);
        app.open(Screen::Settings);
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
                    config.skip_setup
                ),
                (on, !on, !on, on, on, !on, on, on)
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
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
        assert!(start.contains(">   Memory"), "{start}");
        assert!(text.contains(">   Skip setup"), "{text}");
        app.key(KeyCode::Up);
        assert!(screen(&mut app).contains(">   Microphone"));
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
