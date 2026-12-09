//! freehand-rs: a Rust runtime and terminal UI for a Freehand-style agent.
//!
//! It keeps the three things Freehand shows its user — thinking, tool calls and a streaming
//! answer — over one `bash` tool. `--mock` runs the whole thing without a network.

use std::io::{IsTerminal, Read, Write};

use freehand_rs::client::{ChatClient, HttpChatClient};
use freehand_rs::mock::MockClient;
use freehand_rs::{agent, app};

const SYSTEM: &str = "You are Freehand, an agent working in the user's terminal. \
                      Use the bash tool for every action. Think briefly, then act. \
                      When the work is done, answer in one short paragraph.";

struct Options {
    prompt: String,
    mock: bool,
    base: String,
    key: Option<String>,
    model: String,
    effort: Option<String>,
    system: String,
    cwd: String,
    plain: bool,
}

fn parse() -> Result<Options, String> {
    let mut prompt: Option<String> = None;
    let mut mock = false;
    let mut plain = false;
    let mut base = String::new();
    let mut key: Option<String> = None;
    let mut model = String::new();
    let mut effort: Option<String> = None;
    let mut system = SYSTEM.to_string();
    let mut cwd = ".".to_string();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| match args.next() {
            Some(value) => Ok(value),
            None => Err(format!("{name} needs a value")),
        };
        match arg.as_str() {
            "--mock" => mock = true,
            "--plain" => plain = true,
            "--base" => base = value("--base")?,
            "--api-key" => key = Some(value("--api-key")?),
            "--model" => model = value("--model")?,
            "--effort" => effort = Some(value("--effort")?),
            "--system" => system = value("--system")?,
            "--cwd" => cwd = value("--cwd")?,
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other if other.starts_with('-') => return Err(format!("unknown flag {other}")),
            other => {
                if prompt.is_some() {
                    return Err("only one prompt argument is allowed".into());
                }
                prompt = Some(other.to_string());
            }
        }
    }

    let prompt = match prompt {
        Some(prompt) => prompt,
        None if !std::io::stdin().is_terminal() => {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            text
        }
        None => {
            print!("> ");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            std::io::stdin()
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            line
        }
    };
    let prompt = prompt.trim().to_string();
    if prompt.is_empty() {
        return Err("no prompt given".into());
    }

    let base = if base.is_empty() {
        std::env::var("FREEHAND_API_BASE")
            .or_else(|_| std::env::var("OPENAI_BASE_URL"))
            .unwrap_or_else(|_| "https://api.openai.com/v1".into())
    } else {
        base
    };
    let key = key.or_else(|| {
        std::env::var("FREEHAND_API_KEY")
            .or_else(|_| std::env::var("OPENAI_API_KEY"))
            .ok()
    });
    let model = if model.is_empty() {
        std::env::var("FREEHAND_MODEL").unwrap_or_else(|_| "gpt-4o".into())
    } else {
        model
    };

    Ok(Options {
        prompt,
        mock,
        base,
        key,
        model,
        effort,
        system,
        cwd,
        plain,
    })
}

fn print_help() {
    println!(
        "freehand-rs [OPTIONS] [PROMPT]\n\n\
         Options:\n\
           --mock              run the scripted provider (no network, no key)\n\
           --plain             print the transcript as plain text instead of a TUI\n\
           --base URL          chat completions base (env FREEHAND_API_BASE)\n\
           --api-key KEY       API key (env FREEHAND_API_KEY)\n\
           --model NAME        model to call (env FREEHAND_MODEL)\n\
           --effort LEVEL      reasoning effort passed to the provider\n\
           --system TEXT       replace the system prompt\n\
           --cwd PATH          working directory for the bash tool\n\
           -h, --help          this text\n\n\
         Reads the prompt from stdin when it is piped. Keys in the TUI: q/Esc quit, \
         arrows/PageUp/PageDown scroll."
    );
}

fn main() {
    let options = match parse() {
        Ok(options) => options,
        Err(message) => {
            eprintln!("freehand-rs: {message}");
            std::process::exit(2);
        }
    };

    let client: Box<dyn ChatClient> = if options.mock {
        Box::new(MockClient::new())
    } else {
        Box::new(HttpChatClient::new(
            options.base.clone(),
            options.key.clone(),
            options.model.clone(),
            options.effort.clone(),
        ))
    };
    let cwd = std::path::PathBuf::from(&options.cwd)
        .canonicalize()
        .unwrap_or_else(|_| std::path::PathBuf::from(&options.cwd));
    let status = format!("{} · {}", client.label(), cwd.display());
    let agent = agent::Agent::new(client, cwd, options.system.clone(), options.effort.clone());

    if options.plain || !std::io::stdout().is_terminal() {
        if let Err(message) = plain_run(agent, &options.prompt) {
            eprintln!("freehand-rs: {message}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(message) = app::run(agent, options.prompt, status) {
        eprintln!("freehand-rs: {message}");
        std::process::exit(1);
    }
}

/// The same loop with the transcript printed line by line, for pipes and tests.
fn plain_run(mut agent: agent::Agent, prompt: &str) -> Result<(), String> {
    use agent::AgentEvent;
    let mut thinking = false;
    // Whether the tool printed while it ran: then the output is already on screen.
    let mut streamed = false;
    let mut emit = |event: AgentEvent| match event {
        AgentEvent::ThinkingStarted => {
            thinking = true;
            print!("\n[thinking] ");
        }
        AgentEvent::ThinkingDelta(piece) => print!("{piece}"),
        AgentEvent::ToolCallStarted { name, id, .. } => {
            thinking = false;
            print!("\n[tool {id}] {name} ");
        }
        AgentEvent::ToolCallArguments { arguments, .. } => print!("{arguments}"),
        AgentEvent::ToolOutputDelta { text, .. } => {
            if !streamed {
                println!();
            }
            streamed = true;
            print!("{text}");
        }
        AgentEvent::ToolFinished {
            output,
            exit,
            timed_out,
            ..
        } => {
            thinking = false;
            let note = match (exit, timed_out) {
                (_, true) => " [killed]".to_string(),
                (Some(0), false) => String::new(),
                (Some(code), false) => format!(" [exit {code}]"),
                (None, false) => String::new(),
            };
            if streamed {
                println!("[tool{note}]");
                streamed = false;
            } else {
                print!("\n[tool output{note}] {}\n", output.trim_end());
            }
        }
        AgentEvent::TextDelta(piece) => {
            // The answer starts on its own line after a thinking block.
            if thinking {
                thinking = false;
                print!("\n[answer] ");
            }
            print!("{piece}");
        }
        AgentEvent::TurnFinished { usage, model, .. } => {
            thinking = false;
            println!("\n[usage] {}", app::status_line(usage, model));
        }
        AgentEvent::Failed(message) => eprintln!("\n[error] {message}"),
    };
    let result = agent.run(prompt, &mut emit);
    println!();
    let _ = std::io::stdout().flush();
    result
}
