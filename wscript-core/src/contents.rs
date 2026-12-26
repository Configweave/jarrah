//! What a reference-type value holds, and how it is released.
//!
//! Nothing limits how deep a script nests values, and the drop that Rust
//! derives recurses once per level. So each value that holds other values
//! releases them through [`release`]: it recurses to a fixed depth, and
//! past that it puts the contents on a work list, which the outermost
//! release empties.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::mem::{self, ManuallyDrop};
use std::ops::Deref;

use crate::value::{Key, Value};

/// How deep releases nest on the native stack before the work list takes
/// over. Ordinary data stays below it and never touches the list, and the
/// frames of this many levels fit in a small thread stack in debug builds.
const MAX_RELEASE_DEPTH: usize = 64;

struct Releases {
    /// How many calls of [`release`] are on this thread's stack.
    depth: Cell<usize>,
    /// Contents that were too deep to release where they were found.
    /// `ManuallyDrop`, because a thread-local without a destructor can
    /// still be used while the thread drops its other thread-locals, and
    /// a `Vm` can be one of those.
    pending: RefCell<ManuallyDrop<Vec<Box<dyn Any>>>>,
}

thread_local! {
    static RELEASES: Releases = const {
        Releases {
            depth: Cell::new(0),
            pending: RefCell::new(ManuallyDrop::new(Vec::new())),
        }
    };
}

/// Restores the depth, also when the destructor of a host value panics.
struct Nested<'a> {
    releases: &'a Releases,
    outer: usize,
}

impl Drop for Nested<'_> {
    #[inline]
    fn drop(&mut self) {
        self.releases.depth.set(self.outer);
    }
}

/// Empty `contents` without a native stack use that grows with the nesting.
#[inline]
pub(crate) fn release<T: Release>(contents: &mut T) {
    if contents.is_flat() {
        return;
    }
    RELEASES.with(|releases| {
        let outer = releases.depth.get();
        if outer >= MAX_RELEASE_DEPTH {
            defer(releases, Box::new(contents.take()));
            return;
        }
        releases.depth.set(outer + 1);
        let _nested = Nested { releases, outer };
        contents.clear();
        if outer == 0 && !releases.pending.borrow().is_empty() {
            release_pending(releases);
        }
    });
}

#[cold]
fn defer(releases: &Releases, contents: Box<dyn Any>) {
    releases.pending.borrow_mut().push(contents);
}

/// Empty the work list. Each entry can put new ones on it.
#[cold]
fn release_pending(releases: &Releases) {
    loop {
        // The borrow ends before the drop, which can need the list again.
        let next = releases.pending.borrow_mut().pop();
        match next {
            Some(contents) => drop(contents),
            None => break,
        }
    }
    // Nothing runs a destructor for the list, so give its buffer back here.
    drop(mem::take(&mut **releases.pending.borrow_mut()));
}

/// What a value holds and [`release`] can empty.
pub trait Release: 'static {
    /// Move the contents out, and leave a value that owns no other.
    fn take(&mut self) -> Self;

    /// Drop the contents where they are.
    fn clear(&mut self);

    /// Whether the contents are cheaply seen to own no other value that
    /// could nest. `false` is always correct.
    fn is_flat(&self) -> bool;
}

/// The longest list or map that [`Release::is_flat`] looks through. For a
/// longer one the cost of [`release`] is small next to that of its elements.
const MAX_FLAT_SCAN: usize = 8;

impl Release for Vec<Value> {
    #[inline]
    fn take(&mut self) -> Self {
        mem::take(self)
    }

    #[inline]
    fn clear(&mut self) {
        self.clear();
    }

    #[inline]
    fn is_flat(&self) -> bool {
        self.len() <= MAX_FLAT_SCAN && self.iter().all(Value::is_flat)
    }
}

impl Release for BTreeMap<Key, Value> {
    #[inline]
    fn take(&mut self) -> Self {
        mem::take(self)
    }

    #[inline]
    fn clear(&mut self) {
        self.clear();
    }

    #[inline]
    fn is_flat(&self) -> bool {
        self.len() <= MAX_FLAT_SCAN && self.values().all(Value::is_flat)
    }
}

impl Release for Value {
    #[inline]
    fn take(&mut self) -> Self {
        mem::replace(self, Value::Unit)
    }

    #[inline]
    fn clear(&mut self) {
        *self = Value::Unit;
    }

    #[inline]
    fn is_flat(&self) -> bool {
        matches!(
            self,
            Value::Unit
                | Value::Int(_)
                | Value::Float(_)
                | Value::Bool(_)
                | Value::Char(_)
                | Value::Str(_)
                | Value::WeakRef(_)
        )
    }
}

/// A host value, which can hold script values.
impl Release for Box<dyn Any> {
    fn take(&mut self) -> Self {
        mem::replace(self, Box::new(()))
    }

    fn clear(&mut self) {
        *self = Box::new(());
    }

    fn is_flat(&self) -> bool {
        false
    }
}

/// A `RefCell` whose contents can be nested to any depth and still be
/// dropped. It dereferences to the `RefCell`.
pub struct Contents<T: Release>(RefCell<T>);

impl<T: Release> Contents<T> {
    #[inline]
    pub fn new(contents: T) -> Self {
        Contents(RefCell::new(contents))
    }
}

impl<T: Release> Deref for Contents<T> {
    type Target = RefCell<T>;

    #[inline]
    fn deref(&self) -> &RefCell<T> {
        &self.0
    }
}

impl<T: Release> Drop for Contents<T> {
    // Out of line, because a copy inside the dispatch loop of the VM moves
    // its code and makes scripts slower.
    #[inline(never)]
    fn drop(&mut self) {
        release(self.0.get_mut());
    }
}

impl<T: Release + fmt::Debug> fmt::Debug for Contents<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::defs::DefId;
    use crate::value::{Closure, DynObj, OpaqueCell};

    const NODES: usize = 1_000_000;
    const DEF: DefId = DefId(0);

    fn opaque(value: impl Any) -> Value {
        Value::Opaque(Rc::new(OpaqueCell {
            def: DEF,
            cell: RefCell::new(Box::new(value)),
        }))
    }

    /// Nest `NODES` values with `wrap` around a probe, drop the outermost
    /// one, and check that the drop reached the probe.
    fn releases(wrap: impl Fn(Value) -> Value) {
        let probe = Rc::new(());
        let mut head = opaque(probe.clone());
        for _ in 0..NODES {
            head = wrap(head);
        }
        assert_eq!(Rc::strong_count(&probe), 2);
        drop(head);
        assert_eq!(Rc::strong_count(&probe), 1);
        RELEASES.with(|r| {
            assert_eq!(r.depth.get(), 0);
            assert_eq!(r.pending.borrow().capacity(), 0);
        });
    }

    #[test]
    fn deep_structs() {
        releases(|v| Value::new_struct(DEF, vec![v]));
    }

    #[test]
    fn deep_enums() {
        releases(|v| Value::new_enum(DEF, 0, vec![v]));
    }

    #[test]
    fn deep_lists() {
        releases(|v| Value::new_list(vec![v]));
    }

    #[test]
    fn deep_maps() {
        releases(|v| Value::new_map(BTreeMap::from([(Key::Int(0), v)])));
    }

    #[test]
    fn deep_cells() {
        releases(|v| Value::Cell(Rc::new(Contents::new(v))));
    }

    #[test]
    fn deep_closures() {
        releases(|v| {
            Value::Closure(Rc::new(Closure {
                unit: 0,
                proto: 0,
                captures: vec![Rc::new(Contents::new(v))],
            }))
        });
    }

    #[test]
    fn deep_trait_objects() {
        releases(|inner| {
            Value::Dyn(Rc::new(DynObj {
                unit: 0,
                vtable: 0,
                inner,
            }))
        });
    }

    #[test]
    fn deep_opaques() {
        releases(opaque);
    }

    /// A tree puts more than one entry on the list at a time.
    #[test]
    fn a_wide_and_deep_value() {
        let probe = Rc::new(());
        let mut head = Value::Unit;
        for _ in 0..10_000 {
            let side = Value::new_list(vec![opaque(probe.clone())]);
            head = Value::new_list(vec![side.clone(), head, side]);
        }
        drop(head);
        assert_eq!(Rc::strong_count(&probe), 1);
    }

    /// An alias keeps its part of a deep value.
    #[test]
    fn a_shared_tail_survives() {
        let tail = Value::new_list(vec![Value::Int(7)]);
        let mut head = tail.clone();
        for _ in 0..1_000 {
            head = Value::new_list(vec![head]);
        }
        drop(head);
        let Value::List(items) = &tail else {
            unreachable!()
        };
        assert_eq!(Rc::strong_count(items), 1);
        assert!(items.borrow()[0].same(&Value::Int(7)));
    }

    /// A thread can keep a value in a thread-local, which is dropped while
    /// the thread ends.
    #[test]
    fn a_deep_value_in_a_thread_local() {
        thread_local! {
            static KEPT: RefCell<Value> = const { RefCell::new(Value::Unit) };
        }
        struct Sender(std::sync::mpsc::Sender<()>);
        impl Drop for Sender {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut head = opaque(Sender(tx));
            for _ in 0..NODES {
                head = Value::new_list(vec![head]);
            }
            KEPT.with(|kept| *kept.borrow_mut() = head);
        })
        .join()
        .unwrap();
        assert_eq!(rx.try_recv(), Ok(()));
    }

    /// A panic in a host destructor leaves the thread able to release.
    #[test]
    fn a_panicking_destructor() {
        struct Bomb;
        impl Drop for Bomb {
            fn drop(&mut self) {
                panic!("bomb");
            }
        }
        let mut head = opaque(Bomb);
        for _ in 0..1_000 {
            head = Value::new_list(vec![head]);
        }
        let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(head)));
        assert!(dropped.is_err());
        releases(|v| Value::new_list(vec![v]));
    }
}
