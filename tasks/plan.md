# Implementation Plan: Rust `run_bash` lifecycle parity (V1)

Source spec: `SPEC-rust-run-bash.md` (approved 2026-12-10)

## Overview

Make Rust `run_bash` (`rust/freehand-rs/src/tools.rs:42-156`) mirror Python `tool_bash`
(`src/freehand/runtime/agent.py:1490-1570`): own process group at spawn, whole-group SIGKILL on
timeout, bounded post-exit drain (never block on grandchildren holding the pipes), and a
40 000-char head+tail output cap applied at the accumulator, the forwarding callback, and the
TUI block. Four sequential tasks; nothing here is worth parallelizing at this size.

**Task list target:** `tasks/todo.md` (local). `AGENTS.md` designates GitHub Issues on the fork
(`origin` = `mattritchey/freehand-rust`); `gh` works here (verified `gh repo view`), but these
tasks are single-session — mirror them as issues only if you ask.

## Architecture Decisions

- **Mirror Python's lifecycle, not its file mechanism.** Python returns when `bash` exits because
  output is a file, not pipes. Rust keeps live pipe streaming (the TUI needs it) but adopts the same
  contract: status-known ⇒ bounded grace drain (500 ms) ⇒ return, pumps detached. Detached
  grandchildren of a *successful* command survive (advertised `nohup … &` jobs, `tools.rs:16`);
  only timeout kills the group.
- **One capped accumulator, three consumers.** `OutputCap` (head 20 000 chars + rolling tail
  20 000 chars + dropped-char count) owns retention for the returned string, caps what
  `run_bash` forwards once the budget is spent, and is reused by `app.rs` for the `ToolOutput`
  slot — so the cap is defined once, like Python's `truncate_middle` (single definition,
  `agent.py:540-547`).
- **Group kill via std spawn + locked `libc`.** `CommandExt::process_group(0)` (std, Unix) sets
  pgid = child pid; timeout signals `kill(-pid, SIGKILL)` via `libc`, already in `Cargo.lock`
  (0.2.191 transitive) — promoted to a direct dep, no new download. Non-Unix keeps today's
  direct-child kill.
- **Model-visible text: parity only.** Truncation marker `…[N chars truncated]…` (pathless —
  Rust has no outfile); `[harness] killed after Ns` / `[harness] no output` notes unchanged;
  small outputs byte-identical. No tool-spec wording changes (item 3's slice owns dispatch names).
- **`cargo test` is the gate; no Python test can see this code.** Python suite untouched except
  the pyflakes-clean guard. Baseline: cargo 25 passed / 0 failed; pytest core
  694p / 1f-flake / 1s (pre-existing, unrelated paths).

## Task List

### Phase 1: Foundation (TDD)

- [ ] **Task 1:** Branch `improve/rust-run-bash`; new red tests in `tests/tools_stream.rs`
      (grandchild prompt-return, timeout group-kill marker, output cap + forwarding bound)
- [ ] **Task 2:** Implement in `tools.rs` — `OutputCap`, process-group spawn, group kill on
      timeout, bounded drain + detached pumps, forwarding cap; promote `libc` to a direct dep

### Checkpoint: After Tasks 1-2

- [ ] Red→green observed in `cargo test --test tools_stream` (red run bounded: old code blocks
      ~30s on the grandchild fixture — expected, not a hang of the harness)
- [ ] Existing 3 `tools_stream` tests pass **unmodified**
- [ ] `cargo test` green: 25 baseline + new; `cargo build` green

### Phase 2: Screen side

- [ ] **Task 3:** `app.rs` `ToolOutput` slot appends through `OutputCap` so retained screen
      text stays bounded during streaming, not only at `ToolFinished` replacement

### Checkpoint: After Task 3

- [ ] `cargo test` green incl. `tui_blocks`
- [ ] `grep` shows no remaining unbounded `push_str` accumulation on the tool-output path

### Phase 3: Review & delivery

- [ ] **Task 4:** Lockfile-diff review, dual review (`code-review-and-quality` +
      `security-and-hardening`), single commit of the planned files, push to `origin`
      (`mattritchey/freehand-rust`) only — never `upstream`, no tag, no `CHANGELOG.md`

### Checkpoint: Complete

- [ ] All spec Success Criteria 1-8 checked off
- [ ] `git status --short` shows only the planned slice staged; setup files
      (`AGENTS.md` block, `.agents/`, `docs/agents/`, `skills-lock.json`, `IMPROVEMENTS.md`)
      left as-is per the `mike_c` precedent unless you say otherwise
- [ ] Pushed to `origin` only; no merge, no tag — ready for human review

## Risks and Mitigations

| Risk | Impact | Mitigation |
|------|--------|------------|
| Bounded drain truncates legitimately buffered output on fast exit | Med | 500 ms grace + channel-empty check before detaching; existing streaming test asserts exact small output; cap test asserts head+tail presence |
| Detached pump threads leak per call when a grandchild holds pipes | Low | Threads exit on pipe EOF (group kill on timeout closes pipes; detached-job case exits when the job ends); receiver dropped so sends fail fast on next line |
| `kill(-pgid)` races child exit (pgid reuse / ESRCH) | Low | Ignore ESRCH; signal only on the timeout path while child unreaped; pgid==pid fresh from spawn |
| Forwarding cap freezes the live screen mid-command | Low | `ToolFinished` already replaces streamed text with final output (`app.rs:228`); frozen-at-cap interim screen is strictly better than unbounded growth |
| `libc` direct-dep promotion churns `Cargo.lock` | Low | Already locked at 0.2.191; Task 4 reviews the lock diff explicitly — any unrelated version change stops the slice |
| Red grandchild test blocks ~30s under old code | Low | Fixture uses `sleep 30` timeout 60: bounded, one-time cost of proving red |
| Marker wording is model-visible (AGENTS.md ask-first) | Low | Grill approved mirroring `truncate_middle`; pathless marker shape flagged in spec Assumption 3; small outputs unchanged |

## Open Questions

- None for the plan. (Follow-ups already parked in the spec's Out of Scope: dispatch-by-name is
  backlog item 3; cargo-in-CI is backlog item 7.)
