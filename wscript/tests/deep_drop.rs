//! Releasing a value that a script nested very deeply. Nothing limits how
//! deep a script builds, so the drop must not recurse once per level: that
//! would abort the host process, which it cannot catch.
//!
//! Each script links 1,000,000 nodes through another kind of value, and
//! `main` returns while the chain is live, so the frame's exit drops it.

use wscript::{Context, Vm};

fn run(src: &str) {
    let ctx = Context::new();
    let unit = ctx.compile(src).unwrap_or_else(|e| panic!("compile: {e}"));
    let mut vm = Vm::new(&ctx);
    let n: i64 = vm.call_unit(&unit, "main", ()).expect("run");
    assert_eq!(n, 1_000_000);
}

#[test]
fn a_deep_struct_chain_is_released() {
    run("struct N { next: Option[N] }
         fn main() -> int {
             let head = N { next: None }
             let i = 0
             while i < 1000000 { head = N { next: Some(head) }
                 i = i + 1 }
             i
         }");
}

#[test]
fn a_deep_enum_chain_is_released() {
    run("enum E { End, Next(E) }
         fn main() -> int {
             let head = E::End
             let i = 0
             while i < 1000000 { head = E::Next(head)
                 i = i + 1 }
             i
         }");
}

#[test]
fn a_deep_chain_through_lists_is_released() {
    run("struct N { next: List[N] }
         fn main() -> int {
             let head = N { next: [] }
             let i = 0
             while i < 1000000 { head = N { next: [head] }
                 i = i + 1 }
             i
         }");
}

#[test]
fn a_deep_chain_through_maps_is_released() {
    run("struct N { next: Map[int, N] }
         fn main() -> int {
             let head = N { next: #{} }
             let i = 0
             while i < 1000000 { head = N { next: #{ 0: head } }
                 i = i + 1 }
             i
         }");
}

/// Each closure captures the cell of the one before it.
#[test]
fn a_deep_chain_through_captured_cells_is_released() {
    run("fn wrap(f: fn() -> int) -> fn() -> int { || f() }
         fn main() -> int {
             let head = || 0
             let i = 0
             while i < 1000000 { head = wrap(head)
                 i = i + 1 }
             i
         }");
}

#[test]
fn a_deep_chain_through_trait_objects_is_released() {
    run("trait Link { fn id(self) -> int }
         struct End {}
         impl Link for End { fn id(self) -> int { 0 } }
         struct N { next: dyn Link }
         impl Link for N { fn id(self) -> int { 1 } }
         fn main() -> int {
             let head: dyn Link = End {}
             let i = 0
             while i < 1000000 { head = N { next: head }
                 i = i + 1 }
             i
         }");
}
