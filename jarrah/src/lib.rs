//! jarrah — an embeddable, statically typed scripting language for Rust
//! (see `docs/PRD.md`).
//!
//! ```no_run
//! use jarrah::{Context, Module, Vm};
//!
//! let mut math = Module::new("mathx");
//! math.fn_("double", |x: i64| x * 2);
//!
//! let ctx = Context::new().module(math);
//! let unit = ctx
//!     .compile("use mathx\nfn main() -> int { mathx::double(21) }")
//!     .unwrap();
//! let mut vm = Vm::new(&ctx);
//! let n: i64 = vm.call_unit(&unit, "main", ()).unwrap();
//! assert_eq!(n, 42);
//! ```

mod session;

use std::cell::{Ref, RefMut};
use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jarrah_core::file_names::{OLD_SCRIPT_EXT, SCRIPT_EXT};

pub use jarrah_compiler::{
    Analysis, CompileFailure, Compiled, ImportSpec, NoImports, ResolvedSource, SourceResolver,
};
pub use jarrah_core::bytecode::CompiledUnit;
pub use jarrah_core::defs::DefTable;
pub use jarrah_core::diag::{Diagnostic, Severity, default_help as diag_default_help};
pub use jarrah_core::host::{
    ConversionLevel, Fault, FromValue, HostCtx, HostError, IntoValue, MAX_CONVERSION_DEPTH,
    MIN_CONVERSION_DEPTH, ScriptArgs, ScriptClosure, ScriptOpaque, ScriptType,
};
pub use jarrah_core::module::Module;
pub use jarrah_core::registry::Registry;
pub use jarrah_core::source_map::{SourceFileInfo, SourceMap};
pub use jarrah_core::span::Span;
pub use jarrah_core::types::{FnSig, Type};
pub use jarrah_core::value::Value;
pub use jarrah_macros::Script;
pub use jarrah_vm::{
    DEFAULT_CALL_DEPTH_LIMIT, PrintHook, REENTRY_DEPTH_LIMIT, RefuelHook, RuntimeError, TraceFrame,
    VmConfig, stdout_sink,
};
pub use session::{RunOutcome, Session, SessionBuilder};

// Used by `#[derive(Script)]` expansions; not public API.
#[doc(hidden)]
pub use jarrah_core as core;

// Re-exports per PRD §2: the umbrella exposes compiler, vm and std.
pub use jarrah_compiler as compiler;
#[cfg(feature = "std")]
pub use jarrah_std as std_modules;
pub use jarrah_vm as vm;

/// Everything that can go wrong embedding jarrah.
#[derive(Debug)]
pub enum Error {
    /// The script failed to compile; all diagnostics included.
    Compile(Vec<Diagnostic>),
    /// A trappable VM fault (PRD §3.5).
    Runtime(RuntimeError),
    /// A conversion failure at the host boundary (PRD §6.3/6.5).
    Conversion(HostError),
    /// Host-side signature mismatch when calling a script function.
    Signature(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Compile(diags) => {
                let errors = diags
                    .iter()
                    .filter(|d| d.severity == Severity::Error)
                    .count();
                write!(f, "compilation failed with {errors} error(s)")?;
                for d in diags.iter().take(5) {
                    write!(f, "\n  [{}] {}", d.code, d.message)?;
                }
                Ok(())
            }
            Error::Runtime(e) => write!(f, "{e}"),
            Error::Conversion(e) => write!(f, "conversion error: {e}"),
            Error::Signature(msg) => write!(f, "signature error: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<RuntimeError> for Error {
    fn from(e: RuntimeError) -> Error {
        Error::Runtime(e)
    }
}

impl From<HostError> for Error {
    fn from(e: HostError) -> Error {
        Error::Conversion(e)
    }
}

/// A compilation context: host registrations plus the compiler entry
/// point. `Send + Sync` and cheaply cloneable — share one `Context` across
/// threads and spin a `Vm` per thread (PRD §4.3).
#[derive(Clone, Default)]
pub struct Context {
    registry: Arc<Registry>,
}

impl Context {
    pub fn new() -> Context {
        Context {
            registry: Arc::new(Registry::new()),
        }
    }

    /// Register a host module (builder style, PRD §2).
    pub fn module(mut self, module: Module) -> Context {
        let reg = Arc::make_mut(&mut self.registry);
        module.merge_into(reg);
        self
    }

    /// Register a `#[derive(Script)]` type that does not belong to any
    /// module (e.g. a type that only crosses via `ScriptFn` arguments, like
    /// Appendix B's `KeyEvent`). Types are ambient in the script's type
    /// namespace.
    pub fn register_type<T: ScriptType>(mut self) -> Context {
        let reg = Arc::make_mut(&mut self.registry);
        T::script_type(&mut reg.defs);
        self
    }

    /// Give a type that is already registered a second name, for example the
    /// old one after a rename. Scripts may write either name, and both are the
    /// same type. Diagnostics and `str()` show the main name.
    ///
    /// Panics when `T` is not registered here, or when the name is taken by a
    /// builtin type, a registered type or another second name — host
    /// programming errors, like two types with one name.
    /// [`Registry::alias_type`] returns the error instead.
    pub fn alias_type<T: ScriptType + 'static>(mut self, name: &str) -> Context {
        alias_type::<T>(Arc::make_mut(&mut self.registry), name);
        self
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Build a context from an already-assembled registry (used by tools
    /// that merge `.jrhi` interface registrations).
    pub fn from_registry(registry: Registry) -> Context {
        Context {
            registry: Arc::new(registry),
        }
    }

    /// Render every registered module / function / type / const signature
    /// as a `.jrhi` interface file (PRD §9.1) — a textual, human-readable
    /// subset of jarrah syntax (declarations only), consumed by the LSP and
    /// `jarrah check` via `jarrah.toml`. Think `.d.ts`.
    pub fn interface_text(&self) -> String {
        jarrah_compiler::jrhi::render(&self.registry)
    }

    /// Write the interface to a file (PRD §9.1 / Appendix B).
    pub fn write_interface(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        std::fs::write(path, self.interface_text())
    }

    /// Compile a script. **All** type errors — including misuse of
    /// host-registered APIs — surface here (PRD §2).
    pub fn compile(&self, source: &str) -> Result<CompiledUnit, Error> {
        match jarrah_compiler::compile(source, &self.registry) {
            Ok(c) => Ok(c.unit),
            Err(diags) => Err(Error::Compile(diags)),
        }
    }

    /// Compile, returning warnings alongside the unit.
    pub fn compile_verbose(
        &self,
        source: &str,
    ) -> Result<(CompiledUnit, Vec<Diagnostic>), Vec<Diagnostic>> {
        jarrah_compiler::compile(source, &self.registry).map(|c| (c.unit, c.warnings))
    }

    /// Compile a script that may import other script files (`use helpers`
    /// / `use "./x.jrh" as x`), resolved through `resolver` — use
    /// [`FsResolver`] for filesystem imports below the entry file's directory.
    /// The whole import graph becomes ONE unit (see `unit.source_map`
    /// and the returned per-file sources for diagnostics rendering).
    pub fn compile_entry(
        &self,
        entry_path: &str,
        entry_src: &str,
        resolver: &dyn SourceResolver,
    ) -> Result<jarrah_compiler::Compiled, jarrah_compiler::CompileFailure> {
        jarrah_compiler::compile_entry(entry_path, entry_src, resolver, &self.registry)
    }
}

/// [`Context::alias_type`] and [`SessionBuilder::alias_type`]. Looks `T` up
/// rather than registering it, because that would move the type indices.
fn alias_type<T: ScriptType + 'static>(reg: &mut Registry, name: &str) {
    let added = jarrah_core::host::lookup_def::<T>(&reg.defs)
        .map_err(|e| e.to_string())
        .and_then(|def| reg.alias_type(name, def));
    if let Err(e) = added {
        panic!("alias_type(\"{name}\"): {e}");
    }
}

/// Filesystem [`SourceResolver`]: bare names resolve next to the
/// importing file, then under each configured source root; path imports
/// resolve relative to the importing file. Canonicalized paths dedup the
/// import graph.
///
/// It **reads the disk**, but only script files below the directory of the
/// entry file or below a source root. The canonical path counts, so `..`,
/// an absolute path or a symbolic link does not lead out. A script file ends
/// in `.jrh`, in the old ending `.wscript`, or in the ending of the entry file.
///
/// In each directory a bare name is `name.jrh` first, then `name.wscript`. A
/// path import means exactly the file that it names.
pub struct FsResolver {
    /// Extra directories searched (after the importing file's own
    /// directory) for `use name` imports — `jarrah.toml`'s `src_roots`.
    /// A path import may name a file below them too.
    pub roots: Vec<PathBuf>,
}

impl FsResolver {
    pub fn new() -> FsResolver {
        FsResolver { roots: Vec::new() }
    }

    /// The canonical path of `file`, when a program with this entry file may
    /// load it.
    fn loadable(&self, entry: &str, file: &Path) -> Option<PathBuf> {
        let real = file.is_file().then(|| file.canonicalize().ok()).flatten()?;
        let inside = std::iter::once(parent_dir(entry))
            .chain(self.roots.iter().map(PathBuf::as_path))
            .filter_map(|dir| dir.canonicalize().ok())
            .any(|dir| real.starts_with(dir));
        (inside && is_script(entry, &real)).then_some(real)
    }
}

impl Default for FsResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl jarrah_compiler::SourceResolver for FsResolver {
    /// Without an entry file to go by, `from` counts as the entry file.
    fn resolve(
        &self,
        from: &str,
        spec: jarrah_compiler::ImportSpec,
    ) -> Result<jarrah_compiler::ResolvedSource, String> {
        self.resolve_in(from, from, spec)
    }

    fn resolve_in(
        &self,
        entry: &str,
        from: &str,
        spec: jarrah_compiler::ImportSpec,
    ) -> Result<jarrah_compiler::ResolvedSource, String> {
        let from_dir = parent_dir(from);
        let candidates: Vec<PathBuf> = match &spec {
            jarrah_compiler::ImportSpec::Path(p) => {
                if !is_script(entry, Path::new(p)) {
                    return Err(
                        "a script file ends in `.jrh`, or in the ending of the entry file"
                            .to_string(),
                    );
                }
                vec![from_dir.join(p)]
            }
            jarrah_compiler::ImportSpec::Name(n) => std::iter::once(from_dir)
                .chain(self.roots.iter().map(PathBuf::as_path))
                .flat_map(|d| [SCRIPT_EXT, OLD_SCRIPT_EXT].map(|ext| d.join(format!("{n}.{ext}"))))
                .collect(),
        };
        if let Some(cand) = candidates.iter().find(|c| c.is_file())
            && let Some(real) = self.loadable(entry, cand)
        {
            // Read the path that was checked, not the one that was written.
            let src = std::fs::read_to_string(&real).map_err(|e| e.to_string())?;
            return Ok(jarrah_compiler::ResolvedSource {
                key: real.to_string_lossy().into_owned(),
                path: cand.to_string_lossy().into_owned(),
                src,
            });
        }
        // One message for a missing file and a refused one: an import must
        // not tell a script which files exist elsewhere on the disk.
        Err(format!(
            "no such script file below the directory of the entry file or a source root \
             (looked for {})",
            candidates
                .iter()
                .map(|c| c.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    fn old_name_beside(&self, entry: &str, used: &str) -> Option<String> {
        let used = Path::new(used);
        if used.extension()? != SCRIPT_EXT {
            return None;
        }
        let old = used.with_extension(OLD_SCRIPT_EXT);
        let real = self.loadable(entry, &old)?;
        // A link from one name to the other is one file, not two.
        (used.canonicalize().ok()? != real).then(|| old.to_string_lossy().into_owned())
    }
}

/// Whether the ending of `file` is one of the language or the one of the
/// entry file.
fn is_script(entry: &str, file: &Path) -> bool {
    file.extension().is_some_and(|ext| {
        ext == SCRIPT_EXT || ext == OLD_SCRIPT_EXT || Some(ext) == Path::new(entry).extension()
    })
}

/// The directory of a file path; the working directory when it names none.
fn parent_dir(path: &str) -> &Path {
    match Path::new(path).parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// Per-thread execution engine. `!Send` by construction — script values
/// are `Rc`-managed (PRD §4.3).
pub struct Vm {
    inner: jarrah_vm::Vm,
}

impl Vm {
    /// A VM with the default configuration: unmetered, the default
    /// call-depth limit, and `print`/`println` going to stdout.
    pub fn new(ctx: &Context) -> Vm {
        Vm::with_config(ctx, VmConfig::default())
    }

    /// A VM configured explicitly — most usefully to redirect script
    /// output, for a host whose stdout is not a plain text stream (a TUI,
    /// or a tool emitting machine-readable output on stdout):
    ///
    /// ```ignore
    /// let seen = Rc::new(RefCell::new(String::new()));
    /// let sink = seen.clone();
    /// let mut vm = Vm::with_config(&ctx, VmConfig {
    ///     out: Box::new(move |s, nl| {
    ///         sink.borrow_mut().push_str(s);
    ///         if nl { sink.borrow_mut().push('\n'); }
    ///     }),
    ///     ..VmConfig::default()
    /// });
    /// ```
    pub fn with_config(ctx: &Context, config: VmConfig) -> Vm {
        Vm {
            inner: jarrah_vm::Vm::new(ctx.registry(), config),
        }
    }

    /// Set the script call-depth limit (default
    /// [`jarrah_vm::DEFAULT_CALL_DEPTH_LIMIT`]). Exceeding it faults
    /// with a trappable "stack overflow" runtime error — raise it for
    /// deeply recursive scripts, lower it to keep untrusted scripts on a
    /// tighter leash. Frames live on a heap-allocated register stack, so
    /// the limit counts calls, not bytes.
    pub fn set_call_depth_limit(&mut self, limit: usize) {
        self.inner.set_call_depth_limit(limit);
    }

    /// The current script call-depth limit.
    pub fn call_depth_limit(&self) -> usize {
        self.inner.call_depth_limit()
    }

    /// Set the fuel tank. `Some(n)`: subsequent execution may dispatch at
    /// most `n` bytecode instructions before faulting with a trappable
    /// "fuel exhausted" runtime error — set it to bound runaway scripts
    /// (`loop { }`) deterministically. Every instruction costs 1 fuel; a
    /// host call costs 1 for the dispatch, what the host function does
    /// internally is not metered. The tank belongs to the `Vm` and
    /// depletes across calls until set again — set it before each call
    /// for a per-call budget, or once per tick for a shared one. While a
    /// script runs, [`VmConfig::refuel`] can fill it back up to `n`.
    /// Accounting is exact but charged at control-transfer points
    /// (jumps, calls, returns), so exhaustion surfaces at the end of
    /// the current straight-line run of instructions — never past a
    /// host call or a loop iteration. `None` (the default): execution
    /// is unmetered.
    ///
    /// Structural builtins (`==`/`<` on containers, `.clone()`,
    /// `print`/`str` of containers) additionally charge ~1 fuel per
    /// value visited, so a comparison or render of a huge structure
    /// cannot run unmetered inside a single dispatched instruction.
    ///
    /// Copies cost more: 1 fuel for each byte of a string and for each
    /// element of a list or a map that an operator or a builtin copies.
    /// That covers `+` and interpolation on strings, `print`/`str`/`fmt` of
    /// strings, the width and the float precision of a `fmt` placeholder,
    /// the string methods that return a new string or list, the
    /// list and map methods that return a new collection, and the ones that
    /// first copy the receiver (`contains`, `index_of`, `sum`, `min`, `max`
    /// and each method that takes a function). `sort` costs `n * log2(n)`
    /// on primitive elements, and `n` plus the comparisons on others.
    /// Not charged: bytes and elements that are only read or moved in place
    /// (`==` on strings, `len`, `find`, `reverse`, `insert`, `remove`).
    pub fn set_fuel(&mut self, fuel: Option<u64>) {
        self.inner.set_fuel(fuel);
    }

    /// Remaining fuel, or `None` if unmetered. Reading it after a
    /// successful call tells you what the call cost.
    pub fn fuel(&self) -> Option<u64> {
        self.inner.fuel()
    }

    /// One-shot typed call (PRD §6.4): converts arguments, checks the
    /// script function's signature at the boundary, runs, converts the
    /// result.
    ///
    /// `unit` must come from the `Context` of this `Vm`, or from one with
    /// the same registrations in the same order (this `Vm` may have more
    /// after them); any other unit is an [`Error::Runtime`]. Function values may go from one unit to another
    /// on the same `Vm`: each runs in the unit that made it.
    pub fn call_unit<A: IntoArgs, R: FromValue>(
        &mut self,
        unit: &CompiledUnit,
        name: &str,
        args: A,
    ) -> Result<R, Error> {
        let Some((proto, sig)) = unit.exports.get(name) else {
            return Err(Error::Signature(format!(
                "the script does not define a function named `{name}`"
            )));
        };
        let values = args.into_values(&unit.defs)?;
        if values.len() != sig.params.len() {
            return Err(Error::Signature(format!(
                "`{name}` takes {} argument(s), {} were supplied",
                sig.params.len(),
                values.len()
            )));
        }
        let result = self.inner.call_proto(unit, *proto, values)?;
        Ok(R::from_value(result, &unit.defs)?)
    }

    /// Alias for [`Vm::call_unit`] matching the PRD §6.4 spelling.
    pub fn call<A: IntoArgs, R: FromValue>(
        &mut self,
        unit: &CompiledUnit,
        name: &str,
        args: A,
    ) -> Result<R, Error> {
        self.call_unit(unit, name, args)
    }

    /// Untyped call (raw `Value`s in and out).
    pub fn call_values(
        &mut self,
        unit: &CompiledUnit,
        name: &str,
        args: Vec<Value>,
    ) -> Result<Value, Error> {
        Ok(self.inner.call_name(unit, name, args)?)
    }
}

// ---------------------------------------------------------------- args

/// Tuples of `IntoValue` used as call arguments (PRD §6.4).
pub trait IntoArgs {
    fn into_values(self, defs: &DefTable) -> Result<Vec<Value>, HostError>;
    /// Script-level parameter types, for `ScriptFn` signature verification.
    fn arg_types(defs: &mut DefTable) -> Option<Vec<Type>>
    where
        Self: Sized,
    {
        let _ = defs;
        None
    }
}

impl IntoArgs for () {
    fn into_values(self, _defs: &DefTable) -> Result<Vec<Value>, HostError> {
        Ok(vec![])
    }
    fn arg_types(_defs: &mut DefTable) -> Option<Vec<Type>> {
        Some(vec![])
    }
}

impl IntoArgs for Vec<Value> {
    fn into_values(self, _defs: &DefTable) -> Result<Vec<Value>, HostError> {
        Ok(self)
    }
}

macro_rules! impl_into_args {
    ($($name:ident : $idx:tt),+) => {
        impl<$($name: IntoValue),+> IntoArgs for ($($name,)+) {
            fn into_values(self, defs: &DefTable) -> Result<Vec<Value>, HostError> {
                Ok(vec![$(self.$idx.into_value(defs)?),+])
            }
            fn arg_types(_defs: &mut DefTable) -> Option<Vec<Type>> {
                None
            }
        }
    };
}

impl_into_args!(A: 0);
impl_into_args!(A: 0, B: 1);
impl_into_args!(A: 0, B: 1, C: 2);
impl_into_args!(A: 0, B: 1, C: 2, D: 3);
impl_into_args!(A: 0, B: 1, C: 2, D: 3, E: 4);
impl_into_args!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5);
impl_into_args!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6);
impl_into_args!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7);

/// Argument tuples whose script types are statically known — used by
/// [`ScriptFn`] to verify the script signature once at lookup.
pub trait TypedArgs: IntoArgs {
    fn types(defs: &mut DefTable) -> Vec<Type>;
}

impl TypedArgs for () {
    fn types(_defs: &mut DefTable) -> Vec<Type> {
        vec![]
    }
}

macro_rules! impl_typed_args {
    ($($name:ident : $idx:tt),+) => {
        impl<$($name: IntoValue + ScriptType),+> TypedArgs for ($($name,)+) {
            fn types(defs: &mut DefTable) -> Vec<Type> {
                vec![$(<$name as ScriptType>::script_type(defs)),+]
            }
        }
    };
}

impl_typed_args!(A: 0);
impl_typed_args!(A: 0, B: 1);
impl_typed_args!(A: 0, B: 1, C: 2);
impl_typed_args!(A: 0, B: 1, C: 2, D: 3);
impl_typed_args!(A: 0, B: 1, C: 2, D: 3, E: 4);
impl_typed_args!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5);

// ------------------------------------------------------------- ScriptFn

/// A typed handle to a script function (PRD §6.4): the signature is
/// verified once at lookup; calls thereafter are cheap.
///
/// ```ignore
/// let on_key: ScriptFn<(char,), bool> = fn_handle(&unit, "on_key")?;
/// let quit = on_key.call(&mut vm, ('q',))?;
/// ```
pub struct ScriptFn<A, R> {
    unit: Arc<CompiledUnit>,
    proto: u32,
    _pd: PhantomData<fn(A) -> R>,
}

impl<A: TypedArgs, R: FromValue + ScriptType> ScriptFn<A, R> {
    pub fn call(&self, vm: &mut Vm, args: A) -> Result<R, Error> {
        let values = args.into_values(&self.unit.defs)?;
        let result = vm.inner.call_proto(&self.unit, self.proto, values)?;
        Ok(R::from_value(result, &self.unit.defs)?)
    }
}

/// Extension methods on compiled units.
pub trait UnitExt {
    /// Look up a typed function handle, verifying the script signature
    /// against `A`/`R` once (PRD §6.4). A return type of `()` requires
    /// a script function that returns unit.
    fn fn_handle<A: TypedArgs, R: FromValue + ScriptType>(
        &self,
        name: &str,
    ) -> Result<ScriptFn<A, R>, Error>;
}

impl UnitExt for CompiledUnit {
    fn fn_handle<A: TypedArgs, R: FromValue + ScriptType>(
        &self,
        name: &str,
    ) -> Result<ScriptFn<A, R>, Error> {
        let Some((proto, sig)) = self.exports.get(name) else {
            if self.generic_fns.iter().any(|f| f == name) {
                return Err(Error::Signature(format!(
                    "`{name}` is generic; the host cannot call generic script functions \
                     — wrap it in a monomorphic script fn"
                )));
            }
            return Err(Error::Signature(format!(
                "the script does not define a function named `{name}`"
            )));
        };
        // Compute the host-side expectation against a scratch def table so
        // lookups never mutate the compiled unit.
        let mut defs = self.defs.clone();
        let expect_params = A::types(&mut defs);
        let expect_ret = R::script_type(&mut defs);
        if sig.params != expect_params || sig.ret != expect_ret {
            let script_sig = render_sig(sig, &defs);
            let host_sig = render_sig(&FnSig::new(expect_params, expect_ret), &defs);
            return Err(Error::Signature(format!(
                "`{name}` has script signature {script_sig}, but the host requested \
                 {host_sig}"
            )));
        }
        Ok(ScriptFn {
            unit: Arc::new(self.clone()),
            proto: *proto,
            _pd: PhantomData,
        })
    }
}

fn render_sig(sig: &FnSig, defs: &DefTable) -> String {
    let params: Vec<String> = sig.params.iter().map(|p| p.display(defs)).collect();
    format!("fn({}) -> {}", params.join(", "), sig.ret.display(defs))
}

// --------------------------------------------------------------- Shared

/// Host-side handle to a live script value (PRD §6.5). Both sides observe
/// mutation; aliasing violations surface as `Err`, never panics.
///
/// - For **data** types (`#[derive(Script)]`): [`Shared::get`] converts a
///   snapshot out, [`Shared::set`] writes fields through the live value.
/// - For **opaque** types: [`Shared::borrow`] / [`Shared::borrow_mut`]
///   give direct access to the underlying Rust value.
pub struct Shared<T> {
    value: Value,
    defs: Arc<DefTable>,
    _pd: PhantomData<T>,
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Shared {
            value: self.value.clone(),
            defs: self.defs.clone(),
            _pd: PhantomData,
        }
    }
}

impl<T> Shared<T> {
    /// Wrap a raw script value (e.g. obtained from `call_values`).
    pub fn from_value(value: Value, unit: &CompiledUnit) -> Shared<T> {
        Shared {
            value,
            defs: Arc::new(unit.defs.clone()),
            _pd: PhantomData,
        }
    }

    /// The underlying script value (pass it back into calls).
    pub fn value(&self) -> &Value {
        &self.value
    }
}

impl<T: FromValue> Shared<T> {
    /// Convert the current state out (deep for data types).
    pub fn get(&self) -> Result<T, Error> {
        Ok(T::from_value(self.value.clone(), &self.defs)?)
    }
}

impl<T: IntoValue> Shared<T> {
    /// Replace the live value's contents so every script alias observes
    /// the update. For struct values the fields are written in place.
    pub fn set(&self, new: T) -> Result<(), Error> {
        let converted = new.into_value(&self.defs)?;
        match (&self.value, &converted) {
            (Value::Struct(dst), Value::Struct(src)) if dst.def == src.def => {
                let new_fields = src.fields.borrow().clone();
                let mut fields = dst
                    .fields
                    .try_borrow_mut()
                    .map_err(|_| HostError::msg("aliasing violation: value is borrowed"))?;
                *fields = new_fields;
                Ok(())
            }
            _ => Err(Error::Conversion(HostError::msg(
                "Shared::set replaces struct contents in place; for other types build a \
                 new value and pass it into the VM",
            ))),
        }
    }
}

impl<T: ScriptOpaque> Shared<T> {
    /// Borrow the live host value. Errors if the value is currently
    /// mutably borrowed (PRD §6.5).
    pub fn borrow(&self) -> Result<Ref<'_, T>, Error> {
        match &self.value {
            Value::Opaque(cell) => {
                let guard = cell.cell.try_borrow().map_err(|_| {
                    HostError::msg("aliasing violation: opaque value is mutably borrowed")
                })?;
                if guard.downcast_ref::<T>().is_none() {
                    return Err(Error::Conversion(HostError::msg(
                        "opaque handle holds a different Rust type",
                    )));
                }
                Ok(Ref::map(guard, |b| b.downcast_ref::<T>().unwrap()))
            }
            other => Err(Error::Conversion(jarrah_core::host::type_mismatch(
                "opaque handle",
                other,
            ))),
        }
    }

    pub fn borrow_mut(&self) -> Result<RefMut<'_, T>, Error> {
        match &self.value {
            Value::Opaque(cell) => {
                let guard = cell
                    .cell
                    .try_borrow_mut()
                    .map_err(|_| HostError::msg("aliasing violation: opaque value is borrowed"))?;
                if guard.downcast_ref::<T>().is_none() {
                    return Err(Error::Conversion(HostError::msg(
                        "opaque handle holds a different Rust type",
                    )));
                }
                Ok(RefMut::map(guard, |b| b.downcast_mut::<T>().unwrap()))
            }
            other => Err(Error::Conversion(jarrah_core::host::type_mismatch(
                "opaque handle",
                other,
            ))),
        }
    }

    /// Move a host value into the VM's world and keep a shared handle to
    /// it (PRD §6.5 "a host value inserted into the VM").
    pub fn insert(value: T, unit: &CompiledUnit) -> Result<Shared<T>, Error>
    where
        T: IntoValue,
    {
        let defs = Arc::new(unit.defs.clone());
        let v = value.into_value(&defs)?;
        Ok(Shared {
            value: v,
            defs,
            _pd: PhantomData,
        })
    }
}
