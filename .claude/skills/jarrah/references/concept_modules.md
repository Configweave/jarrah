# Modules & use

_use imports host modules, items, and other script files; registered types are ambient; the prelude is always available._

`use module` imports a host-registered module; `use module::item` imports one item.
Registered **types** are ambient — no `use` needed for type names; `use` only governs
functions and constants.


```rust
use math
use fs
use process::run            // import a single item

fn main() -> int {
    let h = math::imax(0, -5)        // module::fn
    fs::write("out.txt", "hi").unwrap()
    0
}
```

## Multi-file scripts

`use` also imports **other script files**:

```rust
use helpers                       // helpers.jrh, next to this file
                                  // (or under jarrah.toml's src_roots)
use helpers::double               // import one fn into scope
use "./sub/geo.jrh" as geo    // explicit path, relative to this file
```

Rules: a registered host module wins over a file of the same name. Each file is a module named by its stem (or `as` alias) — names are unique program-wide. Cyclic imports are fine (there are no top-level statements, so no initialization order). Types declared in any file are ambient across the program, like host types; functions are file-scoped and reached via `module::fn`. Files are loaded only from the directory of the entry file, the directories below it, and `src_roots`: a path that leads elsewhere (`..`, an absolute path, a symbolic link) is an error. Imported files must end in `.jrh` or have the same extension as the entry file. Jarrah also accepts the old `.wscript` extension with a warning. `jarrah check` and the editor take the file that you check as the entry file, so a project whose files import from a parent directory lists that directory in `src_roots`. Only the \*entry\* file's fns are callable by the host. The whole graph compiles into one unit — diagnostics and stack traces name the right file.

> [!NOTE]
> **The prelude**
> Always available, no import: `print println str fmt same weak int float`. See the Prelude fact.

## Related

- [Embedding in Rust](../references/concept_embedding.md)

- [Functions & Closures](../references/concept_functions.md)

- [Prelude (always available, no import)](../references/fact_prelude_functions.md)

[← Back to SKILL.md](../SKILL.md)
