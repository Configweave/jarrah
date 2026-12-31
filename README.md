# Jarrah

An embeddable, statically typed, Rust-flavored scripting language —
occupying the niche for Rust applications that Lua occupies for C
programs. Compiles to bytecode, runs on a register-based VM.

Jarrah is a hard, red Australian timber, and the language was called wscript
before: see [Moving from wscript](.claude/skills/jarrah/references/fact_moving_from_wscript.md).
What changed since v0.3.0 is in the [release notes of 0.4.0](docs/releases/0.4.0.md).

```rust
use math
use fs

struct Player { name: string, hp: int }

trait Damageable { fn take_damage(self, amount: int) }

impl Damageable for Player {
    fn take_damage(self, amount: int) {
        self.hp = math::imax(0, self.hp - amount)
    }
}

fn main() -> int {
    let p = Player { name: "wil", hp: 100 }
    let alias = p                  // reference semantics: same object
    alias.take_damage(30)
    fs::write("game.log", fmt("hp: {}", p.hp)).unwrap()   // p.hp == 70
    0
}
```

What sets it apart from Lua/Rhai/Rune:

1. **Static typing with inference** — type errors, *including misuse of
   host-registered APIs*, are caught when the script compiles, not when
   it runs. Annotations on function signatures only; local inference
   everywhere else. Exhaustive `match`, `Option`/`Result` with `?`.
2. **First-class Rust interop** — exposing host functions and types is
   one derive and one registration call with plain Rust signatures:

   ```rust
   #[derive(Script)]
   struct Point { x: i64, y: i64 }

   let mut m = Module::new("term");
   m.fn_("print_at", |x: i64, y: i64, s: &str| { /* ... */ });
   let ctx = Context::new().module(m);
   let unit = ctx.compile(source)?;   // ALL type errors surface here
   ```

3. **Rust-stripped syntax** — structs, enums, traits (incl. `dyn`
   dispatch), derives — familiar to Rust developers, learnable by anyone
   in an afternoon.
4. **No borrow checker** — Rc-based memory with free aliased mutation;
   the Lua/Python mental model. Cycles leak (documented); `weak[T]`
   provided.

## Crates

| crate | contents |
|---|---|
| `jarrah` | umbrella: embedding API (`Context`, `Vm`, `ScriptFn`, `Shared`), re-exports |
| `jarrah-core` | shared types: spans, diagnostics, type repr, bytecode, values, registry |
| `jarrah-compiler` | lexer, error-recovering parser, type checker, bytecode emitter |
| `jarrah-vm` | register-based VM (one per thread; `Context`/units shared across threads) |
| `jarrah-std` | stdlib: math, fs, process, json/toml/xml over one `Value` type — capability-style, feature-gated |
| `jarrah-macros` | `#[derive(Script)]` |
| `jarrah-cli` | the `jarrah` binary: `run`, `check`, `repl`, `lsp` |

## CLI

```sh
jarrah run script.jrh [args...]  # compile + execute (full stdlib)
jarrah check script.jrh          # compile only; honors jarrah.toml/.jrhi
jarrah repl                      # persistent-binding REPL
jarrah lsp                       # language server (diagnostics, hover,
                                 # goto-definition, completions)
```

## Documentation

The docs are a wdoc/WCL site: `docs/main.wcl` is the landing page and
`docs/wskills/jarrah/` the full reference (language tour, stdlib,
embedding guide, benchmarks), projected into a book, a Claude Code skill
(`.claude/skills/jarrah`), an overview deck and a training course.

- `just docs-serve` — live-preview the site (needs [`wcl`](https://wcl.dev)
  v0.33.2-alpha on PATH: the comment in the `justfile` says why)
- `just docs-build` — render it into `docs/_site/`
- [PRD](docs/PRD.md) — the design source of truth

## Building

Standard Rust toolchain: `cargo build`, `cargo test`, `cargo clippy`.
Examples live in `examples/` (run with `jarrah run`) and
`jarrah/examples/host_app.rs` (`cargo run -p jarrah --example host_app`).

`just ci::check` is the merge bar — format check, lint, tests, examples — and is
what CI runs, one job per part. `just --list ci` shows the parts individually.

The tests give random source text to the compiler for some seconds, with a fixed
seed. `just fuzz-run 600 7` does it for 600 seconds with seed 7.

### Releases

Releases are cut by CI from `main`; nothing is tagged by hand. An empty commit
carrying a trailer publishes a tag and the `jarrah` binaries for
`x86_64-unknown-linux-gnu` and `x86_64-pc-windows-msvc`:

```sh
git commit --allow-empty -m "chore: release" -m "pre-release: true"   # vX.Y.Z-alpha
git commit --allow-empty -m "chore: release" -m "release: true"       # vX.Y.Z
```

The version is the bump implied by the conventional commits since the last `v*`
tag. A push with neither trailer runs the checks and stops. `just release-stamp
<version>` is the manifest edit CI makes before building, if you want to
reproduce a release build locally.

## License

Jarrah is licensed under the MIT License. See [LICENSE](LICENSE) for the full
text. The license is set as `license = "MIT"` in `[workspace.package]` in
`Cargo.toml`.
