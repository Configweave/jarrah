//! VM behavior through the public API: fault traces, unwinding, the call
//! depth limit and fuel metering.

use wscript_core::bytecode::CompiledUnit;
use wscript_core::registry::Registry;
use wscript_vm::{Vm, VmConfig};

fn compile(src: &str) -> CompiledUnit {
    wscript_compiler::compile(src, &Registry::new())
        .unwrap_or_else(|d| panic!("test script failed to compile: {d:?}"))
        .unit
}

fn vm() -> Vm {
    Vm::new(&Registry::new(), VmConfig::default())
}

#[test]
fn fault_carries_span_and_trace() {
    let unit = compile("fn main() -> int {\n    let z = 0\n    10 / z\n}");
    let err = vm().call_name(&unit, "main", vec![]).unwrap_err();
    assert_eq!(err.message, "division by zero");
    assert!(!err.trace.is_empty());
    assert_eq!(err.trace[0].function, "main");
    assert!(err.trace[0].span.is_some());
    assert_eq!(err.span, err.trace[0].span);
}

#[test]
fn fault_trace_is_innermost_first() {
    let unit = compile(
        "fn inner() -> int { 1 / 0 }\n\
         fn outer() -> int { inner() }\n\
         fn main() -> int { outer() }",
    );
    let err = vm().call_name(&unit, "main", vec![]).unwrap_err();
    let names: Vec<&str> = err.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, ["inner", "outer", "main"]);
}

#[test]
fn fault_unwinds_frames_vm_reusable() {
    let unit = compile("fn boom() -> int { 1 / 0 }\nfn ok() -> int { 42 }");
    let mut vm = vm();
    assert!(vm.call_name(&unit, "boom", vec![]).is_err());
    // The fault must have unwound its frames; the same VM keeps working.
    let v = vm.call_name(&unit, "ok", vec![]).unwrap();
    assert!(matches!(v, wscript_core::value::Value::Int(42)));
}

#[test]
fn call_depth_limit_faults() {
    let unit = compile("fn rec() -> int { rec() }\nfn main() -> int { rec() }");
    let err = vm().call_name(&unit, "main", vec![]).unwrap_err();
    assert!(err.message.contains("stack overflow"), "{}", err.message);
}

#[test]
fn call_depth_limit_zero_faults_immediately() {
    let unit = compile("fn main() -> int { 1 }");
    let mut vm = vm();
    vm.set_call_depth_limit(0);
    assert!(vm.call_name(&unit, "main", vec![]).is_err());
}

/// Run `main` of `src`, which recurses without end through native code, on a
/// thread with the default stack of a Rust thread (2 MiB). It must end in the
/// fault of the call depth limit, and the VM must be usable after it.
fn assert_native_recursion_faults(src: &str) {
    assert_faults_on_a_small_stack(src, "stack overflow: too many nested calls");
}

fn assert_faults_on_a_small_stack(src: &str, message: &'static str) {
    let src = format!("{src}\nfn ok() -> int {{ [1, 2].map(|x: int| x + 1).len() }}");
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let unit = compile(&src);
            for fuel in [None, Some(100_000_000)] {
                let mut vm = vm();
                vm.set_fuel(fuel);
                // More than one time: a fault must give its levels back.
                for _ in 0..3 {
                    let err = vm.call_name(&unit, "main", vec![]).unwrap_err();
                    assert_eq!(err.message, message);
                    assert!(err.span.is_some());
                    assert_eq!(err.trace.last().unwrap().function, "main");
                    let v = vm.call_name(&unit, "ok", vec![]).unwrap();
                    assert!(matches!(v, wscript_core::value::Value::Int(2)));
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn recursion_through_a_builtin_faults() {
    assert_native_recursion_faults(
        "fn f(n: int) -> int { [n].map(|x: int| f(x + 1)).len() }\n\
         fn main() -> int { f(0) }",
    );
}

#[test]
fn recursion_through_a_comparator_faults() {
    assert_native_recursion_faults(
        "fn f(n: int) -> int {\n\
             let l = [n, n]\n\
             l.sort_by(|a: int, b: int| f(a + b))\n\
             0\n\
         }\n\
         fn main() -> int { f(0) }",
    );
}

#[test]
fn recursion_through_a_display_impl_faults() {
    assert_native_recursion_faults(
        "struct S { n: int }\n\
         impl Display for S { fn fmt(self) -> string { str(self) } }\n\
         fn main() -> string { str(S { n: 1 }) }",
    );
}

#[test]
fn recursion_through_an_eq_impl_faults() {
    assert_native_recursion_faults(
        "struct S { n: int }\n\
         impl Eq for S {\n\
             fn eq(self, other: S) -> bool { [S { n: 1 }] == [S { n: 1 }] }\n\
         }\n\
         fn main() -> bool { S { n: 1 } == S { n: 1 } }",
    );
}

#[test]
fn recursion_through_an_ord_impl_faults() {
    assert_native_recursion_faults(
        "struct S { n: int }\n\
         impl Ord for S {\n\
             fn cmp(self, other: S) -> int {\n\
                 let l = [S { n: 1 }, S { n: 2 }]\n\
                 l.sort()\n\
                 0\n\
             }\n\
         }\n\
         fn main() -> bool { S { n: 1 } < S { n: 1 } }",
    );
}

/// The most native stack that recursion can use: the lists between two
/// levels take nearly all of the nesting that structural walks may have, and
/// the recursion still gets to the limit of nested calls.
#[test]
fn recursion_through_impls_and_nested_values_faults() {
    assert_native_recursion_faults(
        "struct S { n: int }\n\
         impl Display for S { fn fmt(self) -> string { str([[[[[self]]]]]) } }\n\
         fn main() -> string { str(S { n: 1 }) }",
    );
    assert_native_recursion_faults(
        "struct S { n: int }\n\
         impl Eq for S {\n\
             fn eq(self, other: S) -> bool { [[[[[S { n: 1 }]]]]] == [[[[[S { n: 1 }]]]]] }\n\
         }\n\
         fn main() -> bool { S { n: 1 } == S { n: 1 } }",
    );
}

/// The nesting limit of structural walks holds for the walks of all levels
/// together, not for each level again.
#[test]
fn nested_walks_share_one_nesting_limit() {
    assert_faults_on_a_small_stack(
        "struct S { n: int }\n\
         impl Display for S { fn fmt(self) -> string { str([[[[[[[[[[self]]]]]]]]]]) } }\n\
         fn main() -> string { str(S { n: 1 }) }",
        "value nesting too deep (cyclic value?)",
    );
}

#[test]
fn nested_calls_within_the_limit_work() {
    let unit = compile(
        "struct Node { next: Option[Node] }\n\
         impl Display for Node {\n\
             fn fmt(self) -> string {\n\
                 match self.next { Some(n) => \"o{n}\", None => \"x\" }\n\
             }\n\
         }\n\
         fn count(n: int) -> int {\n\
             if n == 0 { 0 } else { [n].map(|x: int| count(x - 1)).sum() + 1 }\n\
         }\n\
         fn chain(n: int) -> string {\n\
             let node = Node { next: None }\n\
             for i in 1..n { node = Node { next: Some(node) } }\n\
             str(node)\n\
         }",
    );
    let limit = wscript_vm::REENTRY_DEPTH_LIMIT as i64;
    let call = |name: &str, n: i64| {
        let v = wscript_core::value::Value::Int(n);
        vm().call_name(&unit, name, vec![v])
    };
    assert!(call("count", limit).is_ok());
    assert!(call("count", limit + 1).is_err());
    assert!(call("chain", limit).is_ok());
    assert!(call("chain", limit + 1).is_err());
}

#[test]
fn fuel_exhaustion_faults_and_reads_zero() {
    let unit = compile("fn main() -> int {\n    let n = 0\n    while true { n = n + 1 }\n    n\n}");
    let mut vm = vm();
    vm.set_fuel(Some(100));
    let err = vm.call_name(&unit, "main", vec![]).unwrap_err();
    assert_eq!(err.message, "fuel exhausted");
    assert_eq!(vm.fuel(), Some(0));
}

#[test]
fn fuel_zero_edge_faults() {
    let unit = compile("fn main() -> int {\n    let n = 0\n    while true { n = n + 1 }\n    n\n}");
    let mut vm = vm();
    vm.set_fuel(Some(0));
    assert!(vm.call_name(&unit, "main", vec![]).is_err());
}

#[test]
fn fuel_persists_across_calls() {
    let unit = compile("fn f() -> int { 1 + 2 }");
    let mut vm = vm();
    vm.set_fuel(Some(1_000_000));
    vm.call_name(&unit, "f", vec![]).unwrap();
    let after_one = vm.fuel().unwrap();
    assert!(after_one < 1_000_000);
    vm.call_name(&unit, "f", vec![]).unwrap();
    let after_two = vm.fuel().unwrap();
    assert!(after_two < after_one);
}

#[test]
fn fuel_none_unmetered() {
    let unit =
        compile("fn main() -> int {\n    let n = 0\n    for i in 0..1000 { n = n + i }\n    n\n}");
    let mut vm = vm();
    let v = vm.call_name(&unit, "main", vec![]).unwrap();
    assert!(matches!(v, wscript_core::value::Value::Int(499500)));
    assert_eq!(vm.fuel(), None);
}

#[test]
fn call_name_unknown_fn_errs() {
    let unit = compile("fn main() -> int { 0 }");
    let err = vm().call_name(&unit, "nope", vec![]).unwrap_err();
    assert!(err.message.contains("no function named"), "{}", err.message);
}

/// A script that faults, and what its host sees: the message, the source
/// text at the span of each frame (innermost first), and the fuel used.
struct Faulting {
    src: &'static str,
    message: &'static str,
    trace: &'static [(&'static str, &'static str)],
    fuel: u64,
}

/// The dispatch loop keeps the pc of the running frame to itself, so each
/// way out of it has to give the pc back: a fault in it, a call, a return,
/// and a fault after the caller resumed. Each case jumps before it faults,
/// so that a pc that was not given back shows as another span.
const FAULTING: &[Faulting] = &[
    Faulting {
        src: "fn main() -> int { let t = 6\n while t > 0 { t = t - 1 }\n 10 / t }",
        message: "division by zero",
        trace: &[("main", "10 / t")],
        fuel: 46,
    },
    Faulting {
        src: "fn main() -> int { let t = 6\n while t > 0 { t = t - 1 }\n 10 % t }",
        message: "remainder by zero",
        trace: &[("main", "10 % t")],
        fuel: 46,
    },
    Faulting {
        src: "fn main() -> int { let xs = [1, 2]\n let i = 0\n while i < 2 { i = i + 1 }\n xs[i] }",
        message: "list index 2 out of bounds (len 2)",
        trace: &[("main", "xs[i]")],
        fuel: 21,
    },
    Faulting {
        src: "fn main() { let xs = [1, 2]\n let i = 0\n while i < 2 { i = i + 1 }\n xs[i] = 7 }",
        message: "list index 2 out of bounds (len 2)",
        trace: &[("main", "xs[i] = 7")],
        fuel: 21,
    },
    Faulting {
        src: "fn main() -> int { let m = #{1: 2}\n let i = 5\n while i > 3 { i = i - 1 }\n m[i] }",
        message: "missing map key: 3 (use .get() for an Option)",
        trace: &[("main", "m[i]")],
        fuel: 21,
    },
    Faulting {
        src: "fn div(a: int, b: int) -> int { if b > 9 { 0 } else { a / b } }\n\
              fn main() -> int { let t = 3\n while t >= 0 { div(6, t)\n t = t - 1 }\n t }",
        message: "division by zero",
        trace: &[("div", "a / b"), ("main", "div(6, t)")],
        fuel: 55,
    },
    Faulting {
        src: "fn two() -> int { 2 }\n\
              fn main() -> int { let t = two()\n while t > 0 { t = t - 1 }\n two() / t }",
        message: "division by zero",
        trace: &[("main", "two() / t")],
        fuel: 24,
    },
    Faulting {
        src: "fn main() -> int { let z = 0\n let f = |x: int| { z = z + x\n x / (z - 3) }\n\
              [1, 2, 3].map(f).len() }",
        message: "division by zero",
        trace: &[("<closure@38>", "x / (z - 3"), ("main", "[1, 2, 3].map(f)")],
        fuel: 22,
    },
];

/// The frames of a fault, innermost first: the function, and the source text
/// at the span.
fn trace_of<'a>(err: &'a wscript_vm::RuntimeError, src: &'a str) -> Vec<(&'a str, &'a str)> {
    err.trace
        .iter()
        .map(|f| {
            let span = f.span.unwrap();
            let text = &src[span.lo as usize..span.hi as usize];
            (f.function.as_str(), text)
        })
        .collect()
}

#[test]
fn a_fault_after_a_jump_has_the_span_the_trace_and_the_fuel_of_its_place() {
    const TANK: u64 = 100_000;
    for case in FAULTING {
        let unit = compile(case.src);
        for fuel in [None, Some(TANK)] {
            let mut vm = vm();
            vm.set_fuel(fuel);
            let err = vm.call_name(&unit, "main", vec![]).unwrap_err();
            assert_eq!(err.message, case.message, "{}", case.src);
            assert_eq!(trace_of(&err, case.src), case.trace, "{}", case.src);
            let left = fuel.map(|tank| tank - case.fuel);
            assert_eq!(vm.fuel(), left, "{}", case.src);
        }
    }
}

/// The tank ends in the loop of a callee: the trace names the loop whose
/// jump could not be paid for, and the call that led there.
#[test]
fn exhaustion_in_a_callee_has_the_span_of_the_loop() {
    let src = "fn spin(n: int) -> int { while n > 0 { n = n + 1 }\n n }\n\
               fn main() -> int { spin(1) }";
    let mut vm = vm();
    vm.set_fuel(Some(1_000));
    let err = vm.call_name(&compile(src), "main", vec![]).unwrap_err();
    assert_eq!(err.message, "fuel exhausted");
    assert_eq!(
        trace_of(&err, src),
        [("spin", "while n > 0 { n = n + 1 }"), ("main", "spin(1)")]
    );
    assert_eq!(vm.fuel(), Some(0));
}
