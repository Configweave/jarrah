//! `process` — command execution & environment (PRD §7). **Capability**:
//! registering this module grants scripts process control.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use wscript_core::Module;
use wscript_core::host::{Fault, HostError};
use wscript_macros::Script;

/// Result of `process::run` (PRD §7).
#[derive(Script, Debug, Clone, PartialEq)]
#[script(crate_path = "wscript_core")]
pub struct Output {
    pub status: i64,
    pub stdout: String,
    pub stderr: String,
}

pub fn process() -> Module {
    process_with_args(Vec::new())
}

/// `script_args` is what `process::args()` returns — the CLI passes the
/// arguments after the script path (PRD §8).
pub fn process_with_args(script_args: Vec<String>) -> Module {
    let mut m = Module::new("process");
    m.doc("Command execution and environment (capability: process control)");
    m.ty::<Output>();

    let overrides = Arc::new(Mutex::new(HashMap::<String, String>::new()));
    let child_env = Arc::clone(&overrides);
    m.doc_next("Run with this module's environment overrides. Err on spawn failure.");
    m.fn_named(
        "run",
        ["cmd", "args"],
        move |cmd: &str, args: Vec<String>| -> Result<Output, String> {
            let mut command = std::process::Command::new(cmd);
            command.envs(child_env.lock().unwrap().iter());
            let out = command.args(&args).output().map_err(|e| e.to_string())?;
            Ok(Output {
                status: out.status.code().unwrap_or(-1) as i64,
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            })
        },
    );
    let read_env = Arc::clone(&overrides);
    m.doc_next("Read the module override or fall back to the host environment.");
    m.fn_("env", move |key: &str| -> Option<String> {
        let value = read_env.lock().unwrap().get(key).cloned();
        value.or_else(|| std::env::var(key).ok())
    });
    m.doc_next("Override env and run in this module only. Invalid keys or NUL bytes fault.");
    m.fn_named(
        "set_env",
        ["key", "value"],
        move |key: &str, value: &str| -> Fault<()> {
            if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
                return Fault(Err(HostError::msg("set_env: invalid key or value")));
            }
            overrides
                .lock()
                .unwrap()
                .insert(key.to_owned(), value.to_owned());
            Fault(Ok(()))
        },
    );
    m.fn_("cwd", || -> Result<String, String> {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| e.to_string())
    });
    m.doc_next("Arguments passed after the script path on the command line");
    m.fn_("args", move || script_args.clone());
    m.doc_next("Terminate the script with an exit code (a trappable exit fault, not an error)");
    m.fn_("exit", |code: i64| -> Fault<()> {
        Fault(Err(HostError::exit(code as i32)))
    });
    m
}
