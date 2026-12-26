//! Host-boundary types: errors, the callable interface for registered
//! functions, and the `FromValue` / `IntoValue` conversion traits (PRD §6.3).
//!
//! Conversions receive the context's [`DefTable`] so `#[derive(Script)]`
//! types can locate their registered definition (by Rust `TypeId`) in
//! whatever context the value crosses.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;

use crate::defs::{DEF_OPTION, DEF_RESULT, DefTable, TAG_ERR, TAG_NONE, TAG_OK, TAG_SOME};
use crate::types::Type;
use crate::value::{Key, Value};

/// An error crossing the host boundary. Conversion failures and aliasing
/// violations land here (PRD §6.5: `Err`, never panics).
#[derive(Debug, Clone)]
pub struct HostError {
    pub message: String,
    /// Set by `process::exit`-style host functions: the fault is a
    /// requested process exit, not a failure. Embedders (and the CLI)
    /// that honor it should terminate with this code instead of
    /// rendering an error.
    pub exit_code: Option<i32>,
    /// A script fault preserved across the host boundary: set when a
    /// script callback invoked via [`HostCtx::call_value`] faulted, so
    /// re-raising keeps the callback's stack trace. Hosts may also match
    /// on it to recover from callback faults.
    pub fault: Option<Box<crate::fault::ScriptFault>>,
}

impl HostError {
    pub fn msg(message: impl Into<String>) -> HostError {
        HostError {
            message: message.into(),
            exit_code: None,
            fault: None,
        }
    }

    /// A requested process exit (see [`HostError::exit_code`]).
    pub fn exit(code: i32) -> HostError {
        HostError {
            message: format!("process exited with code {code}"),
            exit_code: Some(code),
            fault: None,
        }
    }
}

/// Host-function return wrapper whose `Err` becomes a **raw VM fault**
/// (a trappable `RuntimeError` delivered to the embedder), not a
/// script-level `Result` value. The script-visible signature is `T`'s.
/// Use for faults scripts should never handle — `process::exit`,
/// invalid-argument programming errors.
pub struct Fault<T>(pub Result<T, HostError>);

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HostError {}

/// Services the VM exposes to host functions while they run.
pub trait HostCtx {
    fn defs(&self) -> &DefTable;
    /// Render a value the way `print` would. Infallible: cyclic or
    /// oversized values are truncated with a `…` marker (see
    /// [`Value::display`]) rather than erroring.
    fn display_value(&self, v: &Value) -> String;
    /// Re-enter the VM to call a script function value (a closure the
    /// host received as a [`ScriptClosure`] parameter). A fault inside
    /// the callback arrives as a `HostError` whose `fault` preserves the
    /// callback's stack trace — propagate it with `?` (the VM re-raises
    /// it with full context) or match on it to recover.
    fn call_value(&mut self, f: &Value, args: Vec<Value>) -> Result<Value, HostError> {
        let _ = (f, args);
        Err(HostError::msg(
            "script re-entry is not available in this context",
        ))
    }
}

/// A registered host function, type-erased. The typed registration sugar
/// (`Module::fn_`) wraps plain Rust closures into this via `FromValue` /
/// `IntoValue`. `Send + Sync` so a `Context` can be shared across threads
/// (PRD §4.3) — the *values* never cross threads, only the code.
pub trait HostCallable: Send + Sync {
    fn call(&self, ctx: &mut dyn HostCtx, args: Vec<Value>) -> Result<Value, HostError>;
}

impl<F> HostCallable for F
where
    F: Fn(&mut dyn HostCtx, Vec<Value>) -> Result<Value, HostError> + Send + Sync,
{
    fn call(&self, ctx: &mut dyn HostCtx, args: Vec<Value>) -> Result<Value, HostError> {
        self(ctx, args)
    }
}

/// How deep conversions between script and Rust values can be nested. Each
/// container (`Vec`, `HashMap`, `Option`, `Result`) and each
/// `#[derive(Script)]` data type counts as one level, so one level of a
/// `json::Value::List` counts as two: the enum and its `Vec`.
///
/// Script values can be cyclic or arbitrarily deep, and a conversion
/// recurses natively, so without a limit it would overflow the stack. The
/// limit is higher than [`MAX_VALUE_DEPTH`](crate::value::MAX_VALUE_DEPTH)
/// because the deepest JSON and XML that std parses has to convert: 128
/// nested XML elements with repeated names take four levels each.
/// At the limit a debug build needs about 1.1 MiB of stack for
/// `json::Value`, so it fits in the 2 MiB of a Rust thread. Types with many
/// fields need more for each level.
///
/// Below many nested calls from native code less stack is left, so there the
/// limit goes down, but never under [`MIN_CONVERSION_DEPTH`]. See
/// [`ReservedLevels`].
pub const MAX_CONVERSION_DEPTH: usize = 544;

/// The conversion depth that is always allowed, also at the limit of nested
/// calls from native code.
pub const MIN_CONVERSION_DEPTH: usize = 128;

/// The conversion levels that fit in a 2 MiB stack when nothing else is on
/// it: 2 KiB for each level in a debug build, and some stack to spare.
const STACK_LEVELS: usize = 900;

thread_local! {
    static CONVERSION_DEPTH: Cell<usize> = const { Cell::new(0) };
    static RESERVED_LEVELS: Cell<usize> = const { Cell::new(0) };
}

/// Native stack that a VM uses for a nested call, given as the number of
/// conversion levels that would take as much. While this is alive, the
/// conversions on this thread have that much less. It counts and does not
/// measure the stack, so a script gets the same result in each build.
#[must_use = "the reservation ends when this is dropped"]
pub struct ReservedLevels {
    levels: usize,
    _not_send: PhantomData<*const ()>,
}

impl ReservedLevels {
    pub fn new(levels: usize) -> ReservedLevels {
        RESERVED_LEVELS.with(|reserved| reserved.set(reserved.get() + levels));
        ReservedLevels {
            levels,
            _not_send: PhantomData,
        }
    }
}

impl Drop for ReservedLevels {
    fn drop(&mut self) {
        RESERVED_LEVELS.with(|reserved| reserved.set(reserved.get() - self.levels));
    }
}

/// How deep a conversion may be nested now.
fn conversion_limit() -> usize {
    STACK_LEVELS
        .saturating_sub(RESERVED_LEVELS.with(Cell::get))
        .clamp(MIN_CONVERSION_DEPTH, MAX_CONVERSION_DEPTH)
}

/// One level of a running conversion; dropping it leaves the level.
#[must_use = "the level ends when this is dropped"]
pub struct ConversionLevel(PhantomData<*const ()>);

impl ConversionLevel {
    /// Enter one more level, or fail when as many levels as the limit allows
    /// are active on this thread (see [`MAX_CONVERSION_DEPTH`]). The conversions of this crate and of
    /// `#[derive(Script)]` call it. A hand-written [`FromValue`] or
    /// [`IntoValue`] needs it only when it recurses without going through
    /// one of those. The counter is per thread, not a parameter, so that
    /// the signatures of the traits do not carry it.
    pub fn enter() -> Result<ConversionLevel, HostError> {
        CONVERSION_DEPTH.with(|depth| {
            if depth.get() >= conversion_limit() {
                return Err(HostError::msg(
                    "value nesting too deep to convert at the host boundary (cyclic value?)",
                ));
            }
            depth.set(depth.get() + 1);
            Ok(ConversionLevel(PhantomData))
        })
    }
}

impl Drop for ConversionLevel {
    fn drop(&mut self) {
        CONVERSION_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// Conversion from a script value to a Rust value.
pub trait FromValue: Sized {
    fn from_value(v: Value, defs: &DefTable) -> Result<Self, HostError>;
}

/// Conversion from a Rust value into a script value.
pub trait IntoValue {
    fn into_value(self, defs: &DefTable) -> Result<Value, HostError>;
}

pub fn type_mismatch(expected: &str, got: &Value) -> HostError {
    HostError::msg(format!(
        "type mismatch at host boundary: expected {expected}, got {}",
        got.kind_name()
    ))
}

impl<T: IntoValue> IntoValue for Fault<T> {
    fn into_value(self, defs: &DefTable) -> Result<Value, HostError> {
        self.0.and_then(|v| v.into_value(defs))
    }
}

impl<T: ScriptType> ScriptType for Fault<T> {
    fn script_type(defs: &mut DefTable) -> Type {
        // The fault channel is invisible to scripts — the signature is T's.
        T::script_type(defs)
    }
}

macro_rules! prim_conv {
    ($rust:ty, $variant:ident, $name:literal) => {
        impl FromValue for $rust {
            fn from_value(v: Value, _defs: &DefTable) -> Result<Self, HostError> {
                match v {
                    Value::$variant(x) => Ok(x),
                    other => Err(type_mismatch($name, &other)),
                }
            }
        }
        impl IntoValue for $rust {
            fn into_value(self, _defs: &DefTable) -> Result<Value, HostError> {
                Ok(Value::$variant(self))
            }
        }
    };
}

prim_conv!(i64, Int, "int");
prim_conv!(f64, Float, "float");
prim_conv!(bool, Bool, "bool");
prim_conv!(char, Char, "char");

macro_rules! int_conv {
    ($rust:ty) => {
        impl FromValue for $rust {
            fn from_value(v: Value, _defs: &DefTable) -> Result<Self, HostError> {
                match v {
                    Value::Int(x) => <$rust>::try_from(x).map_err(|_| {
                        HostError::msg(format!("int {x} does not fit in {}", stringify!($rust)))
                    }),
                    other => Err(type_mismatch("int", &other)),
                }
            }
        }
        impl IntoValue for $rust {
            fn into_value(self, _defs: &DefTable) -> Result<Value, HostError> {
                Ok(Value::Int(self as i64))
            }
        }
        impl ScriptType for $rust {
            fn script_type(_defs: &mut DefTable) -> Type {
                Type::Int
            }
        }
    };
}

int_conv!(i8);
int_conv!(i16);
int_conv!(i32);
int_conv!(u8);
int_conv!(u16);
int_conv!(u32);
int_conv!(usize);

impl FromValue for f32 {
    fn from_value(v: Value, _defs: &DefTable) -> Result<Self, HostError> {
        match v {
            Value::Float(x) => Ok(x as f32),
            other => Err(type_mismatch("float", &other)),
        }
    }
}

impl IntoValue for f32 {
    fn into_value(self, _defs: &DefTable) -> Result<Value, HostError> {
        Ok(Value::Float(self as f64))
    }
}

impl ScriptType for f32 {
    fn script_type(_defs: &mut DefTable) -> Type {
        Type::Float
    }
}

impl FromValue for () {
    fn from_value(v: Value, _defs: &DefTable) -> Result<Self, HostError> {
        match v {
            Value::Unit => Ok(()),
            other => Err(type_mismatch("unit", &other)),
        }
    }
}

impl IntoValue for () {
    fn into_value(self, _defs: &DefTable) -> Result<Value, HostError> {
        Ok(Value::Unit)
    }
}

impl FromValue for String {
    fn from_value(v: Value, _defs: &DefTable) -> Result<Self, HostError> {
        match v {
            Value::Str(s) => Ok(s.to_string()),
            other => Err(type_mismatch("string", &other)),
        }
    }
}

impl IntoValue for String {
    fn into_value(self, _defs: &DefTable) -> Result<Value, HostError> {
        Ok(Value::Str(Rc::from(self.as_str())))
    }
}

impl IntoValue for &str {
    fn into_value(self, _defs: &DefTable) -> Result<Value, HostError> {
        Ok(Value::Str(Rc::from(self)))
    }
}

impl FromValue for Value {
    fn from_value(v: Value, _defs: &DefTable) -> Result<Self, HostError> {
        Ok(v)
    }
}

impl IntoValue for Value {
    fn into_value(self, _defs: &DefTable) -> Result<Value, HostError> {
        Ok(self)
    }
}

impl<T: FromValue> FromValue for Vec<T> {
    fn from_value(v: Value, defs: &DefTable) -> Result<Self, HostError> {
        match v {
            Value::List(items) => {
                let _level = ConversionLevel::enter()?;
                let items = items.borrow();
                // A loop, not `collect`: its frames would add to the stack
                // that each level of nesting takes.
                let mut out = Vec::with_capacity(items.len());
                for v in items.iter() {
                    out.push(T::from_value(v.clone(), defs)?);
                }
                Ok(out)
            }
            other => Err(type_mismatch("List", &other)),
        }
    }
}

impl<T: IntoValue> IntoValue for Vec<T> {
    fn into_value(self, defs: &DefTable) -> Result<Value, HostError> {
        let _level = ConversionLevel::enter()?;
        let mut items = Vec::with_capacity(self.len());
        for x in self {
            items.push(x.into_value(defs)?);
        }
        Ok(Value::new_list(items))
    }
}

impl<T: FromValue> FromValue for Option<T> {
    fn from_value(v: Value, defs: &DefTable) -> Result<Self, HostError> {
        match &v {
            Value::Enum(e) if e.def == DEF_OPTION => {
                if e.tag == TAG_NONE {
                    Ok(None)
                } else {
                    let _level = ConversionLevel::enter()?;
                    let payload = e.fields.borrow()[0].clone();
                    Ok(Some(T::from_value(payload, defs)?))
                }
            }
            _ => Err(type_mismatch("Option", &v)),
        }
    }
}

impl<T: IntoValue> IntoValue for Option<T> {
    fn into_value(self, defs: &DefTable) -> Result<Value, HostError> {
        let _level = ConversionLevel::enter()?;
        match self {
            None => Ok(Value::new_enum(DEF_OPTION, TAG_NONE, vec![])),
            Some(x) => Ok(Value::new_enum(
                DEF_OPTION,
                TAG_SOME,
                vec![x.into_value(defs)?],
            )),
        }
    }
}

impl<T: FromValue, E: FromValue> FromValue for Result<T, E> {
    fn from_value(v: Value, defs: &DefTable) -> Result<Self, HostError> {
        match &v {
            Value::Enum(e) if e.def == DEF_RESULT => {
                let _level = ConversionLevel::enter()?;
                let payload = e.fields.borrow()[0].clone();
                if e.tag == TAG_OK {
                    Ok(Ok(T::from_value(payload, defs)?))
                } else {
                    Ok(Err(E::from_value(payload, defs)?))
                }
            }
            _ => Err(type_mismatch("Result", &v)),
        }
    }
}

impl<T: IntoValue, E: IntoValue> IntoValue for Result<T, E> {
    fn into_value(self, defs: &DefTable) -> Result<Value, HostError> {
        let _level = ConversionLevel::enter()?;
        match self {
            Ok(x) => Ok(Value::new_enum(
                DEF_RESULT,
                TAG_OK,
                vec![x.into_value(defs)?],
            )),
            Err(e) => Ok(Value::new_enum(
                DEF_RESULT,
                TAG_ERR,
                vec![e.into_value(defs)?],
            )),
        }
    }
}

/// Marker for the wscript-permitted map key types (`int`, `bool`, `char`,
/// `string`).
pub trait MapKeyType: FromValue + IntoValue {
    fn into_key(self, defs: &DefTable) -> Result<Key, HostError>;
    fn from_key(k: Key, defs: &DefTable) -> Result<Self, HostError>;
}

macro_rules! map_key {
    ($rust:ty) => {
        impl MapKeyType for $rust {
            fn into_key(self, defs: &DefTable) -> Result<Key, HostError> {
                let v = self.into_value(defs)?;
                Key::from_value(&v).ok_or_else(|| HostError::msg("invalid map key"))
            }
            fn from_key(k: Key, defs: &DefTable) -> Result<Self, HostError> {
                Self::from_value(k.to_value(), defs)
            }
        }
    };
}

map_key!(i64);
map_key!(bool);
map_key!(char);
map_key!(String);

impl<K, V, S> FromValue for std::collections::HashMap<K, V, S>
where
    K: MapKeyType + std::hash::Hash + Eq,
    V: FromValue,
    S: std::hash::BuildHasher + Default,
{
    fn from_value(v: Value, defs: &DefTable) -> Result<Self, HostError> {
        match v {
            Value::Map(entries) => {
                let _level = ConversionLevel::enter()?;
                let entries = entries.borrow();
                let mut out = Self::with_capacity_and_hasher(entries.len(), S::default());
                for (k, v) in entries.iter() {
                    out.insert(
                        K::from_key(k.clone(), defs)?,
                        V::from_value(v.clone(), defs)?,
                    );
                }
                Ok(out)
            }
            other => Err(type_mismatch("Map", &other)),
        }
    }
}

impl<K, V, S> IntoValue for std::collections::HashMap<K, V, S>
where
    K: MapKeyType,
    V: IntoValue,
    S: std::hash::BuildHasher,
{
    fn into_value(self, defs: &DefTable) -> Result<Value, HostError> {
        let _level = ConversionLevel::enter()?;
        let mut out = BTreeMap::new();
        for (k, v) in self {
            out.insert(k.into_key(defs)?, v.into_value(defs)?);
        }
        Ok(Value::new_map(out))
    }
}

/// A Rust type with a wscript-level type, used to capture host signatures at
/// registration time so the checker can verify call sites (PRD §6.1).
/// Implemented for primitives/containers here and by `#[derive(Script)]`.
pub trait ScriptType {
    /// The wscript type this Rust type appears as in signatures. `defs` is
    /// consulted/extended for nominal (derived) types.
    fn script_type(defs: &mut DefTable) -> Type;
}

macro_rules! script_type {
    ($rust:ty, $t:expr) => {
        impl ScriptType for $rust {
            fn script_type(_defs: &mut DefTable) -> Type {
                $t
            }
        }
    };
}

script_type!(i64, Type::Int);
script_type!(f64, Type::Float);
script_type!(bool, Type::Bool);
script_type!(char, Type::Char);
script_type!((), Type::Unit);
script_type!(String, Type::Str);
script_type!(&str, Type::Str);

impl<T: ScriptType> ScriptType for Vec<T> {
    fn script_type(defs: &mut DefTable) -> Type {
        Type::List(Box::new(T::script_type(defs)))
    }
}

impl<T: ScriptType> ScriptType for Option<T> {
    fn script_type(defs: &mut DefTable) -> Type {
        Type::Option(Box::new(T::script_type(defs)))
    }
}

impl<T: ScriptType, E: ScriptType> ScriptType for Result<T, E> {
    fn script_type(defs: &mut DefTable) -> Type {
        let t = T::script_type(defs);
        let e = E::script_type(defs);
        Type::Result(Box::new(t), Box::new(e))
    }
}

impl<K: ScriptType, V: ScriptType, S> ScriptType for std::collections::HashMap<K, V, S> {
    fn script_type(defs: &mut DefTable) -> Type {
        let k = K::script_type(defs);
        let v = V::script_type(defs);
        Type::Map(Box::new(k), Box::new(v))
    }
}

/// Marker for `#[derive(Script)] #[script(opaque)]` handle types: they
/// cross the boundary by reference (a live handle), expose methods only,
/// and are the valid receivers of `Module::ty::<T>().method(...)`.
pub trait ScriptOpaque: ScriptType + Sized + 'static {}

// ----------------------------------------------- derive(Script) support

/// Find-or-register a host struct def (used by `#[derive(Script)]`).
/// `fields` runs only on first registration (placeholder-first, so
/// recursive types work). Panics on a script-visible name collision
/// between two different Rust types — a host programming error caught at
/// registration time.
pub fn register_host_struct(
    defs: &mut DefTable,
    name: &str,
    tid: std::any::TypeId,
    opaque: bool,
    fields: impl FnOnce(&mut DefTable) -> Vec<(String, Type)>,
) -> crate::defs::DefId {
    if let Some(id) = defs.by_rust_type(tid) {
        return id;
    }
    assert_name_free(defs, name);
    let id = defs.push(crate::defs::DefKind::Struct(crate::defs::StructDef {
        name: name.to_string(),
        fields: vec![],
        opaque,
        host: true,
        rust_type: Some(tid),
    }));
    let resolved = fields(defs);
    if let crate::defs::DefKind::Struct(sd) = &mut defs.defs[id.index()] {
        sd.fields = resolved;
    }
    id
}

/// Find-or-register a host enum def (used by `#[derive(Script)]`).
pub fn register_host_enum(
    defs: &mut DefTable,
    name: &str,
    tid: std::any::TypeId,
    variants: impl FnOnce(&mut DefTable) -> Vec<crate::defs::VariantDef>,
) -> crate::defs::DefId {
    if let Some(id) = defs.by_rust_type(tid) {
        return id;
    }
    assert_name_free(defs, name);
    let id = defs.push(crate::defs::DefKind::Enum(crate::defs::EnumDef {
        name: name.to_string(),
        variants: vec![],
        host: true,
        rust_type: Some(tid),
    }));
    let resolved = variants(defs);
    if let crate::defs::DefKind::Enum(ed) = &mut defs.defs[id.index()] {
        ed.variants = resolved;
    }
    id
}

fn assert_name_free(defs: &DefTable, name: &str) {
    let taken = defs.defs.iter().any(|d| match d {
        crate::defs::DefKind::Struct(s) => s.name == name,
        crate::defs::DefKind::Enum(e) => e.name == name,
        crate::defs::DefKind::Trait(t) => t.name == name,
        crate::defs::DefKind::Unit(u) => u.name == name,
    });
    assert!(
        !taken,
        "cannot register host type `{name}`: the name is already taken in this context"
    );
}

/// Locate the registered def for a derived type, for conversions.
pub fn lookup_def<T: 'static>(defs: &DefTable) -> Result<crate::defs::DefId, HostError> {
    defs.by_rust_type(std::any::TypeId::of::<T>())
        .ok_or_else(|| {
            HostError::msg(format!(
                "type {} is not registered in this context (register it with \
                 Module::ty or Context::register_type)",
                std::any::type_name::<T>()
            ))
        })
}

// ----------------------------------------------------- script callbacks

/// Argument tuples for [`ScriptClosure::call`]: statically typed, so the
/// checker-facing signature and the runtime conversion agree.
pub trait ScriptArgs {
    fn types(defs: &mut DefTable) -> Vec<Type>;
    fn into_values(self, defs: &DefTable) -> Result<Vec<Value>, HostError>;
}

impl ScriptArgs for () {
    fn types(_defs: &mut DefTable) -> Vec<Type> {
        vec![]
    }
    fn into_values(self, _defs: &DefTable) -> Result<Vec<Value>, HostError> {
        Ok(vec![])
    }
}

macro_rules! impl_script_args {
    ($($name:ident : $idx:tt),+) => {
        impl<$($name: IntoValue + ScriptType),+> ScriptArgs for ($($name,)+) {
            fn types(defs: &mut DefTable) -> Vec<Type> {
                vec![$(<$name as ScriptType>::script_type(defs)),+]
            }
            fn into_values(self, defs: &DefTable) -> Result<Vec<Value>, HostError> {
                Ok(vec![$(self.$idx.into_value(defs)?),+])
            }
        }
    };
}

impl_script_args!(A: 0);
impl_script_args!(A: 0, B: 1);
impl_script_args!(A: 0, B: 1, C: 2);
impl_script_args!(A: 0, B: 1, C: 2, D: 3);
impl_script_args!(A: 0, B: 1, C: 2, D: 3, E: 4);
impl_script_args!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5);

/// A script closure received by a host function (PRD §6.6 direction:
/// host↔script callbacks). Declaring a parameter of this type makes the
/// host function take a `fn(A...) -> R` in the script's signature — the
/// checker then rejects mis-typed closures at script compile time, with
/// no extra registration code:
///
/// ```ignore
/// m.fn_("on_key", |ctx: &mut dyn HostCtx, cb: ScriptClosure<(char,), bool>| {
///     Fault(cb.call(ctx, ('q',)))
/// });
/// ```
///
/// Scoped use only in this release: call it while the host function
/// runs (through its `HostCtx`); storing it for later requires keeping
/// the value alive and re-entering through a live VM — a stored-callback
/// API is a planned follow-up.
pub struct ScriptClosure<A, R> {
    /// The underlying closure value (kind-checked at conversion; the
    /// signature was already enforced by the checker).
    pub value: Value,
    _pd: std::marker::PhantomData<fn(A) -> R>,
}

impl<A, R> FromValue for ScriptClosure<A, R> {
    fn from_value(v: Value, _defs: &DefTable) -> Result<Self, HostError> {
        match v {
            Value::Closure(_) => Ok(ScriptClosure {
                value: v,
                _pd: std::marker::PhantomData,
            }),
            other => Err(type_mismatch("function", &other)),
        }
    }
}

impl<A: ScriptArgs, R: ScriptType> ScriptType for ScriptClosure<A, R> {
    fn script_type(defs: &mut DefTable) -> Type {
        let params = A::types(defs);
        let ret = R::script_type(defs);
        Type::Fn(Box::new(crate::types::FnSig::new(params, ret)))
    }
}

impl<A: ScriptArgs, R: FromValue> ScriptClosure<A, R> {
    /// Invoke the closure through the running host function's context.
    /// Faults inside the callback arrive as `HostError`s carrying the
    /// callback's stack trace (`HostError::fault`).
    pub fn call(&self, ctx: &mut dyn HostCtx, args: A) -> Result<R, HostError> {
        let vals = args.into_values(ctx.defs())?;
        let ret = ctx.call_value(&self.value, vals)?;
        R::from_value(ret, ctx.defs())
    }
}
