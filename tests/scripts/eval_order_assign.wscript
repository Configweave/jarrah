// An assignment reads the whole right side before it changes its target,
// whatever the target is: a local, a captured local, a field, an element.
// expect: and: false false false false
// expect: or: true true true true
// expect: interp: abc abc abc abc
// expect: grow: <abc> <abc> <abc> <abc>
// expect: nested: false true a-b
// expect: twice: abab.
// expect: break: false true s
// expect: continue: false
// expect: inner loop: true
// expect: hole: abcb1

struct Flag { on: bool }
struct Text { s: string }

fn yes() -> bool { true }

fn and_or() {
    let b = yes()
    let no = !b

    let a = false
    a = b && a
    let ca = false
    let set = || { ca = b && ca }
    set()
    let fa = Flag { on: false }
    fa.on = b && fa.on
    let la = [false]
    la[0] = b && la[0]
    println("and: {a} {ca} {fa.on} {la[0]}")

    let o = true
    o = no || o
    let co = true
    let set_o = || { co = no || co }
    set_o()
    let fo = Flag { on: true }
    fo.on = no || fo.on
    let lo = [true]
    lo[0] = no || lo[0]
    println("or: {o} {co} {fo.on} {lo[0]}")
}

fn interpolation() {
    let s = "b"
    s = "a{s}c"
    let cs = "b"
    let set = || { cs = "a{cs}c" }
    set()
    let fs = Text { s: "b" }
    fs.s = "a{fs.s}c"
    let ls = ["b"]
    ls[0] = "a{ls[0]}c"
    println("interp: {s} {cs} {fs.s} {ls[0]}")

    s = "<{s}>"
    let grow = || { cs = "<{cs}>" }
    grow()
    fs.s = "<{fs.s}>"
    ls[0] = "<{ls[0]}>"
    println("grow: {s} {cs} {fs.s} {ls[0]}")
}

// The same operators below the top of the right side.
fn nested() {
    let b = yes()
    let a = false
    a = if b { b && a } else { b }
    let o = true
    o = match b {
        true => { !b || (!b || o) }
        false => b,
    }
    let s = "b"
    s = if b { "a-{s}" } else { s }
    println("nested: {a} {o} {s}")

    let t = "ab"
    t = "{t}{t}."
    println("twice: {t}")
}

// A right side that leaves the loop never assigns.
fn leaves() {
    let b = yes()
    let a = false
    loop { a = b && { break } }
    let o = true
    loop { o = !b || { break } }
    let s = "s"
    loop { s = "x{if b { break } else { 1 }}" }
    println("break: {a} {o} {s}")

    let c = false
    for i in 0..2 { c = b && { continue } }
    println("continue: {c}")

    // A `break` of a loop inside the right side does assign.
    let d = false
    d = b && { loop { break }; b }
    println("inner loop: {d}")
}

// A hole that assigns the target does not disturb the text built so far.
fn hole() {
    let s = "b"
    let r = s
    let n = 1
    s = "a{s}c{if n > 0 { s = "z"; r } else { r }}{n}"
    println("hole: {s}")
}

fn main() -> int {
    and_or()
    interpolation()
    nested()
    leaves()
    hole()
    0
}
