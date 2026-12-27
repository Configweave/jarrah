# Workspace crates

| Crate | Contents |
| --- | --- |
| `jarrah` | umbrella: embedding API (`Context`, `Vm`, `ScriptFn`, `Shared`), re-exports |
| `jarrah-core` | shared types: spans, diagnostics, type repr, bytecode, values, registry |
| `jarrah-compiler` | lexer, error-recovering parser, type checker, bytecode emitter |
| `jarrah-vm` | register-based VM (one per thread; `Context`/units shared across threads) |
| `jarrah-std` | stdlib: math, fs, process, json/toml/xml — capability-style, feature-gated |
| `jarrah-macros` | `#[derive(Script)]` |
| `jarrah-cli` | the `jarrah` binary: `run`, `check`, `repl`, `lsp` |

## Related

- [Embedding in Rust](../references/concept_embedding.md)

[← Back to SKILL.md](../SKILL.md)
