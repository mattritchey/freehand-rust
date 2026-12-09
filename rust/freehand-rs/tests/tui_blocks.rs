//! What the screen is made of: every event folds into a block, and the blocks render as the
//! wrapped lines the terminal draws. This is the data behind the three visible features.

use freehand_rs::agent::AgentEvent;
use freehand_rs::app::{App, Block};

fn rendered(app: &App) -> String {
    app.lines()
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<String>>()
        .join("\n")
}

fn app() -> App {
    let mut app = App::new("model · tokens".into());
    app.width = 40;
    app
}

fn finished(content: &str) -> AgentEvent {
    AgentEvent::TurnFinished {
        message: serde_json::json!({"role": "assistant", "content": content}),
        usage: serde_json::json!({}),
        model: None,
    }
}

#[test]
fn thinking_is_a_block_that_grows_as_it_streams() {
    let mut app = app();
    app.apply(AgentEvent::ThinkingStarted);
    app.apply(AgentEvent::ThinkingDelta("The user wants ".into()));
    app.apply(AgentEvent::ThinkingDelta("the directory.".into()));
    app.apply(finished(""));

    let text = rendered(&app);
    assert!(
        text.contains("✻ thought for"),
        "the closed header: {text:?}"
    );
    assert!(
        text.contains("The user wants the directory."),
        "the streamed text: {text:?}"
    );
    assert!(matches!(app.blocks[0], Block::Thinking { open: false, .. }));
}

#[test]
fn thinking_that_is_still_running_says_so_and_counts_up() {
    let mut app = app();
    app.apply(AgentEvent::ThinkingStarted);
    app.apply(AgentEvent::ThinkingDelta("hmm".into()));

    let text = rendered(&app);
    assert!(text.contains("✻ thinking"), "the open header: {text:?}");
    assert_eq!(app.phase, "thinking", "the status bar phase");
}

#[test]
fn a_tool_call_shows_its_command_and_its_output() {
    let mut app = app();
    app.apply(AgentEvent::ToolCallStarted {
        index: 0,
        id: "call_0".into(),
        name: "bash".into(),
    });
    app.apply(AgentEvent::ToolCallArguments {
        index: 0,
        arguments: r#"{"command":"echo hi"}"#.into(),
    });
    app.apply(AgentEvent::ToolFinished {
        index: 0,
        command: "echo hi".into(),
        output: "hi\n".into(),
        exit: Some(0),
        timed_out: false,
    });

    let text = rendered(&app);
    assert!(text.contains("⏺ bash"), "the tool name: {text:?}");
    assert!(text.contains("echo hi"), "the command: {text:?}");
    assert!(
        text.contains("│ hi"),
        "the output behind its rule: {text:?}"
    );
    assert!(
        matches!(app.blocks[0], Block::Tool { open: false, .. }),
        "the call closes when it runs"
    );
    assert!(
        matches!(app.blocks[1], Block::ToolOutput { .. }),
        "the output follows the call"
    );
}

#[test]
fn tool_output_streams_into_the_block_before_the_call_finishes() {
    let mut app = app();
    app.apply(AgentEvent::ToolCallStarted {
        index: 0,
        id: "call_0".into(),
        name: "bash".into(),
    });
    app.apply(AgentEvent::ToolCallArguments {
        index: 0,
        arguments: r#"{"command":"ls"}"#.into(),
    });
    app.apply(AgentEvent::ToolOutputDelta {
        index: 0,
        text: "one\n".into(),
    });
    app.apply(AgentEvent::ToolOutputDelta {
        index: 0,
        text: "two\n".into(),
    });

    let text = rendered(&app);
    assert!(text.contains("│ one"), "the first line: {text:?}");
    assert!(text.contains("│ two"), "the second line: {text:?}");

    // The final output replaces what streamed, and does not open a second block.
    app.apply(AgentEvent::ToolFinished {
        index: 0,
        command: "ls".into(),
        output: "one\ntwo\n".into(),
        exit: Some(0),
        timed_out: false,
    });
    let outputs = app
        .blocks
        .iter()
        .filter(|block| matches!(block, Block::ToolOutput { .. }))
        .count();
    assert_eq!(outputs, 1, "one output block: {:?}", app.blocks);
}

#[test]
fn long_tool_output_is_collapsed_until_it_is_expanded() {
    let mut app = app();
    let output = (0..20).map(|i| format!("line {i}\n")).collect::<String>();
    app.apply(AgentEvent::ToolCallStarted {
        index: 0,
        id: "call_0".into(),
        name: "bash".into(),
    });
    app.apply(AgentEvent::ToolFinished {
        index: 0,
        command: "seq 20".into(),
        output,
        exit: Some(0),
        timed_out: false,
    });

    let text = rendered(&app);
    assert!(text.contains("│ line 5"), "the first rows: {text:?}");
    assert!(!text.contains("line 19"), "the tail stays hidden: {text:?}");
    assert!(text.contains("… +"), "the collapsed tail: {text:?}");

    app.expand_tools = true;
    let text = rendered(&app);
    assert!(text.contains("│ line 19"), "everything expanded: {text:?}");
    assert!(!text.contains("… +"), "no tail marker: {text:?}");
}

#[test]
fn a_failed_or_killed_command_is_marked_on_its_header() {
    let mut failed = app();
    failed.apply(AgentEvent::ToolCallStarted {
        index: 0,
        id: "call_0".into(),
        name: "bash".into(),
    });
    failed.apply(AgentEvent::ToolFinished {
        index: 0,
        command: "false".into(),
        output: String::new(),
        exit: Some(1),
        timed_out: false,
    });
    let text = rendered(&failed);
    assert!(text.contains("exit 1"), "the failing exit code: {text:?}");

    let mut second = app();
    second.apply(AgentEvent::ToolCallStarted {
        index: 1,
        id: "call_1".into(),
        name: "bash".into(),
    });
    second.apply(AgentEvent::ToolFinished {
        index: 1,
        command: "sleep 99".into(),
        output: String::new(),
        exit: None,
        timed_out: true,
    });
    let text = rendered(&second);
    assert!(text.contains("killed"), "the timeout: {text:?}");
}

#[test]
fn the_answer_streams_under_the_thinking_and_the_status_line_updates() {
    let mut app = app();
    app.apply(AgentEvent::ThinkingStarted);
    app.apply(AgentEvent::ThinkingDelta("Short plan.".into()));
    app.apply(AgentEvent::TextDelta("The command ".into()));
    app.apply(AgentEvent::TextDelta("printed `hi`.".into()));
    app.apply(AgentEvent::TurnFinished {
        message: serde_json::json!({"role": "assistant", "content": "The command printed `hi`."}),
        usage: serde_json::json!({
            "input_tokens": 148,
            "input_tokens_details": {"cached_tokens": 96},
            "output_tokens": 63,
        }),
        model: Some("gpt-x".into()),
    });

    let text = rendered(&app);
    assert!(
        text.contains("The command printed `hi`."),
        "the answer: {text:?}"
    );
    assert_eq!(app.status, "gpt-x · in 148 (cached 96) · out 63");
    assert!(app.phase.is_empty(), "a finished turn has no phase");
}

#[test]
fn repeated_fragments_for_one_call_stay_in_one_block() {
    let mut app = app();
    // The reader reports the call's id on every fragment that carries it; the screen must not
    // open a new block each time.
    for _ in 0..3 {
        app.apply(AgentEvent::ToolCallStarted {
            index: 0,
            id: "call_0".into(),
            name: "bash".into(),
        });
    }
    app.apply(AgentEvent::ToolCallArguments {
        index: 0,
        arguments: r#"{"command":"#.into(),
    });
    app.apply(AgentEvent::ToolCallArguments {
        index: 0,
        arguments: r#""ls"}"#.into(),
    });
    app.apply(AgentEvent::ToolFinished {
        index: 0,
        command: "ls".into(),
        output: "a.txt\n".into(),
        exit: Some(0),
        timed_out: false,
    });

    let tools = app
        .blocks
        .iter()
        .filter(|block| matches!(block, Block::Tool { .. }))
        .count();
    assert_eq!(tools, 1, "one block per call: {:?}", app.blocks);
    assert_eq!(
        app.blocks.len(),
        2,
        "the call and its output: {:?}",
        app.blocks
    );
    match &app.blocks[0] {
        Block::Tool {
            name,
            arguments,
            open,
            ..
        } => {
            assert_eq!(name, "bash");
            assert_eq!(arguments, r#"{"command":"ls"}"#);
            assert!(!open, "the call closes when it runs");
        }
        other => panic!("expected the tool block, got {other:?}"),
    }
}

#[test]
fn long_text_is_wrapped_to_the_width_without_losing_anything() {
    let mut app = app();
    let piece = "word ".repeat(60);
    app.apply(AgentEvent::TextDelta(piece.clone()));

    let lines = app.lines();
    let width = lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.chars().count())
                .sum::<usize>()
        })
        .max()
        .unwrap_or(0);
    assert!(width <= 40, "every line fits: {width}");
    let flattened = lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let joined: Vec<&str> = flattened.split_whitespace().collect();
    let original: Vec<&str> = piece.split_whitespace().collect();
    assert_eq!(joined, original, "wrapping loses no text");
}
