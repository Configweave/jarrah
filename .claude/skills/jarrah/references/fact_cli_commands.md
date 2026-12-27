# The `jarrah` CLI

The `jarrah` binary compiles and runs scripts, type-checks them, drops into an interactive REPL, and serves a language server. `jarrah run` enables the full standard library; execution starts at `fn main()` and its `int` return becomes the process exit code (`unit` means 0).

| Command | Purpose | Example |
| --- | --- | --- |
| `run <script.jrh> [args…]` | Compile and execute a script with the full stdlib. Arguments after the path are read with `process::args()`. | `jarrah run script.jrh --verbose 3` |
| `check <script.jrh>` | Compile and type-check without running. Honors `jarrah.toml` and the `.jrhi` interfaces it lists, so host APIs are checked too. Non-zero exit on any error. | `jarrah check script.jrh` |
| `repl` | Interactive read-eval-print loop with bindings persisted across lines. | `jarrah repl` |
| `lsp` | Language server over stdio: diagnostics, hover, go-to-definition across script files, completions. Reads `jarrah.toml` / `.jrhi` for registered host APIs. | `jarrah lsp` |

## Related

- [Run a Jarrah script](../references/process_run_script.md)

- [Type-check a script (with host APIs)](../references/process_check_script.md)

- [Interface Files & jarrah.toml](../references/concept_interface_files.md)

- [Modules & use](../references/concept_modules.md)

[← Back to SKILL.md](../SKILL.md)
