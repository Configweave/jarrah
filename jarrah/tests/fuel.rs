//! Fuel accounting at the embedding boundary (PRD §5.2): what a control
//! transfer costs, and what a host sees when the tank runs dry.
//!
//! Fuel is charged at control transfers — a straight-line block at a time,
//! paid for by the jump, call or return that ends it. Every transfer arm
//! the dispatch loop has therefore gets a *family* of scripts here whose
//! only variable is how many times that transfer happens, and its cost is
//! asserted to be exactly affine in that count: `base + k * slope`.
//!
//! The pinned `slope` is a golden per-transfer number, and like any golden
//! number it moves when codegen changes — the failure message says so and
//! reports the observed fit. The real quarry is a *non-affine* cost: an arm
//! that forgets to charge flattens its slope (the transfer, and the block
//! it ends, become free), and one that forgets to restart the block bills
//! the same instructions twice or underflows into "fuel exhausted". Either
//! way the family stops fitting.
//!
//! `tests/fuel.snap` (`jarrah-cli/tests/fuel_snapshot.rs`) records what
//! the script corpus costs end to end; this suite isolates one transfer at
//! a time.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;

use jarrah::{Context, Error, Fault, HostCtx, Module, ScriptClosure, UnitExt, Vm, VmConfig};

/// Bigger than any case here needs, so nothing measured is a truncated
/// run. Fuel is charged in dispatched instructions, so the size of the
/// tank does not affect what a run costs.
const TANK: u64 = 1_000_000;

/// How many repetitions each family is measured at. Four points, so a cost
/// that is merely *monotonic* in the repetition count — an arm charging
/// something other than the block it ended — still fails to fit.
const REPS: [usize; 4] = [1, 2, 3, 4];

/// Host functions the families call: a plain host call, and one that calls
/// back into the VM (the re-entry path, where the dispatch loop hands its
/// tank to a nested run and takes back what is left).
fn hosts() -> Module {
    let mut m = Module::new("h");
    m.fn_("id", |x: i64| x);
    m.fn_(
        "apply",
        |ctx: &mut dyn HostCtx, cb: ScriptClosure<(i64,), i64>, x: i64| -> Fault<i64> {
            Fault(cb.call(ctx, (x,)))
        },
    );
    // Catches a callback fault and recovers, so the script runs on after
    // one: the tank has to have come back from the *failed* nested run.
    m.fn_(
        "or",
        |ctx: &mut dyn HostCtx, cb: ScriptClosure<(i64,), i64>, dflt: i64| -> i64 {
            cb.call(ctx, (1,)).unwrap_or(dflt)
        },
    );
    m
}

fn host_context() -> Context {
    Context::new().module(hosts())
}

/// Run `source`'s `main` against a full tank and report what it drew.
fn cost(ctx: &Context, source: &str) -> u64 {
    let unit = ctx
        .compile(source)
        .unwrap_or_else(|e| panic!("case does not compile: {e}\n--- source ---\n{source}"));
    let mut vm = Vm::new(ctx);
    vm.set_fuel(Some(TANK));
    vm.call_values(&unit, "main", vec![])
        .unwrap_or_else(|e| panic!("case faulted: {e}\n--- source ---\n{source}"));
    TANK - vm.fuel().expect("the VM was built metered")
}

/// One kind of control transfer, and a family of scripts whose only
/// variable is how many times the dispatch loop takes it.
struct Case {
    /// The dispatch arm, in the VM's own words.
    what: &'static str,
    /// The family: `k` repetitions of the transfer.
    source: fn(usize) -> String,
    /// Fuel a hypothetical `k = 0` member would cost — the fit's intercept,
    /// pinned so a change in the surrounding scaffolding is visible too.
    base: u64,
    /// Fuel one more repetition costs: the transfer itself plus the
    /// straight-line block it ends.
    slope: u64,
}

const TRANSFERS: &[Case] = &[
    Case {
        what: "a backward jump (a loop iteration)",
        source: backward_jump,
        base: 9,
        slope: 8,
    },
    Case {
        what: "a taken forward jump (an `if` whose body is skipped)",
        source: forward_jump,
        base: 5,
        slope: 2,
    },
    Case {
        what: "a script call and the return from it",
        source: script_call,
        base: 3,
        slope: 5,
    },
    Case {
        what: "a closure call (`CallValue`) and the return from it",
        source: closure_call,
        base: 4,
        slope: 6,
    },
    Case {
        what: "a dynamic-dispatch call (`CallVirtual`) and its return",
        source: virtual_call,
        base: 8,
        slope: 6,
    },
    Case {
        what: "a host call",
        source: host_call,
        base: 3,
        slope: 3,
    },
    Case {
        what: "a builtin call",
        source: builtin_call,
        base: 5,
        slope: 4,
    },
    Case {
        what: "a call returning unit (`RetUnit`), which a callee also \
               falls off the end of its code into",
        source: unit_return,
        base: 3,
        slope: 3,
    },
    Case {
        what: "an instruction inside a host→script re-entry (the callback \
               body draws from the caller's tank)",
        source: re_entry,
        base: 5,
        slope: 2,
    },
    Case {
        what: "a loop iteration inside a re-entrant callback that then \
               faults and is caught by the host (the tank comes back from \
               a nested run that ended in Err)",
        source: re_entry_caught,
        base: 16,
        slope: 8,
    },
];

/// `k` loop iterations: each one runs the body and takes the backward jump
/// that ends it.
fn backward_jump(k: usize) -> String {
    format!("fn main() -> int {{\n    let t = 0\n    for i in 0..{k} {{ t = t + 1 }}\n    t\n}}")
}

/// `k` `if`s over a condition that is false at runtime (so nothing is
/// constant-folded): the body is never dispatched, and all the repetition
/// costs is the taken jump over it.
fn forward_jump(k: usize) -> String {
    let mut body = String::from("fn main() -> int {\n    let t = 0\n    let never = t < 0\n");
    for _ in 0..k {
        body.push_str("    if never { t = t + 1 }\n");
    }
    body.push_str("    t\n}");
    body
}

/// `k` calls to a script function, each with its own `Ret`.
fn script_call(k: usize) -> String {
    let mut body = String::from("fn one() -> int { 1 }\nfn main() -> int {\n    let t = 0\n");
    for _ in 0..k {
        body.push_str("    t = t + one()\n");
    }
    body.push_str("    t\n}");
    body
}

/// `k` calls through a function value.
fn closure_call(k: usize) -> String {
    let mut body =
        String::from("fn main() -> int {\n    let f = |x: int| -> int { x + 1 }\n    let t = 0\n");
    for _ in 0..k {
        body.push_str("    t = f(t)\n");
    }
    body.push_str("    t\n}");
    body
}

/// `k` method calls on a `dyn` receiver — dispatched through the vtable.
fn virtual_call(k: usize) -> String {
    let mut body = String::from(
        "trait Beep { fn beep(self) -> int }\n\
         struct B { v: int }\n\
         impl Beep for B { fn beep(self) -> int { self.v } }\n\
         fn many(s: dyn Beep) -> int {\n    let t = 0\n",
    );
    for _ in 0..k {
        body.push_str("    t = t + s.beep()\n");
    }
    body.push_str("    t\n}\nfn main() -> int { many(B { v: 1 }) }");
    body
}

/// `k` host calls — charged 1 for the dispatch; what the host function
/// does internally is not metered.
fn host_call(k: usize) -> String {
    let mut body = String::from("use h\nfn main() -> int {\n    let t = 0\n");
    for _ in 0..k {
        body.push_str("    t = h::id(t)\n");
    }
    body.push_str("    t\n}");
    body
}

/// `k` builtin calls. Like a host call, the builtin arm leaves the
/// dispatch loop for native code that may re-enter it, so it ends its
/// block for the same reason.
fn builtin_call(k: usize) -> String {
    let mut body = String::from("fn main() -> int {\n    let xs = [1]\n    let t = 0\n");
    for _ in 0..k {
        body.push_str("    t = t + xs.len()\n");
    }
    body.push_str("    t\n}");
    body
}

/// `k` extra instructions in the body of a callback a *host function*
/// invokes. They are dispatched by a nested `execute`, which draws from
/// `Vm::fuel` — so they only show up in the bill if the outer loop handed
/// its tank over and took back what was left.
fn re_entry(k: usize) -> String {
    let adds = "+ 0 ".repeat(k);
    format!("use h\nfn main() -> int {{ h::apply(|x| x {adds}, 5) }}")
}

/// `k` calls to a function with no return value: the callee falls off the
/// end of its code, which the loop dispatches as `RetUnit`.
fn unit_return(k: usize) -> String {
    let mut body = String::from("fn nop() {}\nfn main() -> int {\n    let t = 0\n");
    for _ in 0..k {
        body.push_str("    nop()\n");
    }
    body.push_str("    t\n}");
    body
}

/// A callback that spends `k` loop iterations and *then* faults, with the
/// host catching the fault and returning a default. What it spent before
/// faulting has to reach the outer loop's bill: the nested run drew from
/// `Vm::fuel`, and the outer loop only sees that if it takes the tank back
/// on the error path as well as the success one.
fn re_entry_caught(k: usize) -> String {
    format!(
        "use h\n\
         fn burn(n: int) -> int {{\n    let t = 0\n    for i in 0..n {{ t = t + 1 }}\n    t\n}}\n\
         fn main() -> int {{ h::or(|x| burn({k}) / 0, -7) }}"
    )
}

/// The fit of a family's measurements, reported when it fails so the
/// pinned numbers can be updated (or disbelieved) without re-deriving
/// them by hand.
fn observed(measured: &[(usize, u64)]) -> String {
    measured
        .iter()
        .map(|(k, fuel)| format!("k={k}: {fuel}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[test]
fn every_transfer_charges_its_block() {
    let ctx = host_context();
    for transfer in TRANSFERS {
        let measured: Vec<(usize, u64)> = REPS
            .iter()
            .map(|&k| (k, cost(&ctx, &(transfer.source)(k))))
            .collect();
        for &(k, fuel) in &measured {
            let expected = transfer.base + k as u64 * transfer.slope;
            assert_eq!(
                fuel,
                expected,
                "{} cost {fuel} fuel at {k} repetition(s), not the pinned \
                 {} + {k} × {} = {expected}.\n  observed: {}\n\
                 A slope that collapsed means the arm stopped charging; one \
                 that grew means it charged a block twice or failed to \
                 restart it. If codegen changed instead, re-derive the fit.",
                transfer.what,
                transfer.base,
                transfer.slope,
                observed(&measured),
            );
        }
    }
}

#[test]
fn every_transfer_faults_one_fuel_short() {
    // Exhaustion surfaces at the charge point, so a tank sized to the
    // measured cost is exactly enough and one less is not — for every
    // transfer, not just for the straight-line block that used to be the
    // only case this was checked on.
    let ctx = host_context();
    for transfer in TRANSFERS {
        let source = (transfer.source)(REPS[REPS.len() - 1]);
        let exact = cost(&ctx, &source);
        let unit = ctx.compile(&source).unwrap();

        let mut vm = Vm::new(&ctx);
        vm.set_fuel(Some(exact));
        vm.call_values(&unit, "main", vec![]).unwrap_or_else(|e| {
            panic!(
                "{} did not fit in its own measured cost of {exact}: {e}",
                transfer.what
            )
        });
        assert_eq!(vm.fuel(), Some(0), "{} left fuel behind", transfer.what);

        let mut vm = Vm::new(&ctx);
        vm.set_fuel(Some(exact - 1));
        let err = vm
            .call_values(&unit, "main", vec![])
            .expect_err(transfer.what);
        assert!(
            err.to_string().contains("fuel exhausted"),
            "{} faulted with something other than exhaustion: {err}",
            transfer.what
        );
    }
}

// ---------------------------------------------------------- tank behaviour

#[test]
fn fuel_exhaustion_faults_with_trace() {
    let ctx = Context::new();
    let unit = ctx
        .compile(
            "fn spin() -> int { loop { } }\n\
             fn main() -> int { spin() }",
        )
        .unwrap();
    let mut vm = Vm::new(&ctx);
    vm.set_fuel(Some(1_000));
    let err = match vm.call_values(&unit, "main", vec![]) {
        Err(Error::Runtime(e)) => e,
        other => panic!("expected fuel exhaustion, got {other:?}"),
    };
    assert!(
        err.message.contains("fuel exhausted"),
        "unexpected message: {}",
        err.message
    );
    let names: Vec<&str> = err.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, ["spin", "main"]);
    assert!(err.span.is_some());
    assert_eq!(err.span, err.trace[0].span);
    assert_eq!(vm.fuel(), Some(0));
}

#[test]
fn fuel_zero_faults_before_any_call_completes() {
    let ctx = Context::new();
    let unit = ctx.compile("fn main() -> int { 0 }").unwrap();
    let mut vm = Vm::new(&ctx);
    vm.set_fuel(Some(0));
    let err = vm.call_unit::<_, i64>(&unit, "main", ()).unwrap_err();
    assert!(err.to_string().contains("fuel exhausted"), "{err}");
}

#[test]
fn fuel_default_is_unmetered() {
    let ctx = Context::new();
    let unit = ctx
        .compile(
            "fn main() -> int {\n\
                 let total = 0\n\
                 for i in 0..1000000 { total = total + 1 }\n\
                 total\n\
             }",
        )
        .unwrap();
    let mut vm = Vm::new(&ctx);
    assert_eq!(vm.fuel(), None);
    let n: i64 = vm.call_unit(&unit, "main", ()).unwrap();
    assert_eq!(n, 1_000_000);
    assert_eq!(vm.fuel(), None);
}

#[test]
fn fuel_depletes_across_calls() {
    // The tank belongs to the Vm, not to a call: host→script re-entry
    // (repeated ScriptFn calls) draws from the same budget until the
    // host sets it again.
    let ctx = Context::new();
    let unit = ctx
        .compile("fn add(a: int, b: int) -> int { a + b }\nfn main() {}")
        .unwrap();
    let mut vm = Vm::new(&ctx);
    let add: jarrah::ScriptFn<(i64, i64), i64> = unit.fn_handle("add").unwrap();

    vm.set_fuel(Some(1_000));
    assert_eq!(add.call(&mut vm, (1, 2)).unwrap(), 3);
    let after_one = vm.fuel().unwrap();
    assert!(after_one < 1_000);
    assert_eq!(add.call(&mut vm, (3, 4)).unwrap(), 7);
    let after_two = vm.fuel().unwrap();
    assert_eq!(1_000 - after_one, after_one - after_two);

    // A tank sized for one call exhausts on the second.
    let cost = 1_000 - after_one;
    vm.set_fuel(Some(cost + cost - 1));
    assert_eq!(add.call(&mut vm, (5, 6)).unwrap(), 11);
    let err = add.call(&mut vm, (7, 8)).unwrap_err();
    assert!(err.to_string().contains("fuel exhausted"), "{err}");
}

#[test]
fn fuel_fault_is_not_script_observable() {
    // Exhaustion is a VM fault, not a script-level Err: a script cannot
    // catch its way past its budget with Result/match.
    let ctx = Context::new();
    let unit = ctx
        .compile(
            "fn spin() -> Result[int, string] { loop { } }\n\
             fn main() -> int {\n\
                 match spin() {\n\
                     Ok(n) => n,\n\
                     Err(e) => -1,\n\
                 }\n\
             }",
        )
        .unwrap();
    let mut vm = Vm::new(&ctx);
    vm.set_fuel(Some(1_000));
    let err = vm.call_unit::<_, i64>(&unit, "main", ()).unwrap_err();
    assert!(err.to_string().contains("fuel exhausted"), "{err}");
}

#[test]
fn vm_is_reusable_after_fuel_exhaustion() {
    let ctx = Context::new();
    let unit = ctx
        .compile(
            "fn spin() -> int { loop { } }\n\
             fn burn() -> int { spin() }\n\
             fn add(a: int, b: int) -> int { a + b }\n\
             fn main() {}",
        )
        .unwrap();
    let mut vm = Vm::new(&ctx);

    vm.set_fuel(Some(500));
    let err = vm.call_unit::<_, i64>(&unit, "burn", ()).unwrap_err();
    assert!(err.to_string().contains("fuel exhausted"), "{err}");

    // Refuelled, the same Vm works as after any other fault...
    vm.set_fuel(Some(1_000));
    let n: i64 = vm.call_unit(&unit, "add", (20_i64, 22_i64)).unwrap();
    assert_eq!(n, 42);

    // ...and unmetered again with None.
    vm.set_fuel(None);
    let n: i64 = vm.call_unit(&unit, "add", (1_i64, 2_i64)).unwrap();
    assert_eq!(n, 3);
}

// ----------------------------------------------------------------- copies

/// What `op` costs with inputs of size `n`, without what it costs to make
/// the inputs: `s` is a string of `n` bytes, `cs` a list of its characters,
/// `ss` a list of `n` strings of one byte, and `m` a map of `n` entries.
fn cost_of(op: &str, n: usize) -> u64 {
    let setup = format!(
        "let s = \"{}\"\n\
         let cs = s.chars()\n\
         let ss = s.split(\"\")\n\
         let m: Map[int, int] = #{{}}\n\
         for i in 0..{n} {{ m[i] = i }}\n",
        "x".repeat(n)
    );
    let ctx = Context::new();
    let with = cost(&ctx, &format!("fn main() {{\n{setup}let r = {op}\n}}"));
    let without = cost(&ctx, &format!("fn main() {{\n{setup}}}"));
    with - without
}

#[test]
fn copies_charge_per_byte_and_element() {
    // Fuel for each byte or element of the input. An operation that visits
    // the values as well pays for that too.
    let cases = [
        ("s + s", 2),
        ("str(s)", 1),
        ("fmt(\"{}\", s)", 1),
        ("s.replace(\"x\", \"yy\")", 2),
        ("s.replace(\"y\", \"\")", 1),
        ("s.repeat(3)", 3),
        ("\"\".pad_left(s.len(), \"x\")", 1),
        ("s.trim()", 1),
        ("s.to_upper()", 1),
        ("s.slice(0, s.len())", 1),
        ("s.slice(0, 1)", 0),
        ("s.chars()", 1),
        ("s.split(\"\")", 2),
        ("s.split(\",\")", 1),
        ("ss.join(\"\")", 2),
        ("ss.join(\"--\")", 4),
        ("cs.concat(cs)", 2),
        ("cs.slice(0, cs.len())", 1),
        ("cs.clone()", 1),
        ("cs.contains('y')", 2),
        ("m.keys()", 1),
        ("m.values()", 1),
        ("m.clone()", 2),
        // Only read.
        ("s.len()", 0),
        ("s == s", 0),
        ("s.contains(\"y\")", 0),
        ("cs.len()", 0),
    ];
    for (op, per_unit) in cases {
        let (small, large) = (cost_of(op, 100), cost_of(op, 300));
        assert_eq!(
            large - small,
            200 * per_unit,
            "`{op}` costs {small} at size 100 and {large} at size 300"
        );
    }
}

#[test]
fn a_search_charges_only_the_elements_it_looks_at() {
    // The first element decides, so the length does not matter.
    for op in [
        "cs.contains('x')",
        "cs.index_of('x')",
        "cs.any(|c| true)",
        "cs.all(|c| false)",
        "cs.find(|c| true)",
        "cs.position(|c| true)",
    ] {
        assert_eq!(cost_of(op, 100), cost_of(op, 300), "`{op}`");
    }
}

#[test]
fn a_search_of_a_list_that_grows_exhausts_the_tank() {
    for search in ["any", "find", "position", "count"] {
        exhausts(&format!(
            "let xs = [1]\nlet r = xs.{search}(|x| {{ xs.push(x)\nfalse }})"
        ));
    }
    exhausts("let xs = [1]\nlet r = xs.all(|x| { xs.push(x)\ntrue })");
}

#[test]
fn a_format_spec_charges_the_width_and_the_precision() {
    let ctx = Context::new();
    let fmt = |spec: &str| {
        cost(
            &ctx,
            &format!("fn main() {{ let s = fmt(\"{{:{spec}}}\", 1.5) }}"),
        )
    };
    assert_eq!(fmt("300") - fmt("100"), 200);
    assert_eq!(fmt(".300") - fmt(".100"), 200);
}

/// Run `body` with a tank that pays for its instructions many times over,
/// but not for the data that it makes.
fn exhausts(body: &str) {
    let ctx = Context::new();
    let unit = ctx.compile(&format!("fn main() {{\n{body}\n}}")).unwrap();
    let mut vm = Vm::new(&ctx);
    vm.set_fuel(Some(100_000));
    let err = vm.call_values(&unit, "main", vec![]).expect_err(body);
    assert!(err.to_string().contains("fuel exhausted"), "{body}: {err}");
    assert_eq!(vm.fuel(), Some(0));
}

#[test]
fn doubling_a_string_or_a_list_exhausts_the_tank() {
    exhausts("let s = \"x\"\nfor i in 0..20 { s = s + s }");
    exhausts("let s = \"x\"\nfor i in 0..20 { s = s.replace(\"x\", \"xx\") }");
    exhausts("let s = [1]\nfor i in 0..20 { s = s.concat(s) }");
}

#[test]
fn sorting_charges_n_log_n() {
    // 2^10 elements take 11 levels and 2^12 take 13, whatever their order.
    let sort = |n: usize| {
        let source = |sort| format!("fn main() {{ let xs = \"x\".repeat({n}).chars(){sort} }}");
        let ctx = Context::new();
        cost(&ctx, &source("\nxs.sort()")) - cost(&ctx, &source(""))
    };
    assert_eq!(sort(1 << 12) - sort(1 << 10), (13 << 12) - (11 << 10));
}

// ---------------------------------------------------------- refuel hook

/// The budget of the refuel cases: enough for a few turns of their loops,
/// and far from enough for all of them.
const SMALL: u64 = 200;

/// Run `source`'s `main` on a tank of [`SMALL`] with a hook that gives
/// `answer`. Returns the result, how often the hook was asked, and the VM.
fn run_refuelled(source: &str, answer: bool) -> (Result<i64, Error>, u32, Vm) {
    let mut m = hosts();
    m.fn_("fail", || -> Result<i64, String> { Err("no".into()) });
    let ctx = Context::new().module(m);
    let unit = ctx
        .compile(source)
        .unwrap_or_else(|e| panic!("case does not compile: {e}\n--- source ---\n{source}"));
    let asked = Rc::new(Cell::new(0));
    let count = asked.clone();
    let mut vm = Vm::with_config(
        &ctx,
        VmConfig {
            fuel: Some(SMALL),
            refuel: Some(Box::new(move || {
                count.set(count.get() + 1);
                answer
            })),
            out: Box::new(|_, _| {}),
            ..VmConfig::default()
        },
    );
    let result = vm.call_unit(&unit, "main", ());
    (result, asked.get(), vm)
}

#[track_caller]
fn assert_exhausted(result: Result<i64, Error>) {
    match result {
        Err(Error::Runtime(e)) => assert_eq!(e.message, "fuel exhausted"),
        other => panic!("expected fuel exhaustion, got {other:?}"),
    }
}

const HOST_CALL_LOOP: &str = "use h\nfn main() -> int {\n    let t = 0\n    \
     for i in 0..1000 { t = t + h::id(1) }\n    t\n}";

#[test]
fn a_refill_lets_a_loop_of_host_calls_pass_its_budget() {
    let (result, asked, _) = run_refuelled(HOST_CALL_LOOP, true);
    assert_eq!(result.unwrap(), 1000);
    assert_eq!(asked, 1000);
}

#[test]
fn a_hook_that_gives_false_changes_nothing() {
    let (result, asked, vm) = run_refuelled(HOST_CALL_LOOP, false);
    assert_exhausted(result);
    assert!((1..1000).contains(&asked), "{asked}");
    assert_eq!(vm.fuel(), Some(0));
}

#[test]
fn a_loop_without_a_host_call_stops_with_the_hook() {
    // The host call before the loop refills one time, and only then.
    let (result, asked, _) = run_refuelled(
        "use h\nfn main() -> int {\n    let t = h::id(1)\n    loop { t = t + 1 }\n    t\n}",
        true,
    );
    assert_exhausted(result);
    assert_eq!(asked, 1);
}

#[test]
fn builtins_do_not_ask_the_hook() {
    let (result, asked, _) = run_refuelled(
        "fn main() -> int {\n    let xs = [1, 2].map(|x| x + 1)\n    print(str(xs))\n    xs.len()\n}",
        true,
    );
    assert_eq!(result.unwrap(), 2);
    assert_eq!(asked, 0);

    let (result, asked, _) = run_refuelled(
        "fn main() -> int { loop { print(str([1].map(|x| x))) }\n 0 }",
        true,
    );
    assert_exhausted(result);
    assert_eq!(asked, 0);
}

#[test]
fn an_error_value_of_a_host_function_asks_the_hook() {
    let (result, asked, _) = run_refuelled(
        "use h\nfn main() -> int {\n    let t = 0\n    \
         for i in 0..1000 { t = t + h::fail().unwrap_or(1) }\n    t\n}",
        true,
    );
    assert_eq!(result.unwrap(), 1000);
    assert_eq!(asked, 1000);
}

/// A host call in a run inside the run: `burn` leaves the inner tank nearly
/// dry before the call, so the work after it, in the inner run and in the
/// outer one, is only paid for when both go on with the new amount.
#[test]
fn a_refill_in_a_nested_run_reaches_the_outer_one() {
    let burn = "fn burn() -> int {\n    let t = 0\n    for i in 0..15 { t = t + 1 }\n    t\n}\n";
    let inner = "|x: int| -> int { let a = burn()\n let b = h::id(x)\n b + a - burn() }";
    for body in [
        // A builtin calls the script function.
        format!("[1, 2, 3].map({inner}).len() + burn() - 15"),
        // A host function calls it, and catches its fault or gives it on.
        format!("h::apply({inner}, 3) + burn() - 15"),
        format!("h::or({inner}, 3) + burn() + 2 - 15"),
    ] {
        let source = format!("use h\n{burn}fn main() -> int {{ let c = burn()\n {body} }}");
        let (result, asked, _) = run_refuelled(&source, true);
        assert_eq!(result.unwrap(), 3, "{source}");
        assert!(asked > 0);
        let (result, _, _) = run_refuelled(&source, false);
        assert!(result.is_err(), "the budget covers the case: {source}");
    }
}

#[test]
fn a_refill_in_a_nested_run_gives_the_outer_run_the_exact_amount() {
    // Only the host call inside `map` refills. What the outer run has at its
    // end is then the new amount less the few instructions after the call,
    // also when it had nearly nothing before.
    let (result, asked, vm) = run_refuelled(
        "use h\nfn main() -> int {\n    let t = 0\n    for i in 0..15 { t = t + 1 }\n    \
         [1].map(|x| h::id(x)).len()\n}",
        true,
    );
    assert_eq!(result.unwrap(), 1);
    assert_eq!(asked, 1);
    let left = vm.fuel().unwrap();
    assert!((SMALL - 10..SMALL).contains(&left), "{left}");
}

#[test]
fn a_refill_gives_the_amount_of_the_last_set_fuel() {
    let ctx = host_context();
    let unit = ctx.compile("use h\nfn main() -> int { h::id(7) }").unwrap();
    let mut vm = Vm::with_config(
        &ctx,
        VmConfig {
            fuel: Some(SMALL),
            refuel: Some(Box::new(|| true)),
            ..VmConfig::default()
        },
    );
    let mut left = |fuel: Option<u64>| {
        vm.set_fuel(fuel);
        let n: i64 = vm.call_unit(&unit, "main", ()).unwrap();
        assert_eq!(n, 7);
        vm.fuel()
    };
    let after = SMALL - left(Some(SMALL)).unwrap();
    assert!(after < 10, "{after}");
    assert_eq!(left(Some(5_000)), Some(5_000 - after));
    assert_eq!(left(Some(50)), Some(50 - after));
    // Unmetered: there is no tank to fill.
    assert_eq!(left(None), None);
}

#[test]
fn an_unmetered_vm_does_not_ask_the_hook() {
    let ctx = host_context();
    let unit = ctx.compile(HOST_CALL_LOOP).unwrap();
    let mut vm = Vm::with_config(
        &ctx,
        VmConfig {
            refuel: Some(Box::new(|| panic!("asked without fuel"))),
            ..VmConfig::default()
        },
    );
    let n: i64 = vm.call_unit(&unit, "main", ()).unwrap();
    assert_eq!(n, 1000);
}

#[test]
fn a_panic_in_the_hook_reaches_the_caller() {
    struct Cancelled;
    let ctx = host_context();
    for source in [
        "use h\nfn main() -> int { h::id(1) }",
        "use h\nfn main() -> int { [1].map(|x| h::id(x)).len() }",
        "use h\nfn main() -> int { h::or(|x| h::id(x), 1) }",
    ] {
        let unit = ctx.compile(source).unwrap();
        let mut vm = Vm::with_config(
            &ctx,
            VmConfig {
                fuel: Some(SMALL),
                refuel: Some(Box::new(|| resume_unwind(Box::new(Cancelled)))),
                ..VmConfig::default()
            },
        );
        let run = catch_unwind(AssertUnwindSafe(|| {
            vm.call_unit::<_, i64>(&unit, "main", ())
        }));
        let payload = run.expect_err("the panic of the hook was lost");
        assert!(payload.is::<Cancelled>(), "{source}");
    }
}
