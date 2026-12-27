# Faults

_Trappable VM-level errors delivered to the host with a stack trace; never panics, never caught by script._

VM-level **faults** — index out of bounds, division by zero, `unwrap()` on `None`,
aliasing violations at the host boundary — are trappable errors delivered to the host
with a stack trace. Script code never catches them, and they never panic the host.
Prefer the `Option`-returning APIs where failure is expected.


## What a fault looks like

`jarrah run` shows the fault message, a source snippet when available, and the stack trace with the innermost call first. For more than 21 frames, it shows the first ten and last ten with a count of omitted frames. The host receives the full trace.

```text
Error: list index 10 out of bounds (len 3)
   ╭─[script.jrh:2:5]
 2 │     xs[10]
   │     ───┬──
   │        ╰──── fault raised here
───╯
stack trace (most recent call first):
  at inner  script.jrh:2:5
  at outer  script.jrh:6:5
  at main   script.jrh:11:5
```

Embedders get the same structure programmatically: `RuntimeError.trace` is a `Vec<TraceFrame>` (each a function name and an optional source span), innermost first, with `RuntimeError.span` mirroring the fault site. `vm.call*` returns `Err(Error::Runtime(_))` for faults.

## Resource limits

Runaway scripts fault trappably too. **Fuel:** `vm.set_fuel(Some(n))` budgets execution at one instruction = one fuel; running dry faults with "fuel exhausted", span and trace included. Work that grows with the data costs more: deep equality, clone and display charge 1 for each value visited. A copy charges 1 for each byte of a string and each element of a list or map, before the copy is made: string `+` and interpolation, `print`/`str`/`fmt` of strings, the width and the float precision of a `fmt` placeholder, methods that return a new string, list or map, and methods that first copy the receiver (`min`, `max` and each method that takes a function, but for the ones named next). The searches of a list (`contains`, `index_of`, `any`, `all`, `find`, `position`), `count` and `sum` copy nothing: they charge 1 for each element that they look at, and a search stops at the first element that decides. `sort` charges about n × log2(n). Not charged: data that is only read or moved in place (`==` on strings, `len`, `find` on a string, `reverse`, `insert`, `remove`) and what a host function does inside. Fuel counts work, not time, so exhaustion is deterministic across machines. The tank belongs to the `Vm` and depletes across calls until reset — `vm.fuel()` reads the remainder; `set_fuel(None)` (the default) runs unmetered. An optional hook, `VmConfig::refuel`, can fill the tank again each time a host function returns, so that the budget limits the work between two host calls. A hook that always gives `true` removes the limit on the whole run, and only a script that makes no host call still runs dry. See [embedding](../references/concept_embedding.md). **Memory:** `VmConfig { memory_limit: Some(bytes), ..VmConfig::default() }` limits what the values of scripts may take; past it the script faults with "memory limit exceeded", and the `Vm` can be used again. The default is `None`, no limit. Counted are strings, lists, maps, structs, enums, closures, `dyn` values and captured variables (64 bytes each plus the contents), the register stack, and the copies that a builtin makes while it runs. A value counts one time, as long as anything refers to it: a script, the host, or a cycle that nothing else reaches. Garbage does not count. Arguments from the host and results of host functions count from the moment that a script gets them. Not counted are the compiled script, the contents of opaque host values, what a host function allocates for itself, what the host puts into a value that the script already has (`Shared::set`), and the few bytes that a dead value keeps while a `weak` still refers to it. The sizes are close estimates. A large copy is checked before it is made, small allocations can pass the limit by 1/16 before the fault, and the process can need more for a moment, for example two times the size of a string while it is made. The limit makes each allocation slower, and it does not change what a script costs in fuel. **Call depth:** script recursion is capped by a configurable limit (`vm.set_call_depth_limit`, default `DEFAULT_CALL_DEPTH_LIMIT`); exceeding it faults with "stack overflow: too many nested calls" instead of overflowing the native stack. **Nested calls from native code:** script code that native code calls — a callback of a host function, a closure given to a builtin such as `map` or `sort_by`, a custom `Display`, `Eq` or `Ord` impl — uses native stack, so these calls together may nest only `REENTRY_DEPTH_LIMIT` (32) deep before they fault too. The default fits a thread with a 2 MiB stack; a host with more stack can raise `VmConfig::reentry_depth`. **Nesting:** values can be cyclic or very deep, so the operations that walk them stop with the fault "value nesting too deep": `==`, ordering, `clone()` and `str()` at 200 levels, and conversions between script and Rust values at `MAX_CONVERSION_DEPTH` (544) levels, where each `Vec`, `HashMap`, `Option`, `Result` and `#[derive(Script)]` data type is one level. A `json::Value::List` is two levels: the enum and its list. Below many nested calls from native code less stack is left, so there the limit of conversions goes down, to `MIN_CONVERSION_DEPTH` (128) levels at the lowest. When the host converts outside a script call (a return value, `Shared::get`), the error is `Err(Error::Conversion(_))`.

## Related

- [Option, Result & ?](../references/concept_options_results.md)

- [Memory: Reference Counting & weak references](../references/concept_memory.md)

- [Embedding in Rust](../references/concept_embedding.md)

[← Back to SKILL.md](../SKILL.md)
