# Benchmarks vs Lua / Rhai / Rune

Microbenchmarks against the languages wscript competes with for the embedding niche. Honest numbers, whatever they are. Reproduce with `cargo run --release -p wscript-benchmarks`; each engine runs an equivalent program, only execution is timed (compilation excluded), best of 5, release profile. Sources live in `benchmarks/src/main.rs`.

Measured 2026-12-26 on Linux 7.3.1-1-cachyos, AMD Ryzen 9 9950X, rune 0.14.2, rustc 1.97.1.

| benchmark | wscript | Lua 5.4 (mlua) | Rhai | Rune |
| --- | --- | --- | --- | --- |
| fib(25) recursive | 17.52ms | 2.64ms | 69.85ms | 12.42ms |
| loop sum 1..=2,000,000 | 29.27ms | 4.94ms | 292.80ms | 81.19ms |
| string build (20k pieces) | 3.81ms | 3.29ms | 54.91ms | 8.86ms |
| list sort (10k ints) | 0.65ms | 1.53ms | 3.28ms | 1.37ms |

## Reading the numbers

**Lua wins raw interpretation** (function calls, hot loops) by roughly 6–7× — thirty years of C-interpreter tuning versus a plain-enum register VM with no NaN-boxing and no dispatch tricks (deliberate: start simple, benchmark later). **wscript beats Rhai on every benchmark** (4–14×). **Rune 0.14 wins only the calls**: its tuned call path wins recursive fib (~1.4×). wscript wins the loop (~2.8×) and the builtin-dominated workloads (string build ~2.3×, sort ~2.1×), where its statically-selected typed instructions and native routines pay off.

## Known headroom (v2 candidates)

NaN-boxed values, inline caching of call frames, and fused compare-and-branch instructions.

## Related

- [Milestones (M1-M7)](../references/fact_milestones.md)

- [Not in wscript (by design)](../references/fact_not_in_v1.md)

[← Back to SKILL.md](../SKILL.md)
