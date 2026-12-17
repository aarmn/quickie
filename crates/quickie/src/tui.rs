//! Interactive terminal UI (ratatui).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use quickie_core::{Payload, human_size};
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{
    self, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, Gauge, List, ListItem, ListState, Paragraph, Wrap,
};
use tokio::sync::mpsc;

use crate::backend::{Backend, Command};
use crate::model::{Hint, Model, TransferKey, TransferState, describe_payload};
use crate::settings::Settings;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Devices,
    Queue,
    Transfers,
}

enum Item {
    Path(PathBuf),
    Text(String),
}

impl Item {
    fn label(&self) -> String {
        match self {
            Item::Path(p) => {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.display().to_string());
                if p.is_dir() {
                    format!("📁 {name}/")
                } else {
                    let size = std::fs::metadata(p)
                        .map(|m| human_size(m.len()))
                        .unwrap_or_default();
                    format!("📄 {name}  {size}")
                }
            }
            Item::Text(t) => format!("📝 {}", describe_payload(&Payload::Text(t.clone()))),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Path,
    Text,
    /// Send to IP:port (same as `quickie send --addr`).
    Address,
    Name,
    Folder,
    Port,
}

impl InputKind {
    fn prompt(self) -> &'static str {
        match self {
            InputKind::Path => "Path: ",
            InputKind::Text => "Text or link: ",
            InputKind::Address => "Send to IP:port: ",
            InputKind::Name => "Device name: ",
            InputKind::Folder => "Download folder: ",
            InputKind::Port => "Receive port (0 = any): ",
        }
    }
}

struct App {
    model: Model,
    backend: Backend,
    settings: Settings,
    queue: Vec<Item>,
    focus: Focus,
    devices: ListState,
    queue_state: ListState,
    transfers: ListState,
    input: Option<(InputKind, String)>,
    flash: Option<String>,
    show_settings: bool,
    quit: bool,
}

pub async fn run(settings: Settings, paths: Vec<PathBuf>) -> Result<()> {
    let (backend, mut events) = Backend::start(&tokio::runtime::Handle::current(), &settings);
    if settings.receive_on_start {
        backend.command(Command::SetReceiving(true));
    }
    let mut app = App {
        model: Model::default(),
        backend,
        settings,
        queue: paths.into_iter().map(Item::Path).collect(),
        focus: Focus::Devices,
        devices: ListState::default(),
        queue_state: ListState::default(),
        transfers: ListState::default(),
        input: None,
        flash: None,
        show_settings: false,
        quit: false,
    };

    // Terminal input is blocking; read it on a dedicated thread.
    let (key_tx, mut keys) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        loop {
            match event::poll(Duration::from_millis(200)) {
                Ok(true) => match event::read() {
                    Ok(ev) => {
                        if key_tx.send(ev).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                },
                Ok(false) => {
                    if key_tx.is_closed() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, &mut events, &mut keys).await;
    ratatui::restore();
    result
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    events: &mut mpsc::UnboundedReceiver<crate::backend::Event>,
    keys: &mut mpsc::UnboundedReceiver<TermEvent>,
) -> Result<()> {
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    while !app.quit {
        terminal.draw(|f| draw(f, app))?;
        tokio::select! {
            Some(ev) = events.recv() => {
                if let Some(hint) = app.model.apply(ev) {
                    app.on_hint(hint);
                }
            }
            Some(ev) = keys.recv() => {
                if let TermEvent::Key(k) = ev && k.kind != KeyEventKind::Release {
                    app.on_key(k);
                }
            }
            _ = tick.tick() => {}
        }
    }
    Ok(())
}

impl App {
    fn on_hint(&mut self, hint: Hint) {
        match hint {
            Hint::Incoming(_) => {}
            Hint::AutoAccepted(req) => {
                self.flash = Some(format!(
                    "Auto-accepted {} from {}",
                    req.summary(),
                    req.sender
                ))
            }
            Hint::Received(key) => {
                if let Some(t) = self.model.transfer(key) {
                    self.flash = Some(match &t.text {
                        Some(text) => format!("Received from {}: {}", t.peer, text.content),
                        None => format!("Received from {}: {}", t.peer, t.status_line()),
                    });
                }
            }
            Hint::SendDone { peer, error } => {
                self.flash = Some(match error {
                    None => format!("✔ Sent to {peer}"),
                    Some(e) => format!("✘ {peer}: {e}"),
                });
            }
        }
    }

    fn on_key(&mut self, k: KeyEvent) {
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        // Text entry captures everything.
        if let Some((_, buf)) = &mut self.input {
            match k.code {
                KeyCode::Esc => self.input = None,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Enter => {
                    let (kind, buf) = self.input.take().expect("checked");
                    self.submit_input(kind, buf);
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            }
            return;
        }
        if self.show_settings {
            self.on_settings_key(k);
            return;
        }
        // A pending incoming request takes priority.
        if let Some(req) = self.model.pending.front().cloned() {
            match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    req.accept();
                    self.model.take_pending(req.id);
                    return;
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    req.reject();
                    self.model.take_pending(req.id);
                    if let Some(t) = self.model.transfer_mut(TransferKey::In(req.id)) {
                        t.state = TransferState::Failed("Declined".into());
                    }
                    return;
                }
                _ => return,
            }
        }
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Devices => Focus::Queue,
                    Focus::Queue => Focus::Transfers,
                    Focus::Transfers => Focus::Devices,
                }
            }
            KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Devices => Focus::Transfers,
                    Focus::Queue => Focus::Devices,
                    Focus::Transfers => Focus::Queue,
                }
            }
            KeyCode::Char('r') => {
                self.backend
                    .command(Command::SetReceiving(!self.model.receiving));
            }
            KeyCode::Char('s') => self.backend.command(Command::Rescan),
            KeyCode::Char('a') => self.input = Some((InputKind::Path, String::new())),
            KeyCode::Char('t') => self.input = Some((InputKind::Text, String::new())),
            KeyCode::Char('C') => self.model.clear_finished(),
            KeyCode::Char('p') => self.show_settings = true,
            KeyCode::Char('A') => self.input = Some((InputKind::Address, String::new())),
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1),
            KeyCode::Enter if self.focus == Focus::Devices => self.send_selected(),
            KeyCode::Char('d') | KeyCode::Delete if self.focus == Focus::Queue => {
                if let Some(i) = self.queue_state.selected()
                    && i < self.queue.len()
                {
                    self.queue.remove(i);
                }
            }
            KeyCode::Char('c') if self.focus == Focus::Queue => self.queue.clear(),
            KeyCode::Char('x') if self.focus == Focus::Transfers => {
                if let Some(TransferKey::Out(job)) = self
                    .transfers
                    .selected()
                    .and_then(|i| self.model.transfers.get(i))
                    .map(|t| t.key)
                {
                    self.backend.command(Command::Cancel { job });
                }
            }
            KeyCode::Char('o') if self.focus == Focus::Transfers => {
                if let Some(t) = self
                    .transfers
                    .selected()
                    .and_then(|i| self.model.transfers.get(i))
                {
                    if let Some(text) = &t.text {
                        if text.kind == quickie_core::TextKind::Url {
                            crate::util::open_external(&text.content);
                        }
                    } else if !t.saved.is_empty() {
                        let dir = crate::util::reveal_dir(&t.saved, &self.settings.download_dir);
                        crate::util::open_external(&dir.display().to_string());
                    }
                }
            }
            _ => {}
        }
    }

    fn move_sel(&mut self, delta: i32) {
        let (state, len) = match self.focus {
            Focus::Devices => (&mut self.devices, self.model.devices.len()),
            Focus::Queue => (&mut self.queue_state, self.queue.len()),
            Focus::Transfers => (&mut self.transfers, self.model.transfers.len()),
        };
        if len == 0 {
            state.select(None);
            return;
        }
        let cur = state.selected().unwrap_or(0) as i32;
        state.select(Some((cur + delta).rem_euclid(len as i32) as usize));
    }

    fn submit_input(&mut self, kind: InputKind, buf: String) {
        let buf = buf.trim().to_owned();
        if buf.is_empty() {
            return;
        }
        match kind {
            InputKind::Path => {
                let expanded = match buf.strip_prefix("~/") {
                    Some(rest) => dirs::home_dir()
                        .map(|h| h.join(rest))
                        .unwrap_or_else(|| PathBuf::from(&buf)),
                    None => PathBuf::from(&buf),
                };
                if expanded.exists() {
                    self.queue.push(Item::Path(expanded));
                } else {
                    self.flash = Some(format!("Not found: {buf}"));
                }
            }
            InputKind::Text => self.queue.push(Item::Text(buf)),
            InputKind::Address => match buf.parse::<std::net::SocketAddr>() {
                Ok(addr) => {
                    let device = quickie_core::Device {
                        endpoint_id: buf.clone(),
                        name: buf,
                        device_type: quickie_core::DeviceType::Unknown,
                        addresses: vec![addr],
                    };
                    self.send_payloads(device);
                }
                Err(_) => self.flash = Some(format!("Not an IP:port address: {buf}")),
            },
            InputKind::Name => {
                self.settings.device_name = buf;
                self.apply_settings();
            }
            InputKind::Folder => {
                let dir = match buf.strip_prefix("~/") {
                    Some(rest) => dirs::home_dir()
                        .map(|h| h.join(rest))
                        .unwrap_or_else(|| PathBuf::from(&buf)),
                    None => PathBuf::from(&buf),
                };
                match std::fs::create_dir_all(&dir) {
                    Ok(()) => {
                        self.settings.download_dir = dir;
                        self.apply_settings();
                    }
                    Err(e) => self.flash = Some(format!("Can't use {buf}: {e}")),
                }
            }
            InputKind::Port => match buf.parse::<u16>() {
                Ok(port) => {
                    self.settings.port = port;
                    self.apply_settings();
                }
                Err(_) => self.flash = Some("Port must be 0–65535".into()),
            },
        }
    }

    fn apply_settings(&mut self) {
        if let Err(e) = self.settings.save() {
            self.flash = Some(format!("Couldn't save settings: {e}"));
        }
        self.backend
            .command(Command::UpdateSettings(Box::new(self.settings.clone())));
    }

    fn integration_parts() -> Vec<crate::integrate::Part> {
        crate::integrate::Part::ALL
            .into_iter()
            .filter(|p| p.available())
            .collect()
    }

    fn on_settings_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Esc | KeyCode::Char('p') | KeyCode::Char('q') => self.show_settings = false,
            KeyCode::Char('n') => {
                self.input = Some((InputKind::Name, self.settings.device_name.clone()))
            }
            KeyCode::Char('f') => {
                self.input = Some((
                    InputKind::Folder,
                    self.settings.download_dir.display().to_string(),
                ))
            }
            KeyCode::Char('P') => {
                self.input = Some((InputKind::Port, self.settings.port.to_string()))
            }
            KeyCode::Char('1') => {
                self.settings.receive_on_start = !self.settings.receive_on_start;
                self.apply_settings();
            }
            KeyCode::Char('2') => {
                self.settings.auto_accept = !self.settings.auto_accept;
                self.apply_settings();
            }
            // The TUI keeps the terminal's colors; this is the GUI's setting.
            KeyCode::Char('t') => {
                self.settings.theme = self.settings.theme.next();
                self.apply_settings();
            }
            KeyCode::Char(c @ '3'..='9') => {
                let parts = Self::integration_parts();
                if let Some(&part) = parts.get((c as u8 - b'3') as usize) {
                    let on = !crate::integrate::is_installed(part);
                    let res = if on {
                        crate::integrate::install(part)
                    } else {
                        crate::integrate::remove(part)
                    };
                    self.flash = Some(match res {
                        Ok(_) => format!(
                            "{} {}",
                            part.title(),
                            if on { "installed" } else { "removed" }
                        ),
                        Err(e) => format!("{}: {e}", part.title()),
                    });
                }
            }
            _ => {}
        }
    }

    fn send_selected(&mut self) {
        let Some(device) = self
            .devices
            .selected()
            .and_then(|i| self.model.devices.get(i))
            .cloned()
        else {
            self.flash = Some("No device selected".into());
            return;
        };
        self.send_payloads(device);
    }

    fn send_payloads(&mut self, device: quickie_core::Device) {
        if self.queue.is_empty() {
            self.flash = Some("Nothing to send — press a to add a file or t for text".into());
            return;
        }
        let paths: Vec<PathBuf> = self
            .queue
            .iter()
            .filter_map(|i| {
                if let Item::Path(p) = i {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .collect();
        let mut payloads = Vec::new();
        if !paths.is_empty() {
            payloads.push(Payload::Files(paths));
        }
        for item in &self.queue {
            if let Item::Text(t) = item {
                payloads.push(if t.starts_with("http://") || t.starts_with("https://") {
                    Payload::Url(t.clone())
                } else {
                    Payload::Text(t.clone())
                });
            }
        }
        for p in payloads {
            let what = describe_payload(&p);
            let job = self.backend.send(device.clone(), p);
            self.model.add_outgoing(job, &device, what);
        }
        self.focus = Focus::Transfers;
        self.transfers.select(Some(0));
    }
}

fn panel(title: &str, focused: bool) -> Block<'_> {
    let b = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(format!(" {title} "));
    if focused {
        b.border_style(Style::new().fg(Color::Cyan))
            .title_style(Style::new().bold())
    } else {
        b.dim()
    }
}

fn draw(f: &mut Frame, app: &mut App) {
    let [header, body, transfers, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(6),
        Constraint::Percentage(40),
        Constraint::Length(1),
    ])
    .areas(f.area());

    // Header
    let recv = if app.model.receiving {
        Span::styled(
            " ● receiving ",
            Style::new().fg(Color::Black).bg(Color::Green),
        )
    } else {
        Span::styled(
            " ○ not receiving ",
            Style::new().fg(Color::Black).bg(Color::DarkGray),
        )
    };
    let header_line = vec![
        Span::styled(
            " Quickie ",
            Style::new().bold().fg(Color::Black).bg(Color::Cyan),
        ),
        Span::raw(format!("  visible as “{}”  ", app.settings.device_name)),
        recv,
    ];
    f.render_widget(Line::from(header_line), header);

    // Devices | queue
    let [dev_area, queue_area] =
        Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(body);
    let dev_items: Vec<ListItem> = app
        .model
        .devices
        .iter()
        .map(|d| {
            ListItem::new(Line::from(vec![
                Span::raw(format!("{} ", d.device_type.icon())),
                Span::raw(d.name.clone()).bold(),
                Span::raw(format!("  {}", d.device_type.label())).dim(),
            ]))
        })
        .collect();
    if app.devices.selected().is_none() && !dev_items.is_empty() {
        app.devices.select(Some(0));
    }
    if dev_items.is_empty() {
        let msg = app.model.discovery_error.clone().map(|e| format!("Discovery failed: {e}")).unwrap_or_else(|| {
            "Searching…\n\nOn Android: open Quick Share and set visibility to “Everyone”. Make sure both devices are on the same Wi-Fi.".into()
        });
        f.render_widget(
            Paragraph::new(msg)
                .wrap(Wrap { trim: true })
                .dim()
                .block(panel("Nearby devices", app.focus == Focus::Devices)),
            dev_area,
        );
    } else {
        f.render_stateful_widget(
            List::new(dev_items)
                .block(panel(
                    "Nearby devices · Enter to send",
                    app.focus == Focus::Devices,
                ))
                .highlight_style(Style::new().bg(Color::Cyan).fg(Color::Black))
                .highlight_symbol("▶ "),
            dev_area,
            &mut app.devices,
        );
    }

    let queue_items: Vec<ListItem> = app.queue.iter().map(|i| ListItem::new(i.label())).collect();
    if queue_items.is_empty() {
        f.render_widget(
            Paragraph::new(
                "Nothing queued.\n\na  add a file or folder path\nt  add text or a link",
            )
            .dim()
            .block(panel("To send", app.focus == Focus::Queue)),
            queue_area,
        );
    } else {
        f.render_stateful_widget(
            List::new(queue_items)
                .block(panel(
                    "To send · a add · t text · d remove · c clear",
                    app.focus == Focus::Queue,
                ))
                .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
            queue_area,
            &mut app.queue_state,
        );
    }

    // Transfers
    let block = panel(
        "Transfers · x cancel · o open · C clear finished",
        app.focus == Focus::Transfers,
    );
    let inner = block.inner(transfers);
    f.render_widget(block, transfers);
    let rows_fit = (inner.height / 2) as usize;
    let selected = app.transfers.selected();
    for (i, t) in app.model.transfers.iter().take(rows_fit).enumerate() {
        let row = Rect {
            x: inner.x,
            y: inner.y + (i as u16) * 2,
            width: inner.width,
            height: 2,
        };
        let [top, bottom] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(row);
        let arrow = if t.outgoing() { "↑" } else { "↓" };
        let color = match &t.state {
            TransferState::Done => Color::Green,
            TransferState::Failed(_) => Color::Red,
            TransferState::WaitingForUs => Color::Yellow,
            _ => Color::Cyan,
        };
        let mut spans = vec![
            Span::styled(format!("{arrow} "), Style::new().fg(color).bold()),
            Span::raw(t.peer.clone()).bold(),
            Span::raw(format!("  {}", t.what)),
        ];
        if let Some(pin) = &t.pin
            && t.state.is_active()
        {
            spans.push(Span::raw(format!("  PIN {pin}")).dim());
        }
        let mut line = Line::from(spans);
        if selected == Some(i) && app.focus == Focus::Transfers {
            line = line.patch_style(Style::new().add_modifier(Modifier::REVERSED));
        }
        f.render_widget(line, top);
        match &t.state {
            TransferState::Transferring => f.render_widget(
                Gauge::default()
                    .gauge_style(Style::new().fg(color))
                    .ratio(t.fraction() as f64)
                    .label(t.status_line()),
                bottom,
            ),
            _ => f.render_widget(
                Line::from(format!("  {}", t.status_line())).fg(color),
                bottom,
            ),
        }
    }
    if app.model.transfers.is_empty() {
        f.render_widget(Paragraph::new("No transfers yet.").dim(), inner);
    }

    // Footer / flash / input
    let footer_line = if let Some((kind, buf)) = &app.input {
        let label = kind.prompt();
        Line::from(vec![
            Span::styled(label, Style::new().fg(Color::Cyan).bold()),
            Span::raw(buf.clone()),
            Span::raw("▏"),
        ])
    } else if let Some(msg) = &app.flash {
        Line::from(msg.clone()).fg(Color::Yellow)
    } else {
        Line::from("q quit · Tab panel · r receive · s rescan · A send to IP · p settings").dim()
    };
    f.render_widget(footer_line, footer);

    if app.show_settings {
        draw_settings(f, app);
    }
    if let Some(req) = app.model.pending.front() {
        draw_request(f, req);
    }
}

fn draw_settings(f: &mut Frame, app: &App) {
    let [area] = Layout::horizontal([Constraint::Max(76)])
        .flex(Flex::Center)
        .areas(f.area());
    let parts = App::integration_parts();
    let [area] = Layout::vertical([Constraint::Length(14 + parts.len() as u16)])
        .flex(Flex::Center)
        .areas(area);
    f.render_widget(Clear, area);
    let check = |on: bool| {
        if on {
            Span::styled("[✔]", Style::new().fg(Color::Green))
        } else {
            Span::raw("[ ]").dim()
        }
    };
    let key = |k: &str| {
        Span::styled(
            format!(" {k} "),
            Style::new().bg(Color::Cyan).fg(Color::Black).bold(),
        )
    };
    let s = &app.settings;
    let mut lines = vec![
        Line::from(vec![
            key("n"),
            Span::raw(" Device name      "),
            Span::raw(s.device_name.clone()).bold(),
        ]),
        Line::from(vec![
            key("f"),
            Span::raw(" Download folder  "),
            Span::raw(crate::util::tilde(&s.download_dir)),
        ]),
        Line::from(vec![
            key("P"),
            Span::raw(" Receive port     "),
            Span::raw(if s.port == 0 {
                "any".to_string()
            } else {
                s.port.to_string()
            }),
        ]),
        Line::default(),
        Line::from(vec![
            key("1"),
            Span::raw(" "),
            check(s.receive_on_start),
            Span::raw(" Receive on start"),
        ]),
        Line::from(vec![
            key("2"),
            Span::raw(" "),
            check(s.auto_accept),
            Span::raw(" Accept automatically"),
        ]),
        Line::from(vec![
            key("t"),
            Span::raw(" GUI theme        "),
            Span::raw(s.theme.label()).bold(),
            Span::raw("  (system · light · dark)").dim(),
        ]),
        Line::default(),
        Line::from("Desktop integration").bold(),
    ];
    for (i, part) in parts.iter().enumerate() {
        lines.push(Line::from(vec![
            key(&(i + 3).to_string()),
            Span::raw(" "),
            check(crate::integrate::is_installed(*part)),
            Span::raw(format!(" {:<18}", part.title())),
            Span::raw(part.description()).dim(),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::from("Same as `quickie config` / `quickie integrate`.  Esc to close").dim());
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(Color::Cyan))
                .title(" Settings "),
        ),
        area,
    );
}

fn draw_request(f: &mut Frame, req: &quickie_core::IncomingRequest) {
    let area = f.area();
    let [area] = Layout::horizontal([Constraint::Max(64)])
        .flex(Flex::Center)
        .areas(area);
    let [area] = Layout::vertical([Constraint::Length(11)])
        .flex(Flex::Center)
        .areas(area);
    f.render_widget(Clear, area);
    let mut lines = vec![
        Line::from(vec![
            Span::raw(format!("{} ", req.device_type.icon())),
            Span::raw(req.sender.clone()).bold(),
        ]),
        Line::from(format!("wants to share {}", req.summary())),
        Line::default(),
    ];
    for file in req.files.iter().take(3) {
        lines.push(Line::from(format!("  • {} ({})", file.name, human_size(file.size))).dim());
    }
    if req.files.len() > 3 {
        lines.push(Line::from(format!("  … and {} more", req.files.len() - 3)).dim());
    }
    lines.push(Line::default());
    lines.push(Line::from(vec![
        Span::raw("PIN "),
        Span::raw(req.pin.clone()).bold().fg(Color::Cyan),
    ]));
    lines.push(Line::from(vec![
        Span::styled(" y ", Style::new().bg(Color::Green).fg(Color::Black).bold()),
        Span::raw(" Accept    "),
        Span::styled(" n ", Style::new().bg(Color::Red).fg(Color::Black).bold()),
        Span::raw(" Decline"),
    ]));
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_type(BorderType::Double)
                .border_style(Style::new().fg(Color::Yellow))
                .title(" Incoming Quick Share "),
        ),
        area,
    );
}
