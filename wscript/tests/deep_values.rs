//! Conversions between script and Rust values are limited in depth: a
//! cyclic or very deep value gives an error, not a native stack overflow.

#![cfg(feature = "std")]

use std::any::TypeId;
use std::collections::BTreeMap;

use wscript::core::defs::DefId;
use wscript::core::value::Key;
use wscript::{
    CompiledUnit, Context, DefTable, Error, Fault, FromValue, HostCtx, HostError, IntoValue,
    MAX_CONVERSION_DEPTH, MIN_CONVERSION_DEPTH, Module, REENTRY_DEPTH_LIMIT, Script, ScriptClosure,
    ScriptType, Shared, Type, Value, Vm,
};
use wscript_std::DynValue;

#[derive(Script, Debug, Clone, PartialEq)]
struct Node {
    name: String,
    kids: Vec<Node>,
}

#[derive(Script, Debug, Clone, PartialEq)]
enum Tree {
    Leaf,
    Branch(Vec<Tree>),
    Named { inner: Vec<Tree> },
}

/// A list linked through `Option`. `Next` is the hand-written conversion
/// that a boxed field needs.
#[derive(Script)]
struct Link {
    next: Option<Next>,
}

struct Next(Box<Link>);

impl FromValue for Next {
    fn from_value(v: Value, defs: &DefTable) -> Result<Self, HostError> {
        Ok(Next(Box::new(Link::from_value(v, defs)?)))
    }
}

impl IntoValue for Next {
    fn into_value(self, defs: &DefTable) -> Result<Value, HostError> {
        self.0.into_value(defs)
    }
}

impl ScriptType for Next {
    fn script_type(defs: &mut DefTable) -> Type {
        Link::script_type(defs)
    }
}

impl Link {
    fn len(&self) -> i64 {
        1 + self.next.as_ref().map_or(0, |next| next.0.len())
    }
}

fn node_count(node: &Node) -> i64 {
    1 + node.kids.iter().map(node_count).sum::<i64>()
}

fn tree_count(tree: &Tree) -> i64 {
    match tree {
        Tree::Leaf => 1,
        Tree::Branch(kids) | Tree::Named { inner: kids } => {
            1 + kids.iter().map(tree_count).sum::<i64>()
        }
    }
}

fn context() -> Context {
    let mut types = Module::new("types");
    types.fn_("nodes", |n: Node| node_count(&n));
    types.fn_("trees", |t: Tree| tree_count(&t));
    types.fn_("links", |l: Link| l.len());
    types.fn_("make", |depth: i64| {
        (0..depth).fold(DynValue::Null, |v, _| DynValue::List(vec![v]))
    });
    types.fn_(
        "reenter",
        |ctx: &mut dyn HostCtx, cb: ScriptClosure<(i64,), i64>, x: i64| -> Fault<i64> {
            Fault(cb.call(ctx, (x,)))
        },
    );
    wscript_std::all_modules(Vec::new())
        .into_iter()
        .fold(Context::new(), Context::module)
        .module(types)
}

const SOURCE: &str = r#"
use json
use toml
use xml
use types

fn json_text(v: Value) -> string { json::to_string(v) }
fn json_pretty(v: Value) -> string { json::to_string_pretty(v) }
fn toml_text(v: Value) -> string { toml::to_string(v).unwrap() }
fn toml_pretty(v: Value) -> string { toml::to_string_pretty(v).unwrap() }
fn xml_is_ok(v: Value) -> bool { xml::to_string(v).is_ok() }
fn count(n: Node) -> int { types::nodes(n) }
fn len(v: Value) -> int { v.len() }

fn json_copy(s: string) -> string { json::to_string(json::parse(s).unwrap()) }
fn xml_copy(s: string) -> string { xml::to_string(xml::parse(s).unwrap()).unwrap() }

fn cyclic_list() -> Value {
    let l = [Value::Null]
    l.set(0, Value::List(l))
    Value::List(l)
}

fn cyclic_map() -> Value {
    let m = #{ "k": Value::Null }
    m.insert("k", Value::Map(m))
    Value::Map(m)
}

fn cyclic_node() -> Node {
    let n = Node { name: "n", kids: [] }
    n.kids.push(n)
    n
}

fn list_to_json() -> string { json::to_string(cyclic_list()) }
fn list_to_json_pretty() -> string { json::to_string_pretty(cyclic_list()) }
fn map_to_toml() -> bool { toml::to_string(cyclic_map()).is_ok() }
fn map_to_xml() -> bool { xml::to_string(cyclic_map()).is_ok() }
fn list_receiver() -> int { cyclic_list().len() }

fn node() -> int { types::nodes(cyclic_node()) }
fn tuple_variant() -> int {
    let l = [Tree::Leaf]
    l.set(0, Tree::Branch(l))
    types::trees(Tree::Branch(l))
}
fn struct_variant() -> int {
    let l = [Tree::Leaf]
    l.set(0, Tree::Named { inner: l })
    types::trees(Tree::Named { inner: l })
}
fn link() -> int {
    let l = Link { next: None }
    l.next = Some(l)
    types::links(l)
}
fn short_link() -> int { types::links(Link { next: Some(Link { next: None }) }) }

fn list_str() -> string { str(cyclic_list()) }
fn list_eq() -> bool { cyclic_list() == cyclic_list() }

fn made_len(depth: int) -> int { types::make(depth).len() }
"#;

fn unit(ctx: &Context) -> CompiledUnit {
    ctx.compile(SOURCE).unwrap()
}

fn def<T: 'static>(unit: &CompiledUnit) -> DefId {
    unit.defs.by_rust_type(TypeId::of::<T>()).unwrap()
}

/// A `Value::List` in a `Value::List`, `depth` times, built without
/// recursion.
fn nested_list(unit: &CompiledUnit, depth: usize) -> Value {
    let id = def::<DynValue>(unit);
    let list = id_of_variant(unit, id, "List");
    (0..depth).fold(null(unit), |v, _| {
        Value::new_enum(id, list, vec![Value::new_list(vec![v])])
    })
}

fn nested_map(unit: &CompiledUnit, depth: usize) -> Value {
    let id = def::<DynValue>(unit);
    let map = id_of_variant(unit, id, "Map");
    let string = id_of_variant(unit, id, "String");
    let leaf = Value::new_enum(id, string, vec![Value::Str("x".into())]);
    (0..depth).fold(leaf, |v, _| {
        let entries = BTreeMap::from([(Key::Str("k".into()), v)]);
        Value::new_enum(id, map, vec![Value::new_map(entries)])
    })
}

fn null(unit: &CompiledUnit) -> Value {
    let id = def::<DynValue>(unit);
    Value::new_enum(id, id_of_variant(unit, id, "Null"), vec![])
}

fn id_of_variant(unit: &CompiledUnit, id: DefId, name: &str) -> u32 {
    let variants = &unit.defs.as_enum(id).unwrap().variants;
    variants.iter().position(|v| v.name == name).unwrap() as u32
}

fn nested_node(unit: &CompiledUnit, depth: usize) -> Value {
    let id = def::<Node>(unit);
    let node = |kids| Value::new_struct(id, vec![Value::Str("n".into()), Value::new_list(kids)]);
    (0..depth).fold(node(vec![]), |v, _| node(vec![v]))
}

#[track_caller]
fn assert_too_deep<T: std::fmt::Debug>(result: Result<T, Error>) {
    let message = match result {
        Err(Error::Runtime(e)) => e.message,
        Err(Error::Conversion(e)) => e.message,
        other => panic!("expected a depth error, got {other:?}"),
    };
    assert!(message.contains("nesting too deep"), "{message}");
}

#[test]
fn cyclic_values_give_an_error() {
    let ctx = context();
    let unit = unit(&ctx);
    let mut vm = Vm::new(&ctx);
    for name in [
        // The shared `Value` type, as an argument and as a receiver.
        "list_to_json",
        "list_to_json_pretty",
        "map_to_toml",
        "map_to_xml",
        "list_receiver",
        // Types of the host.
        "node",
        "tuple_variant",
        "struct_variant",
        "link",
    ] {
        println!("{name}");
        assert_too_deep(vm.call_values(&unit, name, vec![]).map(|_| ()));
        // The error leaves nothing behind in the depth counter.
        assert_eq!(
            vm.call::<_, String>(&unit, "json_copy", ("[[1]]",))
                .unwrap(),
            "[[1]]"
        );
    }
    assert_eq!(vm.call::<_, i64>(&unit, "short_link", ()).unwrap(), 2);
}

#[test]
fn a_cyclic_value_returned_to_the_host_gives_an_error() {
    let ctx = context();
    let unit = unit(&ctx);
    let mut vm = Vm::new(&ctx);
    assert_too_deep(vm.call::<_, DynValue>(&unit, "cyclic_list", ()));
    assert_too_deep(vm.call::<_, DynValue>(&unit, "cyclic_map", ()));
    assert_too_deep(vm.call::<_, Node>(&unit, "cyclic_node", ()));

    let node = vm.call_values(&unit, "cyclic_node", vec![]).unwrap();
    assert_too_deep(Shared::<Node>::from_value(node, &unit).get());
}

#[test]
fn very_deep_values_without_a_cycle_give_an_error() {
    let ctx = context();
    let unit = unit(&ctx);
    let mut vm = Vm::new(&ctx);
    let list = nested_list(&unit, 100_000);
    assert_too_deep(vm.call_values(&unit, "json_text", vec![list]));
    let map = nested_map(&unit, 100_000);
    assert_too_deep(vm.call_values(&unit, "toml_text", vec![map]));
    let node = nested_node(&unit, 100_000);
    assert_too_deep(vm.call_values(&unit, "count", vec![node]));
}

#[test]
fn a_very_deep_host_value_gives_an_error() {
    let ctx = context();
    let unit = unit(&ctx);
    let mut vm = Vm::new(&ctx);
    // Not deeper: the host drops its own value, and that recurses.
    assert_too_deep(vm.call::<_, i64>(&unit, "made_len", (2_000i64,)));
    assert_eq!(vm.call::<_, i64>(&unit, "made_len", (100i64,)).unwrap(), 1);

    let node = |kids| Node {
        name: "n".into(),
        kids,
    };
    let deep = (0..2_000).fold(node(vec![]), |n, _| node(vec![n]));
    assert_too_deep(vm.call::<_, i64>(&unit, "count", (deep,)));
}

#[test]
fn str_and_eq_of_a_cyclic_value_give_an_error() {
    let ctx = context();
    let unit = unit(&ctx);
    let mut vm = Vm::new(&ctx);
    assert_too_deep(vm.call::<_, String>(&unit, "list_str", ()));
    assert_too_deep(vm.call::<_, bool>(&unit, "list_eq", ()));
}

/// The deepest documents that the parsers accept convert in both
/// directions.
#[test]
fn the_deepest_parsed_documents_convert() {
    let ctx = context();
    let unit = unit(&ctx);
    let mut vm = Vm::new(&ctx);

    let json = format!("{}{}", "[".repeat(127), "]".repeat(127));
    let copy: String = vm.call(&unit, "json_copy", (json.clone(),)).unwrap();
    assert_eq!(copy, json);

    // Two elements of one name on each level: a map and a list for each.
    let xml = (1..128).fold("<a/>".to_string(), |inner, _| format!("<a><a/>{inner}</a>"));
    let copy: String = vm.call(&unit, "xml_copy", (xml.clone(),)).unwrap();
    assert_eq!(copy, xml);
}

/// At the limit the conversion, and the code of std that walks its result,
/// fit in the 2 MiB stack of a Rust thread. One level more is an error.
#[test]
fn the_depth_limit_fits_in_a_thread_stack() {
    let run = || {
        let ctx = context();
        let unit = unit(&ctx);
        let mut vm = Vm::new(&ctx);
        // A level is an enum and its container; the leaf is an enum too.
        let depth = MAX_CONVERSION_DEPTH / 2 - 1;

        let list = nested_list(&unit, depth);
        let map = nested_map(&unit, depth);
        for (name, v) in [
            ("json_text", &list),
            ("json_pretty", &list),
            ("json_text", &map),
            ("json_pretty", &map),
            ("toml_text", &map),
            ("toml_pretty", &map),
            // An `Err` of the module: XML has a lower limit of its own.
            ("xml_is_ok", &map),
            ("len", &list),
            ("len", &map),
        ] {
            println!("{name}");
            vm.call_values(&unit, name, vec![v.clone()]).unwrap();
        }
        let node = nested_node(&unit, depth);
        let n = vm.call_values(&unit, "count", vec![node]).unwrap();
        assert!(matches!(n, Value::Int(n) if n == depth as i64 + 1));

        let list = nested_list(&unit, depth + 1);
        assert_too_deep(vm.call_values(&unit, "json_text", vec![list]));
        let node = nested_node(&unit, depth + 1);
        assert_too_deep(vm.call_values(&unit, "count", vec![node]));
    };
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}

const NESTED: &str = r#"
use json
use types

fn convert(v: Value) -> int { json::to_string(v).len() }

fn closures(n: int, v: Value) -> int {
    if n == 0 { convert(v) } else { [n].map(|x: int| closures(x - 1, v)).sum() }
}

fn comparators(n: int, v: Value) -> int {
    if n == 0 { return convert(v) }
    let l = [n, n]
    l.sort_by(|a: int, b: int| comparators(n - 1, v))
    n
}

fn callbacks(n: int, v: Value) -> int {
    if n == 0 { convert(v) } else { types::reenter(|x| callbacks(x - 1, v), n) }
}

// The lists take nearly all of the nesting that a structural walk may have.
struct Shown { n: int, v: Value }
impl Display for Shown {
    fn fmt(self) -> string {
        if self.n == 1 { return json::to_string(self.v) }
        str([[[[[Shown { n: self.n - 1, v: self.v }]]]]])
    }
}
fn displays(n: int, v: Value) -> int { str(Shown { n: n, v: v }).len() }

struct Same { n: int, v: Value }
impl Eq for Same {
    fn eq(self, other: Same) -> bool {
        if self.n == 1 { return convert(self.v) > 0 }
        // Two values: a value is equal to itself without a call.
        let a = Same { n: self.n - 1, v: self.v }
        let b = Same { n: self.n - 1, v: self.v }
        let equal = [[[[[a]]]]] == [[[[[b]]]]]
        equal
    }
}
fn equals(n: int, v: Value) -> int {
    let a = Same { n: n, v: v }
    let b = Same { n: n, v: v }
    // In a list: `a == b` is a plain call of the impl, not a nested one.
    let equal = [a] == [b]
    if equal { 1 } else { 0 }
}
"#;

/// The limit of nested calls and the limit of conversions hold together: a
/// conversion below as many nested calls as a VM allows has a lower limit,
/// and fits in the 2 MiB stack of a Rust thread.
#[test]
fn a_deep_conversion_in_nested_calls_fits_in_a_thread_stack() {
    let run = || {
        let ctx = context();
        let unit = ctx.compile(NESTED).unwrap();
        let mut vm = Vm::new(&ctx);
        let depth = MIN_CONVERSION_DEPTH / 2 - 1;
        let calls = Value::Int(REENTRY_DEPTH_LIMIT as i64);
        for name in ["closures", "comparators", "callbacks", "displays", "equals"] {
            for (value, nested) in [
                ("list", nested_list as fn(&CompiledUnit, usize) -> Value),
                ("map", nested_map),
            ] {
                println!("{name}, {value}");
                let fits = nested(&unit, depth);
                vm.call_values(&unit, name, vec![calls.clone(), fits])
                    .unwrap();
                let too_deep = nested(&unit, 100_000);
                assert_too_deep(vm.call_values(&unit, name, vec![calls.clone(), too_deep]));
            }
            // A few nested calls do not lower the limit.
            let fits = nested_list(&unit, MAX_CONVERSION_DEPTH / 2 - 1);
            vm.call_values(&unit, name, vec![Value::Int(8), fits])
                .unwrap();
            // The calls are at their limit: one more is a fault.
            let more = Value::Int(REENTRY_DEPTH_LIMIT as i64 + 1);
            let fault = vm.call_values(&unit, name, vec![more, null(&unit)]);
            let message = fault.unwrap_err().to_string();
            assert!(
                message.contains("too many nested calls") || message.contains("re-entry too deep"),
                "{message}"
            );
        }
    };
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}
