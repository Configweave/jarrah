# Embedding in Rust

_Context + Module + Vm: register host APIs, compile once (Send+Sync), run one Vm per thread; Session for projects whose scripts import each other._

Jarrah's reason to exist: exposing host functions and types is one derive and one
registration call, with plain Rust signatures, and **all** type errors — including
misuse of your host API — surface when the script compiles, not when it runs.


## The 60-second version

```rust
use jarrah::{Context, Module, Vm};

let mut m = Module::new("term");
m.fn_("clear", || { /* ... */ });
m.fn_("print_at", |x: i64, y: i64, s: &str| { /* ... */ });
m.const_("MAX_PANES", 16i64);

let ctx = Context::new()
    .module(jarrah::std_modules::math())
    .module(m);

let unit = ctx.compile(r#"
    use term
    use math
    fn main() -> int {
        term::print_at(1, 2, "hello")
        term::MAX_PANES
    }
"#)?;                                   // ← ALL type errors surface here

let mut vm = Vm::new(&ctx);
let n: i64 = vm.call_unit(&unit, "main", ())?;
```

## Naming parameters

A closure's parameter names live only in its source text, so `fn_` records positions: the generated interface and editor hovers show `atan2(a0: float, a1: float)`, which cannot tell a reader that the arguments are `(y, x)`. Declare the names alongside the closure to fix that — the rule of thumb is to annotate every registration taking two or more arguments (and every method taking one), and leave `|x: f64| x.sqrt()` alone.

```rust
m.fn_named("atan2", ["y", "x"], |y: f64, x: f64| y.atan2(x));
m.fn_named("clamp", ["x", "lo", "hi"], |x: f64, lo: f64, hi: f64| x.clamp(lo, hi));
m.fn_("sqrt", |x: f64| x.sqrt());   // one parameter — nothing to confuse

m.ty::<Config>()
 .method_named("get", ["key"], |c: &Config, key: &str| c.get(key));
```

Names are documentation, not type structure: `fn(int) -> int` is one type however its parameters are written. A count that disagrees with the closure's arity is a registration-time panic, not a script error.

## A second name for a type

When you rename a host type, scripts that use the old name stop compiling. Give the type its old name as a second name, after the type is registered:

```rust
let ctx = Context::new()
    .module(lab)                       // registers `Machine`
    .alias_type::<Machine>("Vm");      // scripts may also write `Vm`
```

Both names are the same type: a script may write either one wherever a type name stands, and a value of one is accepted where the other stands. There is no warning, and diagnostics and `str()` show the main name. `Session::builder()` has the same method. A name that is taken by a builtin type, a registered type or another second name is a registration-time panic, also when the other type is registered later. `Registry::alias_type(name, def)` returns that error instead. A second name changes no type or function number, so a unit still runs on a `Vm` whose context differs only in second names. The generated [interface file](../references/concept_interface_files.md) lists the second names.

## The pieces

| Piece | Role |
| --- | --- |
| `Context` | host registrations + compiler; `Send + Sync`, cheaply cloneable |
| `Session` | a `Context` **plus** the resolver its `use` imports go through — the multi-file path |
| `Module` | a named bag of functions, constants and types; scripts opt in with `use name` |
| `Vm` | per-thread execution; `!Send` (script values are `Rc`-managed) |
| `CompiledUnit` | the output of `ctx.compile(source)`; `Send + Sync` |

Nothing is ambient (capability-style): a script can only touch what you registered. Compile once, share the `Context` and `CompiledUnit` across threads, and spin one `Vm` per thread. See [interop types](../references/concept_interop_types.md) for exposing data, and the **Embed Jarrah in a Rust application** process for the full runbook.

A unit runs on a `Vm` built from the `Context` that compiled it, or from a `Context` with the same registrations in the same order. More registrations after those are allowed. On any other `Vm` the call is an error and no script code runs. Function values can go from one unit to another on the same `Vm`: each one runs in the unit that made it. A `Vm` that has not loaded that unit reports a fault. In a stack trace, the frames of a unit other than the one the host called have no source location. A script-declared struct or enum value belongs to the unit that made it: to use one in another unit, pass it as a `dyn` value or convert it through a host type. Without that, the other unit can show a wrong type name or run the wrong `Display`, `Eq` or `Ord` implementation, because it reads the type number in its own table.

## Embedding a project

Everything above is the single-source path, and it stays the right one when the host owns the whole script: `Context` + `compile` + `Vm::new` is smaller and is not going anywhere. Reach for a `Session` when the script is a \*project\* — an entry file that `use`s other script files, resolved against source roots. A `Context` answers "what has the host registered?"; a session answers the larger question "how is this project compiled?", because it holds the registrations **and** the import resolver, wired once and kept together so the two cannot be paired wrongly.

```rust
use jarrah::{Session, VmConfig};

// In place of the `Context::new()` above: the same `m`, wired into a session.
let session = Session::builder()
    .module(jarrah::std_modules::math())
    .module(m)
    .src_roots(vec!["scripts/lib".into()])   // where `use helper` is searched,
    .build();                                // after the importing file's own dir

// The whole import graph compiles into one unit. `path` is what diagnostics
// name and what relative imports resolve against — it need not exist on disk.
let source = std::fs::read_to_string("scripts/main.jrh")?;
let compiled = session.compile("scripts/main.jrh", &source)?;
session.run(&compiled, VmConfig::default());
```

`compiled.unit` is the same `CompiledUnit` as before, so `Vm`, `call`, `fn_handle` and the rest are unchanged — `session.context()` hands back a `Context` when you want to drive the VM yourself. `compiled.sources` carries every file's text for rendering a diagnostic or a fault trace across the graph, and `session.analyze(path, source)` returns the checker's tables however partial, which is what an editor wants. Sessions are cheap to clone (both halves are behind an `Arc`), so a tool holding state in a mutex clones one rather than rebuilding it. A resolver of your own implements `SourceResolver::resolve`; one that wraps another resolver forwards `resolve_in` too, which also gets the entry path.

## Which files an import can read

**The default reads the disk.** A session without an explicit resolver, or with `src_roots`, resolves imports through `FsResolver`, whether or not you registered the `fs` module. It loads a file only when its canonical path is below the directory of the entry path or below a source root, so `..`, an absolute path or a symbolic link does not lead out. An entry path with no directory part, such as `<repl>`, means the working directory of the process. The file must also end in `.jrh`, or have the ending of the entry path.

The text of each loaded file is in `compiled.sources`, or in `CompileFailure::sources`, and a rendered diagnostic shows lines of it. For scripts that you do not trust, keep nothing but scripts in those directories, or read no disk at all: `.resolver(NoImports)` refuses each import, and a resolver of your own can serve them from memory. To share scripts from a directory beside the entry file's, name that directory in `src_roots`.

## Calling script from Rust

```rust
// One-shot, types checked at the boundary:
let n: i64 = vm.call(&unit, "compute", (5i64, "scale"))?;

// Hot path — typed handle, signature verified once at lookup:
use jarrah::UnitExt;
let on_key: jarrah::ScriptFn<(KeyEvent,), bool> = unit.fn_handle("on_key")?;
let quit = on_key.call(&mut vm, (key_event,))?;   // cheap thereafter
```

Generic script fns (`fn f[T]`) are not callable from the host — wrap them in a monomorphic script fn.

## Script callbacks (host functions taking closures)

A host function can receive a script closure and invoke it: declare a `ScriptClosure<Args, Ret>` parameter and take `&mut dyn HostCtx` as the \*first\* Rust parameter (it does not appear in the script-visible signature):

```rust
use jarrah::{Fault, HostCtx, ScriptClosure};

m.fn_(
    "retry",
    |ctx: &mut dyn HostCtx, cb: ScriptClosure<(i64,), bool>, times: i64| -> Fault<bool> {
        for i in 0..times {
            match cb.call(ctx, (i,)) {
                Ok(true) => return Fault(Ok(true)),
                Ok(false) => continue,
                Err(e) => return Fault(Err(e)),   // propagate script faults
            }
        }
        Fault(Ok(false))
    },
);
```

Scripts see `fn retry(fn(int) -> bool, int) -> bool` — a mis-typed closure is a **compile-time** error like any other host signature misuse. Faults inside the callback arrive as a `HostError` carrying the callback's stack trace (propagate for one coherent trace, or match and recover); callback instructions draw fuel from the same tank; host→script re-entries nest at most `REENTRY_DEPTH_LIMIT` (32) deep, counted together with the closures and trait impls that builtins call, so mutual recursion faults trappably instead of overflowing the native stack.

## Refilling fuel after a host call

A fuel budget stops a script that spins, but it also stops a script that runs for hours and does its work through host calls. The optional hook `VmConfig::refuel` turns the budget into a limit on the work between two host calls:

```rust
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use jarrah::{Vm, VmConfig};

let stop = Arc::new(AtomicBool::new(false));   // the host keeps a clone to end the run

let mut vm = Vm::with_config(&ctx, VmConfig {
    fuel: Some(1_000_000),
    // Asked each time a host function returns: fill the tank again?
    refuel: Some(Box::new(move || !stop.load(Ordering::Relaxed))),
    ..VmConfig::default()
});
```

On `true` the tank goes back to the amount that it was last set to, by `VmConfig::fuel` or `vm.set_fuel`. On `false` nothing changes. The refill also counts for the runs around the host call, for example when a `map` callback or a callback of another host function made it. The VM asks after each host function, also when it returned an error. It does not ask after a builtin (`map`, `str`, `print`), and it does not ask while the `Vm` has no fuel limit. The functions of the standard library modules (`math`, `time` and the others) are host functions, so they ask the hook too.

**A hook that always gives `true` removes the limit on the whole run.** A script that calls a host function in an endless loop then never runs out of fuel. Give `false` when the run must end, or panic in the hook to end it at once: the panic goes through to the caller of the `Vm`, as a panic in a host function does.

## Examples

### Embedding — register a module and call a script function

Register a host `Module`, fold in a stdlib module, compile (all type errors surface here), then run `main` on a per-thread Vm.

```rust
use jarrah::{Context, Module, Vm};

let mut m = Module::new("term");
m.fn_("clear", || { /* ... */ });
m.fn_("print_at", |x: i64, y: i64, s: &str| { /* ... */ });
m.const_("MAX_PANES", 16i64);

let ctx = Context::new()
    .module(jarrah::std_modules::math())
    .module(m);

let unit = ctx.compile(r#"
    use term
    fn main() -> int {
        term::print_at(1, 2, "hello")
        term::MAX_PANES
    }
"#)?;                                   // ← ALL type errors surface here

let mut vm = Vm::new(&ctx);
let n: i64 = vm.call_unit(&unit, "main", ())?;
```

**Expected:** n == 16. Calling `term::print_at("oops", 1, 2)` would instead be a compile error.

## Related

- [Interop: Data vs Opaque Types](../references/concept_interop_types.md)

- [Interface Files & jarrah.toml](../references/concept_interface_files.md)

- [Modules & use](../references/concept_modules.md)

- [The Type System](../references/concept_type_system.md)

[← Back to SKILL.md](../SKILL.md)
