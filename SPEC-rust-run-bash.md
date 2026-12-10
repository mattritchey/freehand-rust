# Spec: Rust `run_bash` — process-group kill, bounded drain, capped output — V1

Status: proposed · 2026-12-10 · Backlog item 1 of `IMPROVEMENTS.md` · Lane B (`spec-driven-development`)

## Objective

`rust/freehand-rs/src/tools.rs:42-156` (`run_bash`) diverges from the Python original
(`src/freehand/runtime/agent.py:1490-1570` `tool_bash`) in three load-bearing ways:

1. **It can hang long after the command exits.** Timeout kills only the direct `bash -c` child
   (`tools.rs:108` `child.kill()`), then `:129-135` drains the channel until both pump threads
   see EOF. A surviving grandchild holding the pipes — `(sleep 300) & echo hi` — makes bash exit
   instantly (`try_wait` returns) while the drain blocks ~300s, wedging the turn thread; Esc/Ctrl-C
   then orphans the grandchild. Python never waits on pipes: output goes to a file, `p.wait()` returns
   when bash exits, group already isolated via `start_new_session=True` (`agent.py:1519`).
2. **Output is unbounded in three places** — the returned `String` (`tools.rs:101,114`), the
   transcript message (`agent.rs:188-192`), and the TUI `ToolOutput` block (`app.rs:198-200`, replaced
   only at `ToolFinished`). `seq 1e8`/`yes` grows all three without limit. Python reads back at most
   4 MB (`agent.py:1557-1562`) and truncates to `tool_output_max_chars` (default 40 000) before the
   transcript (`agent.py:1568`, `truncate_middle` at `agent.py:540-547`).
3. **Timeout kills only the shell.** `sleep 300 & wait` at timeout leaves the `sleep` alive
   (direct-child kill only). Python `os.killpg(..., SIGKILL)`s the whole group (`agent.py:1525,1533,1541`).

**User story:** as an operator of the Rust TUI, a tool call always returns — promptly when bash exits
even if a detached grandchild holds the pipe, and at the timeout with the whole process group dead —
and neither the transcript nor the screen accumulates unbounded output.

**Success looks like:** `run_bash` mirrors Python's lifecycle semantics (own process group, group kill
on timeout, prompt return on bash exit, bounded middle-truncated output) with cargo tests pinning the
grandchild, timeout-group, and cap behaviors; all 25 baseline cargo tests stay green.

## Assumptions

1. **Grill decisions (2026-12-10, recorded):** group-kill + bounded drain + output cap mirroring
   Python — not group-kill-only, not defer-as-prototype.
2. **Detached grandchildren of a *successful* command survive on purpose.** The tool spec advertises
   `nohup … &` long jobs (`tools.rs:16`), and Python returns while they keep writing to the outfile.
   Rust parity: on normal bash exit, return promptly without killing the group; the pumps detach.
3. **Truncation marker is parity-shaped, pathless.** Python's marker reads
   `…[N chars truncated; full output: PATH]…` (`agent.py:547`); Rust keeps no outfile, so the marker is
   `…[N chars truncated]…`. This is new model-visible text on the truncation path only — flagged here
   because AGENTS.md makes model-visible wording ask-first; the grill's "mirroring `truncate_middle`"
   approval covers the shape. Small outputs are byte-identical to today.
4. **`libc` becomes a direct dependency.** `process_group(0)` spawn is std-only
   (`std::os::unix::process::CommandExt`), but signalling a group needs `kill(-pgid, SIGKILL)` —
   `libc 0.2.191` is already in `Cargo.lock` transitively (via crossterm/ratatui). No new download,
   one-line `Cargo.toml` addition; lockfile diff reviewed in the slice. (Python-runtime stdlib rule
   does not apply to Rust.)
5. **Unix-first.** `cfg(unix)` gets group spawn+kill; non-Unix keeps today's direct-child kill
   (documented fallback). The drain/cap fixes apply on all platforms.
6. **Cap char, not byte.** Python's `tool_output_max_chars` counts characters and truncates on char
   boundaries; Rust mirrors with `chars()` counting. Pump lines are already whole UTF-8-lossy strings
   (`tools.rs:78`), so no boundary splitting is introduced.

## Tech Stack

Rust 2024 edition, std + `libc` (direct dep, already locked at 0.2.191). No other deps.
Python side untouched (`runtime/` constraints irrelevant here).

## Commands

```
Test (focused):  cargo test --manifest-path rust/freehand-rs/Cargo.toml --test tools_stream
Test (full):     cargo test --manifest-path rust/freehand-rs/Cargo.toml
Build check:     cargo build --manifest-path rust/freehand-rs/Cargo.toml
Python guard:    uv run pyflakes src tests .github/scripts   # untouched, must stay clean
Baseline:        cargo 25 passed/0 failed; pytest core 694p/1f-flake/1s (unchanged code paths)
```

## Project Structure

```
SPEC-rust-run-bash.md            → this spec (root, committed with the slice)
tasks/plan.md, tasks/todo.md     → plan + tasks (Phase 2, after approval)
rust/freehand-rs/src/tools.rs    → process-group spawn/kill, bounded drain, OutputCap accumulator
rust/freehand-rs/src/app.rs      → ToolOutput slot appends through the same cap (~:198-200)
rust/freehand-rs/Cargo.toml      → + libc = "0.2" direct dep (already in Cargo.lock)
rust/freehand-rs/Cargo.lock      → regenerated by cargo, diff reviewed (no version churn expected)
rust/freehand-rs/tests/tools_stream.rs → new tests: grandchild prompt-return, group kill,
                                   output cap; existing 3 tests must pass unmodified
```

## Code Style

Dense *why*-comments (house style, `tools.rs:67-69`); a small capped accumulator instead of raw
`String` growth:

```rust
// Output retained for the transcript: first + last halves of a 40_000-char budget, mirroring
// Python's truncate_middle (agent.py:540) — the model gets the start and the end of a long
// result, never an unbounded string. Forwarding to the screen is capped by the same budget
// in app.rs so a `yes` cannot grow the TUI block either.
const OUTPUT_MAX_CHARS: usize = 40_000;

pub struct OutputCap { head: String, tail: String, dropped: usize /* chars */ }
impl OutputCap {
    pub fn push(&mut self, text: &str) { /* append; spill oldest tail chars into dropped count */ }
    pub fn finish(self, note: Option<&str>) -> String {
        // head + (dropped>0 ? "\n…[dropped chars truncated]…\n" : "") + tail + note handling as today
    }
}
```

Spawn/kill shape (Unix):

```rust
#[cfg(unix)]
std::os::unix::process::CommandExt::process_group(&mut cmd, 0); // pgid == child pid
// timeout: unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) }  (ignore ESRCH)
// non-unix timeout: child.kill() as today
```

Drain shape: after status is known (exit or timeout-kill), `recv_timeout(10ms)` until the channel
disconnects **or** a 500 ms post-exit deadline passes; then drop the receiver and detach the pump
handles (no `join`). On timeout the group kill closes the pipes, so pumps EOF and exit on their own.

## Testing Strategy

Repo convention: integration tests in `rust/freehand-rs/tests/tools_stream.rs`, calling `run_bash`
directly with a recording `on_output` closure (existing harness at `tools_stream.rs:9-21`).
**TDD (lane B):** new tests first, observed red against current `tools.rs`, then implement.

- **Grandchild prompt return:** `(sleep 30) & echo hi` with a 60s timeout must return in <5s with
  `exit=Some(0)`, output containing `hi`, and the grandchild still alive is *not* asserted (detached
  jobs survive by design) — instead assert return wall-time only. (Old code blocks the full 30s:
  red by construction, bounded at 30s worst case in the red run.)
- **Timeout kills the group:** `sleep 30 & wait` with timeout 1 must return `timed_out=true` in <5s,
  and the backgrounded `sleep` must be dead afterward (assert via a marker: grandchild is
  `sh -c 'sleep 2; touch <tmp>/marker'` — after return + 3s, marker must not appear).
- **Output cap:** `seq 1 100000` → returned `output` ≤ 40_000 chars + marker, starts with `1\n2\n`,
  ends with `100000`, contains `chars truncated`, and the forwarded callback text is likewise bounded
  (count forwarded chars < 200_000, generous bound vs today's ~690k).
- **Regression:** existing 3 tests (`tools_stream.rs:23-78`) pass unmodified — small-output text
  byte-identical, `[harness] no output` / `[harness] killed after Ns` notes unchanged.
- **Full gates:** `cargo test` (25 baseline + new), `cargo build`, pyflakes clean (Python untouched).

## Boundaries

- **Always:** red→green observed in `cargo test`; `git status --short` before commit; branch
  `improve/rust-run-bash`; stage only this slice's files; push only to `origin`
  (`mattritchey/freehand-rust`) — **never `upstream`** (`microsoft/FreeHand`); no tag (repo rule:
  push/tag only when asked — the slice push is asked-for by "do the same", re-confirm at push time).
- **Ask first:** changing the 40_000 cap or the marker wording; touching `agent.rs` dispatch
  (backlog item 3 — separate slice); adding any dependency beyond direct-`libc`; killing detached
  grandchildren of successful commands; anything model-visible beyond the truncation marker.
- **Never:** edit `CHANGELOG.md`; read credential files (`~/.freehand/auth.json`); commit `.venv`/
  `target/` artifacts; weaken or delete an existing test to get green; merge or tag.

## Success Criteria

1. `cargo test` exits 0: 25 baseline + new `tools_stream` tests (grandchild, group-kill, cap), 0 failed.
2. `(sleep 30) & echo hi` (timeout 60) returns in <5s, `exit=Some(0)`, output contains `hi`.
3. `sleep 30 & wait` (timeout 1) returns `timed_out=true` in <5s; backgrounded grandchild dead
   (marker file never appears).
4. `seq 1 100000` returned output ≤ 40_000 chars + marker; contains head (`1\n2\n`), tail (`100000`),
   and `chars truncated`; forwarded text bounded.
5. Existing 3 `tools_stream` tests pass unmodified (small outputs byte-identical; harness notes unchanged).
6. `Cargo.toml` gains only `libc = "0.2"`; `Cargo.lock` diff shows no unrelated version churn
   (reviewed in the commit).
7. `uv run pyflakes src tests .github/scripts` still clean; Python tree untouched.
8. Diff reviewed under `code-review-and-quality` + `security-and-hardening`; committed on
   `improve/rust-run-bash`, pushed to `origin` (`mattritchey`) only. No merge, no tag, no `CHANGELOG.md`.

## Out of Scope (Deferred)

- Rust tool dispatch on `name` / malformed-JSON errors (backlog item 3 — next slice candidate).
- `app.rs` double-wrap-per-frame quadratic rendering (review Optional) — separate perf slice.
- Killing process group on TUI Esc/Ctrl-C mid-turn (turn-thread cancellation design) — the bounded
  drain makes the turn return on its own; explicit cancel wiring is a later decision.
- `timeout_seconds` → Python's `timeout_s` naming (model-visible tool spec — ask-first, separate).
- Wiring `freehand-providers-rs` / cargo CI job (backlog item 7).

## Open Questions

None outstanding. Resolved at grill (2026-12-10): group-kill + bounded drain + Python-parity output cap.
Assumption 3 (pathless truncation marker) is the one judgment call — flagged for approval here.
