# process module

Commands & environment (capability: process control).

| Function | Signature |
| --- | --- |
| `run` | `(string, List[string]) -> Result[Output, string]` |
| `env` | `(string) -> Option[string]` |
| `set_env` | `(string, string)` |
| `cwd` | `() -> Result[string, string]` |
| `args` | `() -> List[string]` — arguments after the script path on the CLI |
| `exit` | `(int)` — terminate the script with an exit code (a trappable exit fault, not an error) |

`set_env` sets an override for this module. `env` checks overrides before the host environment. Commands started by `run` inherit the host environment with these overrides. The host environment stays unchanged.

VMs sharing a module share its overrides. Register separate modules for isolation. An empty key, an equals sign in a key, or a NUL in either argument raises a runtime fault.

`Output` is `{ status: int, stdout: string, stderr: string }`.

```rust
use process
let out = process::run("git", ["status", "--short"])?
```

## Related

- [Modules & use](../references/concept_modules.md)

[← Back to SKILL.md](../SKILL.md)
