//! A second name for a host type (`alias_type`): a host that renames a type
//! keeps the scripts that use the old name.

use std::panic::{AssertUnwindSafe, catch_unwind};

use jarrah::core::defs::{DEF_OPTION, DefId, TRAIT_ADD};
use jarrah::{Context, Error, Module, Registry, Script, ScriptType, Session, Vm};

#[derive(Script, Debug, Clone, PartialEq)]
struct Machine {
    id: i64,
}

#[derive(Script, Debug, Clone, PartialEq)]
enum Signal {
    Stop,
    Go(i64),
    Move { x: i64 },
}

#[derive(Script)]
#[script(opaque)]
struct Handle {
    n: i64,
}

/// A host type whose main name is the second name of [`Machine`].
#[derive(Script)]
struct Vmm {
    id: i64,
}

fn host() -> Module {
    let mut m = Module::new("lab");
    m.ty::<Machine>();
    m.ty::<Signal>();
    m.fn_("make", |id: i64| Machine { id });
    m.fn_("id_of", |m: Machine| m.id);
    m.fn_("open", |n: i64| Handle { n });
    m.ty::<Handle>()
        .method("n", |h: &Handle| h.n)
        .method("same", |h: &Handle, m: Machine| h.n == m.id);
    m
}

/// The types with their main names only.
fn plain() -> Context {
    Context::new().module(host())
}

fn aliased() -> Context {
    plain()
        .alias_type::<Machine>("Vmm")
        .alias_type::<Signal>("Event")
        .alias_type::<Handle>("Ref")
}

fn run(ctx: &Context, body: &str) -> i64 {
    let (unit, warnings) = ctx
        .compile_verbose(&format!("use lab\n{body}"))
        .unwrap_or_else(|e| panic!("{e:?}\n{body}"));
    assert!(warnings.is_empty(), "{warnings:?}\n{body}");
    Vm::new(ctx).call_unit(&unit, "main", ()).unwrap()
}

fn diags(ctx: &Context, src: &str) -> Vec<(String, String)> {
    match ctx.compile(src) {
        Err(Error::Compile(diags)) => diags
            .into_iter()
            .map(|d| (d.code.to_string(), d.message))
            .collect(),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("must not compile:\n{src}"),
    }
}

/// Each script gives 7, and still does with the main name in place of the
/// second one.
#[test]
fn a_script_may_write_the_second_name_wherever_a_type_name_stands() {
    let second = aliased();
    let main = plain();
    for (place, src) in [
        (
            "parameter",
            "fn f(m: Vmm) -> int { m.id }\nfn main() -> int { f(lab::make(7)) }",
        ),
        (
            "result",
            "fn f() -> Vmm { lab::make(7) }\nfn main() -> int { f().id }",
        ),
        (
            "struct field",
            "struct S { m: Vmm }\nfn main() -> int { S { m: lab::make(7) }.m.id }",
        ),
        (
            "variant payload",
            "enum E { A(Vmm) }\nfn main() -> int { match E::A(lab::make(7)) { E::A(m) => m.id } }",
        ),
        (
            "let",
            "fn main() -> int { let m: Vmm = lab::make(7)\n m.id }",
        ),
        (
            "generic argument",
            "fn main() -> int { let ms: List[Vmm] = [lab::make(7)]\n\
             let by: Map[string, Option[Vmm]] = #{ \"a\": Some(ms[0]) }\n\
             by[\"a\"].unwrap().id }",
        ),
        (
            "function type",
            "fn f(g: fn(Vmm) -> int) -> int { g(lab::make(7)) }\n\
             fn main() -> int { f(|m: Vmm| m.id) }",
        ),
        (
            "weak",
            "fn f(m: weak[Vmm]) -> int { 7 }\nfn main() -> int { let m = lab::make(7)\n f(weak(m)) }",
        ),
        (
            "struct literal",
            "fn main() -> int { lab::id_of(Vmm { id: 7 }) }",
        ),
        (
            "struct pattern",
            "fn main() -> int { match lab::make(7) { Vmm { id } => id } }",
        ),
        (
            "variant value and pattern",
            "fn main() -> int { match Event::Stop { Event::Stop => 7, _ => 0 } }",
        ),
        (
            "Type::function and tuple pattern",
            "fn main() -> int { match Event::Go(7) { Event::Go(n) => n, _ => 0 } }",
        ),
        (
            "struct variant and pattern",
            "fn main() -> int { match (Event::Move { x: 7 }) { Event::Move { x } => x, _ => 0 } }",
        ),
        (
            "qualified by its module",
            "fn main() -> int { match lab::Event::Go(7) { lab::Event::Go(n) => n, _ => 0 } }",
        ),
        (
            "method and trait signature",
            "trait T { fn get(self, m: Vmm) -> int }\nstruct S { k: int }\n\
             impl T for S { fn get(self, m: Vmm) -> int { m.id + self.k } }\n\
             impl S { fn own(self, m: Vmm) -> Vmm { m } }\n\
             fn main() -> int { let s = S { k: 0 }\n s.get(s.own(lab::make(7))) }",
        ),
        (
            "opaque type",
            "fn f(h: Ref) -> int { h.n() }\nfn main() -> int { f(lab::open(7)) }",
        ),
    ] {
        assert_eq!(run(&second, src), 7, "{place}");
        let renamed = src.replace("Vmm", "Machine").replace("Event", "Signal");
        assert_eq!(run(&main, &renamed.replace("Ref", "Handle")), 7, "{place}");
    }
}

#[test]
fn both_names_are_one_type() {
    let src = "\
        fn new(m: Machine) -> Vmm { m }\n\
        fn old(m: Vmm) -> Machine { m }\n\
        trait Weight { fn weight(self, m: Vmm) -> int }\n\
        struct Scale {}\n\
        impl Weight for Scale { fn weight(self, m: Machine) -> int { m.id } }\n\
        fn main() -> int {\n\
            let mixed: List[Machine] = [Vmm { id: 1 }, Machine { id: 2 }]\n\
            let again: List[Vmm] = mixed\n\
            let h: Ref = lab::open(4)\n\
            if !h.same(Vmm { id: 4 }) || !h.same(Machine { id: 4 }) { return 0 }\n\
            new(old(again[0])).id + Scale {}.weight(again[1]) + h.n()\n\
        }";
    assert_eq!(run(&aliased(), src), 7);
}

/// A host value goes in under one name and comes out under the other.
#[test]
fn host_values_cross_under_either_name() {
    let ctx = aliased();
    let unit = ctx
        .compile("fn f(m: Vmm) -> Machine { Vmm { id: m.id + 1 } }\nfn g(m: Machine) -> Vmm { m }")
        .unwrap();
    let mut vm = Vm::new(&ctx);
    for (name, want) in [("f", 8), ("g", 7)] {
        let got: Machine = vm.call_unit(&unit, name, (Machine { id: 7 },)).unwrap();
        assert_eq!(got, Machine { id: want });
    }
}

#[test]
fn text_shows_the_main_name() {
    let ctx = aliased();
    let unit = ctx
        .compile("fn a() -> string { str(Vmm { id: 1 }) }\nfn b() -> string { str(Event::Go(2)) }")
        .unwrap();
    let mut vm = Vm::new(&ctx);
    let a: String = vm.call_unit(&unit, "a", ()).unwrap();
    let b: String = vm.call_unit(&unit, "b", ()).unwrap();
    assert!(a.contains("Machine") && !a.contains("Vmm"), "{a}");
    assert!(b.contains("Signal") && !b.contains("Event"), "{b}");
}

#[test]
fn diagnostics_show_the_main_name() {
    let ctx = aliased();
    for (src, code) in [
        ("fn f() -> Vmm { 1 }", "E0220"),
        ("fn f() { let s: string = Vmm { id: 1 } }", "E0220"),
        ("fn f() { let m = Vmm { nope: 1, id: 1 } }", "E0247"),
        (
            "fn f(m: Vmm) { match m { Vmm { nope, .. } => {} } }",
            "E0247",
        ),
        ("fn f(m: Vmm) { Vmm::nope() }", "E0230"),
        ("fn f(m: Vmm[int]) {}", "E0215"),
        ("fn f(m: dyn Vmm) {}", "E0211"),
        ("impl Vmm { fn f(self) {} }", "E0206"),
        ("trait T {}\nimpl T for Vmm {}", "E0206"),
        ("struct S {}\nimpl Vmm for S {}", "E0206"),
    ] {
        let found = diags(&ctx, src);
        assert!(
            found
                .iter()
                .any(|(c, m)| c == code && m.contains("`Machine`")),
            "{src}\n{found:?}"
        );
        assert!(found.iter().all(|(_, m)| !m.contains("Vmm")), "{found:?}");
    }
    let found = diags(&ctx, "fn f() { let e = Event::Nope }");
    assert!(found[0].1.contains("`Signal`"), "{found:?}");
    let found = diags(&ctx, "fn f(e: Event) { match e { Event { .. } => {} } }");
    assert!(
        found.iter().any(|(_, m)| m == "`Signal` is not a struct"),
        "{found:?}"
    );
}

#[test]
fn a_script_type_with_the_second_name_gets_the_error_of_a_host_type() {
    let ctx = aliased();
    for decl in ["struct N {}", "enum N { A }", "trait N {}"] {
        let of = |name: &str| {
            let found = diags(&ctx, &decl.replace('N', name));
            assert_eq!(found[0].0, "E0202", "{found:?}");
            found[0].1.replace(name, "N")
        };
        assert_eq!(of("Vmm"), of("Machine"));
    }
}

#[test]
fn a_taken_name_is_an_error() {
    let ctx = aliased();
    let mut reg = ctx.registry().clone();
    let machine = reg.defs.id_of("Machine").unwrap();
    for name in [
        // Builtin types and traits.
        "int", "float", "bool", "char", "unit", "string", "List", "Map", "Option", "Result", "weak",
        "Display", // Registered types, its own name too.
        "Signal", "Machine", // Second names, of this type and of another one.
        "Vmm", "Event",
    ] {
        let err = reg.alias_type(name, machine).unwrap_err();
        assert!(err.contains("already taken"), "{name}: {err}");
    }
    // Nothing was replaced.
    let names: Vec<_> = reg.defs.aliases().map(|(name, _)| name).collect();
    assert_eq!(names, ["Vmm", "Event", "Ref"]);
    assert_eq!(reg.defs.by_name("Signal"), reg.defs.by_name("Event"));
}

/// The same conflict in the other order: the second name was there first.
#[test]
fn a_type_registered_after_a_second_name_cannot_take_it() {
    fn message(f: impl FnOnce() -> Context) -> String {
        let panic = catch_unwind(AssertUnwindSafe(f)).err().expect("no panic");
        *panic.downcast::<String>().unwrap()
    }
    let mut late = Module::new("late");
    late.fn_("f", |v: Vmm| v.id);
    for text in [
        message(|| aliased().register_type::<Vmm>()),
        message(|| aliased().module(late)),
        message(|| plain().register_type::<Vmm>().alias_type::<Machine>("Vmm")),
        message(|| aliased().alias_type::<Signal>("Vmm")),
        message(|| plain().alias_type::<Machine>("int")),
    ] {
        assert!(text.contains("already taken"), "{text}");
    }
}

#[test]
fn only_a_registered_host_type_gets_a_second_name() {
    let mut reg = Registry::new();
    for def in [DEF_OPTION, TRAIT_ADD, DefId(9999)] {
        let err = reg.alias_type("X", def).unwrap_err();
        assert!(err.contains("not a host type"), "{err}");
    }
    let panic = catch_unwind(|| Context::new().alias_type::<Machine>("Vmm"))
        .err()
        .expect("no panic");
    let text = panic.downcast::<String>().unwrap();
    assert!(text.contains("is not registered"), "{text}");
}

/// #3293: a unit runs on a Vm whose context differs only in second names, in
/// both directions.
#[test]
fn a_second_name_changes_no_number() {
    let (with, without) = (aliased(), plain());
    assert_eq!(
        with.registry().fingerprint(),
        without.registry().fingerprint()
    );
    let old = with
        .compile("use lab\nfn main() -> int { let m: Vmm = lab::make(7)\n lab::id_of(m) }")
        .unwrap();
    let new = without
        .compile("use lab\nfn main() -> int { let m: Machine = lab::make(7)\n lab::id_of(m) }")
        .unwrap();
    for unit in [&old, &new] {
        for ctx in [&with, &without] {
            let n: i64 = Vm::new(ctx).call_unit(unit, "main", ()).unwrap();
            assert_eq!(n, 7);
        }
    }
}

#[test]
fn a_session_and_a_registry_take_second_names_too() {
    let session = Session::builder()
        .module(host())
        .alias_type::<Machine>("Vmm")
        .build();
    let mut reg = Registry::new();
    host().merge_into(&mut reg);
    let machine = match Machine::script_type(&mut reg.defs) {
        jarrah::Type::Named(id) => id,
        other => panic!("{other:?}"),
    };
    reg.alias_type("Vmm", machine).unwrap();
    for ctx in [session.context(), &Context::from_registry(reg)] {
        assert_eq!(run(ctx, "fn main() -> int { Vmm { id: 7 }.id }"), 7);
    }
}
