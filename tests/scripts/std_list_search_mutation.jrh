// The searches of a list, and `count`, read it as a `for` loop does: one
// element at a time, with a new look at the length at each step. So they see
// what their callback does to the list.
// expect: true
// expect: 4
// expect: 3
// expect: 4
// expect: true
// expect: 2
// expect: 1
// expect: []
// expect: 2
// expect: true

struct Probe { n: int, home: List[Probe] }

// Adds the next probe to the list that is searched, up to three.
impl Eq for Probe {
    fn eq(self, other: Probe) -> bool {
        let n = self.home.len()
        if n < 3 { self.home.push(Probe { n: n + 1, home: self.home }) }
        self.n == other.n
    }
}

fn probes() -> List[Probe] {
    let home: List[Probe] = []
    home.push(Probe { n: 1, home: home })
    home
}

// Adds an element to `xs` until there are four.
fn grow(xs: List[int]) {
    let n = xs.len()
    if n < 4 { xs.push(n + 1) }
}

fn main() -> int {
    // Elements that the callback adds are visited.
    let a = [1, 2]
    println(a.any(|x| { grow(a); x == 4 }))
    let b = [1, 2]
    match b.find(|x| { grow(b); x == 4 }) { Some(v) => println(v), None => println("none") }
    let c = [1, 2]
    match c.position(|x| { grow(c); x == 4 }) { Some(i) => println(i), None => println("none") }
    let d = [1, 2]
    println(d.count(|x| { grow(d); true }))

    // Elements that it removes are not.
    let e = [1, 2, 3]
    println(e.all(|x| { e.clear(); x == 1 }))
    let f = [1, 2, 3, 4]
    println(f.count(|x| { f.remove(0); true }))     // 1 and 3

    // The element that was found is returned, also when it is gone.
    let g = [1, 2, 3]
    match g.find(|x| { g.clear(); x == 1 }) { Some(v) => println(v), None => println("none") }
    println(g)

    // `==` can run script code too.
    let home = probes()
    match home.index_of(Probe { n: 3, home: home }) {
        Some(i) => println(i),
        None => println("none"),
    }
    let home = probes()
    println(home.contains(Probe { n: 3, home: home }))
    0
}
