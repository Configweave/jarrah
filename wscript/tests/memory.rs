//! The memory limit (`VmConfig::memory_limit`) as a host sees it: a script
//! that keeps too much faults, one that only makes a lot of garbage does not,
//! and without a limit nothing changes.

use wscript::{Context, Error, HostCtx, Module, RuntimeError, ScriptClosure, Value, Vm, VmConfig};

const MIB: usize = 1 << 20;

fn vm(ctx: &Context, limit: usize) -> Vm {
    Vm::with_config(
        ctx,
        VmConfig {
            memory_limit: Some(limit),
            ..VmConfig::default()
        },
    )
}

fn hosts() -> Module {
    let mut m = Module::new("h");
    m.fn_("text", |n: i64| -> String { "x".repeat(n as usize) });
    m.fn_("numbers", |n: i64| -> Vec<i64> { (0..n).collect() });
    // Recovers from a fault in the callback.
    m.fn_(
        "or",
        |ctx: &mut dyn HostCtx, cb: ScriptClosure<(i64,), i64>, dflt: i64| -> i64 {
            cb.call(ctx, (1,)).unwrap_or(dflt)
        },
    );
    m
}

/// Run `source` under `limit`.
fn run(source: &str, limit: usize) -> Result<Value, Error> {
    let ctx = Context::new().module(hosts());
    let unit = ctx
        .compile(source)
        .unwrap_or_else(|e| panic!("does not compile: {e}\n{source}"));
    vm(&ctx, limit).call_values(&unit, "main", vec![])
}

#[track_caller]
fn fits(source: &str, limit: usize) {
    if let Err(e) = run(source, limit) {
        panic!("{e} under a limit of {limit}\n{source}");
    }
}

#[track_caller]
fn passes_limit(source: &str, limit: usize) -> RuntimeError {
    match run(source, limit) {
        Err(Error::Runtime(e)) if e.message == "memory limit exceeded" => e,
        other => panic!("expected the limit of {limit}, got {other:?}\n{source}"),
    }
}

fn body(text: &str) -> String {
    format!("fn main() {{\n{text}\n}}")
}

#[test]
fn one_operation_cannot_pass_the_limit() {
    for text in [
        "let s = \"x\"\nfor i in 0..30 { s = s + s }",
        "let s = \"x\"\nfor i in 0..30 { s = \"{s}{s}\" }",
        "let s = \"x\"\nfor i in 0..30 { s = s.replace(\"x\", \"xx\") }",
        "let s = [1]\nfor i in 0..26 { s = s.concat(s) }",
        "let s = \"x\".repeat(60000000)",
        "let s = \"\".pad_left(60000000, \"x\")",
        "let s = \"x\".repeat(500000).split(\"\")",
        "let s = \"x\".repeat(500000).chars()",
        "let s = \"x\".repeat(500000)\nlet t = [s, s, s, s, s].join(\"\")",
        "let s = \"x\".repeat(500000)\nlet t = str([s, s, s, s, s])",
        "let s = \"x\".repeat(500000)\nlet t = fmt(\"{}{}{}{}\", s, s, s, s)",
    ] {
        passes_limit(&body(text), MIB);
    }
}

#[test]
fn a_fault_of_the_limit_has_a_trace() {
    let e = passes_limit(
        "fn grow() -> string { let s = \"x\"\nloop { s = s + s } }\n\
         fn main() -> string { grow() }",
        MIB,
    );
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, ["grow", "main"]);
    assert!(e.span.is_some());
}

#[test]
fn small_values_that_are_kept_pass_the_limit() {
    let point = "struct P { x: int }\n";
    let kept = |ty: &str, item: &str| {
        format!(
            "{point}fn main() {{\n let xs: List[{ty}] = []\n for i in 0..200000 {{ xs.push({item}) }}\n}}"
        )
    };
    passes_limit(&kept("int", "i"), MIB);
    passes_limit(&kept("Option[int]", "Some(i)"), MIB);
    passes_limit(&kept("P", "P { x: i }"), MIB);
    passes_limit(&kept("string", "str(i)"), MIB);
    passes_limit(&kept("fn() -> int", "|| i"), MIB);
    passes_limit(
        &body("let m: Map[int, int] = #{}\nfor i in 0..200000 { m[i] = i }"),
        MIB,
    );
    passes_limit(
        &body("let m: Map[int, int] = #{}\nfor i in 0..200000 { m.insert(i, i) }"),
        MIB,
    );
    passes_limit(
        &body("let xs = [1]\nfor i in 0..200000 { xs.insert(0, i) }"),
        MIB,
    );
}

#[test]
fn garbage_does_not_count() {
    // 100 MB in total, 100 kB at a time.
    fits(
        &body("for i in 0..1000 { let s = \"x\".repeat(100000) }"),
        MIB,
    );
    // Small garbage while the live values are close to the limit.
    fits(
        &body(
            "let kept = \"x\".repeat(1000000)\n\
             for i in 0..100000 { let s = Some(str(i)) }",
        ),
        MIB,
    );
}

#[test]
fn a_leaked_cycle_counts() {
    let leak = |close: &str| {
        format!(
            "struct Node {{ next: Option[Node], data: string }}\n\
             fn main() {{\n\
                 for i in 0..50 {{\n\
                     let n = Node {{ next: None, data: \"x\".repeat(100000) }}\n\
                     {close}\n\
                 }}\n\
             }}"
        )
    };
    fits(&leak(""), MIB);
    passes_limit(&leak("n.next = Some(n)"), MIB);
}

#[test]
fn what_a_builtin_holds_counts() {
    fits(
        &body("let r = \"x\".repeat(50).chars().map(|c| \"x\".repeat(100000).len())"),
        MIB,
    );
    passes_limit(
        &body("let r = \"x\".repeat(50).chars().map(|c| \"x\".repeat(100000))"),
        MIB,
    );
}

#[test]
fn sorting_needs_room_for_its_buffer() {
    // 2^16 elements, in a list whose buffer has exactly that size.
    let list = (1 << 16) * size_of::<Value>();
    let source = |sort| {
        body(&format!(
            "let xs: List[int] = []\nfor i in 0..65536 {{ xs.push(-i) }}\n{sort}"
        ))
    };
    fits(&source(""), list + list / 2);
    passes_limit(&source("xs.sort()"), list + list / 2);
    fits(&source("xs.sort()"), 2 * list + list / 2);
    passes_limit(&source("xs.sort_by(|a, b| a - b)"), 2 * list);
}

#[test]
fn searching_needs_no_room_for_a_copy() {
    // As above, 2^16 elements in a buffer of exactly that size.
    let list = (1 << 16) * size_of::<Value>();
    for (ty, item, search) in [
        ("int", "i", "contains(-1)"),
        ("int", "i", "index_of(-1)"),
        ("int", "i", "any(|x| x < 0)"),
        ("int", "i", "all(|x| x >= 0)"),
        ("int", "i", "find(|x| x < 0)"),
        ("int", "i", "position(|x| x < 0)"),
        ("int", "i", "count(|x| x > 0)"),
        ("int", "i", "sum()"),
        ("float", "0.5", "sum()"),
    ] {
        fits(
            &body(&format!(
                "let xs: List[{ty}] = []\nfor i in 0..65536 {{ xs.push({item}) }}\n\
                 let r = xs.{search}"
            )),
            list + list / 2,
        );
    }
}

#[test]
fn the_register_stack_counts() {
    let source = "fn down(n: int) -> int { if n == 0 { 0 } else { 1 + down(n - 1) } }\n\
                  fn main() -> int { down(9000) }";
    fits(source, 16 * MIB);
    passes_limit(source, 64 << 10);
}

#[test]
fn values_of_the_host_count() {
    passes_limit(
        "use h\nfn main() { let kept: List[string] = []\n\
         for i in 0..20 { kept.push(h::text(100000)) } }",
        MIB,
    );
    // A list that a host function made, and that the script lets grow.
    passes_limit(
        "use h\nfn main() { let xs = h::numbers(10)\n\
         for i in 0..200000 { xs.push(i) } }",
        MIB,
    );

    let ctx = Context::new();
    let unit = ctx
        .compile("fn main(s: string) -> int { s.len() }")
        .unwrap();
    let mut vm = vm(&ctx, MIB);
    let small = "x".repeat(MIB / 2);
    assert_eq!(vm.call::<_, i64>(&unit, "main", (small,)).unwrap(), 524_288);
    let err = vm
        .call::<_, i64>(&unit, "main", ("x".repeat(2 * MIB),))
        .unwrap_err();
    assert!(err.to_string().contains("memory limit exceeded"), "{err}");
}

#[test]
fn a_string_that_two_vms_had_is_garbage_after_both() {
    let ctx = Context::new();
    let unit = ctx
        .compile(
            "fn make() -> string { \"x\".repeat(100000) }\n\
             fn size(s: string) -> int { s.len() }\n\
             fn main() {}",
        )
        .unwrap();
    let (mut a, mut b) = (vm(&ctx, MIB), vm(&ctx, MIB));
    // 10 MB in total, one string at a time.
    for round in 0..100 {
        let s = a
            .call_values(&unit, "make", vec![])
            .unwrap_or_else(|e| panic!("round {round}, first VM: {e}"));
        b.call_values(&unit, "size", vec![s])
            .unwrap_or_else(|e| panic!("round {round}, second VM: {e}"));
    }
}

#[test]
fn the_vm_and_the_host_go_on_after_the_fault() {
    let ctx = Context::new().module(hosts());
    let unit = ctx
        .compile(
            "use h\n\
             fn grow(n: int) -> int { let s = \"x\"\nfor i in 0..n { s = s + s }\ns.len() }\n\
             fn deep(n: int) -> int { if n == 0 { 0 } else { 1 + deep(n - 1) } }\n\
             fn caught() -> int { h::or(|x| grow(40), 7) + grow(10) }\n\
             fn main() {}",
        )
        .unwrap();
    let mut vm = vm(&ctx, 64 << 10);
    for _ in 0..3 {
        assert!(vm.call::<_, i64>(&unit, "grow", (40i64,)).is_err());
        assert_eq!(vm.call::<_, i64>(&unit, "grow", (10i64,)).unwrap(), 1024);
        assert!(vm.call::<_, i64>(&unit, "deep", (9000i64,)).is_err());
        assert_eq!(vm.call::<_, i64>(&unit, "deep", (10i64,)).unwrap(), 10);
        assert_eq!(vm.call::<_, i64>(&unit, "caught", ()).unwrap(), 1031);
    }
}

#[test]
fn there_is_no_limit_by_default() {
    assert_eq!(VmConfig::default().memory_limit, None);
    let ctx = Context::new();
    let unit = ctx
        .compile("fn main() -> int { let s = \"x\"\nfor i in 0..22 { s = s + s }\ns.len() }")
        .unwrap();
    let n: i64 = Vm::new(&ctx).call(&unit, "main", ()).unwrap();
    assert_eq!(n, 1 << 22);
}

#[test]
fn the_limit_does_not_change_the_fuel() {
    let source = "fn main() { let xs = \"a,b,c\".split(\",\").map(|s| s + s)\nprintln(str(xs)) }";
    let ctx = Context::new();
    let unit = ctx.compile(source).unwrap();
    let left = |memory_limit| {
        let mut vm = Vm::with_config(
            &ctx,
            VmConfig {
                fuel: Some(10_000),
                memory_limit,
                out: Box::new(|_, _| {}),
                ..VmConfig::default()
            },
        );
        vm.call_values(&unit, "main", vec![]).unwrap();
        vm.fuel()
    };
    assert_eq!(left(None), left(Some(MIB)));
}
