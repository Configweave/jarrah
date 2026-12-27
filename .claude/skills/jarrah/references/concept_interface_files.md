# Interface Files & jarrah.toml

_.jrhi files declare the host API so the LSP and `jarrah check` understand it._

The editor has never seen your host API. `ctx.write_interface("api.jrhi")` dumps
every registered signature into a `.jrhi` file — a strict, diff-friendly subset of
Jarrah syntax (declarations only, think `.d.ts`). A `jarrah.toml` next to your scripts
lists the interface files. Within one interface file, structs and enums can refer
to each other in any declaration order.


```rust
ctx.write_interface("api.jrhi")?;   // from your host's build/setup
```

```toml
# jarrah.toml next to your scripts
interfaces = ["api.jrhi"]
```

`jarrah check` and `jarrah lsp` read the manifest and typecheck scripts against the declared API — completions, hover, and goto-definition included. Regenerate `.jrhi` files in CI to keep them honest. The stdlib ships its own at `jarrah-std/jrhi/std.jrhi`.

Constants carry their value, not just their type — `const MAX_PANES: int = 16`. Module constants fold at compile time, so a declared value is what `jarrah check` folds into the script, and it must be the one the host registered.

A second name that the host gave a type with `alias_type` is one line, `type Vm = Machine`. The right side is the main name of a struct or enum, and the line can stand before or after that declaration. An unknown type or a name that is already taken gives an `E0271` diagnostic with its place in the file. The form belongs to interface files only: in a script it is the error `E0270`.

> [!NOTE]
> **Feature gates grant capability**
> Each stdlib module is a Cargo feature in jarrah-std (`math fs process json toml xml`, default all). Registering a module is what grants the capability — don't register `fs`, and scripts cannot touch the filesystem.

## Related

- [Embedding in Rust](../references/concept_embedding.md)

- [Interop: Data vs Opaque Types](../references/concept_interop_types.md)

- [The Type System](../references/concept_type_system.md)

[← Back to SKILL.md](../SKILL.md)
