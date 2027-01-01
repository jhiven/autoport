//! `autoport watch`: a live view of the forwarded ports in the terminal.

use std::{
    io::{self, stdout},
    panic,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use ratatui::{
    Frame,
    crossterm::{
        event::{
            self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind,
            KeyModifiers, MouseButton, MouseEventKind,
        },
        execute,
    },
    layout::{Constraint, Layout, Position, Rect},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph},
};
use thiserror::Error;

use crate::{
    paths::Paths,
    status::{self, Connection, Port, Status, StatusError},
};

/// How often the list is read again.
const REFRESH: Duration = Duration::from_millis(250);
const COLUMNS: [Constraint; 3] = [
    Constraint::Length(8),
    Constraint::Length(24),
    Constraint::Min(22),
];

#[derive(Debug, Error)]
pub(crate) enum WatchError {
    #[error("could not use the terminal")]
    Terminal(#[from] io::Error),
    #[error(transparent)]
    Status(#[from] StatusError),
}

/// Shows the ports until the owner quits.
pub(crate) fn run(paths: &Paths) -> Result<(), WatchError> {
    let mut screen = Screen::new(status::read(paths)?);
    let mut terminal = ratatui::try_init()?;
    release_mouse_on_panic();
    // The terminal reports clicks to us, so they also work where it does not recognise links,
    // such as inside tmux.
    let result = execute!(stdout(), EnableMouseCapture)
        .map_err(WatchError::from)
        .and_then(|()| {
            loop {
                terminal.draw(|frame| screen.draw(frame))?;
                if event::poll(REFRESH)? {
                    match screen.handle(&event::read()?) {
                        Some(Action::Quit) => return Ok(()),
                        Some(Action::Open(url)) => screen.message = open(&url),
                        None => {}
                    }
                }
                screen.update(status::read(paths)?);
            }
        });
    // Nothing more can be done if the terminal is already gone.
    let _ = execute!(stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

/// Without this, a shell would show every mouse movement as text after a crash.
fn release_mouse_on_panic() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture);
        previous(info);
    }));
}

/// Opens an address in the default browser. Returns what to tell the owner.
fn open(url: &str) -> String {
    let browser = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match browser {
        Ok(mut browser) => {
            thread::spawn(move || browser.wait());
            format!("Opened {url}")
        }
        Err(error) => format!("Could not run xdg-open: {error}"),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Open(String),
    Quit,
}

/// What is shown, and where.
struct Screen {
    /// `None` if autoport is not running.
    status: Option<Status>,
    /// The selected server port. It stays selected when other ports come and go.
    selected: Option<u16>,
    /// The index of the first port that is shown.
    first: usize,
    message: String,
    /// Where the rows and their addresses were last drawn, to find what was clicked.
    rows: Vec<Row>,
}

struct Row {
    server: u16,
    area: Rect,
    link: Rect,
    url: String,
}

impl Screen {
    fn new(status: Option<Status>) -> Self {
        let mut screen = Self {
            status: None,
            selected: None,
            first: 0,
            message: String::new(),
            rows: Vec::new(),
        };
        screen.update(status);
        screen
    }

    fn ports(&self) -> &[Port] {
        self.status.as_ref().map_or(&[], |status| &status.ports)
    }

    fn selected_index(&self) -> Option<usize> {
        self.ports()
            .iter()
            .position(|port| Some(port.server) == self.selected)
    }

    fn update(&mut self, status: Option<Status>) {
        let index = self.selected_index().unwrap_or(0);
        self.status = status;
        if self.selected_index().is_none() {
            self.select(index);
        }
    }

    /// Selects by position, or the last port if there are fewer.
    fn select(&mut self, index: usize) {
        let ports = self.ports();
        let port = ports.get(index).or(ports.last());
        self.selected = port.map(|port| port.server);
    }

    fn handle(&mut self, event: &Event) -> Option<Action> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                let control = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Char('c') if control => return Some(Action::Quit),
                    KeyCode::Char('q') | KeyCode::Esc => return Some(Action::Quit),
                    KeyCode::Down | KeyCode::Char('j') => self.move_down(),
                    KeyCode::Up | KeyCode::Char('k') => self.move_up(),
                    KeyCode::Enter => {
                        let port = self.ports().get(self.selected_index()?)?;
                        return Some(Action::Open(port.url()));
                    }
                    _ => {}
                }
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollDown => self.move_down(),
                MouseEventKind::ScrollUp => self.move_up(),
                MouseEventKind::Down(MouseButton::Left) => {
                    let position = Position::new(mouse.column, mouse.row);
                    let row = self.rows.iter().find(|row| row.area.contains(position))?;
                    self.selected = Some(row.server);
                    if row.link.contains(position) {
                        return Some(Action::Open(row.url.clone()));
                    }
                }
                _ => {}
            },
            _ => {}
        }
        None
    }

    fn move_down(&mut self) {
        self.select(self.selected_index().map_or(0, |index| index + 1));
    }

    fn move_up(&mut self) {
        self.select(
            self.selected_index()
                .map_or(0, |index| index.saturating_sub(1)),
        );
    }

    fn draw(&mut self, frame: &mut Frame) {
        let (color, state, detail) = match self.status.as_ref().map(|status| &status.connection) {
            Some(Connection::Connected) => (Style::new().green(), "Connected", ""),
            Some(Connection::Connecting) => (Style::new().yellow(), "Connecting", ""),
            Some(Connection::Lost(reason)) => (Style::new().red(), "Reconnecting", reason.as_str()),
            None => (Style::new().red(), "Not running", ""),
        };
        let state = Line::from(vec![Span::styled(format!(" ● {state} "), color)]);
        let keys = Line::from(" ↑↓ select   ⏎ or click open   q quit ".dark_gray());
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().dark_gray())
            .title_top(" autoport ".bold())
            .title_top(state.right_aligned())
            .title_bottom(keys);
        let inner = block.inner(frame.area());
        frame.render_widget(block, frame.area());

        let [header, list, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(inner);
        let footer_text = if detail.is_empty() {
            Span::from(self.message.as_str()).dark_gray()
        } else {
            Span::from(detail).red()
        };
        frame.render_widget(Line::from(vec![" ".into(), footer_text]), footer);
        self.draw_ports(frame, header, list);
    }

    fn draw_ports(&mut self, frame: &mut Frame, header: Rect, list: Rect) {
        self.rows.clear();
        let ports = self.status.as_ref().map_or(&[][..], |status| &status.ports);
        if ports.is_empty() {
            let hint = match self.status.as_ref().map(|status| &status.connection) {
                None => "Start autoport with: autoport install",
                Some(Connection::Connected) => "Start a development server, and it appears here",
                Some(_) => "",
            };
            let [middle] = Layout::vertical([Constraint::Length(1)])
                .flex(ratatui::layout::Flex::Center)
                .areas(list);
            frame.render_widget(Paragraph::new(hint.dark_gray()).centered(), middle);
            return;
        }

        for (area, title) in columns(header)
            .into_iter()
            .zip(["PORT", "PROGRAM", "ADDRESS"])
        {
            frame.render_widget(title.dark_gray(), area);
        }

        // Scroll only as far as needed to show the selected port.
        let height = usize::from(list.height).max(1);
        let selected = ports
            .iter()
            .position(|port| Some(port.server) == self.selected)
            .unwrap_or(0);
        self.first = self
            .first
            .min(ports.len().saturating_sub(height))
            .clamp((selected + 1).saturating_sub(height), selected);

        for (port, area) in ports.iter().skip(self.first).zip(list.rows()) {
            let is_selected = Some(port.server) == self.selected;
            if is_selected {
                frame.render_widget(Span::from("▌").cyan(), area);
            }
            let [number, program, address] = columns(area);
            let url = port.url();
            let width = u16::try_from(url.len()).unwrap_or(u16::MAX);
            let link = Rect {
                width: width.min(address.width),
                ..address
            };
            let name = port.program.as_deref().unwrap_or("-");
            let style = if is_selected {
                Style::new().bold()
            } else {
                Style::new()
            };
            frame.render_widget(Span::styled(port.server.to_string(), style), number);
            frame.render_widget(Span::styled(name, style), program);
            let mut text = vec![Span::styled(url.as_str(), style.cyan().underlined())];
            if port.local != port.server {
                text.push("  moved".yellow());
            }
            frame.render_widget(Line::from(text), address);
            self.rows.push(Row {
                server: port.server,
                area,
                link,
                url,
            });
        }
    }
}

/// Splits a row, after a margin for the selection mark.
fn columns(row: Rect) -> [Rect; 3] {
    let [_, row] = Layout::horizontal([Constraint::Length(2), Constraint::Min(0)]).areas(row);
    Layout::horizontal(COLUMNS).spacing(1).areas(row)
}

#[cfg(test)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "helpers return what the screen takes and returns"
)]
mod tests {
    use ratatui::{
        Terminal,
        backend::TestBackend,
        crossterm::event::{KeyEvent, MouseEvent},
    };

    use super::*;

    fn status(connection: Connection, ports: &[(u16, u16)]) -> Option<Status> {
        let ports = ports.iter().map(|&(server, local)| Port {
            server,
            local,
            program: Some("node".into()),
        });
        Some(Status {
            connection,
            ports: ports.collect(),
        })
    }

    fn connected(ports: &[(u16, u16)]) -> Option<Status> {
        status(Connection::Connected, ports)
    }

    fn draw(screen: &mut Screen, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(70, height)).unwrap();
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(70)
            .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
            .collect()
    }

    fn press(screen: &mut Screen, code: KeyCode) -> Option<Action> {
        screen.handle(&Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    fn click(screen: &mut Screen, column: u16, row: u16) -> Option<Action> {
        screen.handle(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }))
    }

    fn open(port: u16) -> Option<Action> {
        Some(Action::Open(format!("http://localhost:{port}")))
    }

    #[test]
    fn shows_ports_and_the_connection() {
        let mut screen = Screen::new(connected(&[(5173, 5173), (8080, 18080)]));
        let lines = draw(&mut screen, 7);
        assert!(lines[0].contains("● Connected"), "{lines:#?}");
        assert!(lines[2].contains("5173") && lines[2].contains("http://localhost:5173 "));
        assert!(lines[3].contains("http://localhost:18080  moved"));
    }

    #[test]
    fn a_click_opens_exactly_the_address() {
        let mut screen = Screen::new(connected(&[(5173, 5173), (8080, 18080)]));
        let lines = draw(&mut screen, 7);
        let before = lines[3].split("http").next().unwrap();
        let start = u16::try_from(before.chars().count()).unwrap();
        let end = start + u16::try_from("http://localhost:18080".len()).unwrap();

        assert_eq!(click(&mut screen, start, 3), open(18080));
        assert_eq!(click(&mut screen, end - 1, 3), open(18080));
        // Elsewhere in the row, a click only selects.
        assert_eq!(click(&mut screen, end, 2), None);
        assert_eq!(screen.selected, Some(5173));
        assert_eq!(click(&mut screen, start, 1), None);
    }

    #[test]
    fn the_selection_follows_its_port() {
        let mut screen = Screen::new(connected(&[(3000, 3000), (5173, 5173)]));
        press(&mut screen, KeyCode::Down);
        assert_eq!(press(&mut screen, KeyCode::Enter), open(5173));

        screen.update(connected(&[(2000, 2000), (3000, 3000), (5173, 5173)]));
        assert_eq!(press(&mut screen, KeyCode::Enter), open(5173));

        screen.update(connected(&[(2000, 2000), (3000, 3000)]));
        assert_eq!(press(&mut screen, KeyCode::Enter), open(3000));
        press(&mut screen, KeyCode::Up);
        press(&mut screen, KeyCode::Up);
        assert_eq!(press(&mut screen, KeyCode::Enter), open(2000));
    }

    #[test]
    fn scrolls_to_the_selected_port() {
        let ports: Vec<_> = (3000..3020).map(|port| (port, port)).collect();
        let mut screen = Screen::new(connected(&ports));
        for _ in 0..30 {
            press(&mut screen, KeyCode::Down);
        }
        let lines = draw(&mut screen, 9);
        assert!(lines[6].contains("3019"), "{lines:#?}");
        // The selection moves inside the list before the list moves.
        press(&mut screen, KeyCode::Up);
        assert_eq!(draw(&mut screen, 9)[6], lines[6].replace('▌', " "));
    }

    #[test]
    fn survives_any_state_and_size() {
        let states = [
            None,
            connected(&[]),
            status(Connection::Connecting, &[]),
            status(Connection::Lost("no network".into()), &[(5173, 5173)]),
        ];
        let mut screen = Screen::new(None);
        assert_eq!(press(&mut screen, KeyCode::Enter), None);
        for state in states {
            screen.update(state);
            for (width, height) in [(0, 0), (1, 1), (5, 3), (30, 4), (200, 50)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| screen.draw(frame)).unwrap();
            }
        }
        assert!(draw(&mut screen, 7)[5].contains("no network"));
        screen.update(None);
        assert!(draw(&mut screen, 7).join("").contains("autoport install"));
    }
}
