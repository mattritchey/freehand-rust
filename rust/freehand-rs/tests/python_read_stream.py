"""Run FreeHand's own Chat.read_stream over a fixture and print the result as JSON.

Used by tests/stream_parity.rs: the Rust reader must produce exactly what the original produces,
including the listener events. No network, no API key, no model.
"""

import json
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO / "src" / "freehand" / "runtime"))

import providers  # noqa: E402  (path set up above)


class FakeAgent:
    """Only `_on_stream` is used by read_stream."""

    def __init__(self):
        self.events = []

    def _on_stream(self, kind, payload):
        self.events.append({"kind": kind, "delta": payload.get("delta")})


def main():
    fixture = Path(sys.argv[1])
    agent = FakeAgent()
    chat = providers.Chat.__new__(providers.Chat)
    try:
        with fixture.open("rb") as handle:
            result = chat.read_stream(handle, agent)
    except Exception as exc:  # noqa: BLE001 - the test compares the class and the message
        print(json.dumps({"error": {"class": type(exc).__name__, "message": str(exc)}}))
        return
    print(json.dumps({"result": result, "events": agent.events}))


if __name__ == "__main__":
    main()
