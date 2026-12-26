// expect: 9223372036854775806
// expect: 9223372036854775807
// expect: 9223372036854775807
// expect: 1
// expect: done

fn main() {
    let top = 9223372036854775807
    // Bound both loops even if the cursor wraps to the smallest int.
    for i in 9223372036854775806..=top {
        println(i)
        if i < 0 { break }
    }
    for i in top..=top {
        println(i)
        if i == top { continue }
        break
    }
    for i in 0..=top {
        if i == 0 { continue }
        println(i)
        break
    }
    for i in top..=0 {
        println(i)
        break
    }
    println("done")
}
