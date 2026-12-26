//! Structural value operations: equality, ordering, deep clone, display.
//!
//! These descend values structurally; when they reach a struct/enum whose
//! type has a *custom* (non-derived) `Eq`/`Ord`/`Display` impl, they call
//! it through `CompiledUnit::impls`. Derived impls are pure structure.
//!
//! Two invariants govern every arm here:
//!
//! 1. **Depth is bounded.** Values are freely aliasable `Rc<RefCell<...>>`
//!    graphs, so scripts can build cyclic (or just very deep) data. Every
//!    recursive walk threads a depth counter and faults past
//!    [`MAX_VALUE_DEPTH`] — a trappable [`RuntimeError`], never a native
//!    stack overflow. The `Rc::ptr_eq` fast paths keep `x == x` true for
//!    cyclic values without recursing. A walk that a custom impl starts
//!    counts on from the walk that called the impl, so the bound holds for
//!    all of them together.
//!
//! 2. **No `RefCell` borrow is held across script re-entry.** `value_eq`,
//!    `value_cmp` and `fmt_value` can call custom impls, which run script
//!    code that may mutate the very collection being walked — so they use
//!    per-element access (borrow, clone one element, drop the borrow)
//!    instead of holding a borrow or snapshotting whole collections.
//!    `deep_clone` never runs script code (Clone is derive-only, PRD §3.8)
//!    and may hold shared borrows across its own recursion.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

use wscript_core::defs::{DefId, DefTable, VariantKind};
use wscript_core::value::{Key, MAX_VALUE_DEPTH, Value};

use crate::memory::{ENTRY_BYTES, OBJECT_BYTES, VALUE_BYTES};
use crate::{RuntimeError, Vm};

/// Shared fault message prefix for all depth-limit faults (asserted by
/// script tests).
const DEPTH_FAULT: &str = "value nesting too deep (cyclic value?)";

/// Clone one element pair out of two lists/field-vectors under a scoped
/// borrow. `Ok(None)` = both ended; `Err(())` = lengths diverged (a custom
/// impl mutated an operand mid-walk — callers treat that as unequal).
fn pair_at(
    x: &RefCell<Vec<Value>>,
    y: &RefCell<Vec<Value>>,
    i: usize,
) -> Result<Option<(Value, Value)>, ()> {
    let (xb, yb) = (x.borrow(), y.borrow());
    match (xb.get(i), yb.get(i)) {
        (Some(a), Some(b)) => Ok(Some((a.clone(), b.clone()))),
        (None, None) => Ok(None),
        _ => Err(()),
    }
}

impl Vm {
    pub(crate) fn value_eq(&mut self, a: &Value, b: &Value) -> Result<bool, RuntimeError> {
        self.value_eq_at(a, b, self.walk_depth)
    }

    fn value_eq_at(&mut self, a: &Value, b: &Value, depth: usize) -> Result<bool, RuntimeError> {
        if depth >= MAX_VALUE_DEPTH {
            return Err(self.fault(DEPTH_FAULT));
        }
        self.charge_structural()?;
        Ok(match (a, b) {
            (Value::Unit, Value::Unit) => true,
            (Value::Int(x), Value::Int(y)) => x == y,
            (Value::Float(x), Value::Float(y)) => x == y,
            (Value::Bool(x), Value::Bool(y)) => x == y,
            (Value::Char(x), Value::Char(y)) => x == y,
            (Value::Str(x), Value::Str(y)) => x == y,
            (Value::List(x), Value::List(y)) => {
                Rc::ptr_eq(x, y)
                    || (x.borrow().len() == y.borrow().len() && self.fields_eq(x, y, depth + 1)?)
            }
            (Value::Map(x), Value::Map(y)) => {
                if Rc::ptr_eq(x, y) {
                    return Ok(true);
                }
                if x.borrow().len() != y.borrow().len() {
                    return Ok(false);
                }
                // Keys are cheap (prims / Rc<str>); values are fetched one
                // at a time so no borrow is held across recursion.
                let keys: Vec<Key> = x.borrow().keys().cloned().collect();
                for k in &keys {
                    let pair = {
                        let (xb, yb) = (x.borrow(), y.borrow());
                        match (xb.get(k), yb.get(k)) {
                            (Some(xv), Some(yv)) => (xv.clone(), yv.clone()),
                            _ => return Ok(false),
                        }
                    };
                    if !self.value_eq_at(&pair.0, &pair.1, depth + 1)? {
                        return Ok(false);
                    }
                }
                true
            }
            (Value::Struct(x), Value::Struct(y)) => {
                if x.def != y.def {
                    return Ok(false);
                }
                if Rc::ptr_eq(x, y) {
                    return Ok(true);
                }
                if let Some(&proto) = self.unit_impls().eq.get(&x.def.0) {
                    return self.custom_eq(proto, a, b, depth);
                }
                return self.fields_eq(&x.fields, &y.fields, depth + 1);
            }
            (Value::Enum(x), Value::Enum(y)) => {
                if x.def != y.def || x.tag != y.tag {
                    return Ok(false);
                }
                if Rc::ptr_eq(x, y) {
                    return Ok(true);
                }
                if let Some(&proto) = self.unit_impls().eq.get(&x.def.0) {
                    return self.custom_eq(proto, a, b, depth);
                }
                return self.fields_eq(&x.fields, &y.fields, depth + 1);
            }
            (Value::Dyn(x), Value::Dyn(y)) => {
                let (ix, iy) = (x.inner.clone(), y.inner.clone());
                self.value_eq_at(&ix, &iy, depth + 1)?
            }
            (Value::Closure(x), Value::Closure(y)) => Rc::ptr_eq(x, y),
            (Value::Opaque(x), Value::Opaque(y)) => Rc::ptr_eq(x, y),
            _ => false,
        })
    }

    /// Pairwise equality of two lists or two sets of fields, whose elements
    /// are at level `depth`.
    fn fields_eq(
        &mut self,
        x: &RefCell<Vec<Value>>,
        y: &RefCell<Vec<Value>>,
        depth: usize,
    ) -> Result<bool, RuntimeError> {
        let mut i = 0;
        loop {
            let Ok(pair) = pair_at(x, y, i) else {
                return Ok(false);
            };
            let Some((xv, yv)) = pair else {
                return Ok(true);
            };
            if !self.value_eq_at(&xv, &yv, depth)? {
                return Ok(false);
            }
            i += 1;
        }
    }

    fn custom_eq(
        &mut self,
        proto: u32,
        a: &Value,
        b: &Value,
        depth: usize,
    ) -> Result<bool, RuntimeError> {
        let args = vec![a.clone(), b.clone()];
        match self.call_proto_nested(self.cur_unit, proto, args, depth)? {
            Value::Bool(b) => Ok(b),
            _ => Err(self.fault("custom Eq impl did not return bool")),
        }
    }

    /// Three-way comparison: -1 / 0 / 1.
    pub(crate) fn value_cmp(&mut self, a: &Value, b: &Value) -> Result<i64, RuntimeError> {
        self.value_cmp_at(a, b, self.walk_depth)
    }

    fn value_cmp_at(&mut self, a: &Value, b: &Value, depth: usize) -> Result<i64, RuntimeError> {
        if depth >= MAX_VALUE_DEPTH {
            return Err(self.fault(DEPTH_FAULT));
        }
        self.charge_structural()?;
        let ord = match (a, b) {
            (Value::Int(x), Value::Int(y)) => x.cmp(y),
            (Value::Float(x), Value::Float(y)) => x.total_cmp(y),
            (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
            (Value::Char(x), Value::Char(y)) => x.cmp(y),
            (Value::Str(x), Value::Str(y)) => x.cmp(y),
            (Value::Unit, Value::Unit) => Ordering::Equal,
            (Value::List(x), Value::List(y)) => {
                if Rc::ptr_eq(x, y) {
                    return Ok(0);
                }
                return self.fields_cmp(x, y, depth + 1);
            }
            (Value::Struct(x), Value::Struct(y)) if x.def == y.def => {
                if let Some(&proto) = self.unit_impls().cmp.get(&x.def.0) {
                    return self.custom_cmp(proto, a, b, depth);
                }
                // Derived path only: identity implies equality under a
                // total structural order (a custom impl must still run).
                if Rc::ptr_eq(x, y) {
                    return Ok(0);
                }
                return self.fields_cmp(&x.fields, &y.fields, depth + 1);
            }
            (Value::Enum(x), Value::Enum(y)) if x.def == y.def => {
                if let Some(&proto) = self.unit_impls().cmp.get(&x.def.0) {
                    return self.custom_cmp(proto, a, b, depth);
                }
                match x.tag.cmp(&y.tag) {
                    Ordering::Equal if Rc::ptr_eq(x, y) => Ordering::Equal,
                    Ordering::Equal => return self.fields_cmp(&x.fields, &y.fields, depth + 1),
                    other => other,
                }
            }
            _ => {
                return Err(self.fault(format!(
                    "cannot order {} and {}",
                    a.kind_name(),
                    b.kind_name()
                )));
            }
        };
        Ok(match ord {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        })
    }

    /// Lexicographic order of two lists or two sets of fields, whose
    /// elements are at level `depth`. The lengths are read again for each
    /// element, so a mutation in the middle of the comparison gives an
    /// unspecified result, never a panic.
    fn fields_cmp(
        &mut self,
        x: &RefCell<Vec<Value>>,
        y: &RefCell<Vec<Value>>,
        depth: usize,
    ) -> Result<i64, RuntimeError> {
        let mut i = 0;
        loop {
            let pair = {
                let (xb, yb) = (x.borrow(), y.borrow());
                match (xb.get(i), yb.get(i)) {
                    (Some(xv), Some(yv)) => (xv.clone(), yv.clone()),
                    (None, None) => return Ok(0),
                    (None, Some(_)) => return Ok(-1),
                    (Some(_), None) => return Ok(1),
                }
            };
            let c = self.value_cmp_at(&pair.0, &pair.1, depth)?;
            if c != 0 {
                return Ok(c);
            }
            i += 1;
        }
    }

    fn custom_cmp(
        &mut self,
        proto: u32,
        a: &Value,
        b: &Value,
        depth: usize,
    ) -> Result<i64, RuntimeError> {
        let args = vec![a.clone(), b.clone()];
        match self.call_proto_nested(self.cur_unit, proto, args, depth)? {
            Value::Int(n) => Ok(n.signum()),
            _ => Err(self.fault("custom Ord impl did not return int")),
        }
    }

    /// Deep clone (derive `Clone`, PRD §3.8). Structs/enums/lists/maps are
    /// recreated recursively; strings are immutable (shared); functions,
    /// opaque handles, weak refs and dyn values copy the reference.
    pub(crate) fn deep_clone(&mut self, v: &Value) -> Result<Value, RuntimeError> {
        self.deep_clone_at(v, self.walk_depth)
    }

    // INVARIANT: deep_clone must never call script code (Clone is
    // derive-only). That is what makes the held borrows below sound —
    // nothing can mutate the collection mid-walk. If custom Clone impls
    // are ever added, this must switch to per-element access like
    // value_eq_at.
    fn deep_clone_at(&mut self, v: &Value, depth: usize) -> Result<Value, RuntimeError> {
        if depth >= MAX_VALUE_DEPTH {
            return Err(self.fault(DEPTH_FAULT));
        }
        self.charge_structural()?;
        Ok(match v {
            Value::List(items) => {
                let items = items.borrow();
                self.hold(OBJECT_BYTES + items.len() * VALUE_BYTES)?;
                let mut out = Vec::with_capacity(items.len());
                for x in items.iter() {
                    out.push(self.deep_clone_at(x, depth + 1)?);
                }
                drop(items);
                Value::new_list(out)
            }
            Value::Map(entries) => {
                let entries = entries.borrow();
                self.hold(OBJECT_BYTES + entries.len() * ENTRY_BYTES)?;
                let mut out = std::collections::BTreeMap::new();
                for (k, x) in entries.iter() {
                    out.insert(k.clone(), self.deep_clone_at(x, depth + 1)?);
                }
                drop(entries);
                Value::new_map(out)
            }
            Value::Struct(s) => {
                let fields = s.fields.borrow();
                self.hold(OBJECT_BYTES + fields.len() * VALUE_BYTES)?;
                let mut out = Vec::with_capacity(fields.len());
                for x in fields.iter() {
                    out.push(self.deep_clone_at(x, depth + 1)?);
                }
                drop(fields);
                Value::new_struct(s.def, out)
            }
            Value::Enum(e) => {
                let fields = e.fields.borrow();
                self.hold(OBJECT_BYTES + fields.len() * VALUE_BYTES)?;
                let mut out = Vec::with_capacity(fields.len());
                for x in fields.iter() {
                    out.push(self.deep_clone_at(x, depth + 1)?);
                }
                drop(fields);
                Value::new_enum(e.def, e.tag, out)
            }
            other => other.clone(),
        })
    }

    /// Render a unit-family value: the raw base-unit count paired with the
    /// largest unit that names it cleanly (`1500000000` in a nanosecond-based
    /// `Duration` → `1.5s`).
    ///
    /// Int-backed families only use a unit that divides the value exactly,
    /// so the rendering always round-trips; float-backed ones take the
    /// largest unit the value reaches.
    pub(crate) fn fmt_quantity(&mut self, v: &Value, def: DefId) -> Result<String, RuntimeError> {
        match self.unit_defs().as_unit(def).and_then(|u| u.render(v)) {
            Some(s) => Ok(s),
            // Not a unit family, or not its backing primitive: the emitter
            // only asks for this where the static type said otherwise, so
            // fall back rather than fault.
            None => self.display_value(v),
        }
    }

    /// Display with custom `Display` impls (used by print/str/fmt).
    pub(crate) fn display_value(&mut self, v: &Value) -> Result<String, RuntimeError> {
        let mut out = String::new();
        self.fmt_value(v, self.cur_unit, &mut out, false, self.walk_depth)?;
        Ok(out)
    }

    /// `unit` is the index of the unit whose tables the type numbers in `v`
    /// refer to: the running one, until the walk enters a `dyn` value. Its
    /// concrete type may be one that the running unit does not know.
    fn fmt_value(
        &mut self,
        v: &Value,
        unit: usize,
        out: &mut String,
        nested: bool,
        depth: usize,
    ) -> Result<(), RuntimeError> {
        if depth >= MAX_VALUE_DEPTH {
            return Err(self.fault(DEPTH_FAULT));
        }
        self.charge_structural()?;
        self.check_room(out.capacity())?;
        // Custom Display impls take priority for nominal types.
        let custom = match v {
            Value::Struct(s) => self.impls_of(unit).display.get(&s.def.0).copied(),
            Value::Enum(e) => self.impls_of(unit).display.get(&e.def.0).copied(),
            Value::Dyn(d) => {
                let unit = self.unit_index(d.unit)?;
                return self.fmt_value(&d.inner, unit, out, nested, depth + 1);
            }
            _ => None,
        };
        if let Some(proto) = custom {
            return self.fmt_custom(proto, v, unit, out, depth);
        }
        match v {
            Value::List(items) => {
                out.push('[');
                self.fmt_fields(items, &[], unit, out, depth + 1)?;
                out.push(']');
                Ok(())
            }
            Value::Map(entries) => self.fmt_entries(entries, unit, out, depth + 1),
            Value::Struct(s) => {
                let Some(names) = self.fmt_struct_head(s.def, unit, out) else {
                    return Ok(()); // opaque
                };
                self.fmt_fields(&s.fields, &names, unit, out, depth + 1)?;
                out.push_str(" }");
                Ok(())
            }
            Value::Enum(e) => {
                let (kind, names) = self.fmt_enum_head(e.def, e.tag, unit, out);
                let (open, close) = match kind {
                    VariantKind::Unit => return Ok(()),
                    VariantKind::Tuple => ("(", ")"),
                    VariantKind::Struct => (" { ", " }"),
                };
                out.push_str(open);
                self.fmt_fields(&e.fields, &names, unit, out, depth + 1)?;
                out.push_str(close);
                Ok(())
            }
            other => {
                if let Value::Str(s) = other {
                    self.charge_fuel(s.len())?;
                    self.check_room(out.capacity().saturating_add(s.len()))?;
                }
                out.push_str(&other_display(other, self.defs_of(unit), nested));
                Ok(())
            }
        }
    }
}

impl Vm {
    fn fmt_custom(
        &mut self,
        proto: u32,
        v: &Value,
        unit: usize,
        out: &mut String,
        depth: usize,
    ) -> Result<(), RuntimeError> {
        // The script code runs with the text so far in memory.
        let held = self.held();
        self.hold(out.capacity())?;
        let r = self.call_proto_nested(unit, proto, vec![v.clone()], depth)?;
        self.set_held(held);
        match r {
            Value::Str(s) => {
                self.charge_fuel(s.len())?;
                self.check_room(out.capacity().saturating_add(s.len()))?;
                out.push_str(&s);
                Ok(())
            }
            _ => Err(self.fault("custom Display impl did not return string")),
        }
    }

    /// Render the elements of a list, or fields, with their names where
    /// `names` has them.
    fn fmt_fields(
        &mut self,
        items: &RefCell<Vec<Value>>,
        names: &[String],
        unit: usize,
        out: &mut String,
        depth: usize,
    ) -> Result<(), RuntimeError> {
        let mut i = 0;
        loop {
            // Per-element access: a custom Display on an element may mutate
            // the list being printed.
            let item = { items.borrow().get(i).cloned() };
            let Some(x) = item else { return Ok(()) };
            if i > 0 {
                out.push_str(", ");
            }
            if let Some(n) = names.get(i) {
                out.push_str(n);
                out.push_str(": ");
            }
            self.fmt_value(&x, unit, out, true, depth)?;
            i += 1;
        }
    }

    fn fmt_entries(
        &mut self,
        entries: &RefCell<BTreeMap<Key, Value>>,
        unit: usize,
        out: &mut String,
        depth: usize,
    ) -> Result<(), RuntimeError> {
        out.push_str("#{");
        let keys: Vec<Key> = entries.borrow().keys().cloned().collect();
        let mut first = true;
        for k in &keys {
            let item = { entries.borrow().get(k).cloned() };
            let Some(x) = item else { continue };
            if !first {
                out.push_str(", ");
            }
            first = false;
            self.fmt_value(&k.to_value(), unit, out, true, depth)?;
            out.push_str(": ");
            self.fmt_value(&x, unit, out, true, depth)?;
        }
        out.push('}');
        Ok(())
    }

    /// Render a struct up to its first field, and give the field names.
    /// `None` when the struct is opaque: then it is complete.
    fn fmt_struct_head(&self, def: DefId, unit: usize, out: &mut String) -> Option<Vec<String>> {
        let defs = self.defs_of(unit);
        out.push_str(defs.name_of(def));
        let sd = defs.as_struct(def);
        if sd.is_some_and(|sd| sd.opaque) {
            out.push_str(" { <opaque> }");
            return None;
        }
        out.push_str(" { ");
        Some(
            sd.map(|sd| sd.fields.iter().map(|(n, _)| n.clone()).collect())
                .unwrap_or_default(),
        )
    }

    /// Render the name of an enum variant, and give the shape of its payload
    /// and the names of its fields. A tuple payload has no names to show.
    fn fmt_enum_head(
        &self,
        def: DefId,
        tag: u32,
        unit: usize,
        out: &mut String,
    ) -> (VariantKind, Vec<String>) {
        let defs = self.defs_of(unit);
        let enum_name = defs.name_of(def);
        if enum_name != "Option" && enum_name != "Result" {
            out.push_str(enum_name);
            out.push_str("::");
        }
        match defs
            .as_enum(def)
            .and_then(|ed| ed.variants.get(tag as usize))
        {
            Some(vd) => {
                out.push_str(&vd.name);
                let names = match vd.kind {
                    VariantKind::Struct => vd.fields.iter().map(|(n, _)| n.clone()).collect(),
                    VariantKind::Tuple | VariantKind::Unit => vec![],
                };
                (vd.kind, names)
            }
            None => {
                out.push_str(&format!("<tag {tag}>"));
                (VariantKind::Tuple, vec![])
            }
        }
    }
}

fn other_display(v: &Value, defs: &DefTable, nested: bool) -> String {
    // Primitives and remaining kinds: reuse the structural renderer.
    let mut s = v.display(defs);
    if nested && matches!(v, Value::Str(_) | Value::Char(_)) {
        s = match v {
            Value::Str(x) => format!("{x:?}"),
            Value::Char(c) => format!("{c:?}"),
            _ => s,
        };
    }
    s
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use wscript_core::registry::Registry;
    use wscript_core::value::{MAX_VALUE_DEPTH, Value};

    use crate::{Vm, VmConfig};

    /// A bare VM. No unit needs loading: `unit_defs`/`unit_impls` fall
    /// back to the registry, so structural ops are safe on a fresh `Vm`.
    fn test_vm() -> Vm {
        Vm::new(&Registry::new(), VmConfig::default())
    }

    /// A VM plus values produced by running script functions — the way to
    /// obtain struct instances / custom-impl types for direct op tests.
    fn vm_with(src: &str) -> (Vm, wscript_core::bytecode::CompiledUnit) {
        let registry = Registry::new();
        let compiled = wscript_compiler::compile(src, &registry).unwrap_or_else(|d| {
            panic!("test script failed to compile: {d:?}");
        });
        let mut vm = Vm::new(&registry, VmConfig::default());
        vm.load(&compiled.unit).unwrap();
        (vm, compiled.unit)
    }

    /// `l = [l]` — a self-containing list, built host-side (no compiler).
    fn cyclic_list() -> Value {
        let l = Value::new_list(vec![]);
        if let Value::List(rc) = &l {
            rc.borrow_mut().push(l.clone());
        }
        l
    }

    fn nested_list(depth: usize) -> Value {
        let mut v = Value::new_list(vec![Value::Int(1)]);
        for _ in 0..depth {
            v = Value::new_list(vec![v]);
        }
        v
    }

    // ------------------------------------------------ cycle / depth

    #[test]
    fn eq_distinct_cyclic_lists_fault() {
        let mut vm = test_vm();
        let (a, b) = (cyclic_list(), cyclic_list());
        let err = vm.value_eq(&a, &b).unwrap_err();
        assert!(err.message.contains("nesting too deep"), "{}", err.message);
    }

    #[test]
    fn eq_same_cyclic_value_is_true() {
        let mut vm = test_vm();
        let a = cyclic_list();
        assert!(vm.value_eq(&a, &a.clone()).unwrap());
    }

    #[test]
    fn cmp_cyclic_lists_fault() {
        let mut vm = test_vm();
        let (a, b) = (cyclic_list(), cyclic_list());
        let err = vm.value_cmp(&a, &b).unwrap_err();
        assert!(err.message.contains("nesting too deep"), "{}", err.message);
    }

    #[test]
    fn cmp_same_cyclic_list_is_equal() {
        let mut vm = test_vm();
        let a = cyclic_list();
        assert_eq!(vm.value_cmp(&a, &a.clone()).unwrap(), 0);
    }

    #[test]
    fn deep_clone_cyclic_list_faults() {
        let mut vm = test_vm();
        let err = vm.deep_clone(&cyclic_list()).unwrap_err();
        assert!(err.message.contains("nesting too deep"), "{}", err.message);
    }

    #[test]
    fn display_cyclic_list_faults() {
        let mut vm = test_vm();
        let err = vm.display_value(&cyclic_list()).unwrap_err();
        assert!(err.message.contains("nesting too deep"), "{}", err.message);
    }

    #[test]
    fn deep_acyclic_data_faults_not_aborts() {
        // Depth chosen well past MAX_VALUE_DEPTH but shallow enough that
        // *dropping* the value doesn't overflow: Value's Rc drop recurses
        // (a separate, known limitation — the ops guard walks, not drops).
        let mut vm = test_vm();
        let v = nested_list(2_000);
        assert!(vm.value_eq(&v, &nested_list(2_000)).is_err());
        assert!(vm.value_cmp(&v, &nested_list(2_000)).is_err());
        assert!(vm.deep_clone(&v).is_err());
        assert!(vm.display_value(&v).is_err());
    }

    #[test]
    fn nesting_just_under_limit_ok() {
        let mut vm = test_vm();
        // Each list level consumes one depth unit; leave slack for the
        // innermost Int comparison.
        let d = MAX_VALUE_DEPTH - 2;
        let (a, b) = (nested_list(d), nested_list(d));
        assert!(vm.value_eq(&a, &b).unwrap());
        assert_eq!(vm.value_cmp(&a, &b).unwrap(), 0);
        assert!(vm.deep_clone(&a).is_ok());
        assert!(vm.display_value(&a).is_ok());
    }

    // ------------------------------------- clone-elimination regressions

    #[test]
    fn eq_nested_lists_by_value() {
        let mut vm = test_vm();
        let mk = |tail: i64| {
            Value::new_list(vec![
                Value::Int(1),
                Value::new_list(vec![Value::Int(2), Value::Int(tail)]),
            ])
        };
        assert!(vm.value_eq(&mk(3), &mk(3)).unwrap());
        assert!(!vm.value_eq(&mk(3), &mk(4)).unwrap());
        let short = Value::new_list(vec![Value::Int(1)]);
        assert!(!vm.value_eq(&mk(3), &short).unwrap());
    }

    #[test]
    fn eq_maps_by_value() {
        use std::collections::BTreeMap;
        use wscript_core::value::Key;
        let mut vm = test_vm();
        let mk = |k: &str, v: i64| {
            let mut m = BTreeMap::new();
            m.insert(Key::Str(Rc::from(k)), Value::Int(v));
            Value::new_map(m)
        };
        assert!(vm.value_eq(&mk("a", 1), &mk("a", 1)).unwrap());
        assert!(!vm.value_eq(&mk("a", 1), &mk("b", 1)).unwrap());
        assert!(!vm.value_eq(&mk("a", 1), &mk("a", 2)).unwrap());
        let empty = Value::new_map(BTreeMap::new());
        assert!(vm.value_eq(&empty, &empty.clone()).unwrap());
        assert!(!vm.value_eq(&mk("a", 1), &empty).unwrap());
    }

    #[test]
    fn cmp_lists_lexicographic() {
        let mut vm = test_vm();
        let l = |xs: &[i64]| Value::new_list(xs.iter().map(|&n| Value::Int(n)).collect());
        assert_eq!(vm.value_cmp(&l(&[1, 2]), &l(&[1, 3])).unwrap(), -1);
        assert_eq!(vm.value_cmp(&l(&[1]), &l(&[1, 0])).unwrap(), -1);
        assert_eq!(vm.value_cmp(&l(&[1, 0]), &l(&[1])).unwrap(), 1);
        assert_eq!(vm.value_cmp(&l(&[1, 2]), &l(&[1, 2])).unwrap(), 0);
        let err = vm
            .value_cmp(&Value::Int(1), &Value::Str(Rc::from("x")))
            .unwrap_err();
        assert!(err.message.contains("cannot order"), "{}", err.message);
    }

    #[test]
    fn deep_clone_is_deep_and_disjoint() {
        let mut vm = test_vm();
        let inner = Value::new_list(vec![Value::Int(1), Value::Int(2)]);
        let outer = Value::new_list(vec![inner.clone()]);
        let cloned = vm.deep_clone(&outer).unwrap();
        if let Value::List(items) = &inner {
            items.borrow_mut().push(Value::Int(3));
        }
        // The clone must not see the mutation, and must not alias.
        assert!(!vm.value_eq(&outer, &cloned).unwrap());
        assert!(!outer.same(&cloned));
        let (Value::List(o), Value::List(c)) = (&outer, &cloned) else {
            unreachable!()
        };
        assert!(!o.borrow()[0].same(&c.borrow()[0]));
    }

    #[test]
    fn deep_clone_shares_strings() {
        let mut vm = test_vm();
        let s = Value::Str(Rc::from("shared"));
        let list = Value::new_list(vec![s.clone()]);
        let cloned = vm.deep_clone(&list).unwrap();
        let Value::List(c) = &cloned else {
            unreachable!()
        };
        // Strings are immutable — the clone shares the Rc.
        assert!(s.same(&c.borrow()[0]));
    }

    #[test]
    fn fuel_charged_by_structural_eq() {
        let mut vm = test_vm();
        let big = |n: i64| Value::new_list((0..10_000).map(|i| Value::Int(i + n)).collect());
        vm.set_fuel(Some(50));
        let err = vm.value_eq(&big(0), &big(0)).unwrap_err();
        assert_eq!(err.message, "fuel exhausted");
        assert_eq!(vm.fuel(), Some(0));
        // Unmetered: the same comparison completes.
        vm.set_fuel(None);
        assert!(vm.value_eq(&big(0), &big(0)).unwrap());
    }

    // ------------------------- mutation during custom impls (no panics)

    #[test]
    fn mutation_during_custom_eq_no_panic() {
        // The custom Eq impl pops from the very list being compared —
        // the regression the snapshot removal must survive without a
        // RefCell panic. The result is unspecified; not panicking is
        // the contract.
        let src = r#"
struct S { owner: List[S] }
impl Eq for S {
    fn eq(self, other: S) -> bool {
        self.owner.pop()
        true
    }
}
fn mk() -> List[S] {
    let l: List[S] = []
    l.push(S { owner: l })
    l.push(S { owner: l })
    l
}
"#;
        let (mut vm, unit) = vm_with(src);
        let a = vm.call_name(&unit, "mk", vec![]).unwrap();
        let b = vm.call_name(&unit, "mk", vec![]).unwrap();
        let _ = vm.value_eq(&a, &b); // Ok or Err — must not panic.
    }

    #[test]
    fn mutation_during_custom_display_no_panic() {
        let src = r#"
struct D { owner: List[D] }
impl Display for D {
    fn fmt(self) -> string {
        self.owner.pop()
        "d"
    }
}
fn mk() -> List[D] {
    let l: List[D] = []
    l.push(D { owner: l })
    l.push(D { owner: l })
    l
}
"#;
        let (mut vm, unit) = vm_with(src);
        let l = vm.call_name(&unit, "mk", vec![]).unwrap();
        let _ = vm.display_value(&l); // Ok or Err — must not panic.
    }

    #[test]
    fn custom_eq_still_called_for_distinct_values() {
        let src = r#"
struct P { x: int }
impl Eq for P {
    fn eq(self, other: P) -> bool { self.x == other.x }
}
fn mk(x: int) -> P { P { x: x } }
"#;
        let (mut vm, unit) = vm_with(src);
        let a = vm.call_name(&unit, "mk", vec![Value::Int(1)]).unwrap();
        let b = vm.call_name(&unit, "mk", vec![Value::Int(1)]).unwrap();
        let c = vm.call_name(&unit, "mk", vec![Value::Int(2)]).unwrap();
        assert!(vm.value_eq(&a, &b).unwrap());
        assert!(!vm.value_eq(&a, &c).unwrap());
    }
}
