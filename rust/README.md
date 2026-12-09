# Rust runtime and terminal UI for Freehand

Two crates, one feature set: **thinking**, **tool calls** and a **streaming answer**.

## `freehand-providers-rs` — the ported transcript code

`src/freehand/runtime/providers.py` ported to Rust with [rust-anything]. The gate compares the port
with the Python original: 464 recorded cases (and 301 held-out inputs) must match exactly, next to
fmt, clippy, tests and the "no recorded value written into the port, no runtime call, no spawned
program" checks.

```bash
export PATH="$HOME/.cargo/bin:$PATH"
rust-anything record .    # re-record from the Python original after it changes
rust-anything diff .      # compare the port with the recording
rust-anything gate .      # everything: fmt, clippy, tests, diff, coverage
```

`iter_sse` and `Chat.read_stream` stayed in Python for rust-anything (generator and callback
signatures); `freehand-rs` implements the same logic in Rust and checks it against the original in
`freehand-rs/tests/stream_parity.rs`.

## `freehand-rs` — the runtime and the TUI

| file | what it is |
| --- | --- |
| `src/stream.rs` | SSE framing and the Chat Completions reader: reasoning deltas, tool-call fragments, text deltas, usage, and the same failure modes as the original |
| `src/agent.rs` | the loop — system prompt, transcript, one streamed reply, the single `bash` tool, its output back into the transcript |
| `src/tools.rs` | `bash`, with the model-set timeout, each printed line forwarded while it still runs |
| `src/app.rs` | the terminal UI: OpenCode-style blocks — `✻` thinking, `⏺ bash <command>` with its output behind `│`, the answer under them — redrawn as events arrive |
| `src/client.rs` | the OpenAI-compatible HTTP client |
| `src/mock.rs` | the scripted provider behind `--mock` |
| `src/transcript.rs` | the ported converters, shared with the crate above |

```bash
cargo test                                  # 25 tests: Python parity, the loop, the screen, the tool
cargo run -- --mock "show me the thinking"  # no network, no key
cargo run -- "your prompt"                  # OPENAI_API_KEY (or FREEHAND_API_KEY) and a base URL
cargo run -- --plain "prompt"               # transcript to stdout instead of a TUI
cargo run -- --help                         # all flags: --base, --model, --effort, --system, --cwd
```

Keys: type at the `❯` prompt for the next turn, Esc or Ctrl+C quits, arrows and PageUp/PageDown
scroll the transcript (the view follows the newest line until you scroll up), and Tab shows a tool
call's output in full instead of its first lines. The status bar carries a spinner on what the turn
is doing: `thinking`, `running bash`, `writing`.

[rust-anything]: https://github.com/erkamyaman/rust-anything
