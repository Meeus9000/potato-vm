//! The panel next to the menu that shows what the VM uses of this PC.

use std::{collections::VecDeque, sync::LazyLock, time::Duration};

use potato_core::{
    modern_terminal,
    stats::{Load, Stats},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    symbols::bar,
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph, RenderDirection, Sparkline, SparklineBar},
};

/// The menu needs this much beside the panel, and the panel needs as much.
const MENU_WIDTH: u16 = 38;
/// Wider than most terminals, with one measurement for each column.
const HISTORY: usize = 400;
/// A disk that does almost nothing must not fill its graph.
const LEAST_SPEED: u64 = 10 << 20;
/// Block characters divide each row into this many steps.
const STEPS: u64 = 8;
const READ: Color = Color::Cyan;
const WRITE: Color = Color::Magenta;
const MEMORY: Color = Color::LightBlue;

#[derive(Default)]
pub struct Live {
    now: Stats,
    /// The newest measurement comes first.
    history: VecDeque<Load>,
}

/// Splits the area into one for the menu and one for the panel, if both fit.
pub fn areas(area: Rect) -> (Rect, Option<Rect>) {
    if area.width < 2 * MENU_WIDTH || area.height < 12 {
        return (area, None);
    }
    let [menu, live] =
        Layout::horizontal([Constraint::Length(MENU_WIDTH), Constraint::Min(0)]).areas(area);
    (menu, Some(live))
}

impl Live {
    pub fn add(&mut self, stats: Stats) {
        match &stats.load {
            Some(load) => {
                self.history.push_front(load.clone());
                self.history.truncate(HISTORY);
            }
            None => self.history.clear(),
        }
        self.now = stats;
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        let mut block = Block::bordered()
            .title(" Live ".bold())
            .title_bottom(self.disk_line().right_aligned());
        if let Some(load) = &self.now.load {
            block = block
                .border_type(BorderType::Rounded)
                .border_style(Color::Green)
                .title(Line::from(format!(" on for {} ", duration(load.uptime))).right_aligned());
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [inner] = Layout::horizontal([Constraint::Min(0)])
            .horizontal_margin(1)
            .areas(inner);
        match &self.now.load {
            Some(load) => self.draw_load(frame, inner, load),
            None => {
                let text = vec![
                    Line::from("macOS is off").bold(),
                    Line::from("Start it to see what it uses").dim(),
                ];
                let middle = inner.centered_vertically(Constraint::Length(2));
                frame.render_widget(Paragraph::new(text).centered(), middle);
            }
        }
    }

    fn draw_load(&self, frame: &mut Frame, area: Rect, load: &Load) {
        let [cpu, cpu_graph, _, memory, bar, _, disk, disk_graph] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(3),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Fill(2),
        ])
        .areas(area);

        let percent = load.cpu.round() as u64;
        let value = Span::from(format!("{percent}%")).fg(heat(load.cpu)).bold();
        draw_title(frame, cpu, "CPU".into(), Line::from(value));
        let bars = self
            .history
            .iter()
            .map(|load| (load.cpu.round() as u64, heat(load.cpu)));
        draw_graph(frame, cpu_graph, bars, 100);

        let value = Line::from(vec![
            Span::from(gb(load.memory)).fg(MEMORY).bold(),
            Span::from(format!(" of {}", gb(load.pc_memory))).dim(),
        ]);
        draw_title(frame, memory, "Memory".into(), value);
        let full = load.memory as f64 / load.pc_memory.max(1) as f64;
        frame.render_widget(filled(full, bar.width), bar);

        let halves = Layout::horizontal([Constraint::Fill(1); 2]).spacing(2);
        let titles: [Rect; 2] = halves.areas(disk);
        let graphs: [Rect; 2] = halves.areas(disk_graph);
        self.draw_speed(frame, [titles[0], graphs[0]], "Read", READ, |load| {
            load.read
        });
        self.draw_speed(frame, [titles[1], graphs[1]], "Write", WRITE, |load| {
            load.written
        });
    }

    fn draw_speed(
        &self,
        frame: &mut Frame,
        [title, area]: [Rect; 2],
        name: &'static str,
        color: Color,
        speed: fn(&Load) -> u64,
    ) {
        // Only what the graph shows decides how high it goes.
        let shown = self.history.iter().take(area.width.into()).map(speed);
        let now = shown.clone().next().unwrap_or(0);
        let highest = shown.clone().max().unwrap_or(0).max(LEAST_SPEED);
        let value = Span::from(rate(now)).fg(color).bold();
        draw_title(frame, title, name.into(), Line::from(value));
        draw_graph(frame, area, shown.map(|speed| (speed, color)), highest);
    }

    fn disk_line(&self) -> Line<'static> {
        if self.now.disk == 0 {
            return Line::default();
        }
        let mut text = format!(" Disk {}", gb(self.now.disk));
        if let Some(free) = self.now.free_gb {
            text += &format!(", {free} GB free");
        }
        Line::from(text + " ").gray()
    }
}

fn draw_title(frame: &mut Frame, area: Rect, name: Span<'static>, value: Line<'static>) {
    frame.render_widget(Line::from(name.bold()), area);
    frame.render_widget(value.right_aligned(), area);
}

/// The first bar is at the right edge.
fn draw_graph(frame: &mut Frame, area: Rect, bars: impl Iterator<Item = (u64, Color)>, max: u64) {
    static SMOOTH: LazyLock<bool> = LazyLock::new(modern_terminal);
    let highest = u64::from(area.height.max(1)) * STEPS;
    let bars = bars.map(|(value, color)| {
        SparklineBar::from(steps(value, max, highest, *SMOOTH)).style(Style::from(color))
    });
    let graph = Sparkline::default()
        .data(bars)
        .max(highest)
        .direction(RenderDirection::RightToLeft);
    // The older console can only draw half and full blocks.
    let graph = if *SMOOTH {
        graph
    } else {
        graph.bar_set(bar::Set {
            one_eighth: "_",
            ..bar::NINE_LEVELS
        })
    };
    frame.render_widget(graph, area);
}

/// The height of a bar. The lowest step always shows, as a base line.
fn steps(value: u64, max: u64, highest: u64, smooth: bool) -> u64 {
    let least = if smooth { 1 } else { STEPS / 2 };
    let part = value.min(max) as f64 / max.max(1) as f64;
    let steps = (part * (highest / least) as f64).round() as u64 * least;
    steps.max(1)
}

fn filled(part: f64, width: u16) -> Line<'static> {
    let full = (part.clamp(0.0, 1.0) * f64::from(width)).round() as usize;
    Line::from(vec![
        Span::from("█".repeat(full)).fg(MEMORY),
        Span::from("░".repeat(usize::from(width) - full)).dark_gray(),
    ])
}

/// Green, then yellow, then red.
fn heat(percent: f64) -> Color {
    match percent {
        ..50.0 => Color::Green,
        ..80.0 => Color::Yellow,
        _ => Color::Red,
    }
}

fn gb(bytes: u64) -> String {
    let gb = format!("{:.1}", bytes as f64 / f64::from(1 << 30));
    format!("{} GB", gb.strip_suffix(".0").unwrap_or(&gb))
}

fn rate(bytes: u64) -> String {
    let mb = bytes as f64 / f64::from(1 << 20);
    match mb {
        ..1.0 => format!("{} KB/s", bytes >> 10),
        ..100.0 => format!("{mb:.1} MB/s"),
        _ => format!("{mb:.0} MB/s"),
    }
}

fn duration(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (0, 0) => format!("{} s", time.as_secs()),
        (0, minutes) => format!("{minutes} min"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn screen(live: &Live, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| live.draw(frame, frame.area()))
            .unwrap();
        terminal.backend().to_string()
    }

    fn stats(cpu: f64) -> Stats {
        Stats {
            load: Some(Load {
                cpu,
                memory: 10 << 30,
                pc_memory: 16 << 30,
                read: 12 << 20,
                written: 300 << 10,
                uptime: Duration::from_secs(3 * 3600 + 5 * 60),
            }),
            disk: 24 << 30,
            free_gb: Some(150),
        }
    }

    #[test]
    fn shows_what_macos_uses() {
        let mut live = Live::default();
        assert!(screen(&live, 42, 16).contains("macOS is off"));
        for cpu in [3.0, 40.0, 95.4] {
            live.add(stats(cpu));
        }
        let text = screen(&live, 42, 16);
        for part in [
            "95%",
            "10 GB of 16 GB",
            "12.0 MB/s",
            "300 KB/s",
            "on for 3 h 5 min",
            "Disk 24 GB, 150 GB free",
        ] {
            assert!(text.contains(part), "{part} is missing in {text}");
        }
        // The newest measurement is at the right edge.
        let row = text.lines().find(|line| line.contains('█')).unwrap();
        assert!(row.trim_matches('"').ends_with("█ │"), "{text}");

        live.add(Stats::default());
        assert!(live.history.is_empty());
        assert!(screen(&live, 42, 16).contains("macOS is off"));
    }

    #[test]
    fn draws_in_any_size() {
        let mut live = Live::default();
        for cpu in 0..500 {
            live.add(stats(f64::from(cpu % 101)));
        }
        assert_eq!(live.history.len(), HISTORY);
        for (width, height) in [(1, 1), (5, 3), (20, 8), (400, 100)] {
            screen(&live, width, height);
        }
        assert!(areas(Rect::new(0, 0, 70, 20)).1.is_none());
        assert_eq!(areas(Rect::new(0, 0, 80, 16)).1.unwrap().width, 42);
    }

    #[test]
    fn bars_fit_the_terminal() {
        assert_eq!(steps(0, 100, 80, true), 1);
        assert_eq!(steps(33, 100, 80, true), 26);
        assert_eq!(steps(500, 100, 80, true), 80);
        // The older console gets the base line, and halves of rows.
        for value in 0..=100 {
            let steps = steps(value, 100, 80, false);
            assert!(steps == 1 || steps.is_multiple_of(4), "{value}: {steps}");
        }
        assert_eq!(steps(33, 100, 80, false), 28);
    }

    #[test]
    fn numbers_are_short() {
        assert_eq!(rate(0), "0 KB/s");
        assert_eq!(rate(250 << 20), "250 MB/s");
        assert_eq!(gb(24_955_000_000), "23.2 GB");
        assert_eq!(duration(Duration::from_secs(59)), "59 s");
        assert_eq!(duration(Duration::from_secs(120)), "2 min");
    }
}
