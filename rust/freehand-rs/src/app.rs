//! The terminal UI: thinking, tool calls and the streamed answer, each in its own block,
//! redrawn as the agent's events arrive.

use std::collections::BTreeMap;
use std::io::{Write, stdout};
use std::time::{Duration, Instant};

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
use crate::tools::OutputCap;

/// What one block of the transcript is.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// A prompt the user typed.
    User { text: String },
    /// Reasoning, streamed in while it is being written.
    Thinking {
        text: String,
        open: bool,
        started: Instant,
        /// Set when the block closed: how long the model spent reasoning.
        took: Option<Duration>,
    },
    /// A tool call: what it is called and the command it will run.
    Tool {
        name: String,
        arguments: String,
        open: bool,
        started: Instant,
        took: Option<Duration>,
        exit: Option<i32>,
        timed_out: bool,
    },
    /// What the tool printed, retained through the same cap as the transcript text so
    /// a loud command cannot grow the screen without bound while it streams.
    ToolOutput { cap: OutputCap },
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
    /// What the running turn is doing right now, for the status bar.
    pub phase: String,
    /// Call index → the block it renders in, so fragments arriving in any order land together.
    tool_blocks: BTreeMap<usize, usize>,
    /// Call index → the block holding the output it printed while it ran.
    tool_outputs: BTreeMap<usize, usize>,
    /// Whether the last block is an answer this turn is still writing into.
    answer_open: bool,
    /// Tool output is collapsed to its first lines until the user expands it.
    pub expand_tools: bool,
    /// Whether the view follows the newest line; the user's own scrolling turns it off.
    pub pinned: bool,
    /// Frame counter: the spinner only advances while a turn runs.
    pub tick: usize,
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
            phase: String::new(),
            tool_blocks: BTreeMap::new(),
            tool_outputs: BTreeMap::new(),
            answer_open: false,
            expand_tools: false,
            pinned: true,
            tick: 0,
        }
    }

    /// The reasoning block ends the moment the model stops reasoning and starts acting.
    fn close_thinking(&mut self) {
        if let Some(Block::Thinking {
            open,
            started,
            took,
            ..
        }) = self.blocks.last_mut()
            && *open
        {
            *open = false;
            *took = Some(started.elapsed());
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
            started: Instant::now(),
            took: None,
            exit: None,
            timed_out: false,
        });
        self.tool_blocks.insert(index, position);
        position
    }

    /// Fold one agent event into the blocks on screen.
    pub fn apply(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::ThinkingStarted => {
                self.close_thinking();
                self.phase = "thinking".into();
                self.blocks.push(Block::Thinking {
                    text: String::new(),
                    open: true,
                    started: Instant::now(),
                    took: None,
                });
            }
            AgentEvent::ThinkingDelta(piece) => {
                self.phase = "thinking".into();
                match self.blocks.last_mut() {
                    // A stray delta after the block closed reopens it: the model is still reasoning.
                    Some(Block::Thinking {
                        text, open, took, ..
                    }) => {
                        text.push_str(&piece);
                        *open = true;
                        *took = None;
                    }
                    _ => self.blocks.push(Block::Thinking {
                        text: piece,
                        open: true,
                        started: Instant::now(),
                        took: None,
                    }),
                }
            }
            AgentEvent::ToolCallStarted { index, name, .. } => {
                self.close_thinking();
                self.phase = format!("running {name}");
                self.tool_block(index, &name);
            }
            AgentEvent::ToolCallArguments { index, arguments } => {
                self.close_thinking();
                let position = self.tool_block(index, "");
                if let Some(Block::Tool {
                    arguments: slot, ..
                }) = self.blocks.get_mut(position)
                {
                    slot.push_str(&arguments);
                }
            }
            AgentEvent::ToolOutputDelta { index, text } => {
                let position = match self.tool_outputs.get(&index) {
                    Some(&position) => position,
                    None => {
                        let position = self.blocks.len();
                        self.blocks.push(Block::ToolOutput {
                            cap: OutputCap::new(),
                        });
                        self.tool_outputs.insert(index, position);
                        position
                    }
                };
                if let Some(Block::ToolOutput { cap }) = self.blocks.get_mut(position) {
                    cap.push(&text);
                }
            }
            AgentEvent::ToolFinished {
                index,
                command,
                output,
                exit,
                timed_out,
            } => {
                self.close_thinking();
                let position = self.tool_block(index, "");
                if let Some(Block::Tool {
                    arguments,
                    open,
                    started,
                    took,
                    exit: slot_exit,
                    timed_out: slot_killed,
                    ..
                }) = self.blocks.get_mut(position)
                {
                    if arguments.is_empty() {
                        *arguments = format!("{{\"command\": {command:?}}}");
                    }
                    *open = false;
                    *took = Some(started.elapsed());
                    *slot_exit = exit;
                    *slot_killed = timed_out;
                }
                // The final output replaces whatever streamed while the tool ran.
                match self.tool_outputs.get(&index) {
                    Some(&slot) => {
                        if let Some(Block::ToolOutput { cap }) = self.blocks.get_mut(slot) {
                            *cap = OutputCap::from_capped(output);
                        }
                    }
                    None => {
                        let slot = self.blocks.len();
                        self.blocks.push(Block::ToolOutput { cap: OutputCap::from_capped(output) });
                        self.tool_outputs.insert(index, slot);
                    }
                }
                self.phase = "running".into();
            }
            AgentEvent::TextDelta(piece) => {
                self.close_thinking();
                self.phase = "writing".into();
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
                self.close_thinking();
                if let Some(Block::Tool { open, .. }) = self.blocks.last_mut() {
                    *open = false;
                }
                self.answer_open = false;
                self.phase.clear();
                self.status = status_line(usage, model);
            }
            AgentEvent::Failed(message) => {
                // The turn stops, but the session does not: the user can type again.
                self.close_thinking();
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
                    let rows = wrap(
                        text,
                        width.saturating_sub(3),
                        Style::default().fg(Color::Green),
                    );
                    let marker = Span::styled(
                        " ❯ ",
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    );
                    for (position, row) in rows.into_iter().enumerate() {
                        let mut spans = if position == 0 {
                            vec![marker.clone()]
                        } else {
                            vec![Span::styled("   ", Style::default().fg(Color::Green))]
                        };
                        spans.extend(row.spans);
                        out.push(Line::from(spans));
                    }
                }
                Block::Thinking {
                    text,
                    open,
                    started,
                    took,
                } => {
                    let spent = took.unwrap_or_else(|| started.elapsed());
                    let label = if *open {
                        format!("thinking {}", seconds(spent))
                    } else {
                        format!("thought for {}", seconds(spent))
                    };
                    out.push(Line::from(vec![
                        Span::styled(
                            " ✻ ",
                            Style::default()
                                .fg(Color::DarkGray)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            label,
                            Style::default()
                                .fg(Color::DarkGray)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]));
                    out.extend(wrap(
                        text,
                        width,
                        Style::default()
                            .fg(Color::DarkGray)
                            .add_modifier(Modifier::ITALIC),
                    ));
                }
                Block::Tool {
                    name,
                    arguments,
                    open,
                    started,
                    took,
                    exit,
                    timed_out,
                } => {
                    let mut spans = vec![
                        Span::styled(
                            " ⏺ ",
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            name.clone(),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ];
                    let summary = clip(&tool_summary(arguments), width.saturating_sub(16));
                    if !summary.is_empty() {
                        spans.push(Span::styled(
                            format!(" {summary}"),
                            Style::default().fg(Color::White),
                        ));
                    }
                    if *open {
                        spans.push(Span::styled(
                            " · running".to_string(),
                            Style::default().fg(Color::DarkGray),
                        ));
                    } else {
                        let spent = took.unwrap_or_else(|| started.elapsed());
                        spans.push(Span::styled(
                            format!(" · {}", seconds(spent)),
                            Style::default().fg(Color::DarkGray),
                        ));
                        if *timed_out {
                            spans.push(Span::styled(
                                " · killed".to_string(),
                                Style::default().fg(Color::Red),
                            ));
                        } else if let Some(code) = exit
                            && *code != 0
                        {
                            spans.push(Span::styled(
                                format!(" · exit {code}"),
                                Style::default().fg(Color::Red),
                            ));
                        }
                    }
                    out.push(Line::from(spans));
                    let detail = tool_detail(arguments);
                    // The raw fragments only add something while they are still arriving.
                    if !detail.trim().is_empty() {
                        out.extend(output_lines(&detail, self.expand_tools, width));
                    }
                }
                Block::ToolOutput { cap } => {
                    let rendered = cap.render();
                    out.extend(output_lines(&rendered, self.expand_tools, width));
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

/// The one line a tool call shows under its name: the command once the arguments parse, the
/// fragments as they stream in before that.
fn tool_summary(arguments: &str) -> String {
    let trimmed = arguments.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => match &value {
            Value::Object(map) => map
                .get("command")
                .and_then(Value::as_str)
                .map(flatten)
                .unwrap_or_else(|| compact(&value)),
            _ => compact(&value),
        },
        // Still streaming: show what has arrived so far, on one line.
        Err(_) => flatten(trimmed),
    }
}

/// Arguments a tool call shows only while they are being parsed: the raw fragments add nothing
/// once the command on the header line is known.
fn tool_detail(arguments: &str) -> String {
    if arguments.trim().is_empty() || serde_json::from_str::<Value>(arguments.trim()).is_ok() {
        String::new()
    } else {
        arguments.to_string()
    }
}

/// One line out of text that may hold a whole script.
fn flatten(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// How long a block ran, the way a status line writes it.
fn seconds(spent: Duration) -> String {
    if spent.as_secs() < 60 {
        format!("{:.1}s", spent.as_secs_f64())
    } else {
        format!("{}m {:02}s", spent.as_secs() / 60, spent.as_secs() % 60)
    }
}

/// Cut `text` to `columns` display columns, with an ellipsis when it does not fit.
fn clip(text: &str, columns: usize) -> String {
    if UnicodeWidthStr::width(text) <= columns {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let wide = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + wide + 1 > columns {
            break;
        }
        out.push(ch);
        used += wide;
    }
    out.push('…');
    out
}

/// Tool output: every line behind a `│`, collapsed to the first few until the user expands it.
fn output_lines(text: &str, expand: bool, width: usize) -> Vec<Line<'static>> {
    const COLLAPSED: usize = 6;
    let style = Style::default().fg(Color::DarkGray);
    let mut rows: Vec<&str> = text
        .split('\n')
        .map(|row| row.trim_end_matches('\r'))
        .collect();
    // A command's output ends with a newline: the empty row after it is not a line of output.
    if rows.len() > 1 && rows.last() == Some(&"") {
        rows.pop();
    }
    if rows.iter().all(|row| row.trim().is_empty()) {
        return vec![Line::from(vec![
            Span::styled(" │ ", style),
            Span::styled("(no output)", style),
        ])];
    }
    let mut shown = rows.len();
    if !expand && shown > COLLAPSED {
        shown = COLLAPSED;
    }
    let mut out = Vec::new();
    for row in &rows[..shown] {
        for line in wrap(row, width.saturating_sub(3), style) {
            let mut spans = vec![Span::styled(" │ ", style)];
            spans.extend(line.spans);
            out.push(Line::from(spans));
        }
    }
    if shown < rows.len() {
        out.push(Line::from(vec![
            Span::styled(" │ ", style),
            Span::styled(format!("… +{} lines", rows.len() - shown), style),
        ]));
    }
    if out.is_empty() {
        out.push(Line::from(vec![
            Span::styled(" │ ", style),
            Span::styled("(no output)", style),
        ]));
    }
    out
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
        // The status bar: a spinner on the phase the turn is in right now.
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let spin = FRAMES[app.tick % FRAMES.len()];
        let text = if app.phase.is_empty() {
            format!(" {spin} {} ", app.status)
        } else {
            format!(" {spin} {} ", app.phase)
        };
        let status = widgets::Paragraph::new(Line::from(vec![Span::styled(
            text,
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
                    app.phase.clear();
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
                        app.phase.clear();
                        // Call indices restart each turn; the blocks they pointed at are past.
                        app.tool_blocks.clear();
                        app.tool_outputs.clear();
                        worker_alive = true;
                        spawn_turn(tx.clone(), agent, prompt);
                    }
                }
                KeyCode::Up => {
                    app.pinned = false;
                    app.scroll = app.scroll.saturating_sub(1);
                }
                KeyCode::Down => {
                    app.scroll = app.scroll.saturating_add(1);
                }
                KeyCode::PageUp => {
                    app.pinned = false;
                    app.scroll = app.scroll.saturating_sub(10);
                }
                KeyCode::PageDown => {
                    app.scroll = app.scroll.saturating_add(10);
                }
                KeyCode::Home => {
                    app.pinned = false;
                    app.scroll = 0;
                }
                // Tool output is collapsed to a few lines until the user asks for all of it.
                KeyCode::Tab => app.expand_tools = !app.expand_tools,
                _ => {}
            }
        }

        let size = terminal.size().map_err(|e| e.to_string())?;
        app.width = size.width;
        // The spinner only moves while a turn is running.
        if !app.idle {
            app.tick = app.tick.wrapping_add(1);
        }
        // Follow the newest line unless the user scrolled up to read.
        let total = app.lines().len() as u16;
        let view_rows = size.height.saturating_sub(1);
        let follow = total.saturating_sub(view_rows);
        if app.pinned {
            app.scroll = follow;
        } else {
            if app.scroll > follow {
                app.scroll = follow;
            }
            // Scrolling back down to the bottom resumes following.
            if follow > 0 && app.scroll >= follow {
                app.pinned = true;
            }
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
