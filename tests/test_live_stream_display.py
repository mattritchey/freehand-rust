"""Live display of streamed thinking and forming tool calls (Chat/Zen/LM Studio route)."""
from __future__ import annotations

import io
import json
from types import SimpleNamespace

from rich.console import Console

from freehand import ui
from freehand.runtime import providers


def sse(*chunks):
    lines = []
    for chunk in chunks:
        lines.append(("data: " + (chunk if isinstance(chunk, str) else json.dumps(chunk)) + "\n").encode())
        lines.append(b"\n")
    return lines


class StubAgent:
    def __init__(self):
        self.events = []

    def _on_stream(self, kind, data):
        self.events.append((kind, data))

    def _check_cancel(self):
        pass


def test_chat_stream_emits_forming_tool_call_events():
    agent = StubAgent()
    chunks = [
        {"choices": [{"delta": {"reasoning_content": "let me look\n"}}]},
        {"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "call_1", "type": "function",
             "function": {"name": "ba", "arguments": ""}}]}}]},
        {"choices": [{"delta": {"tool_calls": [
            {"index": 0, "function": {"name": "sh", "arguments": "{\"command\": \"echo "}}]}}]},
        {"choices": [{"delta": {"tool_calls": [
            {"index": 0, "function": {"arguments": "hi\"}"},
             "extra_content": {"google": {"thought_signature": "sig"}}}]},
            "finish_reason": "tool_calls"}]},
        "[DONE]",
    ]
    resp = providers.Chat().read_stream(sse(*chunks), agent)
    kinds = [k for k, _ in agent.events]
    assert "response.output_item.added" in kinds
    deltas = [d for k, d in agent.events if k == "response.function_call_arguments.delta"]
    assert [d["delta"] for d in deltas] == ["", "{\"command\": \"echo ", "hi\"}"]
    assert deltas[-1]["name"] == "bash" and deltas[-1]["output_index"] == 0
    assert deltas[-1]["call_id"] == "call_1"
    added = next(d for k, d in agent.events if k == "response.output_item.added")
    assert added["item"]["type"] == "function_call" and added["output_index"] == 0
    # assembly unchanged, vendor fields kept
    call = resp["output"]["tool_calls"][0]
    assert call["function"] == {"name": "bash", "arguments": "{\"command\": \"echo hi\"}"}
    assert call["extra_content"] == {"google": {"thought_signature": "sig"}}
    assert resp["output"]["reasoning_content"] == "let me look\n"


def test_anthropic_relay_emits_forming_tool_call_events():
    agent = StubAgent()
    kinds = {}
    relay = providers.Anthropic.relay
    relay(agent, SimpleNamespace(type="content_block_start", index=1,
                                 content_block=SimpleNamespace(type="tool_use", name="bash", id="toolu_1")), kinds)
    relay(agent, SimpleNamespace(type="content_block_delta", index=1,
                                 delta=SimpleNamespace(type="input_json_delta",
                                                       partial_json="{\"command\": \"ls\"}")), kinds)
    relay(agent, SimpleNamespace(type="content_block_stop", index=1), kinds)
    assert agent.events[0][0] == "response.output_item.added"
    assert agent.events[0][1]["item"]["name"] == "bash"
    delta = next(d for k, d in agent.events if k == "response.function_call_arguments.delta")
    assert delta["delta"] == "{\"command\": \"ls\"}" and delta["name"] == "bash" and delta["output_index"] == 1


def renderer(buf, **kw):
    return ui.Renderer(Console(file=buf, force_terminal=False, width=100, highlight=False), **kw)


def test_live_thinking_text_shows_dim_and_is_not_repeated_at_settle():
    buf = io.StringIO()
    r = renderer(buf, live=True)
    r("stream", {"event": "response.reasoning_summary_part.added", "data": {}})
    r("stream", {"event": "response.reasoning_summary_text.delta",
                 "data": {"delta": "first thought line\nsecond thought"}})
    assert "first thought line" in buf.getvalue()          # live, before the step ends
    r("stream", {"event": "response.reasoning_summary_part.done", "data": {}})
    r("stream", {"event": "response.output_text.delta", "data": {"delta": "Answer.\n"}})
    out = buf.getvalue()
    assert out.count("first thought line") == 1
    assert out.count("second thought") == 1


def test_thinking_off_shows_nothing():
    buf = io.StringIO()
    r = renderer(buf, live=True, thinking="off")
    r("stream", {"event": "response.reasoning_summary_text.delta", "data": {"delta": "secret thought\n"}})
    r("stream", {"event": "response.reasoning_summary_part.done", "data": {}})
    r.settle()
    assert "secret thought" not in buf.getvalue()


def test_forming_tool_call_shows_in_activity_line_then_hands_over():
    buf = io.StringIO()
    r = renderer(buf, live=True)
    r("stream", {"event": "response.output_item.added",
                 "data": {"output_index": 0, "item": {"type": "function_call", "name": "bash",
                                                       "call_id": "call_1", "arguments": ""}}})
    r("stream", {"event": "response.function_call_arguments.delta",
                 "data": {"output_index": 0, "name": "bash", "delta": "{\"command\": \"echo "}})
    assert "bash" in r.doing() and "echo" in r.doing()
    r("stream", {"event": "response.function_call_arguments.delta",
                 "data": {"output_index": 0, "name": "bash", "delta": "hi\x1b[31m\"}"}})
    assert "\x1b" not in r.doing()                          # model text is sanitized
    r("tool_start", {"name": "bash", "args": {"command": "echo hi"}})
    assert r.doing() == "Running"                           # forming preview handed over, not duplicated
    r("tool_end", {"name": "bash", "args": {"command": "echo hi"}, "result": "hi\n[exit 0, 0.1s]"})


def test_json_events_include_tool_call_deltas():
    buf = io.StringIO()
    j = ui.JsonEvents(buf)
    j("stream", {"event": "response.output_item.added",
                 "data": {"output_index": 0, "item": {"type": "function_call", "name": "bash",
                                                       "call_id": "call_1"}}})
    j("stream", {"event": "response.function_call_arguments.delta",
                 "data": {"output_index": 0, "name": "bash", "call_id": "call_1",
                          "delta": "{\"command\": \"ls\"}"}})
    events = [json.loads(line) for line in buf.getvalue().splitlines()]
    assert events[0] == {"type": "tool_call_start", "name": "bash", "index": 0, "call_id": "call_1"}
    assert events[1]["type"] == "tool_call_delta" and events[1]["delta"] == "{\"command\": \"ls\"}"
    assert events[1]["name"] == "bash"
