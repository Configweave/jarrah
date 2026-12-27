//! The `.jrhi` format end to end: emit a registry, read it back, and
//! insist nothing was lost on the way.
//!
//! Keeps `jarrah-std/jrhi/std.jrhi` in sync with the actual
//! registrations (PRD §9.1: jarrah-std ships generated interface files),
//! proves the interface parses with the same parser as scripts, and pins
//! what an interface may and may not declare. It lives in `jarrah-cli`
//! because that is the crate that can see the stdlib and the umbrella
//! `Context` at once — the code under test is `jarrah-compiler`'s
//! `jrhi` module.
//!
//! Regenerate with: `JARRAH_REGEN_JRHI=1 cargo test -p jarrah-cli --test jrhi_gen`

use std::path::PathBuf;

use jarrah_core::bytecode::Const;

#[test]
fn interface_field_can_name_a_later_struct() {
    let mut reg = jarrah::Registry::new();
    let src = "struct A { b: B }\nstruct B { n: int }";
    let (diags, _) = jarrah_compiler::jrhi::load(src, &mut reg);
    assert!(diags.is_empty(), "{diags:?}");
    let a = reg.defs.id_of("A").unwrap();
    let b = reg.defs.id_of("B").unwrap();
    let fields = &reg.defs.as_struct(a).unwrap().fields;
    assert_eq!(fields[0].1, jarrah::Type::Named(b));
}

#[test]
fn interface_types_can_reference_each_other() {
    let mut reg = jarrah::Registry::new();
    let src = "enum Link { End, Next(Node) }\nstruct Node { link: Link }";
    let (diags, _) = jarrah_compiler::jrhi::load(src, &mut reg);
    assert!(diags.is_empty(), "{diags:?}");
    let link = reg.defs.id_of("Link").unwrap();
    let node = reg.defs.id_of("Node").unwrap();
    let variants = &reg.defs.as_enum(link).unwrap().variants;
    assert_eq!(variants[1].fields[0].1, jarrah::Type::Named(node));
    let fields = &reg.defs.as_struct(node).unwrap().fields;
    assert_eq!(fields[0].1, jarrah::Type::Named(link));
}

fn jrhi_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("jarrah-std/jrhi/std.jrhi")
}

fn current_interface() -> String {
    let mut ctx = jarrah::Context::new();
    for m in jarrah_std::all_modules(Vec::new()) {
        ctx = ctx.module(m);
    }
    ctx.interface_text()
}

#[test]
fn std_jrhi_is_in_sync() {
    let expected = current_interface();
    let path = jrhi_path();
    if std::env::var("JARRAH_REGEN_JRHI").is_ok() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &expected).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        on_disk,
        expected,
        "stale {}; regenerate with JARRAH_REGEN_JRHI=1 cargo test -p jarrah-cli --test jrhi_gen",
        path.display()
    );
}

#[test]
fn std_jrhi_parses_with_the_script_parser() {
    // PRD §9.1: the .jrhi grammar is a strict subset of the language
    // grammar — the same parser must accept it without diagnostics.
    let text = current_interface();
    let parsed = jarrah_compiler::parse(&text);
    assert!(
        parsed.diags.is_empty(),
        "interface text does not parse cleanly: {:?}\n--- text ---\n{text}",
        parsed.diags
    );
}

/// Declared parameter names (issue #22) are written out and read back
/// unchanged; undeclared ones stay positional placeholders rather than
/// being laundered into names the host never gave.
#[test]
fn declared_parameter_names_round_trip() {
    let text = current_interface();
    assert!(
        text.contains("fn atan2(y: float, x: float)"),
        "declared names belong in the interface:\n{text}"
    );

    let mut reg = jarrah::Registry::new();
    let (diags, _index) = jarrah_compiler::jrhi::load(&text, &mut reg);
    assert!(diags.is_empty(), "{diags:?}");

    let math = reg.module("math").expect("math module");
    let atan2 = math.fns.iter().find(|f| f.name == "atan2").unwrap();
    assert_eq!(
        atan2.param_names(),
        Some(&["y".to_string(), "x".into()][..])
    );
    let sqrt = math.fns.iter().find(|f| f.name == "sqrt").unwrap();
    assert_eq!(sqrt.param_names(), None, "`sqrt` declares no names");

    // Re-emitting reproduces the file verbatim, consts included.
    let reloaded = jarrah::Context::from_registry(reg).interface_text();
    assert_eq!(
        reloaded, text,
        "declarations must survive a load and re-emit unchanged"
    );
}

/// A module exercising every constant shape a host can register, including
/// the ones with no literal spelling (±inf, NaN) and the ones whose text
/// needs escaping (braces read as interpolation holes; quotes and control
/// characters need backslashes).
fn const_zoo() -> jarrah::Module {
    let mut m = jarrah::Module::new("zoo");
    m.const_("MAX_PANES", 16i64);
    m.const_("MIN", -9223372036854775808i64);
    m.const_("MAX", 9223372036854775807i64);
    m.const_("RATIO", 1.5f64);
    m.const_("NEG", -0.25f64);
    m.const_("TINY", 5e-324f64);
    m.const_("HUGE", f64::MAX);
    m.const_("INF", f64::INFINITY);
    m.const_("NEG_INF", f64::NEG_INFINITY);
    m.const_("NAN", f64::NAN);
    m.const_("ZERO", 0.0f64);
    m.const_("NEG_ZERO", -0.0f64);
    m.const_("ON", true);
    m.const_("OFF", false);
    m.const_("TICK", '\n');
    m.const_("QUOTE", '\'');
    m.const_("EMOJI", '\u{1F600}');
    m.const_("OPEN", '{');
    m.const_("CLOSE", '}');
    m.const_("GREETING", "hi \"there\"\n\tbye\\");
    m.const_("TEMPLATE", "score: {x} and {{literal}}");
    m.const_("EMPTY", "");
    m
}

fn zoo_interface() -> String {
    jarrah::Context::new().module(const_zoo()).interface_text()
}

/// The bug this file's ticket (#15) exists for: the emitter wrote const
/// values into a comment and the loader invented a zero, so `jarrah check`
/// const-folded 0 where `jarrah run` folded 16.
#[test]
fn check_and_run_agree_on_host_const_values() {
    let live = jarrah::Context::new().module(const_zoo());
    let mut from_interface = jarrah::Registry::new();
    let (diags, _index) = jarrah_compiler::jrhi::load(&zoo_interface(), &mut from_interface);
    assert!(diags.is_empty(), "{diags:?}");

    let src = "use zoo\nfn main() -> int { zoo::MAX_PANES }";
    let checked = jarrah_compiler::compile(src, &from_interface).unwrap().unit;
    let ran = live.compile(src).unwrap();

    // Module consts fold at compile time, so the interface-only unit runs
    // without any host implementation — and must fold the same value.
    let fold = |reg: &jarrah::Registry, unit: &jarrah::CompiledUnit| -> i64 {
        let mut vm = jarrah_vm::Vm::new(reg, jarrah_vm::VmConfig::default());
        match vm.call_name(unit, "main", vec![]).unwrap() {
            jarrah::Value::Int(n) => n,
            other => panic!("expected an int, got {other:?}"),
        }
    };
    let from_check = fold(&from_interface, &checked);
    assert_eq!(from_check, 16, "the checker folds the registered value");
    assert_eq!(from_check, fold(live.registry(), &ran));
}

/// Every registered constant survives emit → parse → load unchanged.
#[test]
fn const_values_round_trip() {
    let text = zoo_interface();
    let mut reg = jarrah::Registry::new();
    let (diags, _index) = jarrah_compiler::jrhi::load(&text, &mut reg);
    assert!(diags.is_empty(), "{diags:?}\n--- text ---\n{text}");

    let original = const_zoo();
    let live = jarrah::Context::new().module(original);
    let expected = &live.registry().module("zoo").unwrap().consts;
    let actual = &reg.module("zoo").expect("zoo module").consts;
    assert_eq!(actual.len(), expected.len(), "{text}");
    for ((n1, t1, c1), (n2, t2, c2)) in expected.iter().zip(actual) {
        assert_eq!(n1, n2);
        assert_eq!(t1, t2, "{n1}");
        assert!(
            same_const(c1, c2),
            "{n1}: {c1:?} loaded back as {c2:?}\n{text}"
        );
    }

    // Re-emitting is a fixed point: the second render is byte-identical.
    assert_eq!(jarrah::Context::from_registry(reg).interface_text(), text);
}

/// The text round trip, swept rather than sampled.
///
/// `const_zoo` is a hand-picked list, and hand-picked lists are exactly
/// what missed `'{'` — a brace doubles inside a string but a char literal
/// holds one character, so `'{{'` did not lex. Every code point that could
/// need escaping is cheap to enumerate, so enumerate them: each one as a
/// `char` constant and again inside a `string`.
#[test]
fn every_escapable_character_round_trips() {
    let interesting: Vec<char> = (0u32..=0x2FF)
        .chain([0x2028, 0x1F600, 0xFEFF, 0x10FFFF])
        .filter_map(char::from_u32)
        .collect();

    let mut m = jarrah::Module::new("chars");
    for (i, c) in interesting.iter().enumerate() {
        m.const_(format!("C{i}"), *c);
        // Padded, so a mis-escape that swallows a neighbour shows up.
        m.const_(format!("S{i}"), format!("<{c}{c}>"));
    }
    let text = jarrah::Context::new().module(m).interface_text();

    let mut reg = jarrah::Registry::new();
    let (diags, _index) = jarrah_compiler::jrhi::load(&text, &mut reg);
    assert!(diags.is_empty(), "{diags:?}\n--- text ---\n{text}");

    let consts = &reg.module("chars").expect("chars module").consts;
    assert_eq!(consts.len(), interesting.len() * 2);
    for (i, c) in interesting.iter().enumerate() {
        let (_, _, loaded) = &consts[i * 2];
        assert_eq!(*loaded, Const::Char(*c), "char U+{:04X}", *c as u32);
        let (_, _, loaded) = &consts[i * 2 + 1];
        assert_eq!(
            *loaded,
            Const::Str(format!("<{c}{c}>").into()),
            "string containing U+{:04X}",
            *c as u32
        );
    }
}

/// `Const`'s `PartialEq` is no use for floats here: NaN is never equal to
/// itself, and the round trip must still be judged to have preserved it.
fn same_const(a: &Const, b: &Const) -> bool {
    use Const::Float;
    match (a, b) {
        (Float(x), Float(y)) => (x.is_nan() && y.is_nan()) || x.to_bits() == y.to_bits(),
        _ => a == b,
    }
}

/// A constant the loader cannot fold is reported, never quietly stood in
/// for: an invented value is exactly the `check`/`run` divergence #15 was
/// filed about.
#[test]
fn a_constant_without_a_usable_value_is_reported() {
    for (src, what) in [
        ("mod m {\n    const A: int\n}\n", "no value at all"),
        ("mod m {\n    const A: int = 1.5\n}\n", "float for an int"),
        ("mod m {\n    const A: float = 1\n}\n", "int for a float"),
        (
            "mod m {\n    const A: string = 'c'\n}\n",
            "char for a string",
        ),
        (
            "mod m {\n    const A: int = 1 / 0\n}\n",
            "int divide by zero",
        ),
        (
            "mod m {\n    const A: int = 9223372036854775807 + 1\n}\n",
            "int overflow",
        ),
        (
            "mod m {\n    const A: bool = other::B\n}\n",
            "not a literal",
        ),
    ] {
        let mut reg = jarrah::Registry::new();
        let (diags, _index) = jarrah_compiler::jrhi::load(src, &mut reg);
        // E0271 specifically: the interface loader rejected it, rather
        // than the parser having failed to reach it.
        assert!(
            diags.iter().any(|d| d.code == "E0271"),
            "{what} should be reported by the loader: {src}\n{diags:?}"
        );
    }
}

/// One `resolve_type`: an interface cannot declare a type no script could
/// write. Before #15 the loader had its own copy with none of these checks.
#[test]
fn interfaces_cannot_declare_types_a_script_could_not_write() {
    // The codes are the checker's own — the point is that these come from
    // the shared resolver and not from a second opinion in the loader.
    for (src, code) in [
        ("mod m {\n    fn f(a0: Map[float, int])\n}\n", "E0214"),
        ("mod m {\n    fn f(a0: weak[int])\n}\n", "E0213"),
        ("mod m {\n    fn f(a0: List[int, int])\n}\n", "E0210"),
        ("mod m {\n    fn f(a0: List)\n}\n", "E0210"),
        ("mod m {\n    fn f(a0: Nope)\n}\n", "E0212"),
        // Host traits to dispatch through are v2, and sharing the resolver
        // must not have quietly admitted them. Every trait an interface
        // registry can see is a builtin operator trait, so this is the
        // resolver's own rejection; `Loader::resolve_type` backstops the
        // case where that stops being true.
        ("mod m {\n    fn f(a0: dyn Display)\n}\n", "E0211"),
        ("mod m {\n    fn f(a0: List[dyn Nope])\n}\n", "E0212"),
    ] {
        let mut reg = jarrah::Registry::new();
        let (diags, _index) = jarrah_compiler::jrhi::load(src, &mut reg);
        assert!(
            diags.iter().any(|d| d.code == code),
            "{src} should be rejected with {code}\n{diags:?}"
        );
    }
}

#[test]
fn scripts_typecheck_against_jrhi_alone() {
    // PRD §9.1: the LSP/check can typecheck against interfaces with no
    // live host functions at all.
    let text = current_interface();
    let mut reg = jarrah::Registry::new();
    let (diags, _index) = jarrah_compiler::jrhi::load(&text, &mut reg);
    assert!(diags.is_empty(), "{diags:?}");

    let ok = jarrah_compiler::compile(
        "use math\nuse json\nfn main() -> float { \
             let v = json::parse(\"1\").unwrap()\n \
             math::abs(v.as_float().unwrap_or(0.0)) }",
        &reg,
    );
    assert!(ok.is_ok());

    // Misuse is still a type error.
    let err = jarrah_compiler::compile("use math\nfn main() { math::abs(\"x\"); }", &reg);
    assert!(err.is_err());

    // Running against stubs faults rather than panicking.
    let unit = jarrah_compiler::compile("use math\nfn main() -> float { math::abs(-1.0) }", &reg)
        .unwrap()
        .unit;
    let mut vm = jarrah_vm::Vm::new(&reg, jarrah_vm::VmConfig::default());
    let result = vm.call_name(&unit, "main", vec![]);
    assert!(result.is_err());
}

/// A registry with two second names for one type and one for another.
fn second_names() -> jarrah::Registry {
    let (diags, reg) = load(
        "type Vm = Machine\n\
         enum Signal { Stop, Go(Vm) }\n\
         impl Vm {\n    fn peer(self, a0: Box) -> Vm\n}\n\
         type Box = Machine\n\
         type Event = Signal\n\
         struct Machine { id: int, last: Option[Event] }\n\
         mod lab {\n    fn make(a0: Event) -> Vm\n}\n",
    );
    assert!(diags.is_empty(), "{diags:?}");
    reg
}

fn load(src: &str) -> (Vec<jarrah::Diagnostic>, jarrah::Registry) {
    let mut reg = jarrah::Registry::new();
    let (diags, _) = jarrah_compiler::jrhi::load(src, &mut reg);
    (diags, reg)
}

/// Each second name with the main name of its type, sorted.
fn names(reg: &jarrah::Registry) -> Vec<(String, String)> {
    let mut names: Vec<_> = reg
        .defs
        .aliases()
        .map(|(name, id)| (name.to_string(), reg.defs.name_of(id).to_string()))
        .collect();
    names.sort();
    names
}

#[test]
fn second_names_round_trip() {
    let live = second_names();
    let want = [("Box", "Machine"), ("Event", "Signal"), ("Vm", "Machine")];
    let want = want.map(|(a, b)| (a.to_string(), b.to_string()));
    assert_eq!(names(&live), want);

    let text = jarrah_compiler::jrhi::render(&live);
    assert!(text.contains("\ntype Vm = Machine\n"), "{text}");
    // Everything else is written with the main name.
    for line in text.lines().filter(|l| !l.starts_with("type ")) {
        for second in ["Vm", "Box", "Event"] {
            assert!(!line.contains(second), "{line}");
        }
    }
    let (diags, reloaded) = load(&text);
    assert!(diags.is_empty(), "{diags:?}\n{text}");
    assert_eq!(names(&reloaded), want);
    assert_eq!(jarrah_compiler::jrhi::render(&reloaded), text);

    let src = "use lab\nfn f(m: Vm) -> Box { m.peer(lab::make(Event::Go(m))) }";
    assert!(jarrah_compiler::compile(src, &reloaded).is_ok());
}

/// The second names add their own lines and change nothing else.
#[test]
fn an_interface_without_second_names_is_unchanged() {
    let plain = "struct Machine {\n    id: int,\n}\n";
    let without = jarrah_compiler::jrhi::render(&load(plain).1);
    let with = jarrah_compiler::jrhi::render(&load(&format!("{plain}type Vm = Machine\n")).1);
    assert!(without.ends_with(&format!("\n\n{plain}")), "{without}");
    assert_eq!(with, format!("{without}\ntype Vm = Machine\n"));
}

/// Loading over registrations that have the name already: the same type is no
/// conflict, another type is one, whichever of the two comes first.
#[test]
fn second_names_meet_live_registrations() {
    let mut reg = second_names();
    let text = jarrah_compiler::jrhi::render(&reg);
    let (diags, _) = jarrah_compiler::jrhi::load(&text, &mut reg);
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(jarrah_compiler::jrhi::render(&reg), text);

    for src in [
        "type Vm = Signal\n",
        "struct Vm {}\n",
        "type Signal = Machine\n",
    ] {
        let (diags, _) = jarrah_compiler::jrhi::load(src, &mut reg);
        assert_eq!(diags.len(), 1, "{src}{diags:?}");
        assert_eq!(diags[0].code, "E0271");
        let at = &src[diags[0].span.lo as usize..diags[0].span.hi as usize];
        assert!(["Vm", "Signal"].contains(&at), "{src}{at}");
        assert_eq!(jarrah_compiler::jrhi::render(&reg), text);
    }
}

/// The two faults, with the place of each and whatever the order is.
#[test]
fn a_faulty_second_name_is_reported_where_it_stands() {
    for (src, at, text) in [
        ("type Vm = Nope\n", "Nope", "unknown type `Nope`"),
        (
            "type Vm = Machine\nstruct Machine {}\nstruct Vm {}\n",
            "Vm",
            "already taken",
        ),
        (
            "struct Vm {}\nstruct Machine {}\ntype Vm = Machine\n",
            "Vm",
            "already taken",
        ),
        ("struct M {}\ntype int = M\n", "int", "already taken"),
        (
            "struct M {}\ntype A = M\ntype A = M\n",
            "A",
            "already taken",
        ),
    ] {
        let (diags, _) = load(src);
        assert_eq!(diags.len(), 1, "{src}{diags:?}");
        let span = diags[0].span;
        assert_eq!(diags[0].code, "E0271");
        assert!(diags[0].message.contains(text), "{src}{diags:?}");
        assert_eq!(&src[span.lo as usize..span.hi as usize], at, "{src}");
    }
}
