//! The terminal UI: thinking, tool calls and the streamed answer, each in its own block,
//! redrawn as the agent's events arrive.

use std::collections::BTreeMap;
use std::io::{Write, stdout};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::{ExecutableCommand, cursor};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::{Frame, widgets};
use unicode_width::UnicodeWidthStr;

use crate::agent::{Agent, AgentEvent};

/// What one block of the transcript is.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// A prompt the user typed.
    User { text: String },
    /// Reasoning, streamed in while it is being written.
    Thinking { text: String, open: bool },
    /// A tool call: what it is called and the command it will run.
    Tool {
        name: String,
        arguments: String,
        open: bool,
    },
    /// What the tool printed.
    ToolOutput { text: String },
    /// The streamed answer.
    Answer { text: String },
    /// A line the runtime itself printed (an error, a note).
    Note { text: String },
}

/// Everything the screen shows, plus where the view is scrolled and what the user is typing.
pub struct App {
    pub blocks: Vec<Block>,
    pub scroll: u16,
    pub status: String,
    pub width: u16,
    /// The prompt line: filled in when the agent is idle and waiting for the next instruction.
    pub input: String,
    pub idle: bool,
    /// Call index → the block it renders in, so fragments arriving in any order land together.
    tool_blocks: BTreeMap<usize, usize>,
    /// Whether the last block is an answer this turn is still writing into.
    answer_open: bool,
}

impl App {
    pub fn new(status: String) -> Self {
        Self {
            blocks: Vec::new(),
            scroll: 0,
            status,
            width: 80,
            input: String::new(),
            idle: false,
            tool_blocks: BTreeMap::new(),
            answer_open: false,
        }
    }

    /// The block a tool call renders in, created on the first fragment that mentions it.
    fn tool_block(&mut self, index: usize, name: &str) -> usize {
        if let Some(&position) = self.tool_blocks.get(&index) {
            // A call whose name arrives after its id keeps the first non-empty name it saw.
            if let Some(Block::Tool { name: slot, .. }) = self.blocks.get_mut(position)
                && slot.is_empty()
                && !name.is_empty()
            {
                *slot = name.to_string();
            }
            return position;
        }
        let position = self.blocks.len();
        self.blocks.push(Block::Tool {
            name: name.to_string(),
            arguments: String::new(),
            open: true,
        });
        self.tool_blocks.insert(index, position);
        position
    }

    /// Fold one agent event into the blocks on screen.
    pub fn apply(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::ThinkingStarted => self.blocks.push(Block::Thinking {
                text: String::new(),
                open: true,
            }),
            AgentEvent::ThinkingDelta(piece) => {
                if let Some(Block::Thinking { text, .. }) = self.blocks.last_mut() {
                    text.push_str(&piece);
                } else {
                    self.blocks.push(Block::Thinking {
                        text: piece,
                        open: true,
                    });
                }
            }
            AgentEvent::ToolCallStarted { index, name, .. } => {
                self.tool_block(index, &name);
            }
            AgentEvent::ToolCallArguments { index, arguments } => {
                let position = self.tool_block(index, "");
                if let Some(Block::Tool {
                    arguments: slot, ..
                }) = self.blocks.get_mut(position)
                {
                    slot.push_str(&arguments);
                }
            }
            AgentEvent::ToolFinished {
                index,
                command,
                output,
                exit,
                timed_out,
            } => {
                let position = self.tool_block(index, "");
                if let Some(Block::Tool {
                    arguments, open, ..
                }) = self.blocks.get_mut(position)
                {
                    if arguments.is_empty() {
                        *arguments = format!("{{\"command\": {command:?}}}");
                    }
                    *open = false;
                }
                let head = match (exit, timed_out) {
                    (_, true) => "[killed] ".to_string(),
                    (Some(0), false) => String::new(),
                    (Some(code), false) => format!("[exit {code}] "),
                    (None, false) => String::new(),
                };
                self.blocks.push(Block::ToolOutput {
                    text: format!("{head}{output}"),
                });
            }
            AgentEvent::TextDelta(piece) => {
                if self.answer_open
                    && let Some(Block::Answer { text }) = self.blocks.last_mut()
                {
                    text.push_str(&piece);
                } else {
                    self.blocks.push(Block::Answer { text: piece });
                    self.answer_open = true;
                }
            }
            AgentEvent::TurnFinished { usage, model, .. } => {
                if let Some(Block::Thinking { open, .. }) = self.blocks.last_mut() {
                    *open = false;
                }
                if let Some(Block::Tool { open, .. }) = self.blocks.last_mut() {
                    *open = false;
                }
                self.answer_open = false;
                self.status = status_line(usage, model);
            }
            AgentEvent::Failed(message) => {
                // The turn stops, but the session does not: the user can type again.
                self.blocks.push(Block::Note {
                    text: format!("[error] {message}"),
                });
                self.answer_open = false;
                self.status = "the turn failed — type a new prompt, or Esc to quit".into();
            }
        }
    }

    /// The scrollable transcript as ratatui lines, wrapped to the current width.
    pub fn lines(&self) -> Vec<Line<'static>> {
        let width = self.width.max(20) as usize;
        let mut out = Vec::new();
        for block in &self.blocks {
            match block {
                Block::User { text } => {
                    out.push(Line::from(vec![Span::styled(
                        "❯ ",
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    )]));
                    out.extend(wrap(text, width, Style::default().fg(Color::Green)));
                }
                Block::Thinking { text, open } => {
                    out.push(header(
                        if *open { "thinking" } else { "thought" },
                        Color::DarkGray,
                        *open,
                    ));
                    out.extend(wrap(text, width, Style::default().fg(Color::DarkGray)));
                }
                Block::Tool {
                    name,
                    arguments,
                    open,
                } => {
                    out.push(header(
                        &format!("{name} {}", if *open { "…" } else { "" }),
                        Color::Cyan,
                        *open,
                    ));
                    out.extend(wrap(arguments, width, Style::default().fg(Color::Cyan)));
                }
                Block::ToolOutput { text } => {
                    out.extend(wrap(text, width, Style::default().fg(Color::Gray)));
                }
                Block::Answer { text } => {
                    out.extend(wrap(text, width, Style::default().fg(Color::White)));
                }
                Block::Note { text } => {
                    out.extend(wrap(text, width, Style::default().fg(Color::Red)));
                }
            }
            out.push(Line::from(""));
        }
        out
    }
}

fn header(label: &str, color: Color, live: bool) -> Line<'static> {
    let mark = if live { "◆" } else { "◇" };
    Line::from(vec![
        Span::styled(
            format!(" {mark} "),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            label.to_string(),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
    ])
}

/// Wrap `text` to `width` display columns, keeping hard line breaks.
fn wrap(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut used = 0usize;
        for word in paragraph.split(' ') {
            let word_width = UnicodeWidthStr::width(word);
            let space = if line.is_empty() { 0 } else { 1 };
            if used + space + word_width > width && !line.is_empty() {
                out.push(Line::from(Span::styled(std::mem::take(&mut line), style)));
                used = 0;
            }
            if !line.is_empty() {
                line.push(' ');
                used += 1;
            }
            line.push_str(word);
            used += word_width;
        }
        out.push(Line::from(Span::styled(line, style)));
    }
    out
}

/// The one-line summary of a finished turn: model, tokens, cost.
pub fn status_line(usage: Value, model: Option<String>) -> String {
    let get = |path: &str| -> i64 {
        usage
            .get(path)
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
    };
    let cached = usage
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let cost = usage
        .get("cost_usd")
        .and_then(serde_json::Value::as_f64)
        .map(|c| format!(" · ${c:.4}"))
        .unwrap_or_default();
    format!(
        "{} · in {} (cached {cached}) · out {}{cost}",
        model.unwrap_or_else(|| "unknown model".into()),
        get("input_tokens"),
        get("output_tokens"),
    )
}

use serde_json::Value;

/// Draw one frame: the transcript on top, the status line at the bottom.
fn draw(frame: &mut Frame<'_>, app: &App) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(frame.area());
    let lines = app.lines();
    let text = ratatui::text::Text::from(lines);
    let view = widgets::Paragraph::new(text).scroll((app.scroll, 0));
    frame.render_widget(view, rows[0]);

    let bottom = rows[1];
    if app.idle {
        // The prompt line: the cursor sits at the end of what is typed so far.
        let line = Line::from(vec![
            Span::styled(
                "❯ ",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(app.input.clone()),
        ]);
        frame.render_widget(
            widgets::Paragraph::new(line).style(Style::default().bg(Color::Black)),
            bottom,
        );
        let x = bottom.x + 2 + UnicodeWidthStr::width(app.input.as_str()) as u16;
        frame.set_cursor_position((x.min(bottom.right().saturating_sub(1)), bottom.y));
    } else {
        let status = widgets::Paragraph::new(Line::from(vec![Span::styled(
            format!(" {} ", app.status),
            Style::default().bg(Color::DarkGray).fg(Color::White),
        )]));
        frame.render_widget(status, bottom);
    }
}

/// One turn on its own thread: the events it streams, then the agent handed back so the next
/// prompt can run in the same session.
enum Message {
    Event(AgentEvent),
    Finished(Agent),
}

fn spawn_turn(tx: std::sync::mpsc::Sender<Message>, mut agent: Agent, prompt: String) {
    std::thread::spawn(move || {
        let mut emit = |event: AgentEvent| {
            let _ = tx.send(Message::Event(event));
        };
        if let Err(message) = agent.run(&prompt, &mut emit) {
            let _ = tx.send(Message::Event(AgentEvent::Failed(message)));
        }
        let _ = tx.send(Message::Finished(agent));
    });
}

/// Run the UI: one prompt starts the session, then the user keeps typing until they quit.
pub fn run(agent: Agent, prompt: String, status: String) -> Result<(), String> {
    enable_raw_mode().map_err(|e| e.to_string())?;
    let mut out = stdout();
    out.execute(EnterAlternateScreen)
        .map_err(|e| e.to_string())?;
    let backend = CrosstermBackend::new(out);
    let mut terminal: Terminal<_> = Terminal::new(backend).map_err(|e| e.to_string())?;

    let (tx, rx) = std::sync::mpsc::channel::<Message>();
    let mut app = App::new(status);
    app.blocks.push(Block::User {
        text: prompt.clone(),
    });
    app.idle = false;
    spawn_turn(tx.clone(), agent, prompt);

    // The agent comes back with every finished turn; `None` means a turn is running.
    let mut slot: Option<Agent> = None;
    let mut worker_alive = true;
    let mut quit = false;
    loop {
        // Drain everything the turn produced since the last frame.
        loop {
            match rx.try_recv() {
                Ok(Message::Event(event)) => app.apply(event),
                Ok(Message::Finished(returned)) => {
                    slot = Some(returned);
                    worker_alive = false;
                    app.idle = true;
                    app.status = "type a prompt · Esc or Ctrl+C quits".into();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // The sender lives in the turn thread: a disconnect without a returned agent
                    // means the thread died, and there is nobody left to run the next prompt.
                    worker_alive = false;
                    if slot.is_none() {
                        quit = true;
                    }
                    break;
                }
            }
        }

        if let Ok(true) = event::poll(Duration::from_millis(50))
            && let Ok(Event::Key(key)) = event::read()
        {
            let control = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Char('c') if control => quit = true,
                KeyCode::Esc if !app.idle => quit = true,
                KeyCode::Esc if app.idle && app.input.is_empty() => quit = true,
                KeyCode::Esc if app.idle => app.input.clear(),
                KeyCode::Char(ch) if app.idle && !control => app.input.push(ch),
                KeyCode::Backspace if app.idle => {
                    app.input.pop();
                }
                KeyCode::Enter if app.idle => {
                    let prompt = app.input.trim().to_string();
                    if !prompt.is_empty()
                        && let Some(agent) = slot.take()
                    {
                        app.blocks.push(Block::User {
                            text: prompt.clone(),
                        });
                        app.input.clear();
                        app.idle = false;
                        app.status = "streaming…".into();
                        worker_alive = true;
                        spawn_turn(tx.clone(), agent, prompt);
                    }
                }
                KeyCode::Up => app.scroll = app.scroll.saturating_sub(1),
                KeyCode::Down => app.scroll = app.scroll.saturating_add(1),
                KeyCode::PageUp => app.scroll = app.scroll.saturating_sub(10),
                KeyCode::PageDown => app.scroll = app.scroll.saturating_add(10),
                KeyCode::Home => app.scroll = 0,
                _ => {}
            }
        }

        let size = terminal.size().map_err(|e| e.to_string())?;
        app.width = size.width;
        // Follow the newest line unless the user scrolled up.
        let total = app.lines().len() as u16;
        let view_rows = size.height.saturating_sub(1);
        let follow = total.saturating_sub(view_rows);
        if app.scroll > follow && follow > 0 {
            app.scroll = follow;
        }
        terminal
            .draw(|frame| draw(frame, &app))
            .map_err(|e| e.to_string())?;

        if quit || (!worker_alive && slot.is_none() && !app.idle) {
            break;
        }
    }

    let out = terminal.backend_mut();
    let _ = out.execute(cursor::Show);
    let _ = out.execute(LeaveAlternateScreen);
    let _ = disable_raw_mode();
    let _ = writeln!(stdout());
    Ok(())
}
