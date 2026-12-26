// An operand that leaves the function or the loop yields no value, so the
// operation around it never runs. It is odd to write, and it compiles.
// expect: loop: 0 1 2
// expect: 1 2 3 4 5 6 7 8 9 10 11 12

struct P { x: int }

fn binary() -> int { (return 1) % 2 }
fn less() -> int { if (return 2) < 3 { 0 } else { 0 } }
fn negate() -> int { -(return 3) }
fn method() -> int { (return 4).len() }
fn field() -> int { (return 5).x }
fn index() -> int { (return 6)[0] }
fn call() -> int { (return 7)(1) }
fn question() -> Option[int] { Some((return Some(8))?) }
fn chain() -> int { ((return 9) + 1).x.len()[0] * 2 }
fn compound() -> int {
    (return 10).x += 1
    0
}
fn each() -> int {
    for x in return 11 { x.y() }
    0
}
fn binding() -> int {
    let v = return 12
    v += 1
    v(2)
    match v { Some(n) => n.x, _ => v.y }
}

fn main() -> int {
    let seen = ""
    for i in 0..3 {
        seen += " {i}"
        if continue % 2 {}
        seen += "!"
    }
    println("loop:{seen}")
    let eight = question().unwrap()
    println("{binary()} {less()} {negate()} {method()} {field()} {index()} {call()} {eight} {chain()} {compound()} {each()} {binding()}")
    0
}
