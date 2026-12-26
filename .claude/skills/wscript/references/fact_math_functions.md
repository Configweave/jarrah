# math module

Pure numerics (always safe). Import with `use math`, then `math::abs(x)`.

| Group | Functions |
| --- | --- |
| Float core | `abs min max clamp floor ceil round trunc sqrt pow exp ln log2 log10 signum lerp` |
| Trig | `sin cos tan asin acos atan atan2 sinh cosh tanh asinh acosh atanh` |
| Int variants | `iabs imin imax iclamp isignum` (wscript has no overloading) |
| Constants | `PI E TAU INF NAN` |
| Random | `rand() -> float` in \[0,1); `rand_range(a, b) -> int` in \[a,b) |

`clamp` and `iclamp` treat an upper bound below the lower bound as equal to the lower bound. `clamp` returns NaN if any argument is NaN.

`rand_range` accepts any two `int` bounds and returns `a` when `b <= a`.

## Related

- [Modules & use](../references/concept_modules.md)

[← Back to SKILL.md](../SKILL.md)
