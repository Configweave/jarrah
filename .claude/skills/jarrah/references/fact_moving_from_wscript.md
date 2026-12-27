# Moving from wscript

Jarrah was called wscript before. The language is the same: only names changed.

| What | Old name | New name |
| --- | --- | --- |
| Program | `wscript` | `jarrah` |
| Umbrella crate | `wscript` | `jarrah` |
| Other crates | `wscript-core`, `wscript-compiler`, `wscript-vm`, `wscript-std`, `wscript-macros`, `wscript-cli` | `jarrah-core`, `jarrah-compiler`, `jarrah-vm`, `jarrah-std`, `jarrah-macros`, `jarrah-cli` |
| Script file | `.wscript` | `.jrh` |
| Interface file | `.wscripti` | `.jrhi` |
| Project manifest | `wscript.toml` | `jarrah.toml` |
| REPL history file | `WSCRIPT_HISTORY`, or `wscript/history` in the state directory | `JARRAH_HISTORY`, or `jarrah/history` in the state directory |

The repository moved to `https://github.com/Configweave/jarrah`. The old address redirects to the new one. Use the new address for all Jarrah crates in your project because Cargo treats the two addresses as different sources.

## Files with an old name still work

The extensions `.wscript` and `.wscripti` and the manifest `wscript.toml` still work. Each file with an old name gives one warning, and the warning names the new file name. In a script it has the code `W0003`.

When you rename a file, change the paths to it too: `use "./x.wscript"` in scripts, and the `interfaces` list in the manifest. A bare `use x` needs no change. In each directory it looks for `x.jrh` first and then for `x.wscript`, and the manifest is found in the same way. A path that you write out loads exactly that file.

## Keep the code of a Rust project for now

A Rust project can use the new crate under the old name, so `use wscript::...` in its code stays as it is:

```toml
[dependencies]
wscript = { package = "jarrah", git = "https://github.com/Configweave/jarrah" }
```

A crate that uses `#[derive(Script)]` also needs this line in its crate root (`main.rs` or `lib.rs`), because the generated code names the crate `jarrah`:

```rust
extern crate wscript as jarrah;
```

## Changes in the Rust API

- The module `wscript_compiler::wscripti` is now `jarrah_compiler::jrhi`, and its type `WscriptiIndex` is `JrhiIndex`. The old names do not work.
- A `SourceResolver` that wraps `FsResolver` forwards the new method `old_name_beside`. Without it, there is no warning when a file with the old name is beside the one that is used.
- `W0003` is in the same list as the other diagnostics (`Compiled::warnings`, `CompileFailure::diags`), and it can be the first one. A host that shows only the first diagnostic filters on the severity.

## Environment variables for work on Jarrah itself

| Old name | New name |
| --- | --- |
| `WSCRIPT_REGEN_WSCRIPTI` | `JARRAH_REGEN_JRHI` |
| `WSCRIPT_REGEN_SNAP` | `JARRAH_REGEN_SNAP` |
| `WSCRIPT_REGEN_FUEL` | `JARRAH_REGEN_FUEL` |
| `WSCRIPT_FUZZ_SECONDS`, `WSCRIPT_FUZZ_SEED`, `WSCRIPT_FUZZ_TRACE` | `JARRAH_FUZZ_SECONDS`, `JARRAH_FUZZ_SEED`, `JARRAH_FUZZ_TRACE` |

These old variables do nothing now. `WSCRIPT_HISTORY` is different: the REPL reads the old history file when the new one does not exist yet and `JARRAH_HISTORY` is not set. It never changes the old file.

## Related

- [Workspace crates](../references/fact_crates.md)

- [The `jarrah` CLI](../references/fact_cli_commands.md)

- [Interface Files & jarrah.toml](../references/concept_interface_files.md)

- [Embedding in Rust](../references/concept_embedding.md)

[← Back to SKILL.md](../SKILL.md)
