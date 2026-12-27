# CLAUDE.md

Project context for Claude Code.

## Project Purpose

**Jarrah** is a scripting language implemented in Rust. The product
requirements live in `docs/PRD.md` — read that first; it is the source of
truth for language design and scope.

## Status

v1 complete: all seven PRD milestones (M1–M7) are implemented and tested —
core pipeline, data types, traits/Rc semantics, Rust interop, stdlib,
tooling (REPL/LSP/jarrah.toml), and polish (diagnostics/docs/benchmarks).

## Layout

Cargo workspace per PRD §2: `jarrah` (umbrella/embedding API), `jarrah-core`
(shared types/bytecode/values), `jarrah-compiler`, `jarrah-vm`, `jarrah-std`,
`jarrah-macros` (`#[derive(Script)]`), `jarrah-cli` (binary `jarrah`),
`benchmarks`. Script behaviour tests live in `tests/scripts/*.jrh`; three
suites consume that corpus — `jarrah-cli/tests/scripts.rs` asserts output via
`// expect:` directives, `jarrah-cli/tests/fuel_snapshot.rs` records what
each script costs to run in `tests/fuel.snap`, so adding a script means
regenerating that table too, and `jarrah-cli/tests/verify_corpus.rs` checks
that what the emitter produced for it is in range. Every `.jrh` directly
in that directory is run as an entry by all three, so files that exist only to
be `use`d by another script live in `tests/scripts/modules/`.
Docs are authored in wdoc/WCL: `docs/main.wcl` is the landing site and
`docs/wskills/jarrah/` the reference model (language, stdlib, CLI, embedding),
projected into a book, the committed `.claude/skills/jarrah` skill, a deck and
a training course. `just docs-serve` previews; `just skill-build` regenerates
the skill (delete `.claude/skills/jarrah` first — stale files aren't wiped).

## Conventions

- Ticket-branch development, driven by the aciddog kanban board: work happens
  on a branch named for the ticket id (`t-…`) in that ticket's worktree at
  `.tree/<ticket-id>`, and lands on `main` through a pull request. Never commit
  or push directly to `main` — the board's Tests and Review stages gate every
  change, and a direct push bypasses them.
- Standard Rust toolchain: `cargo build`, `cargo test`, `cargo clippy`,
  `cargo fmt`.
  When you update Rust in the build container, update `channel` in
  `rust-toolchain.toml` to match. GitHub Actions reads that file in every Rust job.
- `just ci::check` is the merge bar — format check, lint, tests, examples. It
  lives in `.just/ci/mod.just`; its recipes are in `.just/shared.just` so both
  the module and the root justfile can import them. `.github/workflows/ci.yml`
  fans the same recipes out one check job per part, so the two cannot drift. Its
  release jobs are the exception and inline their steps — they have no local
  counterpart to drift from.
- Regenerate the stdlib interface after changing registrations:
  `JARRAH_REGEN_JRHI=1 cargo test -p jarrah-cli --test jrhi_gen`.
- Regenerate the fuel table after adding a corpus script or changing what
  execution costs: `just fuel-regen`. Fuel is observable behaviour — a moved
  number in `tests/fuel.snap` is a behavioural diff to review, not noise.
- `jarrah-cli/tests/fuzz.rs` gives random and mutated scripts to the compiler,
  with a fixed seed and a time limit in `just ci::check`. After a change to the
  lexer, parser, checker or emitter, run it longer: `just fuzz-run <seconds>
  <seed>`. Its header says how to find the input of a failure.
- Releases are trailer-gated CI, never a hand-made tag. An empty commit on
  `main` carrying `pre-release: true` (or `release: true`) makes
  `.github/workflows/ci.yml` compute the version from the conventional commits
  since the last `v*` tag, build the `jarrah` binaries and cut the GitHub
  release; a push with neither trailer only runs the checks. That empty commit
  is the **one** thing pushed straight to `main` — it carries no tree change, so
  there is nothing for the board's stages to gate. Never add a `release:`
  trailer on a repo's behalf — `/afk-release` cuts pre-releases, a human
  promotes them.

## Agent skills

### Issue tracker

Issues live in GitHub Issues for `Configweave/wscript`, driven via the `gh`
CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The five canonical roles, each label string equal to its name. See
`docs/agents/triage-labels.md`.

### Domain docs

Single-context: `CONTEXT.md` and `docs/adr/` at the repo root. See
`docs/agents/domain.md`.
