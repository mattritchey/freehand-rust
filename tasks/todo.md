# tasks/todo.md — Rust `run_bash` lifecycle parity (V1)

Source spec: `SPEC-rust-run-bash.md` · Plan: `tasks/plan.md` · Lane B · 2026-12-10
Tasks tracked locally (see plan.md note on GitHub Issues).

## Task 1: Branch + red tests for hang, group-kill, and cap

**Description:** Create `improve/rust-run-bash` from current HEAD. In
`rust/freehand-rs/tests/tools_stream.rs`, using the existing `lines()` harness (`:9-21`), add:
(a) `(sleep 30) & echo hi` with 60s timeout — must return <5s, `exit=Some(0)`, output contains
`hi`; (b) `sleep 30 & wait` shape with a marker grandchild
(`sh -c 'sleep 2; touch <tmpdir>/marker' & wait`, timeout 1) — returns `timed_out` in <5s and the
marker must not exist 3s later; (c) `seq 1 100000` — returned output ≤40_000 chars + marker,
contains `1\n2\n`, `100000`, `chars truncated`, and total forwarded chars <200_000.
Run against current `tools.rs` and observe red (bounded: (a) blocks ~30s under old code).

**Acceptance criteria:**
- [ ] All three new tests fail on current code for the stated reasons (elapsed / marker appears /
      output unbounded), verified by running them
- [ ] Existing 3 tests in the file untouched and still passing
- [ ] Branch is `improve/rust-run-bash`

**Verification:**
- [ ] `cargo test --manifest-path rust/freehand-rs/Cargo.toml --test tools_stream` (red observed)
- [ ] `git branch --show-current`

**Dependencies:** None
**Files likely touched:** `rust/freehand-rs/tests/tools_stream.rs`
**Estimated scope:** S (1 file)

## Task 2: Implement lifecycle parity in `tools.rs`

**Description:** In `rust/freehand-rs/src/tools.rs`: spawn with `process_group(0)` on Unix
(`cfg(unix)`; fallback unchanged elsewhere); on timeout `libc::kill(-pid, SIGKILL)` (ignore
ESRCH) instead of direct-child kill; after status is known, drain with `recv_timeout(10ms)`
until channel disconnect or a 500 ms post-exit deadline, then drop the receiver and detach pump
handles (no join); accumulate output through a new `OutputCap` (head 20 000 + rolling tail
20 000 chars + dropped count, `finish()` emits Python-parity marker
`…[N chars truncated]…`); stop forwarding to `on_output` once forwarded chars pass the budget.
Preserve `[harness] killed after Ns` / `[harness] no output` notes and small-output bytes.
Add `libc = "0.2"` to `Cargo.toml` direct deps (already locked).

**Acceptance criteria:**
- [ ] Grandchild test returns <5s with correct exit/output; detached grandchild of a successful
      command is not killed (no group signal on the exit path)
- [ ] Timeout test: group dead (marker absent), `timed_out=true`, return <5s
- [ ] Cap test: returned ≤40_000 chars + marker with head and tail present; forwarded <200_000 chars
- [ ] Existing 3 tests pass unmodified; `cargo test` all green (25 baseline + 3 new)

**Verification:**
- [ ] `cargo test --manifest-path rust/freehand-rs/Cargo.toml --test tools_stream`
- [ ] `cargo test --manifest-path rust/freehand-rs/Cargo.toml`
- [ ] `cargo build --manifest-path rust/freehand-rs/Cargo.toml`

**Dependencies:** Task 1
**Files likely touched:** `rust/freehand-rs/src/tools.rs`, `rust/freehand-rs/Cargo.toml`,
`rust/freehand-rs/Cargo.lock`
**Estimated scope:** S–M (3 files)

## Checkpoint: After Tasks 1-2

- [ ] Red→green observed; full cargo suite green; build green
- [ ] Report status before Task 3

## Task 3: Bound the TUI `ToolOutput` block in `app.rs`

**Description:** The screen slot at `rust/freehand-rs/src/app.rs:198-200` accumulates streamed
text unboundedly until `ToolFinished` replaces it. Route slot appends through
`tools::OutputCap` (same 40_000 budget) so retained screen text is bounded *during* streaming;
rendering reads the capped view. `ToolFinished` replacement semantics (`app.rs:228ff`) unchanged.

**Acceptance criteria:**
- [ ] No unbounded `push_str` remains on the tool-output streaming path (`grep` evidence)
- [ ] `cargo test` green including `tui_blocks`; small transcripts render byte-identically

**Verification:**
- [ ] `cargo test --manifest-path rust/freehand-rs/Cargo.toml`
- [ ] `grep -n "push_str" rust/freehand-rs/src/app.rs` reviewed (other blocks out of scope)

**Dependencies:** Task 2 (exports `OutputCap`)
**Files likely touched:** `rust/freehand-rs/src/app.rs` (and `tools.rs` only if the cap API needs a variant)
**Estimated scope:** S (1–2 files)

## Checkpoint: After Task 3

- [ ] Full cargo suite + build green; report before review/delivery

## Task 4: Lockfile review, dual review, commit, push

**Description:** Review the `Cargo.lock` diff (expect only the `libc` direct-dep edge, no version
churn — stop if more appears). Full gates, independent dual-lens review of the diff
(`code-review-and-quality` + `security-and-hardening`), resolve/record findings, one commit,
push to `origin` only.

**Acceptance criteria:**
- [ ] `cargo test` (28 tests) and `cargo build` green; `uv run pyflakes src tests .github/scripts` clean
- [ ] Spec Success Criteria 1-8 each checked; lockfile diff reviewed and cited in the report
- [ ] One commit on `improve/rust-run-bash` with exactly the planned files
      (`SPEC-rust-run-bash.md`, `tasks/plan.md`, `tasks/todo.md`, `rust/freehand-rs/src/tools.rs`,
      `rust/freehand-rs/src/app.rs`, `rust/freehand-rs/Cargo.toml`, `rust/freehand-rs/Cargo.lock`,
      `rust/freehand-rs/tests/tools_stream.rs`); pushed `git push origin improve/rust-run-bash` —
      never `upstream`, no tag, no `CHANGELOG.md` edit, no merge

**Verification:**
- [ ] `cargo test` && `cargo build` && pyflakes
- [ ] `git status --short` && `git log -1 --stat` && `git diff HEAD~1 -- rust/freehand-rs/Cargo.lock | head`
- [ ] `git push origin improve/rust-run-bash` succeeds; `git ls-remote upstream improve/rust-run-bash` empty

**Dependencies:** Tasks 1, 2, 3
**Files likely touched:** none new (process task; the commit carries the 8 files above)
**Estimated scope:** S

## Checkpoint: Complete

- [ ] All spec Success Criteria 1-8 met
- [ ] Only planned files committed; setup/survey files untouched
- [ ] Branch on `origin` (`mattritchey/freehand-rust`), no merge, no tag — handed to the human
