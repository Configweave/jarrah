//! The size limits of the bytecode format: the largest program that fits
//! compiles and runs, and one step past it is an `E0280`, not a panic and not
//! a wrong program.
//!
//! Instruction operands are 16 bits wide. A size of 65,536 or more used to
//! wrap, so each case also tries a size that wraps to a small number.
//!
//! The sources are generated, and each is about as large as it has to be to
//! reach its limit. Keep the elements trivial, so that the suite stays fast.

use wscript::{Context, Error, FromValue, Vm};

const MAX: usize = u16::MAX as usize;

/// `n` items, each written by `item`, on one line.
fn repeat(n: usize, item: impl Fn(usize) -> String) -> String {
    (0..n).map(item).collect()
}

/// Compile `src` and call its `main`.
fn run<R: FromValue>(src: &str) -> R {
    let ctx = Context::new();
    let unit = match ctx.compile(src) {
        Ok(unit) => unit,
        Err(e) => panic!("does not compile: {e}"),
    };
    Vm::new(&ctx).call(&unit, "main", ()).expect("runs")
}

/// Assert that `src` is refused with one `E0280`, whose message has `what`.
fn refused(src: &str, what: &str) {
    match Context::new().compile(src) {
        Ok(_) => panic!("compiled, but `{what}` was expected"),
        Err(Error::Compile(diags)) => {
            let shown: Vec<_> = diags
                .iter()
                .take(5)
                .map(|d| (d.code, &d.message))
                .collect();
            assert!(
                matches!(&shown[..], [("E0280", m)] if m.contains(what)),
                "expected one E0280 with `{what}`, got {shown:?}"
            );
        }
        Err(e) => panic!("expected a diagnostic, got {e}"),
    }
}

/// The literal is the tail of `main`, so its frame is the return register
/// and one register per element.
#[test]
fn list_literal() {
    let src = |n| format!("fn main() -> List[int] {{ [{}7] }}", "1,".repeat(n - 1));

    let list: Vec<i64> = run(&src(MAX - 1));
    assert_eq!(list.len(), MAX - 1);
    assert_eq!(list.last(), Some(&7));

    refused(
        &src(MAX),
        "function `main` is too large: it needs 65536 registers, and the limit is 65535",
    );
    refused(&src(MAX + 1), "it needs 65537 registers");
}

/// Two registers per entry, so a map reaches the limit at half the size.
#[test]
fn map_literal() {
    let src = |n| {
        let entries = repeat(n, |i| format!("{i}:{i},"));
        format!(
            "fn main() -> int {{ let m = #{{{entries}}}; m.len() + m[{}] }}",
            n - 1
        )
    };
    // One local and the return register, then the entries.
    let most = (MAX - 2) / 2;
    assert_eq!(run::<i64>(&src(most)), (most + most - 1) as i64);
    refused(&src(most + 1), "it needs 65536 registers");
    refused(&src(40_000), "it needs 80002 registers");
}

/// Every `let` is a register of its own, also when it shadows (ADR-0001).
#[test]
fn locals() {
    let src = |n| {
        let lets = "let x=1;".repeat(n - 1);
        format!("fn main() -> int {{ {lets}let y=x+1; y }}")
    };
    // `y = x + 1` holds the `1` in a register above the return register.
    let most = MAX - 2;
    assert_eq!(run::<i64>(&src(most)), 2);
    refused(&src(most + 1), "function `main` is too large");
    refused(&src(MAX + 5), "function `main` is too large");
}

/// A closure has a frame of its own, and no name to report.
#[test]
fn closure() {
    let items = "1,".repeat(MAX);
    refused(
        &format!("fn main() {{ let f = || [{items}]; }}"),
        "this closure is too large",
    );
}

/// A tag past the operand width would be the tag of another variant.
#[test]
fn enum_variants() {
    let src = |n| {
        let variants = repeat(n, |i| format!("V{i},"));
        let last = n - 1;
        format!(
            "enum E {{ {variants} }}\n\
             fn main() -> int {{ match E::V{last} {{ E::V0 => 0, E::V{last} => 1, _ => 2 }} }}"
        )
    };
    assert_eq!(run::<i64>(&src(MAX)), 1);
    refused(
        &src(MAX + 1),
        "enum `E` is too large: it has 65536 variants, and the limit is 65535",
    );
    refused(&src(MAX + 2), "it has 65537 variants");
}

#[test]
fn struct_fields_and_trait_methods() {
    let fields = repeat(MAX + 1, |i| format!("f{i}:int,"));
    refused(
        &format!("struct S {{ {fields} }}\nfn main() {{}}"),
        "struct `S` is too large: it has 65536 fields",
    );
    refused(
        &format!("enum E {{ V {{ {fields} }} }}\nfn main() {{}}"),
        "variant `E::V` is too large: it has 65536 fields",
    );
    let methods = repeat(MAX + 1, |i| format!("fn m{i}(self)\n"));
    refused(
        &format!("trait T {{ {methods} }}\nfn main() {{}}"),
        "trait `T` is too large: it has 65536 methods",
    );
}
