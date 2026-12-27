//! The jarrah compiler: lexer → parser → type checker → bytecode emitter
//! (PRD §5.1).

pub mod ast;
pub mod check;
pub mod emit;
pub mod jrhi;
pub mod lexer;
pub mod parser;
pub mod token;

use jarrah_core::bytecode::CompiledUnit;
use jarrah_core::diag::{Diagnostic, Severity};
use jarrah_core::file_names;
use jarrah_core::registry::Registry;
use jarrah_core::source_map::{SourceFileInfo, SourceMap};
use jarrah_core::span::Span;

pub use parser::{ParseOutput, parse, parse_file};

/// A successful compilation (possibly with warnings).
pub struct Compiled {
    pub unit: CompiledUnit,
    pub warnings: Vec<Diagnostic>,
    /// Every compiled file's (display path, source text) in span-address
    /// order — what diagnostic/trace renderers need alongside
    /// `unit.source_map`.
    pub sources: Vec<(String, String)>,
}

/// A failed compilation, with everything a renderer needs to point
/// diagnostics at the right file of a multi-file program.
#[derive(Debug)]
pub struct CompileFailure {
    pub diags: Vec<Diagnostic>,
    pub sources: Vec<(String, String)>,
    pub source_map: SourceMap,
}

/// How a script import is spelled at the `use` site.
pub enum ImportSpec<'a> {
    /// `use helpers` (bare name; only consulted when no registered host
    /// module has the name).
    Name(&'a str),
    /// `use "./helpers.jrh"` (explicit path, relative to the
    /// importing file).
    Path(&'a str),
}

/// A resolved script import.
pub struct ResolvedSource {
    /// Canonical identity for dedup (e.g. the canonicalized path).
    pub key: String,
    /// Display path (diagnostics, stack traces).
    pub path: String,
    pub src: String,
}

/// Resolves script-to-script imports for [`compile_entry`]. `from` is
/// the display path of the importing file.
pub trait SourceResolver: Sync {
    fn resolve(&self, from: &str, spec: ImportSpec) -> Result<ResolvedSource, String>;

    /// [`resolve`](Self::resolve), with the path of the entry file of the
    /// program. The compiler calls this one. Implement it for a rule that
    /// depends on the entry file, and forward it in a resolver that wraps
    /// another one. The default ignores `entry`.
    fn resolve_in(
        &self,
        entry: &str,
        from: &str,
        spec: ImportSpec,
    ) -> Result<ResolvedSource, String> {
        let _ = entry;
        self.resolve(from, spec)
    }

    /// The file with the old name that `use name` passed over because `used`,
    /// the [`path`](ResolvedSource::path) of the result, is beside it. The
    /// compiler warns about the two. Forward it in a resolver that wraps
    /// another one. The default knows of none.
    fn old_name_beside(&self, entry: &str, used: &str) -> Option<String> {
        let _ = (entry, used);
        None
    }
}

/// A resolver that refuses every import — plain `compile()` uses it, so
/// single-source compilation reports a pointed error on `use "..."`.
pub struct NoImports;

impl SourceResolver for NoImports {
    fn resolve(&self, _from: &str, _spec: ImportSpec) -> Result<ResolvedSource, String> {
        Err(
            "script-file imports are not available here — compile with a source \
             resolver (Context::compile_entry / `jarrah run`)"
                .to_string(),
        )
    }
}

/// The parser and checker recurse (bounded — see the parser's
/// `MAX_NESTING_BUDGET` and the checker's `MAX_EXPR_DEPTH`), and debug
/// frames are big enough that deeply nested scripts need real headroom.
/// Callers can sit on small stacks (tokio gives the LSP's threads 2 MiB),
/// so the pipeline runs on a scoped thread with a dedicated stack.
const PIPELINE_STACK: usize = 32 * 1024 * 1024;

fn on_pipeline_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("jarrah-compile".into())
            .stack_size(PIPELINE_STACK)
            .spawn_scoped(scope, f)
            .expect("failed to spawn compile thread");
        match handle.join() {
            Ok(v) => v,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}

/// Compile a single script against the registered host context. All type
/// errors — including misuse of host-registered APIs — surface here
/// (PRD §1).
pub fn compile(source: &str, registry: &Registry) -> Result<Compiled, Vec<Diagnostic>> {
    compile_entry("script", source, &NoImports, registry).map_err(|f| f.diags)
}

/// Breadth-first loader of the script-import graph, deduped by canonical
/// key. `use` name resolution order: registered host module wins; the
/// path form is always a file. Bare-name resolver misses fall through to
/// the checker's E0200; path-form misses error here.
#[allow(clippy::too_many_arguments)]
fn load_imports(
    files: &mut Vec<LoadedFile>,
    keys: &mut std::collections::HashMap<String, usize>,
    base: &mut u32,
    next_id: &mut u32,
    diags: &mut Vec<Diagnostic>,
    resolver: &dyn SourceResolver,
    registry: &Registry,
) {
    let entry = files[0].display.clone();
    if let Some(message) = file_names::old_name_warning(&entry) {
        diags.push(Diagnostic::warning("W0003", Span::new(0, 0), message));
    }
    let mut i = 0;
    while i < files.len() {
        let imports: Vec<(String, Option<String>, Span)> = files[i]
            .parse
            .file
            .items
            .iter()
            .filter_map(|item| match item {
                ast::Item::Use(u) => Some((u.module.name.clone(), u.path_lit.clone(), u.span)),
                _ => None,
            })
            .collect();
        let from = files[i].display.clone();
        for (module_name, path_lit, span) in imports {
            let is_path = path_lit.is_some();
            if !is_path && registry.modules().iter().any(|m| m.name == module_name) {
                continue; // host module wins
            }
            let spec = match &path_lit {
                Some(p) => ImportSpec::Path(p),
                None => ImportSpec::Name(&module_name),
            };
            let resolved = match resolver.resolve_in(&entry, &from, spec) {
                Ok(r) => r,
                Err(msg) => {
                    if is_path {
                        diags.push(
                            Diagnostic::error(
                                "E0200",
                                span,
                                format!(
                                    "cannot load `{}`: {msg}",
                                    path_lit.as_deref().unwrap_or(&module_name)
                                ),
                            )
                            .with_help("the path is resolved relative to the importing file"),
                        );
                    }
                    continue;
                }
            };
            if let Some(&existing) = keys.get(&resolved.key) {
                let existing_name = files[existing].module_name.clone();
                if existing_name != module_name && !module_name.is_empty() {
                    diags.push(
                        Diagnostic::error(
                            "E0200",
                            span,
                            format!("file already imported as `{existing_name}`; use that name"),
                        )
                        .with_help("a script file has one module name program-wide"),
                    );
                }
                continue;
            }
            if files.iter().any(|f| f.module_name == module_name) {
                diags.push(
                    Diagnostic::error(
                        "E0200",
                        span,
                        format!("two imported files share the module name `{module_name}`"),
                    )
                    .with_help("disambiguate with `use \"path\" as other_name`"),
                );
                continue;
            }
            // One warning for each file: a file comes here once, but the
            // entry file has its warning already and can be imported too.
            let old_name = match file_names::old_name_warning(&resolved.path) {
                Some(_) if is_entry(resolver, &entry, &resolved) => None,
                None if !is_path => resolver
                    .old_name_beside(&entry, &resolved.path)
                    .map(|old| file_names::both_names_warning(&resolved.path, &old)),
                message => message,
            };
            if let Some(message) = old_name {
                diags.push(Diagnostic::warning("W0003", span, message));
            }
            let parse = parse_file(&resolved.src, *base, next_id);
            *base += resolved.src.len() as u32 + 1;
            keys.insert(resolved.key, files.len());
            files.push(LoadedFile {
                module_name,
                display: resolved.path,
                src: resolved.src,
                parse,
            });
        }
        i += 1;
    }
}

/// Whether an import led back to the entry file. The resolver answers it: only
/// it knows when two paths are the same file.
fn is_entry(resolver: &dyn SourceResolver, entry: &str, import: &ResolvedSource) -> bool {
    let name = |path| std::path::Path::new(path).file_name();
    let Some(file) = name(entry).and_then(|f| f.to_str()) else {
        return false;
    };
    name(&import.path) == name(entry)
        && resolver
            .resolve_in(entry, entry, ImportSpec::Path(file))
            .is_ok_and(|r| r.key == import.key)
}

/// One loaded file of a multi-file program.
struct LoadedFile {
    module_name: String,
    display: String,
    src: String,
    parse: ParseOutput,
}

/// Compile a script that may import other script files (`use helpers` /
/// `use "./sub/x.jrh" as x`). The whole import graph is compiled
/// into ONE merged unit: spans live in a global address space described
/// by `unit.source_map`, and no call leaves the unit. Cycles between
/// files are allowed (no top-level statements ⇒ no initialization
/// order); only the ENTRY file's fns are exported to the host.
pub fn compile_entry(
    entry_path: &str,
    entry_src: &str,
    resolver: &dyn SourceResolver,
    registry: &Registry,
) -> Result<Compiled, CompileFailure> {
    on_pipeline_stack(|| {
        let mut diags: Vec<Diagnostic> = Vec::new();
        let mut next_id = 0;
        let mut base: u32 = 0;
        let mut files: Vec<LoadedFile> = Vec::new();
        let mut keys: std::collections::HashMap<String, usize> = Default::default();

        let entry_parse = parse_file(entry_src, base, &mut next_id);
        base += entry_src.len() as u32 + 1;
        files.push(LoadedFile {
            module_name: String::new(),
            display: entry_path.to_string(),
            src: entry_src.to_string(),
            parse: entry_parse,
        });

        load_imports(
            &mut files,
            &mut keys,
            &mut base,
            &mut next_id,
            &mut diags,
            resolver,
            registry,
        );

        let mut map_base = 0u32;
        let source_map = SourceMap {
            files: files
                .iter()
                .map(|f| {
                    let info = SourceFileInfo {
                        path: f.display.clone(),
                        base: map_base,
                        len: f.src.len() as u32,
                    };
                    map_base += f.src.len() as u32 + 1;
                    info
                })
                .collect(),
        };
        let refs: Vec<(String, &ast::SourceFile)> = files
            .iter()
            .map(|f| (f.module_name.clone(), &f.parse.file))
            .collect();
        let mut checked = check::check_files(&refs, registry);
        for f in &files {
            diags.extend(f.parse.diags.iter().cloned());
        }
        diags.append(&mut checked.diags);
        diags.sort_by_key(|d| (d.span.lo, d.span.hi));
        if diags.iter().any(|d| d.severity == Severity::Error) {
            return Err(CompileFailure {
                diags,
                sources: files.into_iter().map(|f| (f.display, f.src)).collect(),
                source_map,
            });
        }
        let asts: Vec<&ast::SourceFile> = files.iter().map(|f| &f.parse.file).collect();
        let (mut unit, emit_diags) = emit::emit_files(&asts, &checked);
        // Either a function too large for the bytecode format, or a node
        // the checker should have resolved but did not. In the second case
        // the script is fine and the compiler is not. Both are diagnostics,
        // so an embedder gets an error rather than a wrong program.
        if !emit_diags.is_empty() {
            diags.extend(emit_diags);
            return Err(CompileFailure {
                diags,
                sources: files.into_iter().map(|f| (f.display, f.src)).collect(),
                source_map,
            });
        }
        unit.source_map = source_map;
        unit.registry = registry.fingerprint();
        Ok(Compiled {
            unit,
            warnings: diags,
            sources: files.into_iter().map(|f| (f.display, f.src)).collect(),
        })
    })
}

/// Parse + check without emitting — the LSP's entry point: always returns
/// the (possibly partial) AST, the check tables and every diagnostic.
pub struct Analysis {
    pub parse: ParseOutput,
    pub check: check::CheckResult,
    /// Position lookups over the analysed files — what an editor asks its
    /// questions of. Built here rather than in `check` because only an
    /// analysis wants it, and because the traversal needs the pipeline's
    /// stack rather than the caller's.
    pub index: check::Index,
    /// File layout of the analysis (entry first). Single-file analyses
    /// have one entry at base 0.
    pub source_map: SourceMap,
    /// Every analyzed file's (display path, source text) in span-address
    /// order, matching `source_map` — what a renderer needs to point a
    /// diagnostic at the imported file it actually came from, instead of
    /// dropping it for landing outside the entry.
    pub sources: Vec<(String, String)>,
}

impl Analysis {
    /// The editor's view of this analysis: position index, check tables
    /// and host registrations, together. Every question an editor asks
    /// needs all three, so they are not offered separately.
    pub fn editor<'a>(&'a self, registry: &'a Registry) -> check::Editor<'a> {
        check::Editor::new(&self.index, &self.check, registry)
    }
}

pub fn analyze(source: &str, registry: &Registry) -> Analysis {
    analyze_entry("script", source, &NoImports, registry)
}

/// [`analyze`] with script-import resolution — the LSP's entry point for
/// files that `use` other script files. The entry file's AST/tables are
/// returned as usual; `source_map` locates diagnostics that land in
/// imported files (the entry file occupies `[0, len]` as before, so all
/// single-file consumers keep working unchanged).
pub fn analyze_entry(
    entry_path: &str,
    entry_src: &str,
    resolver: &dyn SourceResolver,
    registry: &Registry,
) -> Analysis {
    on_pipeline_stack(|| {
        let mut next_id = 0;
        let mut base: u32 = 0;
        let mut files: Vec<LoadedFile> = Vec::new();
        let mut keys: std::collections::HashMap<String, usize> = Default::default();
        let mut load_diags: Vec<Diagnostic> = Vec::new();

        let entry_parse = parse_file(entry_src, base, &mut next_id);
        base += entry_src.len() as u32 + 1;
        files.push(LoadedFile {
            module_name: String::new(),
            display: entry_path.to_string(),
            src: entry_src.to_string(),
            parse: entry_parse,
        });
        load_imports(
            &mut files,
            &mut keys,
            &mut base,
            &mut next_id,
            &mut load_diags,
            resolver,
            registry,
        );

        let refs: Vec<(String, &ast::SourceFile)> = files
            .iter()
            .map(|f| (f.module_name.clone(), &f.parse.file))
            .collect();
        let index = check::Index::build(&refs);
        let mut check = check::check_files(&refs, registry);
        check.diags.extend(load_diags);
        // Parse diags of IMPORTED files surface too (they explain
        // downstream errors); the entry's own parse diags stay in
        // `parse.diags` as before.
        for f in files.iter().skip(1) {
            check.diags.extend(f.parse.diags.iter().cloned());
        }
        let mut map_base = 0u32;
        let source_map = SourceMap {
            files: files
                .iter()
                .map(|f| {
                    let info = SourceFileInfo {
                        path: f.display.clone(),
                        base: map_base,
                        len: f.src.len() as u32,
                    };
                    map_base += f.src.len() as u32 + 1;
                    info
                })
                .collect(),
        };
        let sources = files
            .iter()
            .map(|f| (f.display.clone(), f.src.clone()))
            .collect();
        let parse = files.swap_remove(0).parse;
        Analysis {
            parse,
            check,
            index,
            source_map,
            sources,
        }
    })
}
