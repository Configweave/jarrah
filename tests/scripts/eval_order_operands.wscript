// Operands are read left to right: a later operand that assigns a variable
// does not change an operand that was read before it.
// expect: add: 11 11 11 11
// expect: sub: -9
// expect: float: 3.5
// expect: concat: ab
// expect: compare: true false true false
// expect: user eq: false
// expect: branch: 11 3
// expect: chain: 111
// expect: call: 11
// expect: index: 20 1
// expect: compound: 3 3 3 3
// expect: compound str: ac
// expect: list target: [5, 0] [0, 0]
// expect: list compound: [6, 0]
// expect: map target: 5 0
// expect: field target: 5 0
// expect: callee: 2

struct Num { n: int }

fn add(a: int, b: int) -> int { a + b }

fn binary() {
    let x = 1
    let local = x + { x = 10; x }

    let c = 1
    let read = || c
    let captured = c + { c = 10; c }

    let f = Num { n: 1 }
    let field = f.n + { f.n = 10; f.n }

    let l = [1]
    let elem = l[0] + { l[0] = 10; l[0] }
    println("add: {local} {captured} {field} {elem}")

    x = 1
    println("sub: {x - { x = 10; x }}")
    let y = 1.0
    println("float: {y + { y = 2.5; y }}")
    let s = "a"
    let joined = s + { s = "b"; s }
    println("concat: {joined}")

    x = 1
    let lt = x < { x = 10; x }
    x = 1
    let gt = x > { x = 10; 5 }
    x = 1
    let ne = x != { x = 10; x }
    x = 1
    let eq = x == { x = 10; x }
    println("compare: {lt} {gt} {ne} {eq}")

    let xs = [1]
    println("user eq: {xs == { xs = [2]; xs }}")

    // The assignment is on one path only, or in a loop.
    x = 1
    let taken = x + if x == 1 { x = 10; x } else { 0 }
    x = 1
    let looped = x + { for i in 0..1 { x += 1 }; x }
    println("branch: {taken} {looped}")

    x = 1
    let chain = x + { x = 10; x } + { x = 100; x }
    println("chain: {chain}")

    x = 1
    println("call: {add(x, { x = 10; x })}")
}

fn index() {
    let xs = [10, 20]
    let i = 1
    let old = xs
    let first = old[{ old = [7, 8]; i }]
    let m = #{ 1: 1 }
    let second = m[{ m = #{ 1: 2 }; 1 }]
    println("index: {first} {second}")
}

fn compound() {
    let x = 1
    x += { x = 10; 2 }

    let c = 1
    let read = || c
    c += { c = 10; 2 }

    let f = Num { n: 1 }
    f.n += { f.n = 10; 2 }

    let l = [1]
    l[0] += { l[0] = 10; 2 }
    println("compound: {x} {c} {f.n} {l[0]}")

    let s = "a"
    s += { s = "b"; "c" }
    println("compound str: {s}")
}

// The target is found before the right side runs.
fn targets() {
    let a = [0, 0]
    let b = [0, 0]
    let t = a
    let i = 0
    t[i] = { t = b; i = 1; 5 }
    println("list target: {a} {b}")

    t = a
    i = 0
    t[i] += { t = b; i = 1; 1 }
    println("list compound: {a}")

    let m = #{ "k": 0, "z": 0 }
    let k = "k"
    m[k] = { k = "z"; 5 }
    println("map target: {m["k"]} {m["z"]}")

    let p = Num { n: 0 }
    let q = Num { n: 0 }
    let r = p
    r.n = { r = q; 5 }
    println("field target: {p.n} {q.n}")
}

fn callee() {
    let f = |n: int| n + 1
    println("callee: {f({ f = |n: int| n + 100; 1 })}")
}

fn main() -> int {
    binary()
    index()
    compound()
    targets()
    callee()
    0
}
