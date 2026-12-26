use std::cell::RefCell;
use std::rc::Rc;
use wscript_core::registry::Registry;
use wscript_vm::{Vm, VmConfig};

fn measure(name: &str, src: &str) {
    let unit = wscript_compiler::compile(src, &Registry::new()).unwrap_or_else(|d| panic!("{name}: {d:?}")).unit;
    let v: Rc<RefCell<Vec<usize>>> = Rc::default();
    let w = v.clone();
    let cfg = VmConfig { out: Box::new(move |_, _| { let x = 0u8; w.borrow_mut().push(std::hint::black_box(&x) as *const u8 as usize) }), ..Default::default() };
    let r = Vm::new(&Registry::new(), cfg).call_name(&unit, "main", vec![]);
    let v = v.borrow();
    let d: Vec<i64> = v.windows(2).map(|w| w[0] as i64 - w[1] as i64).collect();
    println!("MEASURE {name}: ok={} {:?}", r.is_ok(), &d[..d.len().min(6)]);
    if let Err(e) = r { println!("{}", e.message) }
}

#[test]
fn sizes() {
    std::thread::Builder::new().stack_size(256 << 20).spawn(|| {
        measure("map", "fn f(n: int) -> int { println(n)\n if n == 5 { return 0 }\n [n].map(|x: int| f(x + 1)).len() }\nfn main() -> int { f(0) }");
        measure("sort_by", "fn f(n: int) -> int { println(n)\n if n == 5 { return 0 }\n let l = [n, n]\n l.sort_by(|a: int, b: int| f(a + 1))\n 0 }\nfn main() -> int { f(0) }");
        measure("display", "struct S { n: int }\nimpl Display for S { fn fmt(self) -> string { println(self.n)\n if self.n == 5 { return \"x\" }\n str(S { n: self.n + 1 }) } }\nfn main() -> string { str(S { n: 0 }) }");
        measure("interp", "struct S { n: int }\nimpl Display for S { fn fmt(self) -> string { println(self.n)\n if self.n == 5 { return \"x\" }\n let s = S { n: self.n + 1 }\n \"a{s:>10}\" } }\nfn main() -> string { str(S { n: 0 }) }");
        measure("eq", "struct S { n: int }\nimpl Eq for S { fn eq(self, o: S) -> bool { println(self.n)\n if self.n == 5 { return true }\n [S { n: self.n + 1 }] == [S { n: self.n + 1 }] } }\nfn main() -> bool { S { n: 0 } == S { n: 0 } }");
        let deep = |k: usize| format!("{}self.next{}", "[".repeat(k), "]".repeat(k));
        for k in [1, 11, 51] {
            measure(&format!("display_list{k}"), &format!("struct S {{ n: int }}\nimpl Display for S {{ fn fmt(self) -> string {{ println(self.n)\n if self.n == 5 {{ return \"x\" }}\n str({}) }} }}\nfn main() -> string {{ str(S {{ n: 0 }}) }}", deep(k).replace("self.next", "S { n: self.n + 1 }")));
        }
    }).unwrap().join().unwrap();
}
