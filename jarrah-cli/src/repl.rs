//! `jarrah repl` (PRD §8): line-oriented REPL with persistent top-level
//! `let` bindings, implemented by incremental re-compilation (best-effort,
//! per the PRD).
//!
//! How it works: item declarations (`fn`, `struct`, `use`, …) accumulate
//! as a source prefix. A statement is compiled twice — once wrapped in a
//! unit function to *infer* its type, then (when it produces a value)
//! wrapped in a function returning that type so the value can be captured
//! into the persistent environment and printed. Bindings are passed back
//! into later lines as function parameters.
//!
//! All lines run on one `Vm`: a function value runs in the unit that made
//! it, so a struct with a `fn` or `dyn` field works on later lines only
//! while that unit stays loaded.
//!
//! Known limitation (documented): a binding whose own type is a function or
//! `dyn` type is not kept.

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::ExitCode;

use jarrah::{DefTable, Session, Value};
use jarrah_compiler::ast::{Item, Stmt};
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::diag_render;
use crate::manifest::Project;

/// The entry path a repl line is compiled under. Imports resolve relative
/// to it, so `use "./helpers.jrh"` means what it does in a shell.
const ENTRY: &str = "<repl>";

pub fn run(project: Project) -> ExitCode {
    println!(
        "jarrah {} — type expressions or declarations; :help for commands",
        env!("CARGO_PKG_VERSION")
    );
    crate::report_old_names(&project, &mut diag_render::Renderer::stderr());
    let Ok(mut editor) = DefaultEditor::new() else {
        eprintln!("error: cannot initialize the line editor");
        return ExitCode::FAILURE;
    };
    let history = history_path();
    if let Some(path) = &history {
        let old = if path.exists() {
            None
        } else {
            old_history_path()
        };
        // absent on first run — fine
        let _ = editor.load_history(old.as_ref().unwrap_or(path));
    }
    let defs = project.session.registry().defs.clone();
    let mut repl = Repl {
        vm: jarrah::Vm::new(project.session.context()),
        session: project.session,
        items: String::new(),
        bindings: Vec::new(),
        defs,
        old_names: HashSet::new(),
    };
    loop {
        let line = match read_input(&mut editor) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed {
            ":quit" | ":q" | "exit" => break,
            ":help" => {
                println!(
                    ":help          show this help\n\
                     :clear         forget all declarations and bindings\n\
                     :env           list current bindings\n\
                     :quit          leave the repl\n\
                     \n\
                     Anything else is jarrah: declarations (fn/struct/enum/trait/impl/use/units)\n\
                     persist, `let` bindings persist, expressions print their value."
                );
                continue;
            }
            ":clear" => {
                repl.items.clear();
                repl.bindings.clear();
                // No binding is left to call into the earlier lines' units.
                repl.vm = jarrah::Vm::new(repl.session.context());
                println!("cleared");
                continue;
            }
            ":env" => {
                for (name, ty, value) in &repl.bindings {
                    println!("{name}: {ty} = {}", value.display(&repl.defs));
                }
                continue;
            }
            _ => {}
        }
        let _ = editor.add_history_entry(trimmed);
        repl.handle(trimmed);
    }
    if let Some(path) = &history {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = editor.save_history(path);
    }
    ExitCode::SUCCESS
}

/// Where REPL history lives: `$JARRAH_HISTORY` override, else
/// `$XDG_STATE_HOME/jarrah/history`, else `~/.local/state/jarrah/history`.
/// `None` when no home directory is resolvable.
fn history_path() -> Option<PathBuf> {
    env_path("JARRAH_HISTORY").or_else(|| Some(state_dir()?.join("jarrah/history")))
}

/// Where the history was while the program was called `wscript`. It is read
/// when the new file does not exist yet, and never written or deleted. A
/// `$JARRAH_HISTORY` file is the choice of the user, so nothing is brought
/// into it.
fn old_history_path() -> Option<PathBuf> {
    if env_path("JARRAH_HISTORY").is_some() {
        return None;
    }
    env_path("WSCRIPT_HISTORY").or_else(|| Some(state_dir()?.join("wscript/history")))
}

fn state_dir() -> Option<PathBuf> {
    env_path("XDG_STATE_HOME").or_else(|| Some(env_path("HOME")?.join(".local/state")))
}

/// The path in an environment variable. Empty counts as not set.
fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var(name)
        .ok()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// Read one logical input, continuing across lines while delimiters are
/// open (naive brace counting that skips string/char literals).
fn read_input(editor: &mut DefaultEditor) -> Result<Option<String>, ReadlineError> {
    let mut buffer = String::new();
    loop {
        let prompt = if buffer.is_empty() {
            "jarrah> "
        } else {
            "  ... "
        };
        match editor.readline(prompt) {
            Ok(line) => {
                buffer.push_str(&line);
                buffer.push('\n');
                if open_delims(&buffer) == 0 {
                    return Ok(Some(buffer));
                }
            }
            Err(ReadlineError::Interrupted) => return Ok(Some(String::new())),
            Err(ReadlineError::Eof) => return Ok(None),
            Err(e) => return Err(e),
        }
    }
}

fn open_delims(src: &str) -> i32 {
    let mut depth = 0;
    let mut chars = src.chars().peekable();
    let mut in_str = false;
    let mut in_char = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' if in_str || in_char => {
                chars.next();
            }
            '"' if !in_char => in_str = !in_str,
            '\'' if !in_str => in_char = !in_char,
            '(' | '[' | '{' if !in_str && !in_char => depth += 1,
            ')' | ']' | '}' if !in_str && !in_char => depth -= 1,
            '/' if !in_str && !in_char && chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    depth.max(0)
}

struct Repl {
    session: Session,
    /// Holds the unit of every line so far; see the module docs.
    vm: jarrah::Vm,
    items: String,
    bindings: Vec<(String, String, Value)>,
    /// Def table from the most recent successful compile — script-declared
    /// types live here (the registry alone only has host defs).
    defs: DefTable,
    /// The warnings about old file names that were shown. Each line compiles
    /// the `use` lines before it again, and one warning for a file is enough.
    old_names: HashSet<String>,
}

impl Repl {
    fn render(&self, value: &Value) -> String {
        value.display(&self.defs)
    }

    /// Render a result whose static type the REPL already knows. Unit
    /// values are erased to plain numbers, so the type name is the only
    /// way to show `1500ms` rather than `1500000000`.
    fn render_typed(&self, value: &Value, ty: &str) -> String {
        self.defs
            .defs
            .iter()
            .find_map(|d| match d {
                jarrah::core::defs::DefKind::Unit(u) if u.name == ty => u.render(value),
                _ => None,
            })
            .unwrap_or_else(|| self.render(value))
    }
}

impl Repl {
    /// Render diagnostics, without a repeated warning about a file name.
    fn report(
        &mut self,
        sources: &[(String, String)],
        map: &jarrah::SourceMap,
        diags: &[jarrah::Diagnostic],
    ) {
        let mut diags = diags.to_vec();
        diags.retain(|d| d.code != "W0003" || self.old_names.insert(d.message.clone()));
        diag_render::Renderer::stderr().render_multi(sources, map, &diags);
    }

    fn handle(&mut self, input: &str) {
        if starts_item(input) {
            self.handle_item(input);
        } else {
            self.handle_stmt(input);
        }
    }

    fn handle_item(&mut self, input: &str) {
        let candidate = if self.items.is_empty() {
            input.to_string()
        } else {
            format!("{}\n{input}", self.items)
        };
        let probe = format!("{candidate}\nfn __probe() {{}}\n");
        match self.session.compile(ENTRY, &probe) {
            Ok(c) => {
                self.report(&c.sources, &c.unit.source_map, &c.warnings);
                self.items = candidate;
            }
            Err(f) => {
                self.report(&f.sources, &f.source_map, &f.diags);
            }
        }
    }

    fn params(&self) -> String {
        self.bindings
            .iter()
            .map(|(name, ty, _)| format!("{name}: {ty}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn args(&self) -> Vec<Value> {
        self.bindings.iter().map(|(_, _, v)| v.clone()).collect()
    }

    fn handle_stmt(&mut self, input: &str) {
        // Pass 1: wrap in a unit fn (statement-terminated) to infer types.
        let src1 = format!(
            "{}\nfn __line({}) {{\n{input};\n}}\n",
            self.items,
            self.params()
        );
        let analysis = self.session.analyze(ENTRY, &src1);
        let errors: Vec<jarrah::Diagnostic> = {
            let mut all = analysis.parse.diags.clone();
            all.extend(analysis.check.diags.clone());
            all
        };
        if errors.iter().any(|d| d.severity == jarrah::Severity::Error) {
            self.report(&analysis.sources, &analysis.source_map, &errors);
            return;
        }

        // What does the last statement produce?
        let last = analysis
            .parse
            .file
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::Fn(f) if f.name.name == "__line" => f.body.stmts.last(),
                _ => None,
            });
        enum Kind {
            Binding(String, String),
            Show(String),
            Run,
        }
        let kind = match last {
            Some(Stmt::Let { name, id, .. }) => {
                let ty = analysis.check.types.get(id).cloned();
                match ty {
                    Some(t) if nameable(&t) => {
                        Kind::Binding(name.name.clone(), t.display(&analysis.check.defs))
                    }
                    _ => Kind::Run,
                }
            }
            Some(Stmt::Expr { expr, .. }) => {
                let ty = analysis.check.types.get(&expr.id).cloned();
                match ty {
                    Some(t)
                        if !matches!(
                            t,
                            jarrah::Type::Unit | jarrah::Type::Never | jarrah::Type::Error
                        ) && nameable(&t) =>
                    {
                        Kind::Show(t.display(&analysis.check.defs))
                    }
                    _ => Kind::Run,
                }
            }
            _ => Kind::Run,
        };

        match kind {
            Kind::Run => {
                self.execute(&src1, None);
            }
            Kind::Show(ty) => {
                let src2 = format!(
                    "{}\nfn __line({}) -> {ty} {{\n{input}\n}}\n",
                    self.items,
                    self.params()
                );
                if let Some(value) = self.execute(&src2, None) {
                    println!("{}", self.render_typed(&value, &ty));
                }
            }
            Kind::Binding(name, ty) => {
                let src2 = format!(
                    "{}\nfn __line({}) -> {ty} {{\n{input}\n{name}\n}}\n",
                    self.items,
                    self.params()
                );
                if let Some(value) = self.execute(&src2, None) {
                    println!("{name}: {ty} = {}", self.render_typed(&value, &ty));
                    self.bindings.retain(|(n, ..)| *n != name);
                    self.bindings.push((name, ty, value));
                }
            }
        }
    }

    fn execute(&mut self, src: &str, _expect: Option<&str>) -> Option<Value> {
        let compiled = match self.session.compile(ENTRY, src) {
            Ok(c) => {
                self.report(&c.sources, &c.unit.source_map, &c.warnings);
                self.defs = c.unit.defs.clone();
                c
            }
            Err(f) => {
                self.report(&f.sources, &f.source_map, &f.diags);
                return None;
            }
        };
        let args = self.args();
        match self.vm.call_values(&compiled.unit, "__line", args) {
            Ok(value) => Some(value),
            // process::exit in the REPL: report, keep the session alive.
            Err(jarrah::Error::Runtime(e)) if e.exit_code.is_some() => {
                println!("script requested exit with code {}", e.exit_code.unwrap());
                None
            }
            Err(jarrah::Error::Runtime(e)) => {
                diag_render::Renderer::stderr().render_runtime_multi(
                    &compiled.sources,
                    &compiled.unit.source_map,
                    &e,
                );
                None
            }
            Err(e) => {
                eprintln!("error: {e}");
                None
            }
        }
    }
}

fn starts_item(input: &str) -> bool {
    let first = input.split_whitespace().next().unwrap_or("");
    matches!(
        first,
        "fn" | "struct" | "enum" | "trait" | "impl" | "use" | "units"
    ) || input.trim_start().starts_with("#[")
}

/// Types whose surface syntax can round-trip through a generated
/// signature. A bare function or `dyn` type is left out; a named type with
/// such a field is not.
fn nameable(t: &jarrah::Type) -> bool {
    use jarrah::Type;
    match t {
        Type::Int | Type::Float | Type::Bool | Type::Char | Type::Unit | Type::Str => true,
        Type::List(e) | Type::Option(e) | Type::Weak(e) => nameable(e),
        Type::Map(k, v) => nameable(k) && nameable(v),
        Type::Result(a, b) => nameable(a) && nameable(b),
        Type::Named(_) => true,
        _ => false,
    }
}
