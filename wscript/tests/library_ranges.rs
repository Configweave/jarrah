#![cfg(feature = "std")]

use wscript::{Context, Error, Vm};

fn check_padding(method: &str) {
    let ctx = Context::new();
    let unit = ctx
        .compile(&format!(
            r#"fn pad(n: int) -> string {{ "a".{method}(n, "𐀀") }}"#
        ))
        .unwrap();
    // The fill alone fits in 64 MiB. The original byte puts it over.
    let result = Vm::new(&ctx).call::<_, String>(&unit, "pad", (16_777_217i64,));
    assert!(matches!(result, Err(Error::Runtime(e)) if e.message.contains("too large")));
    let result = Vm::new(&ctx).call::<_, String>(&unit, "pad", (i64::MAX,));
    assert!(matches!(result, Err(Error::Runtime(e)) if e.message.contains("too large")));
}

#[test]
fn pad_left_limits_utf8_bytes() {
    check_padding("pad_left");
}

#[test]
fn pad_right_limits_utf8_bytes() {
    check_padding("pad_right");
}

fn clamp(lo: f64, hi: f64) -> f64 {
    let ctx = Context::new().module(wscript_std::math());
    let unit = ctx
        .compile("use math\nfn f(lo: float, hi: float) -> float { math::clamp(1.0, lo, hi) }")
        .unwrap();
    Vm::new(&ctx).call(&unit, "f", (lo, hi)).unwrap()
}

#[test]
fn reversed_bounds_match_iclamp() {
    assert_eq!(clamp(5.0, 2.0), 5.0);
}

#[test]
fn nan_bounds_propagate() {
    assert!(clamp(f64::NAN, 2.0).is_nan());
    assert!(clamp(1.0, f64::NAN).is_nan());
}

#[test]
fn random_range_can_span_more_than_i64_max() {
    let ctx = Context::new().module(wscript_std::math());
    let unit = ctx
        .compile("use math\nfn f(a: int, b: int) -> int { math::rand_range(a, b) }")
        .unwrap();
    let mut vm = Vm::new(&ctx);
    for (a, b) in [(-i64::MAX, i64::MAX), (i64::MIN, 1), (4, 4), (4, 2)] {
        let n: i64 = vm.call(&unit, "f", (a, b)).unwrap();
        assert!(if a < b { (a..b).contains(&n) } else { n == a });
    }
}

fn check_invalid_env(key: &str, value: &str) {
    let ctx = Context::new().module(wscript_std::process());
    let unit = ctx
        .compile("use process\nfn set(k: string, v: string) { process::set_env(k, v) }")
        .unwrap();
    let result = Vm::new(&ctx).call::<_, ()>(&unit, "set", (key.to_owned(), value.to_owned()));
    assert!(matches!(result, Err(Error::Runtime(e)) if e.message.contains("set_env")));
}

#[test]
fn empty_env_key_faults() {
    check_invalid_env("", "x");
}

#[test]
fn equals_in_env_key_faults() {
    check_invalid_env("A=B", "x");
}

#[test]
fn nul_in_environment_faults() {
    check_invalid_env("A\0B", "x");
    check_invalid_env("A", "x\0y");
}

#[cfg(unix)]
#[test]
fn environment_overrides_are_shared_only_within_the_module() {
    const KEY: &str = "WSCRIPT_TEST_LOCAL_OVERRIDE";
    let before = std::env::var(KEY).ok();
    let src = r#"
        use process
        fn set() {
            process::set_env("WSCRIPT_TEST_LOCAL_OVERRIDE", "first")
            process::set_env("WSCRIPT_TEST_LOCAL_OVERRIDE", "second=value")
        }
        fn read() -> Option[string] { process::env("WSCRIPT_TEST_LOCAL_OVERRIDE") }
        fn child() -> string {
            let out = process::run("sh", ["-c", "echo $WSCRIPT_TEST_LOCAL_OVERRIDE"]).unwrap()
            out.stdout.trim()
        }
    "#;
    let ctx = Context::new().module(wscript_std::process());
    let unit = ctx.compile(src).unwrap();
    Vm::new(&ctx).call::<_, ()>(&unit, "set", ()).unwrap();
    let mut vm = Vm::new(&ctx);
    let read: Option<String> = vm.call(&unit, "read", ()).unwrap();
    assert_eq!(read.as_deref(), Some("second=value"));
    let child: String = vm.call(&unit, "child", ()).unwrap();
    assert_eq!(child, "second=value");
    assert_eq!(std::env::var(KEY).ok(), before);

    let other = Context::new().module(wscript_std::process());
    let unit = other.compile(src).unwrap();
    let read: Option<String> = Vm::new(&other).call(&unit, "read", ()).unwrap();
    assert_eq!(read, before);
}
