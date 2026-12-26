# Faults

_Trappable VM-level errors delivered to the host with a stack trace; never panics, never caught by script._

VM-level **faults** — index out of bounds, division by zero, `unwrap()` on `None`,
aliasing violations at the host boundary — are trappable errors delivered to the host
with a stack trace. Script code never catches them, and they never panic the host.
Prefer the `Option`-returning APIs where failure is expected.


## What a fault looks like

`wscript run` renders a fault with the message, a source snippet at the fault site, and a full script stack trace (one frame per call, innermost first, each with `file:line:col`):

```text
Error: list index 10 out of bounds (len 3)
   ╭─[script.wscript:2:5]
 2 │     xs[10]
   │     ───┬──
   │        ╰──── fault raised here
───╯
stack trace (most recent call first):
  at inner  script.wscript:2:5
  at outer  script.wscript:6:5
  at main   script.wscript:11:5
```

Embedders get the same structure programmatically: `RuntimeError.trace` is a `Vec<TraceFrame>` (each a function name and an optional source span), innermost first, with `RuntimeError.span` mirroring the fault site. `vm.call*` returns `Err(Error::Runtime(_))` for faults.

## Resource limits

Runaway scripts fault trappably too. **Fuel:** `vm.set_fuel(Some(n))` budgets execution at one instruction = one fuel (structural ops like deep equality/clone/display are metered per element); running dry faults with "fuel exhausted", span and trace included. Fuel counts instructions, not time, so exhaustion is deterministic across machines. The tank belongs to the `Vm` and depletes across calls until reset — `vm.fuel()` reads the remainder; `set_fuel(None)` (the default) runs unmetered. **Call depth:** script recursion is capped by a configurable limit (`vm.set_call_depth_limit`, default `DEFAULT_CALL_DEPTH_LIMIT`); exceeding it faults instead of overflowing the native stack. Host→script re-entries (callbacks) are separately bounded at `REENTRY_DEPTH_LIMIT` (32). **Nesting:** values can be cyclic or very deep, so the operations that walk them stop with the fault "value nesting too deep": `==`, ordering, `clone()` and `str()` at 200 levels, and conversions between script and Rust values at `MAX_CONVERSION_DEPTH` (544) levels, where each `Vec`, `HashMap`, `Option`, `Result` and `#[derive(Script)]` data type is one level. A `json::Value::List` is two levels: the enum and its list. When the host converts outside a script call (a return value, `Shared::get`), the error is `Err(Error::Conversion(_))`.

## Related

- [Option, Result & ?](../references/concept_options_results.md)

- [Memory: Reference Counting & weak references](../references/concept_memory.md)

- [Embedding in Rust](../references/concept_embedding.md)

[← Back to SKILL.md](../SKILL.md)
