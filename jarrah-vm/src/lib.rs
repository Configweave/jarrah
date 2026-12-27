//! The jarrah virtual machine: a register-based bytecode interpreter
//! (PRD §5.2).
//!
//! One `Vm` per thread — values are `Rc`-managed and `!Send` (PRD §4.3).
//! VM-level faults (out-of-bounds indexing, division by zero, borrow
//! conflicts at the host boundary) are trappable [`RuntimeError`]s returned
//! to the host; script code never observes a panic (PRD §3.5).
//!
//! Bytecode is trusted: instruction operands (proto/register/capture/
//! vtable/field indices) are the jarrah compiler's own output and are
//! not re-validated per instruction — the dispatch loop indexes with
//! them directly. Everything that crosses the *script* boundary (values,
//! arithmetic, collection indices, recursion depth) is checked and
//! faults; running hand-crafted or corrupted `CompiledUnit`s is outside
//! the threat model and may panic.

mod builtins;
mod memory;
mod ops;

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use jarrah_core::bytecode::{CallTarget, CompiledUnit, FaultCode, Instr};
use jarrah_core::contents::Contents;
use jarrah_core::host::{HostCallable, HostCtx, HostError, ReservedLevels};
use jarrah_core::registry::{Fingerprint, Registry};
use jarrah_core::value::{Closure, DynObj, Value};

/// The fault types live in `jarrah-core` so `HostError` can carry a
/// script fault across the host boundary (script callbacks); the VM's
/// historical names are aliases.
pub use jarrah_core::fault::TraceFrame;
/// A trappable runtime fault (alias of [`jarrah_core::ScriptFault`]).
pub type RuntimeError = jarrah_core::fault::ScriptFault;

// ---------------------------------------------------------------- output
//
// `print`/`println` write to stdout by default, but an embedder may need
// to capture script output (a TUI host whose stdout is a live screen, or
// a tool whose stdout carries machine-readable output). The sink belongs
// to the `Vm`: it is already one-per-thread and `!Send`, so a thread-local
// bought nothing a plain field does not, and leaked between VMs and across
// tests on the same thread.

/// Receives printed text and `true` for `println` (trailing newline).
pub type PrintHook = Box<dyn FnMut(&str, bool)>;

/// Says whether the fuel tank is filled again now that a host function has
/// returned; see [`VmConfig::refuel`].
pub type RefuelHook = Box<dyn FnMut() -> bool>;

/// The default sink: the process's stdout.
pub fn stdout_sink() -> PrintHook {
    Box::new(|s: &str, newline: bool| {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(s.as_bytes());
        if newline {
            let _ = out.write_all(b"\n");
        }
        let _ = out.flush();
    })
}

/// Everything a [`Vm`] is configured with, supplied at construction.
///
/// The limits previously had three different shapes — a setter pair, a
/// setter pair over `Option`, and a private constant — and output was a
/// thread-local installed by a free function. Collecting them here means a
/// `Vm` is fully described by the value it was built from.
pub struct VmConfig {
    /// Execution budget in dispatched instructions, copied bytes and copied
    /// elements; see [`Vm::set_fuel`].
    /// `None` (the default) is unmetered.
    pub fuel: Option<u64>,
    /// Asked each time a host function returns, also when it returns an
    /// error. On `true` the tank goes back to the amount that it was last
    /// set to, by [`VmConfig::fuel`] or [`Vm::set_fuel`]. On `false` it
    /// stays as it is. `None` (the default) never fills it.
    ///
    /// The hook makes the fuel a limit on the work between two host calls. A
    /// hook that always gives `true` removes the limit on the whole run: a
    /// script that keeps calling host functions then never runs dry.
    ///
    /// Every function of a registered module is a host function, those of
    /// the standard library modules (`math`, `time`, ...) too. Builtins
    /// (`map`, `str`, `print`) are not, and the hook is not asked after
    /// them. It is not asked while the `Vm` is unmetered.
    ///
    /// A panic in the hook goes through to the caller of the `Vm`, as a
    /// panic in a host function does.
    pub refuel: Option<RefuelHook>,
    /// Script call-depth limit; see [`Vm::set_call_depth_limit`].
    pub call_depth: usize,
    /// Maximum concurrently-nested calls from native code back into script:
    /// callbacks of host functions, closures that a builtin calls (`map`,
    /// `sort_by`, ...) and custom operator impls (`Display`, `Eq`, `Ord`).
    /// One more faults. See [`REENTRY_DEPTH_LIMIT`].
    pub reentry_depth: usize,
    /// The most bytes that the values of scripts may take. `None` (the
    /// default) is no limit. A script that passes it faults with a trappable
    /// "memory limit exceeded" [`RuntimeError`], and the `Vm` can be used
    /// again.
    ///
    /// Counted: strings, lists, maps, structs, enums, closures, `dyn` values
    /// and captured variables, each with 64 bytes on top of its contents; the
    /// register stack; and the copies that a builtin makes while it runs. A
    /// value counts one time, as long as anything refers to it: a script, a
    /// cycle of values, or the host. Arguments from the host and results of
    /// host functions count from the moment that a script gets them.
    ///
    /// Not counted: the compiled script, the contents of opaque host
    /// values, what a host function allocates for itself, what the host puts
    /// into a value that the script already has (`Shared::set`), and the few
    /// bytes that a dead value keeps while a `weak` still refers to it.
    ///
    /// The sizes are close estimates, not those of the allocator. The size of
    /// a large copy is checked before it is made, and small allocations can
    /// pass the limit by 1/16 before the fault. The process can need more for
    /// a moment, for example two times the size of a string while it is
    /// made. The bookkeeping makes each allocation slower.
    pub memory_limit: Option<usize>,
    /// Where `print`/`println` deliver their text.
    pub out: PrintHook,
}

impl Default for VmConfig {
    fn default() -> VmConfig {
        VmConfig {
            fuel: None,
            refuel: None,
            call_depth: DEFAULT_CALL_DEPTH_LIMIT,
            reentry_depth: REENTRY_DEPTH_LIMIT,
            memory_limit: None,
            out: stdout_sink(),
        }
    }
}

impl std::fmt::Debug for VmConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VmConfig")
            .field("fuel", &self.fuel)
            .field("refuel", &self.refuel.as_ref().map(|_| "<hook>"))
            .field("call_depth", &self.call_depth)
            .field("reentry_depth", &self.reentry_depth)
            .field("memory_limit", &self.memory_limit)
            .field("out", &"<sink>")
            .finish()
    }
}

struct UnitState {
    unit: CompiledUnit,
    consts: Vec<Value>,
}

struct Frame {
    /// Index into [`Vm::units`] of the unit that `proto` belongs to.
    unit: u32,
    proto: u32,
    /// Absolute stack index of register 0.
    base: usize,
    pc: usize,
    /// Absolute stack slot receiving the return value (`usize::MAX` for
    /// entry frames).
    ret_slot: usize,
    closure: Option<Rc<Closure>>,
}

/// Where a new frame's arguments come from. The two sources are the only
/// difference between a call made by the host and one made by a call
/// instruction, so [`Vm::push_frame`] takes this rather than existing
/// twice — and the depth limit is then checked in exactly one place.
enum Args<'a> {
    /// Values the host already holds: an entry call, or a closure invoked
    /// from a builtin.
    Values(&'a [Value]),
    /// `n` values sitting on the register stack from absolute index `at`,
    /// where a call instruction's compiler-assigned argument window put
    /// them.
    Stack { at: usize, n: usize },
}

impl Args<'_> {
    fn len(&self) -> usize {
        match *self {
            Args::Values(vs) => vs.len(),
            Args::Stack { n, .. } => n,
        }
    }
}

/// A jarrah virtual machine. Not `Send`: script values are `Rc`-managed
/// (PRD §4.3) — spin one `Vm` per thread from a shared `Context`.
pub struct Vm {
    host_fns: Vec<Arc<dyn HostCallable>>,
    units: Vec<UnitState>,
    unit_ids: HashMap<u64, usize>,
    /// [`Registry::fingerprint`] of the registry this was built from.
    registry: Fingerprint,
    /// The unit of the topmost frame, kept here so the dispatch loop does
    /// not read it from the frame. [`Vm::push_frame`],
    /// [`Transfer::transfer_out`] and [`Vm::unwind`] maintain it.
    cur_unit: usize,
    stack: Vec<Value>,
    frames: Vec<Frame>,
    /// Recursion guard; see [`Vm::set_call_depth_limit`].
    depth_limit: usize,
    /// Execution budget; see [`Vm::set_fuel`]. `None` means unmetered.
    fuel: Option<u64>,
    /// The amount that `fuel` was last set to: what a refill gives.
    full_tank: Option<u64>,
    /// See [`VmConfig::refuel`].
    refuel: Option<RefuelHook>,
    /// Live nested dispatch loops: script code called by a host function
    /// (`HostCtx::call_value`), by a builtin, or by a custom operator impl.
    /// Each one adds *native* stack, so they get their own, much smaller
    /// limit than script frame depth.
    nested_loops: usize,
    /// Ceiling for `nested_loops`; see [`VmConfig::reentry_depth`].
    nested_limit: usize,
    /// The level at which a structural walk (eq/cmp/clone/display) starts:
    /// 0, or inside a custom operator impl the level of the walk that
    /// called it.
    walk_depth: usize,
    /// The ledger of the memory limit; `None` without a limit. See
    /// [`VmConfig::memory_limit`].
    memory: Option<Box<memory::Memory>>,
    /// Where `print`/`println` deliver their text.
    out: PrintHook,
    /// Defs visible before any unit is loaded (builtins + host
    /// registrations), so structural ops work on a freshly-built `Vm`.
    base_defs: jarrah_core::defs::DefTable,
    /// Returned by [`Vm::unit_impls`] when no unit is loaded.
    no_impls: jarrah_core::bytecode::ImplMaps,
    /// How often a dispatch loop looked up the code of a frame.
    #[cfg(test)]
    frame_loads: usize,
}

/// Default for [`VmConfig::reentry_depth`]. Each level holds a full nested
/// dispatch-loop native frame (tens of KiB in debug builds), so this is
/// sized to fit a 2 MiB thread stack. An embedder that runs scripts on a
/// larger stack can set a higher limit.
pub const REENTRY_DEPTH_LIMIT: usize = 32;

/// The native stack of one nested dispatch loop, with the builtin or host
/// function that starts it, in levels of a conversion between script and
/// Rust values (2 KiB each in a debug build). See [`ReservedLevels`].
const NESTED_LOOP_LEVELS: usize = 15;

/// The same for one level of a structural walk.
const WALK_LEVELS: usize = 2;

/// Default script call-depth limit (frames, not bytes — script frames
/// live on the heap-allocated register stack).
pub const DEFAULT_CALL_DEPTH_LIMIT: usize = 10_000;

/// Fault message for recursion past either limit.
const STACK_OVERFLOW: &str = "stack overflow: too many nested calls";

/// `*slot = Value::$variant(v)` for a primitive.
///
/// It writes the tag and the payload straight into the slot. An assignment
/// builds the whole [`Value`] in a temporary first, and the CPU then waits
/// for the parts of it to be stored before it can copy them: that wait took
/// more time than all the rest of most instructions.
macro_rules! set_primitive {
    ($slot:expr, $variant:ident, $v:expr) => {{
        let slot: &mut Value = $slot;
        if let Value::$variant(old) = slot {
            *old = $v;
        } else {
            release_register(slot);
            // The slot owns nothing now, so there is nothing to drop.
            std::mem::forget(std::mem::replace(slot, Value::$variant($v)));
        }
    }};
}

impl Vm {
    /// Build a VM against `registry`, configured by `config`.
    ///
    /// The result is usable immediately: structural operations fall back
    /// to the registry's defs until a unit is loaded, so nothing panics on
    /// a freshly-built `Vm`.
    pub fn new(registry: &Registry, config: VmConfig) -> Vm {
        Vm {
            host_fns: registry.host_fns.iter().map(|e| e.imp.clone()).collect(),
            units: Vec::new(),
            unit_ids: HashMap::new(),
            registry: registry.fingerprint(),
            cur_unit: 0,
            stack: Vec::new(),
            frames: Vec::new(),
            depth_limit: config.call_depth,
            fuel: config.fuel,
            full_tank: config.fuel,
            refuel: config.refuel,
            nested_loops: 0,
            nested_limit: config.reentry_depth,
            walk_depth: 0,
            memory: config
                .memory_limit
                .map(|limit| Box::new(memory::Memory::new(limit))),
            out: config.out,
            base_defs: registry.defs.clone(),
            no_impls: jarrah_core::bytecode::ImplMaps::default(),
            #[cfg(test)]
            frame_loads: 0,
        }
    }

    /// Deliver script output to the configured sink.
    pub(crate) fn print_text(&mut self, s: &str, newline: bool) {
        (self.out)(s, newline);
    }

    /// Set the script call-depth limit (default
    /// [`DEFAULT_CALL_DEPTH_LIMIT`]). Exceeding it faults with a
    /// trappable "stack overflow" [`RuntimeError`] rather than growing
    /// without bound. A limit of 0 makes every call fault.
    pub fn set_call_depth_limit(&mut self, limit: usize) {
        self.depth_limit = limit;
    }

    /// The current script call-depth limit.
    pub fn call_depth_limit(&self) -> usize {
        self.depth_limit
    }

    /// Set the fuel tank. `Some(n)`: subsequent execution may dispatch at
    /// most `n` instructions (1 instruction = 1 fuel; copies and structural
    /// operations cost more, see below; a host
    /// call costs 1 for the dispatch, what the host function does
    /// internally is not metered) before faulting with a trappable
    /// "fuel exhausted" [`RuntimeError`]. `None` (the default): execution
    /// is unmetered. The tank belongs to the `Vm` and depletes across
    /// calls until set again, or until [`VmConfig::refuel`] fills it back up
    /// to `n`. Accounting is exact but charged at
    /// control-transfer points (jumps, calls, returns), so exhaustion —
    /// including the `Some(0)` edge — surfaces at the end of the current
    /// straight-line run of instructions: never past a host call or a
    /// loop iteration.
    ///
    /// Structural builtins (`==`/`<` on containers, `.clone()`,
    /// `print`/`str` of containers) additionally charge ~1 fuel per value
    /// visited, so comparing or rendering a huge structure cannot run
    /// unmetered inside a single dispatched instruction.
    ///
    /// Copies cost more: 1 fuel for each byte of a string and for each
    /// element of a list or a map that an operator or a builtin copies.
    /// That covers `+` and interpolation on strings, `print`/`str`/`fmt` of
    /// strings, the width and the float precision of a `fmt` placeholder,
    /// the string methods that return a new string or list, the
    /// list and map methods that return a new collection, and the ones that
    /// first copy the receiver (`min`, `max` and each method that takes a
    /// function, but for the searches). `sort` costs `n * log2(n)`
    /// on primitive elements, and `n` plus the comparisons on others.
    ///
    /// The searches of a list (`contains`, `index_of`, `any`, `all`, `find`,
    /// `position`), `count` and `sum` copy nothing. They cost 1 fuel for
    /// each element that they look at, and a search stops at the first
    /// element that decides.
    /// Not charged: bytes and elements that are only read or moved in place
    /// (`==` on strings, `len`, `find` on a string, `reverse`, `insert`, `remove`).
    pub fn set_fuel(&mut self, fuel: Option<u64>) {
        self.fuel = fuel;
        self.full_tank = fuel;
    }

    /// Remaining fuel, or `None` if unmetered. Exact after a successful
    /// call and after exhaustion (0); a call that ends in some *other*
    /// fault leaves its final straight-line run uncharged.
    pub fn fuel(&self) -> Option<u64> {
        self.fuel
    }

    /// Load (or find the cached copy of) a compiled unit.
    ///
    /// Fails when this `Vm` does not have the host registrations that the
    /// unit was compiled against, at the same places: host calls are
    /// indices, and here they would name other functions. Registrations
    /// that this `Vm` has after those do no harm.
    pub fn load(&mut self, unit: &CompiledUnit) -> Result<usize, RuntimeError> {
        if let Some(&idx) = self.unit_ids.get(&unit.id) {
            return Ok(idx);
        }
        if !self.registry.extends(&unit.registry) {
            return Err(self.fault(
                "the unit was compiled against a context with other host registrations \
                 than the context of this Vm",
            ));
        }
        let consts = unit.consts.iter().map(Value::from_const).collect();
        let idx = self.units.len();
        self.units.push(UnitState {
            unit: unit.clone(),
            consts,
        });
        self.unit_ids.insert(unit.id, idx);
        Ok(idx)
    }

    /// Call a function by proto index with already-converted values. The
    /// typed wrappers live in the `jarrah` umbrella crate.
    pub fn call_proto(
        &mut self,
        unit: &CompiledUnit,
        proto: u32,
        args: Vec<Value>,
    ) -> Result<Value, RuntimeError> {
        let unit_idx = self.load(unit)?;
        for arg in &args {
            self.track(arg)?;
        }
        let entry_depth = self.frames.len();
        self.push_frame(unit_idx, proto, usize::MAX, None, Args::Values(&args))?;
        let result = self.execute(entry_depth);
        if result.is_err() {
            self.unwind(entry_depth);
        }
        result
    }

    /// Call a function by exported name (signature checking happens in the
    /// `jarrah` umbrella crate at the typed boundary).
    pub fn call_name(
        &mut self,
        unit: &CompiledUnit,
        name: &str,
        args: Vec<Value>,
    ) -> Result<Value, RuntimeError> {
        let Some(&(proto, _)) = unit.exports.get(name) else {
            let message = if unit.generic_fns.iter().any(|f| f == name) {
                format!(
                    "`{name}` is generic; the host cannot call generic script functions \
                     — wrap it in a monomorphic script fn"
                )
            } else {
                format!("no function named `{name}` in the compiled script")
            };
            return Err(RuntimeError {
                message,
                span: None,
                trace: vec![],
                exit_code: None,
            });
        };
        self.call_proto(unit, proto, args)
    }

    fn stack_top(&self) -> usize {
        match self.frames.last() {
            Some(f) => {
                let n_regs = self.units[self.cur_unit].unit.protos[f.proto as usize].n_regs;
                f.base + n_regs as usize
            }
            None => 0,
        }
    }

    /// Drop the frames above `depth`, left behind by a fault.
    fn unwind(&mut self, depth: usize) {
        while self.frames.len() > depth {
            let f = self.frames.pop().unwrap();
            self.stack.truncate(f.base);
        }
        if let Some(f) = self.frames.last() {
            self.cur_unit = f.unit as usize;
        }
    }

    /// Index of the unit with this id, for a value that carries one. The
    /// running unit is nearly always the answer, so it is tried first.
    pub(crate) fn unit_index(&self, id: u64) -> Result<usize, RuntimeError> {
        if self
            .units
            .get(self.cur_unit)
            .is_some_and(|u| u.unit.id == id)
        {
            return Ok(self.cur_unit);
        }
        self.unit_ids.get(&id).copied().ok_or_else(|| {
            self.fault("a function or `dyn` value comes from a unit that this Vm has not loaded")
        })
    }

    /// Push a frame for a closure, in the unit that made it.
    fn push_closure(
        &mut self,
        c: Rc<Closure>,
        ret_slot: usize,
        args: Args<'_>,
    ) -> Result<(), RuntimeError> {
        let unit = self.unit_index(c.unit)?;
        self.push_frame(unit, c.proto, ret_slot, Some(c), args)
    }

    /// Push a call frame for `proto` of `unit` (an index into
    /// [`Vm::units`]) on top of the register stack, with `args` copied into
    /// its leading registers. The one place a script frame comes into
    /// existence, so the one place the recursion guard has to be checked.
    fn push_frame(
        &mut self,
        unit: usize,
        proto: u32,
        ret_slot: usize,
        closure: Option<Rc<Closure>>,
        args: Args<'_>,
    ) -> Result<(), RuntimeError> {
        if self.frames.len() >= self.depth_limit {
            return Err(self.fault(STACK_OVERFLOW));
        }
        let base = self.stack_top();
        let n_regs = self.units[unit].unit.protos[proto as usize].n_regs as usize;
        // A proto always has registers for its own parameters, so the max
        // only bites if a caller passes more arguments than the callee
        // declares — impossible from checked bytecode and rejected at the
        // typed host boundary, but it costs one comparison to write the
        // args somewhere addressable rather than off the end of the stack.
        let needed = base + n_regs.max(args.len());
        if self.stack.len() < needed {
            if needed > self.stack.capacity() {
                self.check_room((needed - self.stack.capacity()) * memory::VALUE_BYTES)?;
            }
            self.stack.resize(needed, Value::Unit);
        }
        match args {
            Args::Values(vs) => {
                for (i, a) in vs.iter().enumerate() {
                    self.stack[base + i] = a.clone();
                }
            }
            Args::Stack { at, n } => {
                for i in 0..n {
                    copy_register(&mut self.stack, base + i, at + i);
                }
            }
        }
        self.cur_unit = unit;
        self.frames.push(Frame {
            unit: unit as u32,
            proto,
            base,
            pc: 0,
            ret_slot,
            closure,
        });
        Ok(())
    }

    /// Call a function value from inside a builtin (map/filter/custom
    /// impls): runs a nested dispatch loop until the frame returns.
    pub(crate) fn call_function(
        &mut self,
        f: &Value,
        args: Vec<Value>,
    ) -> Result<Value, RuntimeError> {
        match f {
            Value::Closure(c) => {
                let unit = self.unit_index(c.unit)?;
                self.execute_nested(unit, c.proto, Some(c.clone()), &args)
            }
            other => Err(self.fault(format!("cannot call a {} value", other.kind_name()))),
        }
    }

    /// Host→script re-entry (`HostCtx::call_value`): run a script
    /// function value from inside a running host function. Unlike
    /// `call_function`, frames are unwound on `Err` — the host may catch
    /// the error and continue, so no stale frames can be left behind.
    fn reenter(&mut self, f: &Value, args: Vec<Value>) -> Result<Value, RuntimeError> {
        // `execute_nested` has the same limit. The check here only gives the
        // fault a message that names the host function.
        if self.nested_loops >= self.nested_limit {
            return Err(
                self.fault("host re-entry too deep (host function and script calling each other?)")
            );
        }
        for arg in &args {
            self.track(arg)?;
        }
        let entry_depth = self.frames.len();
        let result = self.call_function(f, args);
        if result.is_err() {
            self.unwind(entry_depth);
        }
        result
    }

    /// Call a custom operator impl from a structural walk that is at level
    /// `depth`. The walks that the impl starts continue from there: all the
    /// live walks together stay within
    /// [`MAX_VALUE_DEPTH`](jarrah_core::value::MAX_VALUE_DEPTH) levels, and
    /// so within the native stack.
    pub(crate) fn call_proto_nested(
        &mut self,
        unit: usize,
        proto: u32,
        args: Vec<Value>,
        depth: usize,
    ) -> Result<Value, RuntimeError> {
        let outer = std::mem::replace(&mut self.walk_depth, depth + 1);
        let _walk = ReservedLevels::new((depth + 1 - outer) * WALK_LEVELS);
        let result = self.execute_nested(unit, proto, None, &args);
        self.walk_depth = outer;
        result
    }

    /// Run a script function in a dispatch loop inside the running one. Each
    /// such loop holds native stack, so this is the one place that starts
    /// one, and the one place that counts them.
    fn execute_nested(
        &mut self,
        unit: usize,
        proto: u32,
        closure: Option<Rc<Closure>>,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        if self.nested_loops >= self.nested_limit {
            return Err(self.fault(STACK_OVERFLOW));
        }
        let entry_depth = self.frames.len();
        self.push_frame(unit, proto, usize::MAX, closure, Args::Values(args))?;
        self.nested_loops += 1;
        let _loop = ReservedLevels::new(NESTED_LOOP_LEVELS);
        let result = self.execute(entry_depth);
        self.nested_loops -= 1;
        result
    }

    /// Charge one fuel for a structural-op node visit (eq/cmp/clone/
    /// display). These builtins walk arbitrarily large value graphs in a
    /// single dispatched instruction, so without this a huge (or DAG-
    /// shaped) comparison would run unmetered and unkillable. Draws from
    /// `self.fuel` directly — sound because a builtin is only ever reached
    /// through [`Transfer::transfer_native`], which lends `self.fuel` the
    /// dispatch loop's tank for the duration of the call.
    pub(crate) fn charge_structural(&mut self) -> Result<(), RuntimeError> {
        self.charge_fuel(1)
    }

    /// Charge `n` fuel from inside a builtin: 1 for each byte or element
    /// that it copies. Call it before the copy, so that a script without
    /// the fuel does not get the copy either. It draws from `self.fuel`
    /// directly, as [`Vm::charge_structural`] does.
    pub(crate) fn charge_fuel(&mut self, n: usize) -> Result<(), RuntimeError> {
        if let Some(tank) = self.fuel {
            let Some(rest) = tank.checked_sub(n as u64) else {
                self.fuel = Some(0);
                return Err(self.fault("fuel exhausted"));
            };
            self.fuel = Some(rest);
        }
        Ok(())
    }

    /// The fault for a value of another kind than the checked bytecode
    /// promises. Out of line, so that the many places that can raise it do
    /// not each add to the native frame of the dispatch loop.
    #[cold]
    #[inline(never)]
    pub(crate) fn type_confusion<T>(
        &self,
        expected: &str,
        found: &Value,
    ) -> Result<T, RuntimeError> {
        Err(self.fault(type_confusion_message(expected, found)))
    }

    /// Like [`Vm::type_confusion`], for an operation on the wrong kind.
    #[cold]
    #[inline(never)]
    fn confused_op<T>(&self, op: &str, found: &Value) -> Result<T, RuntimeError> {
        Err(self.fault(confused_op_message(op, found)))
    }

    pub(crate) fn fault(&self, message: impl Into<String>) -> RuntimeError {
        // The host renders spans with the source map of the unit it called,
        // so a frame of another unit gets no span rather than a wrong one.
        let entry_unit = self.frames.first().map(|f| f.unit);
        let trace: Vec<TraceFrame> = self
            .frames
            .iter()
            .rev()
            .map(|f| {
                let proto = &self.units[f.unit as usize].unit.protos[f.proto as usize];
                TraceFrame {
                    function: proto.name.clone(),
                    span: proto
                        .spans
                        .get(f.pc.saturating_sub(1))
                        .copied()
                        .filter(|_| Some(f.unit) == entry_unit),
                }
            })
            .collect();
        let span = trace.first().and_then(|t| t.span);
        RuntimeError {
            message: message.into(),
            span,
            trace,
            exit_code: None,
        }
    }

    /// Defs of the current unit, falling back to the registry's when none
    /// is loaded. Total, so structural ops are safe on a fresh `Vm`.
    pub(crate) fn unit_defs(&self) -> &jarrah_core::defs::DefTable {
        self.defs_of(self.cur_unit)
    }

    /// Like [`Vm::unit_defs`], for the unit with this index.
    pub(crate) fn defs_of(&self, unit: usize) -> &jarrah_core::defs::DefTable {
        match self.units.get(unit) {
            Some(u) => &u.unit.defs,
            None => &self.base_defs,
        }
    }

    /// Custom operator impls of the current unit; empty when none is
    /// loaded (a unit-less VM has no script `impl`s by construction).
    pub(crate) fn unit_impls(&self) -> &jarrah_core::bytecode::ImplMaps {
        self.impls_of(self.cur_unit)
    }

    /// Like [`Vm::unit_impls`], for the unit with this index.
    pub(crate) fn impls_of(&self, unit: usize) -> &jarrah_core::bytecode::ImplMaps {
        match self.units.get(unit) {
            Some(u) => &u.unit.impls,
            None => &self.no_impls,
        }
    }

    // --------------------------------------------------------- dispatch

    fn execute(&mut self, entry_depth: usize) -> Result<Value, RuntimeError> {
        // Monomorphized dispatch: the unmetered loop carries no fuel
        // bookkeeping at all, and the metered loop charges in
        // straight-line blocks rather than per instruction (the benchmark
        // gate for this feature was ≤2% unmetered / ≤5% metered; a
        // per-instruction check blew both). Both are [`Transfer`]'s
        // doing — see there for the accounting; the tank it carries is a
        // local the optimizer can hold in a register, so it is written
        // back to `self.fuel` here.
        match self.fuel {
            Some(tank) => {
                let mut transfer = Transfer::<true>::new(self, tank);
                let result = self.execute_impl(entry_depth, &mut transfer);
                self.fuel = Some(transfer.fuel);
                result
            }
            None => {
                let mut transfer = Transfer::<false>::new(self, 0);
                self.execute_impl(entry_depth, &mut transfer)
            }
        }
    }

    /// Run instructions of the topmost frame that need only its code, its
    /// constants and its registers, until one that needs more.
    ///
    /// The code, the pc and the registers stay in locals here, so that they
    /// are looked up one time and not for each instruction. The borrows
    /// make sure that they stay valid: nothing in this loop can push a
    /// frame or grow the stack. The frame gets its pc back at the one exit,
    /// so a fault raised after it has the right span. Nothing calls back
    /// into the VM from here, so this native frame is never held by a nested
    /// loop.
    fn run_registers<const METERED: bool>(&mut self, transfer: &mut Transfer<METERED>) -> Stop {
        #[cfg(test)]
        {
            self.frame_loads += 1;
        }
        let unit = &self.units[self.cur_unit];
        let frame = self.frames.last_mut().unwrap();
        let proto = &unit.unit.protos[frame.proto as usize];
        let code = proto.code.as_slice();
        let regs = &mut self.stack[frame.base..frame.base + proto.n_regs as usize];
        let mut pc = frame.pc;

        let stop = 'run: loop {
            macro_rules! reg {
                ($r:expr) => {
                    regs[$r as usize]
                };
            }
            macro_rules! ok {
                ($result:expr) => {
                    match $result {
                        Ok(v) => v,
                        Err(stop) => break 'run stop,
                    }
                };
            }
            macro_rules! operand {
                ($r:expr, $variant:ident, $what:literal) => {
                    match &reg!($r) {
                        Value::$variant(x) => x,
                        other => break 'run Stop::type_confusion($what, other),
                    }
                };
            }
            macro_rules! set {
                ($dst:expr, $variant:ident, $v:expr) => {
                    set_primitive!(&mut reg!($dst), $variant, $v)
                };
            }
            // `dst = $wrap(a op b)` on two operands of one kind.
            macro_rules! binary {
                ($dst:expr, $a:expr, $b:expr, $variant:ident, $what:literal,
                 $wrap:ident, |$x:ident, $y:ident| $result:expr) => {{
                    let $x = operand!($a, $variant, $what);
                    let $y = operand!($b, $variant, $what);
                    let v = $result;
                    set!($dst, $wrap, v);
                }};
            }
            macro_rules! jump {
                ($off:expr) => {
                    match transfer.jump(pc, $off) {
                        Some(target) => pc = target,
                        None => break 'run Stop::Exhausted,
                    }
                };
            }

            // Past the end of the code a function returns unit.
            let instr = code.get(pc).copied().unwrap_or(Instr::RetUnit);
            // The one pc movement that is not a transfer, and the unit that
            // the length of a block is measured in.
            pc += 1;

            match instr {
                Instr::Nop => {}
                Instr::LoadConst { dst, k } => {
                    copy_value(&mut reg!(dst), &unit.consts[k as usize]);
                }
                Instr::LoadUnit { dst } => reg!(dst) = Value::Unit,
                Instr::LoadBool { dst, v } => set!(dst, Bool, v),
                Instr::LoadInt { dst, v } => set!(dst, Int, v as i64),
                Instr::Move { dst, src } => copy_register(regs, dst as usize, src as usize),

                Instr::AddI { dst, a, b } => {
                    binary!(dst, a, b, Int, "int", Int, |x, y| x.wrapping_add(*y));
                }
                Instr::SubI { dst, a, b } => {
                    binary!(dst, a, b, Int, "int", Int, |x, y| x.wrapping_sub(*y));
                }
                Instr::MulI { dst, a, b } => {
                    binary!(dst, a, b, Int, "int", Int, |x, y| x.wrapping_mul(*y));
                }
                Instr::DivI { dst, a, b } => {
                    if *operand!(b, Int, "int") == 0 {
                        break 'run Stop::Fault("division by zero".into());
                    }
                    binary!(dst, a, b, Int, "int", Int, |x, y| x.wrapping_div(*y));
                }
                Instr::RemI { dst, a, b } => {
                    if *operand!(b, Int, "int") == 0 {
                        break 'run Stop::Fault("remainder by zero".into());
                    }
                    binary!(dst, a, b, Int, "int", Int, |x, y| x.wrapping_rem(*y));
                }
                Instr::NegI { dst, src } => {
                    let v = operand!(src, Int, "int").wrapping_neg();
                    set!(dst, Int, v);
                }

                Instr::AddF { dst, a, b } => {
                    binary!(dst, a, b, Float, "float", Float, |x, y| x + y);
                }
                Instr::SubF { dst, a, b } => {
                    binary!(dst, a, b, Float, "float", Float, |x, y| x - y);
                }
                Instr::MulF { dst, a, b } => {
                    binary!(dst, a, b, Float, "float", Float, |x, y| x * y);
                }
                Instr::DivF { dst, a, b } => {
                    binary!(dst, a, b, Float, "float", Float, |x, y| x / y);
                }
                Instr::RemF { dst, a, b } => {
                    binary!(dst, a, b, Float, "float", Float, |x, y| x % y);
                }
                Instr::NegF { dst, src } => {
                    let v = -*operand!(src, Float, "float");
                    set!(dst, Float, v);
                }

                Instr::Not { dst, src } => {
                    let v = !*operand!(src, Bool, "bool");
                    set!(dst, Bool, v);
                }

                Instr::EqI { dst, a, b } => {
                    binary!(dst, a, b, Int, "int", Bool, |x, y| x == y);
                }
                Instr::EqF { dst, a, b } => {
                    binary!(dst, a, b, Float, "float", Bool, |x, y| x == y);
                }
                Instr::EqBool { dst, a, b } => {
                    binary!(dst, a, b, Bool, "bool", Bool, |x, y| x == y);
                }
                Instr::EqChar { dst, a, b } => {
                    binary!(dst, a, b, Char, "char", Bool, |x, y| x == y);
                }
                Instr::EqStr { dst, a, b } => {
                    binary!(dst, a, b, Str, "string", Bool, |x, y| x == y);
                }
                Instr::LtI { dst, a, b } => {
                    binary!(dst, a, b, Int, "int", Bool, |x, y| x < y);
                }
                Instr::LeI { dst, a, b } => {
                    binary!(dst, a, b, Int, "int", Bool, |x, y| x <= y);
                }
                Instr::LtF { dst, a, b } => {
                    binary!(dst, a, b, Float, "float", Bool, |x, y| x < y);
                }
                Instr::LeF { dst, a, b } => {
                    binary!(dst, a, b, Float, "float", Bool, |x, y| x <= y);
                }
                Instr::LtChar { dst, a, b } => {
                    binary!(dst, a, b, Char, "char", Bool, |x, y| x < y);
                }
                Instr::LeChar { dst, a, b } => {
                    binary!(dst, a, b, Char, "char", Bool, |x, y| x <= y);
                }
                Instr::LtStr { dst, a, b } => {
                    binary!(dst, a, b, Str, "string", Bool, |x, y| x < y);
                }
                Instr::LeStr { dst, a, b } => {
                    binary!(dst, a, b, Str, "string", Bool, |x, y| x <= y);
                }

                Instr::Jump { off } => jump!(off),
                Instr::JumpIfFalse { cond, off } => {
                    if !*operand!(cond, Bool, "bool") {
                        jump!(off);
                    }
                }
                Instr::JumpIfTrue { cond, off } => {
                    if *operand!(cond, Bool, "bool") {
                        jump!(off);
                    }
                }

                Instr::GetField { dst, obj, idx } => {
                    reg!(dst) = ok!(get_field(&reg!(obj), idx as usize));
                }
                Instr::SetField { obj, idx, src } => {
                    let v = reg!(src).clone();
                    ok!(set_field(&reg!(obj), idx as usize, v));
                }
                Instr::GetTag { dst, obj } => {
                    let tag = match &reg!(obj) {
                        Value::Enum(e) => e.tag as i64,
                        other => break 'run Stop::confused_op("tag read", other),
                    };
                    set!(dst, Int, tag);
                }
                Instr::ListIndexGet { dst, list, idx } => {
                    let i = *operand!(idx, Int, "int");
                    reg!(dst) = ok!(list_index_get(&reg!(list), i));
                }
                Instr::ListIndexSet { list, idx, src } => {
                    let i = *operand!(idx, Int, "int");
                    let v = reg!(src).clone();
                    ok!(list_index_set(&reg!(list), i, v));
                }

                Instr::CellGet { dst, cell } => {
                    let v = match &reg!(cell) {
                        Value::Cell(c) => c.borrow().clone(),
                        other => break 'run Stop::confused_op("cell read", other),
                    };
                    reg!(dst) = v;
                }
                Instr::CellSet { cell, src } => {
                    let v = reg!(src).clone();
                    match &reg!(cell) {
                        Value::Cell(c) => *c.borrow_mut() = v,
                        other => break 'run Stop::confused_op("cell write", other),
                    }
                }
                Instr::LoadCapture { dst, slot } => {
                    let Some(c) = &frame.closure else {
                        break 'run Stop::Fault("type confusion: capture outside closure".into());
                    };
                    reg!(dst) = Value::Cell(c.captures[slot as usize].clone());
                }

                Instr::Fault { code } => {
                    let msg = match code {
                        FaultCode::UnreachableMatch => {
                            "internal error: a match proven exhaustive fell through \
                             (this is a jarrah bug — please report it)"
                        }
                    };
                    break 'run Stop::Fault(msg.into());
                }

                // These move between frames, run native code, or allocate
                // and so consult the ledger of the memory limit. No `_` arm:
                // a new instruction has to be put in one of the two loops.
                Instr::ConcatStr { .. }
                | Instr::Call { .. }
                | Instr::CallValue { .. }
                | Instr::CallVirtual { .. }
                | Instr::Ret { .. }
                | Instr::RetUnit
                | Instr::NewStruct { .. }
                | Instr::NewEnum { .. }
                | Instr::NewList { .. }
                | Instr::NewMap { .. }
                | Instr::MapIndexGet { .. }
                | Instr::MapIndexSet { .. }
                | Instr::NewCell { .. }
                | Instr::MakeClosure { .. }
                | Instr::MakeDyn { .. } => break 'run Stop::Instr(instr),
            }
        };
        frame.pc = pc;
        stop
    }

    fn execute_impl<const METERED: bool>(
        &mut self,
        entry_depth: usize,
        transfer: &mut Transfer<METERED>,
    ) -> Result<Value, RuntimeError> {
        macro_rules! reg {
            ($base:expr, $r:expr) => {
                self.stack[$base + $r as usize]
            };
        }
        macro_rules! string {
            ($base:expr, $r:expr) => {
                match &reg!($base, $r) {
                    Value::Str(s) => s.clone(),
                    other => {
                        return self.type_confusion("string", other);
                    }
                }
            };
        }

        // No arm below touches the tank or restarts a block itself: every
        // move to another frame, every escape into native code that could
        // spend fuel of its own, and every copy whose size the script
        // decides goes through a `transfer.*` call. See [`Transfer`].
        loop {
            let instr = match self.run_registers(transfer) {
                Stop::Instr(instr) => instr,
                Stop::Fault(message) => return Err(self.fault(message)),
                Stop::Exhausted => return Err(self.fault("fuel exhausted")),
            };
            let base = self.frames.last().unwrap().base;

            match instr {
                Instr::ConcatStr { dst, a, b } => {
                    let (a, b) = (string!(base, a), string!(base, b));
                    let n = a.len() + b.len();
                    transfer.charge_copy(self, n)?;
                    self.check_room(n)?;
                    reg!(base, dst) = concat_str(&a, &b);
                    self.track_slot(base + dst as usize)?;
                }

                Instr::Call {
                    dst,
                    base: abase,
                    nargs,
                    target,
                } => {
                    let args_at = base + abase as usize;
                    match target {
                        CallTarget::Proto(p) => {
                            let ret_slot = base + dst as usize;
                            let args = Args::Stack {
                                at: args_at,
                                n: nargs as usize,
                            };
                            transfer.transfer_into(self, |vm| {
                                vm.push_frame(vm.cur_unit, p, ret_slot, None, args)
                            })?;
                        }
                        // A host function may re-enter the VM through
                        // HostCtx::call_value (script callbacks). Builtins
                        // re-enter a nested dispatch loop (map/filter/custom
                        // impls) and charge for the value graphs they walk.
                        // So both run with the tank lent to them.
                        CallTarget::Host(h) => {
                            let r = transfer
                                .transfer_native(self, |vm| vm.call_host(h, args_at, nargs))?;
                            reg!(base, dst) = r?;
                            self.track_slot(base + dst as usize)?;
                        }
                        CallTarget::Builtin(b) => {
                            let r = transfer
                                .transfer_native(self, |vm| vm.call_builtin(b, args_at, nargs))?;
                            reg!(base, dst) = r?;
                        }
                    }
                }
                Instr::CallValue {
                    dst,
                    f,
                    base: abase,
                    nargs,
                } => {
                    let callee = reg!(base, f).clone();
                    let ret_slot = base + dst as usize;
                    let args = Args::Stack {
                        at: base + abase as usize,
                        n: nargs as usize,
                    };
                    transfer.transfer_into(self, |vm| match callee {
                        Value::Closure(c) => vm.push_closure(c, ret_slot, args),
                        other => {
                            Err(vm.fault(format!("cannot call a {} value", other.kind_name())))
                        }
                    })?;
                }
                Instr::CallVirtual {
                    dst,
                    base: abase,
                    nargs,
                    slot,
                } => {
                    let args_at = base + abase as usize;
                    let ret_slot = base + dst as usize;
                    transfer.transfer_into(self, |vm| {
                        let recv = vm.stack[args_at].clone();
                        let Value::Dyn(d) = recv else {
                            return Err(vm.fault(format!(
                                "type confusion: dynamic dispatch on a {} value",
                                recv.kind_name()
                            )));
                        };
                        let unit = vm.unit_index(d.unit)?;
                        let targets = &vm.units[unit].unit.vtables[d.vtable as usize].targets;
                        let Some(&CallTarget::Proto(p)) = targets.get(slot as usize) else {
                            return Err(vm.fault("invalid vtable entry"));
                        };
                        // Unwrap the receiver for the concrete method.
                        vm.stack[args_at] = d.inner.clone();
                        vm.push_frame(
                            unit,
                            p,
                            ret_slot,
                            None,
                            Args::Stack {
                                at: args_at,
                                n: nargs as usize,
                            },
                        )
                    })?;
                }
                Instr::Ret { src } => {
                    let v = reg!(base, src).clone();
                    if let Some(v) = transfer.transfer_out(self, entry_depth, v)? {
                        return Ok(v);
                    }
                }
                Instr::RetUnit => {
                    if let Some(v) = transfer.transfer_out(self, entry_depth, Value::Unit)? {
                        return Ok(v);
                    }
                }

                Instr::NewStruct {
                    dst,
                    def,
                    base: abase,
                    n,
                } => {
                    let fields = self.window(base + abase as usize, n as usize);
                    reg!(base, dst) = Value::new_struct(jarrah_core::defs::DefId(def), fields);
                    self.track_slot(base + dst as usize)?;
                }
                Instr::NewEnum {
                    dst,
                    def,
                    tag,
                    base: abase,
                    n,
                } => {
                    let fields = self.window(base + abase as usize, n as usize);
                    reg!(base, dst) =
                        Value::new_enum(jarrah_core::defs::DefId(def), tag as u32, fields);
                    self.track_slot(base + dst as usize)?;
                }

                Instr::NewList {
                    dst,
                    base: abase,
                    n,
                } => {
                    let items = self.window(base + abase as usize, n as usize);
                    reg!(base, dst) = Value::new_list(items);
                    self.track_slot(base + dst as usize)?;
                }
                Instr::NewMap {
                    dst,
                    base: abase,
                    n,
                } => {
                    let map = self.new_map(base + abase as usize, n as usize)?;
                    reg!(base, dst) = map;
                    self.track_slot(base + dst as usize)?;
                }
                Instr::MapIndexGet { dst, map, key } => {
                    let v = self.map_index_get(&reg!(base, map), &reg!(base, key))?;
                    reg!(base, dst) = v;
                }
                Instr::MapIndexSet { map, key, src } => {
                    let v = reg!(base, src).clone();
                    self.map_index_set(&reg!(base, map), &reg!(base, key), v)?;
                    self.track_growth(base + map as usize)?;
                }

                Instr::NewCell { dst, src } => {
                    let v = reg!(base, src).clone();
                    reg!(base, dst) = Value::Cell(Rc::new(Contents::new(v)));
                    self.track_slot(base + dst as usize)?;
                }
                Instr::MakeClosure { dst, proto } => {
                    let closure = self.make_closure(base, proto)?;
                    reg!(base, dst) = closure;
                    self.track_slot(base + dst as usize)?;
                }
                Instr::MakeDyn { dst, src, vt } => {
                    let inner = reg!(base, src).clone();
                    reg!(base, dst) = Value::Dyn(Rc::new(DynObj {
                        unit: self.units[self.cur_unit].unit.id,
                        vtable: vt,
                        inner,
                    }));
                    self.track_slot(base + dst as usize)?;
                }

                _ => unreachable!("`run_registers` executes {instr:?}"),
            }
        }
    }

    // ----------------------------------------------- instruction bodies
    //
    // The larger arms of the dispatch loop. Without optimization each local
    // and each temporary of an arm has its own place in the native frame of
    // `execute_impl`, and a nested loop holds that frame for each level. As
    // methods they use native stack only while they run.

    fn call_host(&mut self, h: u32, args_at: usize, nargs: u16) -> Result<Value, RuntimeError> {
        let args = self.window(args_at, nargs as usize);
        let imp = self.host_fns[h as usize].clone();
        let mut ctx = VmHostCtx { vm: self };
        let result = imp.call(&mut ctx, args);
        self.refill();
        result.map_err(|e| self.host_fault(e))
    }

    /// A host function has returned: fill the tank again if the hook says so
    /// ([`VmConfig::refuel`]). It works on `self.fuel`, which
    /// [`Transfer::transfer_native`] lends for the call, so each dispatch
    /// loop below this one gets the new amount when it takes its tank back.
    /// Out of line, so that it adds nothing to the dispatch loop.
    #[inline(never)]
    fn refill(&mut self) {
        if self.fuel.is_some()
            && let Some(hook) = &mut self.refuel
            && hook()
        {
            self.fuel = self.full_tank;
        }
    }

    /// Copy `n` values from the register stack, from absolute index `at`.
    fn window(&self, at: usize, n: usize) -> Vec<Value> {
        self.stack[at..at + n].to_vec()
    }

    fn new_map(&self, at: usize, n: usize) -> Result<Value, RuntimeError> {
        let mut map = std::collections::BTreeMap::new();
        for i in 0..n {
            let key = self.as_key(&self.stack[at + i * 2])?;
            map.insert(key, self.stack[at + i * 2 + 1].clone());
        }
        Ok(Value::new_map(map))
    }

    fn map_index_get(&self, map: &Value, k: &Value) -> Result<Value, RuntimeError> {
        let key = self.as_key(k)?;
        let v = match map {
            Value::Map(entries) => entries.borrow().get(&key).cloned(),
            other => return self.confused_op("map index", other),
        };
        v.ok_or_else(|| {
            let ks = k.display(&self.units[self.cur_unit].unit.defs);
            self.fault(format!("missing map key: {ks} (use .get() for an Option)"))
        })
    }

    fn map_index_set(&self, map: &Value, k: &Value, v: Value) -> Result<(), RuntimeError> {
        let key = self.as_key(k)?;
        match map {
            Value::Map(entries) => {
                entries.borrow_mut().insert(key, v);
                Ok(())
            }
            other => self.confused_op("map index", other),
        }
    }

    fn make_closure(&self, base: usize, proto: u32) -> Result<Value, RuntimeError> {
        use jarrah_core::bytecode::CaptureSrc;
        let unit = &self.units[self.cur_unit].unit;
        let cap_srcs = &unit.protos[proto as usize].captures;
        let mut captures = Vec::with_capacity(cap_srcs.len());
        for src in cap_srcs {
            match *src {
                CaptureSrc::Reg(r) => match &self.stack[base + r as usize] {
                    Value::Cell(c) => captures.push(c.clone()),
                    other => {
                        return Err(self.fault(format!(
                            "type confusion: capture of non-cell {}",
                            other.kind_name()
                        )));
                    }
                },
                CaptureSrc::Capture(i) => match &self.frames.last().unwrap().closure {
                    Some(c) => captures.push(c.captures[i as usize].clone()),
                    None => return Err(self.fault("type confusion: capture outside closure")),
                },
            }
        }
        Ok(Value::Closure(Rc::new(Closure {
            unit: unit.id,
            proto,
            captures,
        })))
    }

    fn host_fault(&self, e: HostError) -> RuntimeError {
        // A fault raised inside a script callback (HostCtx::call_value)
        // that the host function propagated: re-raise it with the
        // callback's own frames first, a <host function> marker, then
        // the outer script frames — one coherent trace across the
        // boundary.
        if let Some(inner) = e.fault {
            let mut f = *inner;
            f.trace.push(TraceFrame {
                function: "<host function>".into(),
                span: None,
            });
            f.trace.extend(self.fault("").trace);
            return f;
        }
        let mut f = self.fault(e.message);
        f.exit_code = e.exit_code;
        f.trace.insert(
            0,
            TraceFrame {
                function: "<host function>".into(),
                span: None,
            },
        );
        f
    }
}

/// Why [`Vm::run_registers`] stopped.
enum Stop {
    /// At an instruction that [`Vm::execute_impl`] executes. The pc of the
    /// frame is past it already.
    Instr(Instr),
    /// The last instruction faults with this message. The `Vm` adds the
    /// span and the trace.
    Fault(String),
    /// The tank does not cover the block that ends here.
    Exhausted,
}

impl Stop {
    /// [`Vm::type_confusion`], for the inner loop.
    #[cold]
    #[inline(never)]
    fn type_confusion(expected: &str, found: &Value) -> Stop {
        Stop::Fault(type_confusion_message(expected, found))
    }

    /// [`Vm::confused_op`], for the inner loop.
    #[cold]
    #[inline(never)]
    fn confused_op(op: &str, found: &Value) -> Stop {
        Stop::Fault(confused_op_message(op, found))
    }
}

fn type_confusion_message(expected: &str, found: &Value) -> String {
    format!(
        "type confusion: expected {expected}, found {}",
        found.kind_name()
    )
}

fn confused_op_message(op: &str, found: &Value) -> String {
    format!("type confusion: {op} on {}", found.kind_name())
}

/// Make `slot` own nothing. That is nearly always so already, and then this
/// is one test, where the drop of any [`Value`] is a call.
#[inline(always)]
fn release_register(slot: &mut Value) {
    #[cold]
    #[inline(never)]
    fn release(slot: &mut Value) {
        *slot = Value::Unit;
    }
    if !matches!(
        slot,
        Value::Unit | Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Char(_)
    ) {
        release(slot);
    }
}

/// `*dst = src.clone()`, where the common primitives skip the temporary; see
/// [`set_primitive`].
#[inline(always)]
fn copy_value(dst: &mut Value, src: &Value) {
    match src {
        Value::Int(n) => set_primitive!(dst, Int, *n),
        Value::Float(x) => set_primitive!(dst, Float, *x),
        Value::Bool(b) => set_primitive!(dst, Bool, *b),
        other => *dst = other.clone(),
    }
}

/// [`copy_value`] between two places of one register stack.
#[inline(always)]
fn copy_register(stack: &mut [Value], dst: usize, src: usize) {
    match stack[src] {
        Value::Int(n) => set_primitive!(&mut stack[dst], Int, n),
        Value::Float(x) => set_primitive!(&mut stack[dst], Float, x),
        Value::Bool(b) => set_primitive!(&mut stack[dst], Bool, b),
        ref other => stack[dst] = other.clone(),
    }
}

#[inline]
fn get_field(obj: &Value, idx: usize) -> Result<Value, Stop> {
    let v = match obj {
        Value::Struct(s) => s.fields.borrow().get(idx).cloned(),
        Value::Enum(e) => e.fields.borrow().get(idx).cloned(),
        other => return Err(Stop::confused_op("field access", other)),
    };
    v.ok_or_else(|| Stop::Fault("field index out of range".into()))
}

#[inline]
fn set_field(obj: &Value, idx: usize, v: Value) -> Result<(), Stop> {
    let fields = match obj {
        Value::Struct(s) => &s.fields,
        Value::Enum(e) => &e.fields,
        other => return Err(Stop::confused_op("field write", other)),
    };
    match fields.borrow_mut().get_mut(idx) {
        Some(slot) => {
            *slot = v;
            Ok(())
        }
        None => Err(Stop::Fault("field index out of range".into())),
    }
}

#[inline]
fn list_index_get(list: &Value, i: i64) -> Result<Value, Stop> {
    let Value::List(items) = list else {
        return Err(Stop::confused_op("list index", list));
    };
    let items = items.borrow();
    match usize::try_from(i).ok().and_then(|i| items.get(i)) {
        Some(v) => Ok(v.clone()),
        None => Err(Stop::Fault(format!(
            "list index {i} out of bounds (len {})",
            items.len()
        ))),
    }
}

#[inline]
fn list_index_set(list: &Value, i: i64, v: Value) -> Result<(), Stop> {
    let Value::List(items) = list else {
        return Err(Stop::confused_op("list index", list));
    };
    let mut items = items.borrow_mut();
    let len = items.len();
    match usize::try_from(i).ok().and_then(|i| items.get_mut(i)) {
        Some(slot) => {
            *slot = v;
            Ok(())
        }
        None => Err(Stop::Fault(format!(
            "list index {i} out of bounds (len {len})"
        ))),
    }
}

fn concat_str(a: &str, b: &str) -> Value {
    let mut s = String::with_capacity(a.len() + b.len());
    s.push_str(a);
    s.push_str(b);
    Value::Str(Rc::from(s.as_str()))
}

// ------------------------------------------------------- control transfer

/// Control transfer for one running dispatch loop: the only thing that
/// moves a `pc` other than past the instruction just fetched, and so the
/// only thing that charges fuel for the instructions it moved past.
/// [`jump`](Transfer::jump) works on the pc that [`Vm::run_registers`] keeps
/// in a local, the `transfer_*` methods on that of the topmost frame.
///
/// Fuel is 1 instruction = 1 fuel, exact (a string concatenation also pays
/// for the bytes it copies, see [`charge_copy`](Transfer::charge_copy)),
/// but *charged* a straight-line block at a time: `block_start` marks the pc where the current uncharged
/// run began, and each transfer pays for the run that ends at it before
/// starting the next one. Straight-line dispatch therefore carries no fuel
/// overhead at all, and unmetered dispatch (`METERED = false`, a separate
/// monomorphization) carries none of the bookkeeping either.
///
/// The visible consequence is the one [`Vm::set_fuel`] documents:
/// exhaustion surfaces at the charge point, so up to one basic block may
/// run past the budget — but never a host call, a script call or a loop
/// iteration, because each of those *is* a charge point. A fault other
/// than exhaustion abandons its block uncharged.
///
/// Three obligations used to sit on each dispatch arm that transferred
/// control, and each was a comment rather than a check: charge before
/// moving `pc`, restart the block at the right pc for that kind of
/// transfer, and lend the tank to anything that might re-enter the VM.
/// They live here now, so an arm cannot honour two of the three, and a new
/// control-transfer instruction gets them by construction.
///
/// Every method takes the `Vm` it is transferring within rather than
/// holding it: the dispatch loop runs as `&mut self` on the `Vm`, so a
/// `Transfer` that borrowed it could not be a local of that loop — which
/// is exactly what keeping the tank in a register requires.
struct Transfer<const METERED: bool> {
    /// The pc where the current uncharged straight-line run began.
    block_start: usize,
    /// The dispatch loop's fuel tank: a local mirror of [`Vm::fuel`] the
    /// optimizer can keep in a register. Meaningless when `!METERED`.
    fuel: u64,
}

impl<const METERED: bool> Transfer<METERED> {
    /// Begin accounting at the frame the loop starts in. Its pc is 0 —
    /// every entry into a dispatch loop pushes the frame it runs — but
    /// the block starts wherever the frame is, so that the accounting
    /// does not rest on it.
    fn new(vm: &Vm, fuel: u64) -> Transfer<METERED> {
        Transfer {
            block_start: vm.frames.last().unwrap().pc,
            fuel,
        }
    }

    /// Pay for the straight-line run that ends at `pc`. `false` when the
    /// tank does not cover it.
    #[inline(always)]
    fn pay(&mut self, pc: usize) -> bool {
        if METERED {
            let ran = (pc - self.block_start) as u64;
            let Some(rest) = self.fuel.checked_sub(ran) else {
                self.fuel = 0;
                return false;
            };
            self.fuel = rest;
        }
        true
    }

    /// [`pay`](Transfer::pay) up to the pc of the topmost frame, or fault.
    fn charge(&mut self, vm: &Vm) -> Result<(), RuntimeError> {
        if METERED && !self.pay(vm.frames.last().unwrap().pc) {
            return Err(vm.fault("fuel exhausted"));
        }
        Ok(())
    }

    /// Pay for `n` bytes that the current instruction is about to copy, on
    /// top of the instruction itself. The block goes on: this is not a
    /// transfer.
    fn charge_copy(&mut self, vm: &Vm, n: usize) -> Result<(), RuntimeError> {
        if METERED {
            let Some(rest) = self.fuel.checked_sub(n as u64) else {
                self.fuel = 0;
                return Err(vm.fault("fuel exhausted"));
            };
            self.fuel = rest;
        }
        Ok(())
    }

    /// Jump within the current frame: the new pc is `pc + off`, where `pc`
    /// has already been advanced past the jump. `None` when the tank does
    /// not cover the block that ends here.
    #[inline(always)]
    fn jump(&mut self, pc: usize, off: i32) -> Option<usize> {
        if !self.pay(pc) {
            return None;
        }
        let target = (pc as i64 + off as i64) as usize;
        self.block_start = target;
        Some(target)
    }

    /// Call into a new script frame. `push` does the pushing, plus any
    /// resolution that must happen after the caller's block is paid for —
    /// so a callee that cannot be resolved faults with the same fuel spent
    /// as one that can.
    fn transfer_into(
        &mut self,
        vm: &mut Vm,
        push: impl FnOnce(&mut Vm) -> Result<(), RuntimeError>,
    ) -> Result<(), RuntimeError> {
        self.charge(vm)?;
        push(vm)?;
        // The callee starts at the top of its own code.
        self.block_start = 0;
        Ok(())
    }

    /// Return `v` from the current frame. `Ok(None)` means the caller's
    /// frame took the value and dispatch continues there; `Ok(Some(v))`
    /// means the frame that returned was this loop's entry frame, so the
    /// loop is done.
    fn transfer_out(
        &mut self,
        vm: &mut Vm,
        entry_depth: usize,
        v: Value,
    ) -> Result<Option<Value>, RuntimeError> {
        self.charge(vm)?;
        let frame = vm.frames.pop().unwrap();
        vm.stack.truncate(frame.base);
        if let Some(caller) = vm.frames.last() {
            // Also for the native code that a nested loop returns to: it
            // runs on behalf of the caller's unit.
            vm.cur_unit = caller.unit as usize;
        }
        if vm.frames.len() == entry_depth {
            return Ok(Some(v));
        }
        // The caller resumes mid-block, at the instruction after its call.
        self.block_start = vm.frames.last().unwrap().pc;
        vm.stack[frame.ret_slot] = v;
        Ok(None)
    }

    /// Leave the dispatch loop for native code — a host function or a
    /// builtin — and come back. The pc does not move, but the block ends
    /// here all the same: the callee may spend fuel of its own, either by
    /// re-entering a nested `execute` (script callbacks, `map`/`filter`,
    /// custom operator impls) or through [`Vm::charge_structural`]. Both
    /// draw from `Vm::fuel`, so the tank is lent across the call and taken
    /// back afterwards — on the error path too, since a host may catch a
    /// callback's fault and run on.
    fn transfer_native<R>(
        &mut self,
        vm: &mut Vm,
        call: impl FnOnce(&mut Vm) -> R,
    ) -> Result<R, RuntimeError> {
        self.charge(vm)?;
        self.block_start = vm.frames.last().unwrap().pc;
        if METERED {
            vm.fuel = Some(self.fuel);
        }
        let result = call(vm);
        if METERED {
            self.fuel = vm.fuel.unwrap_or(0);
        }
        Ok(result)
    }
}

/// `HostCtx` implementation handed to host functions while they run.
struct VmHostCtx<'a> {
    vm: &'a mut Vm,
}

impl<'a> HostCtx for VmHostCtx<'a> {
    fn defs(&self) -> &jarrah_core::defs::DefTable {
        &self.vm.units[self.vm.cur_unit].unit.defs
    }

    fn display_value(&self, v: &Value) -> String {
        // Structural rendering (custom Display impls are not consulted at
        // the host boundary — documented limitation).
        v.display(self.defs())
    }

    fn call_value(&mut self, f: &Value, args: Vec<Value>) -> Result<Value, HostError> {
        self.vm.reenter(f, args).map_err(|e| HostError {
            message: e.message.clone(),
            exit_code: e.exit_code,
            fault: Some(Box::new(e)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dispatch loop looks up the code of a frame when it starts or
    /// resumes the frame, not for each instruction.
    #[test]
    fn a_loop_looks_up_its_frame_one_time() {
        let unit = jarrah_compiler::compile(
            "fn main() -> int {\n\
                 let total = 0\n\
                 let i = 1\n\
                 while i <= 1000 { total = total + i\n i = i + 1 }\n\
                 total\n\
             }",
            &Registry::new(),
        )
        .unwrap_or_else(|d| panic!("test script failed to compile: {d:?}"))
        .unit;
        for fuel in [None, Some(100_000)] {
            let mut vm = Vm::new(&Registry::new(), VmConfig::default());
            vm.set_fuel(fuel);
            let v = vm.call_name(&unit, "main", vec![]).unwrap();
            assert!(matches!(v, Value::Int(500_500)), "{v:?}");
            assert_eq!(vm.frame_loads, 1);
        }
    }

    /// A primitive that replaces a reference value releases it.
    #[test]
    fn a_primitive_releases_what_its_register_held() {
        let text: Rc<str> = Rc::from("text");
        let mut regs = vec![Value::Str(text.clone()), Value::Str(text.clone())];
        assert_eq!(Rc::strong_count(&text), 3);
        set_primitive!(&mut regs[0], Int, 7);
        assert!(matches!(regs[0], Value::Int(7)));
        assert_eq!(Rc::strong_count(&text), 2);
        copy_register(&mut regs, 1, 0);
        assert!(matches!(regs[1], Value::Int(7)));
        assert_eq!(Rc::strong_count(&text), 1);
    }
}
