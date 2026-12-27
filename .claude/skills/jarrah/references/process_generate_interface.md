# Generate .jrhi and wire up jarrah.toml

## Purpose

Give the LSP and `jarrah check` knowledge of your host API.

## Prerequisites

- A built Context with your registrations.

## Flowchart

![diagram](../_wdoc/process_generate_interface-diagram-1.svg)

## Steps

### Step 1: Write the interface from the Context

```rust
ctx.write_interface("api.jrhi")?;
```

This dumps every registered signature into a diff-friendly subset of Jarrah syntax (declarations only). Regenerate it in CI to keep it honest.

### Step 2: List it in jarrah.toml

```toml
# jarrah.toml next to your scripts
interfaces = ["api.jrhi"]
```

`jarrah check` and `jarrah lsp` read the manifest and typecheck scripts against the declared API — completions, hover and goto included.

> [!TIP]
> **Verification**
> Opening a script in an LSP-enabled editor gives completions and hover for your host functions; `jarrah check` flags misuse of them.

## Related

- [Interface Files & jarrah.toml](../references/concept_interface_files.md)

- [The Type System](../references/concept_type_system.md)

[← Back to SKILL.md](../SKILL.md)
