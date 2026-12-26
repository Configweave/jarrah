//! The optional memory limit ([`VmConfig::memory_limit`]).
//!
//! With a limit, the VM keeps a **ledger**: one entry for each heap object
//! that the script made or was given, with its size in bytes. An entry does
//! not keep the object alive, so a value can be in the ledgers of two VMs.
//! When the sum passes the limit, a **sweep** drops the entries of dead
//! objects and measures the live ones again. If the sum is still too high,
//! the script faults.
//!
//! The ledger asks each object whether it is alive, rather than walking the
//! values that the script can reach. So it also counts what such a walk does
//! not find: cycles that nothing refers to any more, which reference counts
//! never release, and values that only native code holds, such as the
//! results that `map` has so far.
//!
//! Without a limit there is no ledger, and the cost is one test for each
//! allocation.
//!
//! [`VmConfig::memory_limit`]: crate::VmConfig::memory_limit

use std::collections::HashMap;
use std::rc::{Rc, Weak};

use wscript_core::contents::Contents;
use wscript_core::value::{Key, Value, WeakValue};

use crate::{RuntimeError, Vm};

/// Bytes of one register, list element or field.
pub(crate) const VALUE_BYTES: usize = size_of::<Value>();
/// Bytes counted for each object on top of its contents: the reference
/// counts, the header, and the entry of the ledger.
pub(crate) const OBJECT_BYTES: usize = 64;
/// Bytes counted for each entry of a map. The nodes of a `BTreeMap` are
/// about half full when the keys come in order.
pub(crate) const ENTRY_BYTES: usize = 2 * (size_of::<Key>() + VALUE_BYTES);

/// How the ledger refers to an object.
enum Handle {
    /// The bytes of a dead string stay allocated until the sweep, because
    /// they are in one allocation with the reference counts.
    Str(Weak<str>),
    Weak(WeakValue),
    Cell(Weak<Contents<Value>>),
}

impl Handle {
    /// The object, or `None` when nothing refers to it any more.
    fn live(&self) -> Option<Value> {
        match self {
            Handle::Str(s) => s.upgrade().map(Value::Str),
            Handle::Weak(w) => w.upgrade(),
            Handle::Cell(c) => c.upgrade().map(Value::Cell),
        }
    }
}

struct Entry {
    handle: Handle,
    bytes: usize,
}

pub(crate) struct Memory {
    limit: usize,
    /// Sum of `bytes` over `entries`, dead objects included.
    used: usize,
    /// The sum that starts the next sweep. It is the limit, or a little more
    /// when the last sweep found the script close to it: otherwise each small
    /// allocation there would start a sweep of its own.
    next_sweep: usize,
    /// Bytes that running builtins hold outside of any object: copies of
    /// receivers, and results that are not complete.
    held: usize,
    /// By address. An address cannot be used again while its entry exists,
    /// because the handle keeps the allocation (for a container only the
    /// header, for a string all of it).
    entries: HashMap<usize, Entry>,
}

impl Memory {
    pub(crate) fn new(limit: usize) -> Memory {
        Memory {
            limit,
            used: 0,
            next_sweep: limit,
            held: 0,
            entries: HashMap::new(),
        }
    }

    /// Whether `extra` bytes more than the ledger has are within the limit.
    fn admit(&mut self, extra: usize) -> bool {
        let extra = extra.saturating_add(self.held);
        if self.used.saturating_add(extra) <= self.next_sweep {
            return true;
        }
        self.sweep();
        let total = self.used.saturating_add(extra);
        self.next_sweep = self.limit;
        if total > self.limit {
            return false;
        }
        self.next_sweep = self.limit.max(total.saturating_add(self.limit / 16));
        true
    }

    fn sweep(&mut self) {
        let mut used = 0;
        self.entries.retain(|_, entry| {
            let Some(v) = entry.handle.live() else {
                return false;
            };
            entry.bytes = size_of_object(&v).unwrap_or(entry.bytes);
            used += entry.bytes;
            true
        });
        self.used = used;
    }

    /// Add `v` to the ledger. `false` when it is there already, or is not an
    /// object that the ledger counts.
    fn insert(&mut self, v: &Value) -> bool {
        let (address, handle) = match v {
            Value::Str(s) => (
                Rc::as_ptr(s) as *const u8 as usize,
                Handle::Str(Rc::downgrade(s)),
            ),
            Value::Cell(c) => (address(c), Handle::Cell(Rc::downgrade(c))),
            Value::List(x) => (address(x), Handle::Weak(WeakValue::List(Rc::downgrade(x)))),
            Value::Map(x) => (address(x), Handle::Weak(WeakValue::Map(Rc::downgrade(x)))),
            Value::Struct(x) => (
                address(x),
                Handle::Weak(WeakValue::Struct(Rc::downgrade(x))),
            ),
            Value::Enum(x) => (address(x), Handle::Weak(WeakValue::Enum(Rc::downgrade(x)))),
            Value::Closure(x) => (
                address(x),
                Handle::Weak(WeakValue::Closure(Rc::downgrade(x))),
            ),
            Value::Dyn(x) => (address(x), Handle::Weak(WeakValue::Dyn(Rc::downgrade(x)))),
            // Inline, or the host's own.
            Value::Unit
            | Value::Int(_)
            | Value::Float(_)
            | Value::Bool(_)
            | Value::Char(_)
            | Value::Opaque(_)
            | Value::WeakRef(_) => return false,
        };
        if self.entries.contains_key(&address) {
            return false;
        }
        let bytes = size_of_object(v).unwrap_or(OBJECT_BYTES);
        self.used = self.used.saturating_add(bytes);
        self.entries.insert(address, Entry { handle, bytes });
        true
    }

    /// Add `v` and each object that it refers to. The walk stops at objects
    /// that the ledger has, because what they refer to is in it as well. It
    /// keeps its own work list: a value of the host can be of any depth.
    fn insert_all(&mut self, v: &Value) {
        if !self.insert(v) {
            return;
        }
        let mut work = vec![v.clone()];
        while let Some(v) = work.pop() {
            for_each_child(&v, |child| {
                if self.insert(child) && !matches!(child, Value::Str(_)) {
                    work.push(child.clone());
                }
            });
        }
    }

    /// Measure a container again after it grew.
    fn grown(&mut self, v: &Value) {
        let address = match v {
            Value::List(x) => address(x),
            Value::Map(x) => address(x),
            _ => return,
        };
        match (self.entries.get_mut(&address), size_of_object(v)) {
            (Some(entry), Some(bytes)) => {
                self.used = (self.used - entry.bytes).saturating_add(bytes);
                entry.bytes = bytes;
            }
            (Some(_), None) => {}
            (None, _) => self.insert_all(v),
        }
    }
}

fn address<T>(rc: &Rc<T>) -> usize {
    Rc::as_ptr(rc) as usize
}

/// Bytes that `v` has on the heap, without the objects that it refers to.
/// `None` while a host function has it borrowed for writing.
fn size_of_object(v: &Value) -> Option<usize> {
    // Capacity rather than length: a list that was cleared keeps its buffer.
    let contents = match v {
        Value::Str(s) => s.len(),
        Value::List(x) => x.try_borrow().ok()?.capacity() * VALUE_BYTES,
        Value::Map(x) => x.try_borrow().ok()?.len() * ENTRY_BYTES,
        Value::Struct(x) => x.fields.try_borrow().ok()?.capacity() * VALUE_BYTES,
        Value::Enum(x) => x.fields.try_borrow().ok()?.capacity() * VALUE_BYTES,
        Value::Closure(x) => x.captures.capacity() * size_of::<usize>(),
        _ => 0,
    };
    Some(OBJECT_BYTES + contents)
}

fn for_each_child(v: &Value, mut f: impl FnMut(&Value)) {
    match v {
        Value::List(x) => {
            if let Ok(items) = x.try_borrow() {
                items.iter().for_each(f);
            }
        }
        Value::Map(x) => {
            if let Ok(entries) = x.try_borrow() {
                for (k, v) in entries.iter() {
                    f(&k.to_value());
                    f(v);
                }
            }
        }
        Value::Struct(x) => {
            if let Ok(fields) = x.fields.try_borrow() {
                fields.iter().for_each(f);
            }
        }
        Value::Enum(x) => {
            if let Ok(fields) = x.fields.try_borrow() {
                fields.iter().for_each(f);
            }
        }
        Value::Closure(x) => x.captures.iter().for_each(|c| f(&Value::Cell(c.clone()))),
        Value::Dyn(x) => f(&x.inner),
        Value::Cell(x) => {
            if let Ok(inner) = x.try_borrow() {
                f(&inner);
            }
        }
        _ => {}
    }
}

/// The VM's side of the limit. Each of these does nothing without one.
impl Vm {
    /// Fault unless `bytes` more fit. Called before a large allocation, so
    /// that one operation cannot go far past the limit.
    #[inline]
    pub(crate) fn check_room(&mut self, bytes: usize) -> Result<(), RuntimeError> {
        if self.memory.is_none() {
            return Ok(());
        }
        self.check_room_in_ledger(bytes)
    }

    /// Out of line, so that the dispatch loop has only the test above.
    #[cold]
    #[inline(never)]
    fn check_room_in_ledger(&mut self, bytes: usize) -> Result<(), RuntimeError> {
        let Some(memory) = &mut self.memory else {
            return Ok(());
        };
        let stack = self.stack.capacity() * VALUE_BYTES;
        if memory.admit(bytes.saturating_add(stack)) {
            return Ok(());
        }
        // The stack keeps the size of the deepest call so far.
        self.stack.shrink_to_fit();
        let stack = self.stack.capacity() * VALUE_BYTES;
        if memory.admit(bytes.saturating_add(stack)) {
            return Ok(());
        }
        Err(self.fault("memory limit exceeded"))
    }

    /// Count `bytes` that a builtin is about to allocate for itself, until
    /// the builtin returns.
    #[inline]
    pub(crate) fn hold(&mut self, bytes: usize) -> Result<(), RuntimeError> {
        self.check_room(bytes)?;
        if let Some(memory) = &mut self.memory {
            memory.held += bytes;
        }
        Ok(())
    }

    /// The bytes that running builtins hold; [`Vm::set_held`] goes back to
    /// them when a builtin is over.
    pub(crate) fn held(&self) -> usize {
        self.memory.as_ref().map_or(0, |m| m.held)
    }

    pub(crate) fn set_held(&mut self, held: usize) {
        if let Some(memory) = &mut self.memory {
            memory.held = held;
        }
    }

    /// Count a value that has come into being, with all that it refers to.
    pub(crate) fn track(&mut self, v: &Value) -> Result<(), RuntimeError> {
        let Some(memory) = &mut self.memory else {
            return Ok(());
        };
        memory.insert_all(v);
        self.check_room(0)
    }

    /// [`Vm::track`] for the value in the stack slot `at`.
    #[inline]
    pub(crate) fn track_slot(&mut self, at: usize) -> Result<(), RuntimeError> {
        if self.memory.is_none() {
            return Ok(());
        }
        self.track_slot_in_ledger(at)
    }

    #[cold]
    #[inline(never)]
    fn track_slot_in_ledger(&mut self, at: usize) -> Result<(), RuntimeError> {
        let v = self.stack[at].clone();
        self.track(&v)
    }

    /// Count what the container in the stack slot `at` has grown by.
    pub(crate) fn track_growth(&mut self, at: usize) -> Result<(), RuntimeError> {
        let Some(memory) = &mut self.memory else {
            return Ok(());
        };
        memory.grown(&self.stack[at]);
        self.check_room(0)
    }

    /// Fault unless the buffer that one more element needs fits: a full
    /// `Vec` doubles.
    pub(crate) fn check_push(&mut self, items: &Vec<Value>) -> Result<(), RuntimeError> {
        if items.len() == items.capacity() {
            self.check_room(items.capacity() * VALUE_BYTES)?;
        }
        Ok(())
    }
}
