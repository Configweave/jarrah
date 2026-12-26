//! VM-native builtins: prelude functions and the methods of `string`,
//! `List`, `Map`, `Option`, `Result` and `weak[T]`.
//!
//! String semantics: `len`, `slice`, `find`, `pad_*` work in *characters*
//! (documented); `bytes_len` exposes the UTF-8 byte length.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use wscript_core::bytecode::Builtin;
use wscript_core::defs::{DEF_OPTION, DefId, TAG_NONE, TAG_SOME};
use wscript_core::fmt_spec::{self, FmtNum, FmtSpec};
use wscript_core::value::{Key, Value};

use crate::memory::{ENTRY_BYTES, OBJECT_BYTES, VALUE_BYTES};
use crate::{RuntimeError, Vm};

const MAX_STRING_BYTES: usize = 64 * 1024 * 1024;

fn none() -> Value {
    Value::new_enum(DEF_OPTION, TAG_NONE, vec![])
}

fn some(v: Value) -> Value {
    Value::new_enum(DEF_OPTION, TAG_SOME, vec![v])
}

fn str_value(s: &str) -> Value {
    Value::Str(Rc::from(s))
}

impl Vm {
    /// Run a builtin, and account for the memory of what it made.
    pub(crate) fn call_builtin(
        &mut self,
        b: Builtin,
        args_at: usize,
        nargs: u16,
    ) -> Result<Value, RuntimeError> {
        if self.memory.is_none() {
            return self.run_builtin(b, args_at, nargs);
        }
        let held = self.held();
        let result = self.run_builtin(b, args_at, nargs);
        self.set_held(held);
        let v = result?;
        if matches!(
            b,
            Builtin::ListPush | Builtin::ListInsert | Builtin::MapInsert
        ) {
            self.track_growth(args_at)?;
        }
        self.track(&v)?;
        Ok(v)
    }

    fn run_builtin(
        &mut self,
        b: Builtin,
        args_at: usize,
        nargs: u16,
    ) -> Result<Value, RuntimeError> {
        let args: Vec<Value> = (0..nargs as usize)
            .map(|i| self.stack[args_at + i].clone())
            .collect();
        match b {
            Builtin::Print => self.print_value(args.first(), false),
            Builtin::Println => self.print_value(args.first(), true),
            Builtin::Str => self.str_of(&args[0]),
            Builtin::Fmt => self.fmt_template(&args),
            Builtin::FmtQuantity => {
                let Value::Int(def) = args[1] else {
                    return Err(self.fault("FmtQuantity: expected a unit family id"));
                };
                Ok(str_value(&self.fmt_quantity(&args[0], DefId(def as u32))?))
            }
            Builtin::ValueEq => Ok(Value::Bool(self.value_eq(&args[0], &args[1])?)),
            Builtin::ValueCmp => Ok(Value::Int(self.value_cmp(&args[0], &args[1])?)),
            Builtin::ListContains => Ok(Value::Bool(self.list_index_of(&args)?.is_some())),
            Builtin::ListIndexOf => Ok(match self.list_index_of(&args)? {
                Some(i) => some(Value::Int(i as i64)),
                None => none(),
            }),
            Builtin::ListSort => self.list_sort(&args),
            Builtin::ListSortBy => self.list_sort_by(&args),
            Builtin::ListAny => self.list_any_all("any", false, &args),
            Builtin::ListAll => self.list_any_all("all", true, &args),
            Builtin::ListFind => Ok(match self.list_search("find", &args)? {
                Some((_, item)) => some(item),
                None => none(),
            }),
            Builtin::ListPosition => Ok(match self.list_search("position", &args)? {
                Some((i, _)) => some(Value::Int(i as i64)),
                None => none(),
            }),
            Builtin::ListCount => self.list_count(&args),
            Builtin::ListMin => self.list_extreme(true, &args),
            Builtin::ListMax => self.list_extreme(false, &args),
            Builtin::ListMapIndexed => self.list_map_indexed(&args),
            Builtin::ListZipWith => self.list_zip_with(&args),
            Builtin::ListMap => self.list_map(&args),
            Builtin::ListFilter => self.list_filter(&args),
            Builtin::ListFold => self.list_fold(&args),
            Builtin::MapEach => self.map_each(&args),
            Builtin::MapMapEntries => self.map_map_entries(&args),
            Builtin::MapFilter => self.map_filter(&args),
            Builtin::ResultUnwrap => self.result_unwrap(&args),
            Builtin::ResultExpect => self.result_expect(&args),
            _ => self.call_leaf_builtin(b, &args),
        }
    }

    /// The builtins that never call script code. Their arms share one native
    /// frame, which is very large without optimization, so it must not stay
    /// on the stack below a nested dispatch loop: a builtin that can start
    /// one gets a method of its own in [`Vm::call_builtin`].
    fn call_leaf_builtin(&mut self, b: Builtin, args: &[Value]) -> Result<Value, RuntimeError> {
        macro_rules! str_arg {
            ($i:expr) => {
                match &args[$i] {
                    Value::Str(s) => s.clone(),
                    other => {
                        return Err(self.fault(format!(
                            "type confusion: expected string, found {}",
                            other.kind_name()
                        )));
                    }
                }
            };
        }
        macro_rules! int_arg {
            ($i:expr) => {
                match &args[$i] {
                    Value::Int(n) => *n,
                    other => {
                        return Err(self.fault(format!(
                            "type confusion: expected int, found {}",
                            other.kind_name()
                        )));
                    }
                }
            };
        }
        macro_rules! list_arg {
            ($i:expr) => {
                match &args[$i] {
                    Value::List(l) => l.clone(),
                    other => {
                        return Err(self.fault(format!(
                            "type confusion: expected List, found {}",
                            other.kind_name()
                        )));
                    }
                }
            };
        }
        macro_rules! map_arg {
            ($i:expr) => {
                match &args[$i] {
                    Value::Map(m) => m.clone(),
                    other => {
                        return Err(self.fault(format!(
                            "type confusion: expected Map, found {}",
                            other.kind_name()
                        )));
                    }
                }
            };
        }
        macro_rules! enum_arg {
            ($i:expr) => {
                match &args[$i] {
                    Value::Enum(e) => e.clone(),
                    other => {
                        return Err(self.fault(format!(
                            "type confusion: expected enum, found {}",
                            other.kind_name()
                        )));
                    }
                }
            };
        }

        Ok(match b {
            // ------------------------------------------------- prelude
            Builtin::Same => Value::Bool(args[0].same(&args[1])),
            Builtin::WeakNew => match args[0].downgrade() {
                Some(w) => Value::WeakRef(w),
                None => {
                    return Err(self.fault(format!(
                        "cannot create a weak reference to a {} value",
                        args[0].kind_name()
                    )));
                }
            },
            Builtin::WeakUpgrade => match &args[0] {
                Value::WeakRef(w) => match w.upgrade() {
                    Some(v) => some(v),
                    None => none(),
                },
                other => {
                    return Err(
                        self.fault(format!("type confusion: upgrade on {}", other.kind_name()))
                    );
                }
            },
            Builtin::IntCast => match &args[0] {
                Value::Int(n) => Value::Int(*n),
                Value::Float(f) => Value::Int(*f as i64),
                Value::Char(c) => Value::Int(*c as u32 as i64),
                other => {
                    return Err(
                        self.fault(format!("int() cannot convert from {}", other.kind_name()))
                    );
                }
            },
            Builtin::FloatCast => match &args[0] {
                Value::Int(n) => Value::Float(*n as f64),
                Value::Float(f) => Value::Float(*f),
                other => {
                    return Err(
                        self.fault(format!("float() cannot convert from {}", other.kind_name()))
                    );
                }
            },
            Builtin::DeepClone => self.deep_clone(&args[0])?,

            // -------------------------------------------------- string
            Builtin::StrLen => Value::Int(str_arg!(0).chars().count() as i64),
            Builtin::StrBytesLen => Value::Int(str_arg!(0).len() as i64),
            Builtin::StrIsEmpty => Value::Bool(str_arg!(0).is_empty()),
            Builtin::StrSplit => {
                let s = str_arg!(0);
                let sep = str_arg!(1);
                let (n, bytes) = if sep.is_empty() {
                    (s.chars().count(), s.len())
                } else {
                    let seps = s.matches(&*sep).count();
                    (seps + 1, s.len() - seps * sep.len())
                };
                self.charge_elements(n)?;
                self.charge_bytes(bytes)?;
                self.hold(n.saturating_mul(OBJECT_BYTES))?;
                let parts: Vec<Value> = if sep.is_empty() {
                    s.chars()
                        .map(|c| Value::Str(Rc::from(c.to_string().as_str())))
                        .collect()
                } else {
                    s.split(&*sep).map(|p| Value::Str(Rc::from(p))).collect()
                };
                Value::new_list(parts)
            }
            Builtin::StrTrim => self.copy_str(str_arg!(0).trim())?,
            Builtin::StrTrimStart => self.copy_str(str_arg!(0).trim_start())?,
            Builtin::StrTrimEnd => self.copy_str(str_arg!(0).trim_end())?,
            Builtin::StrToUpper => {
                let s = str_arg!(0);
                self.charge_bytes(s.len())?;
                Value::Str(Rc::from(s.to_uppercase().as_str()))
            }
            Builtin::StrToLower => {
                let s = str_arg!(0);
                self.charge_bytes(s.len())?;
                Value::Str(Rc::from(s.to_lowercase().as_str()))
            }
            Builtin::StrStartsWith => Value::Bool(str_arg!(0).starts_with(&*str_arg!(1))),
            Builtin::StrEndsWith => Value::Bool(str_arg!(0).ends_with(&*str_arg!(1))),
            Builtin::StrContains => Value::Bool(str_arg!(0).contains(&*str_arg!(1))),
            Builtin::StrFind => {
                let s = str_arg!(0);
                let needle = str_arg!(1);
                match s.find(&*needle) {
                    Some(byte_idx) => {
                        let char_idx = s[..byte_idx].chars().count() as i64;
                        some(Value::Int(char_idx))
                    }
                    None => none(),
                }
            }
            Builtin::StrReplace => {
                let s = str_arg!(0);
                let from = str_arg!(1);
                let to = str_arg!(2);
                let n = s.matches(&*from).count();
                let len = (s.len() - n * from.len()).saturating_add(n.saturating_mul(to.len()));
                self.charge_bytes(len)?;
                Value::Str(Rc::from(s.replace(&*from, &to).as_str()))
            }
            Builtin::StrRepeat => {
                let s = str_arg!(0);
                let n = usize::try_from(int_arg!(1).max(0)).unwrap_or(usize::MAX);
                if s.len().saturating_mul(n) > MAX_STRING_BYTES {
                    return Err(self.fault("repeat: resulting string too large"));
                }
                self.charge_bytes(s.len() * n)?;
                Value::Str(Rc::from(s.repeat(n).as_str()))
            }
            Builtin::StrPadLeft | Builtin::StrPadRight => {
                let s = str_arg!(0);
                let width = usize::try_from(int_arg!(1).max(0)).unwrap_or(usize::MAX);
                let pad = str_arg!(2);
                let pad_char = pad.chars().next().unwrap_or(' ');
                let cur = s.chars().count();
                if cur >= width {
                    Value::Str(s)
                } else {
                    let fill_bytes = (width - cur).saturating_mul(pad_char.len_utf8());
                    if s.len().saturating_add(fill_bytes) > MAX_STRING_BYTES {
                        return Err(self.fault("pad: resulting string too large"));
                    }
                    self.charge_bytes(s.len() + fill_bytes)?;
                    let fill: String = std::iter::repeat_n(pad_char, width - cur).collect();
                    let result = if b == Builtin::StrPadLeft {
                        format!("{fill}{s}")
                    } else {
                        format!("{s}{fill}")
                    };
                    Value::Str(Rc::from(result.as_str()))
                }
            }
            Builtin::StrChars => {
                let s = str_arg!(0);
                self.charge_elements(s.chars().count())?;
                Value::new_list(s.chars().map(Value::Char).collect())
            }
            Builtin::StrSlice => {
                let s = str_arg!(0);
                // Finds the two byte offsets rather than collecting the
                // characters, so that only the result is a copy.
                let at = |chars: i64| {
                    s.char_indices()
                        .nth(chars as usize)
                        .map_or(s.len(), |(byte, _)| byte)
                };
                let start = int_arg!(1).max(0);
                let end = int_arg!(2).max(0);
                self.copy_str(if start < end {
                    &s[at(start)..at(end)]
                } else {
                    ""
                })?
            }
            Builtin::StrParseInt => {
                let s = str_arg!(0);
                match s.trim().parse::<i64>() {
                    Ok(n) => some(Value::Int(n)),
                    Err(_) => none(),
                }
            }
            Builtin::StrParseFloat => {
                let s = str_arg!(0);
                match s.trim().parse::<f64>() {
                    Ok(f) => some(Value::Float(f)),
                    Err(_) => none(),
                }
            }

            // ---------------------------------------------------- list
            Builtin::ListLen => Value::Int(list_arg!(0).borrow().len() as i64),
            Builtin::ListIsEmpty => Value::Bool(list_arg!(0).borrow().is_empty()),
            Builtin::ListPush => {
                let l = list_arg!(0);
                self.check_push(&l.borrow())?;
                l.borrow_mut().push(args[1].clone());
                Value::Unit
            }
            Builtin::ListPop => match list_arg!(0).borrow_mut().pop() {
                Some(v) => some(v),
                None => none(),
            },
            Builtin::ListGet => {
                let l = list_arg!(0);
                let i = int_arg!(1);
                let items = l.borrow();
                if i >= 0 && (i as usize) < items.len() {
                    some(items[i as usize].clone())
                } else {
                    none()
                }
            }
            Builtin::ListSet => {
                let l = list_arg!(0);
                let i = int_arg!(1);
                let mut items = l.borrow_mut();
                if i < 0 || i as usize >= items.len() {
                    let len = items.len();
                    drop(items);
                    return Err(self.fault(format!("list index {i} out of bounds (len {len})")));
                }
                items[i as usize] = args[2].clone();
                Value::Unit
            }
            Builtin::ListInsert => {
                let l = list_arg!(0);
                let i = int_arg!(1);
                self.check_push(&l.borrow())?;
                let mut items = l.borrow_mut();
                if i < 0 || i as usize > items.len() {
                    let len = items.len();
                    drop(items);
                    return Err(self.fault(format!("insert index {i} out of bounds (len {len})")));
                }
                items.insert(i as usize, args[2].clone());
                Value::Unit
            }
            Builtin::ListRemove => {
                let l = list_arg!(0);
                let i = int_arg!(1);
                let mut items = l.borrow_mut();
                if i < 0 || i as usize >= items.len() {
                    let len = items.len();
                    drop(items);
                    return Err(self.fault(format!("remove index {i} out of bounds (len {len})")));
                }
                items.remove(i as usize)
            }
            Builtin::ListClear => {
                list_arg!(0).borrow_mut().clear();
                Value::Unit
            }
            Builtin::ListReverse => {
                list_arg!(0).borrow_mut().reverse();
                Value::Unit
            }
            Builtin::ListSumInt => {
                let items = self.list_arg(&args[0])?.borrow();
                self.charge_fuel(items.len())?;
                let mut acc: i64 = 0;
                for item in items.iter() {
                    match item {
                        Value::Int(n) => acc = acc.wrapping_add(*n),
                        other => {
                            return Err(self.fault(format!(
                                "type confusion: sum over {} elements",
                                other.kind_name()
                            )));
                        }
                    }
                }
                Value::Int(acc)
            }
            Builtin::ListSumFloat => {
                let items = self.list_arg(&args[0])?.borrow();
                self.charge_fuel(items.len())?;
                let mut acc: f64 = 0.0;
                for item in items.iter() {
                    match item {
                        Value::Float(f) => acc += f,
                        other => {
                            return Err(self.fault(format!(
                                "type confusion: sum over {} elements",
                                other.kind_name()
                            )));
                        }
                    }
                }
                Value::Float(acc)
            }
            Builtin::ListJoin => {
                let snapshot = self.list_snapshot(&args[0])?;
                let sep = str_arg!(1);
                let bytes = snapshot.iter().fold(
                    sep.len().saturating_mul(snapshot.len().saturating_sub(1)),
                    |sum, item| match item {
                        Value::Str(s) => sum.saturating_add(s.len()),
                        _ => sum,
                    },
                );
                self.charge_bytes(bytes)?;
                let mut out = String::new();
                for (i, item) in snapshot.iter().enumerate() {
                    if i > 0 {
                        out.push_str(&sep);
                    }
                    match item {
                        Value::Str(s) => out.push_str(s),
                        other => {
                            return Err(self.fault(format!(
                                "join: expected string elements, found {}",
                                other.kind_name()
                            )));
                        }
                    }
                }
                Value::Str(Rc::from(out.as_str()))
            }
            Builtin::ListFirst => match list_arg!(0).borrow().first() {
                Some(v) => some(v.clone()),
                None => none(),
            },
            Builtin::ListLast => match list_arg!(0).borrow().last() {
                Some(v) => some(v.clone()),
                None => none(),
            },
            Builtin::ListSlice => {
                let l = list_arg!(0);
                let len = l.borrow().len() as i64;
                let start = int_arg!(1).clamp(0, len) as usize;
                let end = (int_arg!(2).clamp(0, len) as usize).max(start);
                self.charge_elements(end - start)?;
                let out = l.borrow()[start..end].to_vec();
                Value::new_list(out)
            }
            Builtin::ListConcat => {
                let (a, b) = (list_arg!(0), list_arg!(1));
                let n = a.borrow().len() + b.borrow().len();
                self.charge_elements(n)?;
                let mut out = Vec::with_capacity(n);
                out.extend_from_slice(&a.borrow());
                out.extend_from_slice(&b.borrow());
                Value::new_list(out)
            }
            Builtin::ListClone => {
                let v = args[0].clone();
                self.deep_clone(&v)?
            }

            // ----------------------------------------------------- map
            Builtin::MapLen => Value::Int(map_arg!(0).borrow().len() as i64),
            Builtin::MapIsEmpty => Value::Bool(map_arg!(0).borrow().is_empty()),
            Builtin::MapInsert => {
                let key = self.as_key(&args[1])?;
                map_arg!(0).borrow_mut().insert(key, args[2].clone());
                Value::Unit
            }
            Builtin::MapRemove => {
                let key = self.as_key(&args[1])?;
                match map_arg!(0).borrow_mut().remove(&key) {
                    Some(v) => some(v),
                    None => none(),
                }
            }
            Builtin::MapGet => {
                let key = self.as_key(&args[1])?;
                match map_arg!(0).borrow().get(&key) {
                    Some(v) => some(v.clone()),
                    None => none(),
                }
            }
            Builtin::MapContainsKey => {
                let key = self.as_key(&args[1])?;
                Value::Bool(map_arg!(0).borrow().contains_key(&key))
            }
            Builtin::MapKeys => {
                let m = map_arg!(0);
                self.charge_elements(m.borrow().len())?;
                let keys: Vec<Value> = m.borrow().keys().map(|k| k.to_value()).collect();
                Value::new_list(keys)
            }
            Builtin::MapValues => {
                let m = map_arg!(0);
                self.charge_elements(m.borrow().len())?;
                let values: Vec<Value> = m.borrow().values().cloned().collect();
                Value::new_list(values)
            }
            Builtin::MapClear => {
                map_arg!(0).borrow_mut().clear();
                Value::Unit
            }
            Builtin::MapClone => {
                let snapshot = self.map_snapshot(&args[0])?;
                let mut out = BTreeMap::new();
                for (k, x) in snapshot {
                    self.hold(ENTRY_BYTES)?;
                    out.insert(k, self.deep_clone(&x)?);
                }
                Value::new_map(out)
            }
            // ------------------------------------------ option / result
            Builtin::OptionIsSome => Value::Bool(enum_arg!(0).tag == TAG_SOME),
            Builtin::OptionIsNone => Value::Bool(enum_arg!(0).tag == TAG_NONE),
            Builtin::OptionUnwrap => {
                let e = enum_arg!(0);
                if e.tag == TAG_SOME {
                    e.fields.borrow()[0].clone()
                } else {
                    return Err(self.fault("called unwrap() on None"));
                }
            }
            Builtin::OptionUnwrapOr => {
                let e = enum_arg!(0);
                if e.tag == TAG_SOME {
                    e.fields.borrow()[0].clone()
                } else {
                    args[1].clone()
                }
            }
            Builtin::OptionExpect => {
                let e = enum_arg!(0);
                if e.tag == TAG_SOME {
                    e.fields.borrow()[0].clone()
                } else {
                    let msg = str_arg!(1);
                    return Err(self.fault(msg.to_string()));
                }
            }
            Builtin::ResultIsOk => Value::Bool(enum_arg!(0).tag == wscript_core::defs::TAG_OK),
            Builtin::ResultIsErr => Value::Bool(enum_arg!(0).tag == wscript_core::defs::TAG_ERR),
            Builtin::ResultUnwrapOr => {
                let e = enum_arg!(0);
                if e.tag == wscript_core::defs::TAG_OK {
                    e.fields.borrow()[0].clone()
                } else {
                    args[1].clone()
                }
            }
            Builtin::ResultUnwrapErr => {
                let e = enum_arg!(0);
                if e.tag == wscript_core::defs::TAG_ERR {
                    e.fields.borrow()[0].clone()
                } else {
                    return Err(self.fault("called unwrap_err() on Ok"));
                }
            }

            // Listed by name, so that a new builtin does not compile until
            // it has a place here or in `call_builtin`.
            Builtin::Print
            | Builtin::Println
            | Builtin::Str
            | Builtin::Fmt
            | Builtin::FmtQuantity
            | Builtin::ValueEq
            | Builtin::ValueCmp
            | Builtin::ListContains
            | Builtin::ListIndexOf
            | Builtin::ListSort
            | Builtin::ListSortBy
            | Builtin::ListAny
            | Builtin::ListAll
            | Builtin::ListFind
            | Builtin::ListPosition
            | Builtin::ListCount
            | Builtin::ListMin
            | Builtin::ListMax
            | Builtin::ListMapIndexed
            | Builtin::ListZipWith
            | Builtin::ListMap
            | Builtin::ListFilter
            | Builtin::ListFold
            | Builtin::MapEach
            | Builtin::MapMapEntries
            | Builtin::MapFilter
            | Builtin::ResultUnwrap
            | Builtin::ResultExpect => {
                return Err(self.fault("internal error: builtin sent to the wrong table"));
            }
        })
    }

    // ------------------------------------ builtins that call script code
    //
    // One method for each, see `call_leaf_builtin`. The script code can change
    // the receiver, so none of them keeps it borrowed. The searches and `count`
    // read it by index ([`Vm::list_item`]), the others work on a snapshot.

    fn str_arg(&self, v: &Value) -> Result<Rc<str>, RuntimeError> {
        match v {
            Value::Str(s) => Ok(s.clone()),
            other => self.type_confusion("string", other),
        }
    }

    fn list_arg<'v>(&self, v: &'v Value) -> Result<&'v RefCell<Vec<Value>>, RuntimeError> {
        match v {
            Value::List(l) => Ok(l),
            other => self.type_confusion("List", other),
        }
    }

    /// A copy of the elements of a list (not of what they refer to).
    fn list_snapshot(&mut self, v: &Value) -> Result<Vec<Value>, RuntimeError> {
        let list = self.list_arg(v)?;
        self.charge_elements(list.borrow().len())?;
        Ok(list.borrow().clone())
    }

    /// The element at `i`, or `None` at the end of the list. A walk with this
    /// sees what script code does to the list meanwhile, as a `for` loop does,
    /// and it pays only for the elements that it reaches.
    fn list_item(&mut self, list: &Value, i: usize) -> Result<Option<Value>, RuntimeError> {
        let item = self.list_arg(list)?.borrow().get(i).cloned();
        if item.is_some() {
            self.charge_fuel(1)?;
        }
        Ok(item)
    }

    /// Like [`Vm::list_snapshot`], for the entries of a map.
    fn map_snapshot(&mut self, v: &Value) -> Result<BTreeMap<Key, Value>, RuntimeError> {
        match v {
            Value::Map(m) => {
                self.charge_fuel(m.borrow().len())?;
                self.hold(m.borrow().len() * ENTRY_BYTES)?;
                Ok(m.borrow().clone())
            }
            other => self.type_confusion("Map", other),
        }
    }

    /// Call the predicate `f` of the builtin `name`.
    fn call_predicate(
        &mut self,
        name: &str,
        f: &Value,
        args: Vec<Value>,
    ) -> Result<bool, RuntimeError> {
        match self.call_function(f, args)? {
            Value::Bool(hit) => Ok(hit),
            other => Err(self.fault(format!(
                "{name}: predicate returned {}, expected bool",
                other.kind_name()
            ))),
        }
    }

    /// Pay for a string of `n` bytes that is about to be made: the fuel, and
    /// the room under the memory limit.
    fn charge_bytes(&mut self, n: usize) -> Result<(), RuntimeError> {
        self.charge_fuel(n)?;
        self.hold(n)
    }

    /// Like [`Vm::charge_bytes`], for a list of `n` elements.
    fn charge_elements(&mut self, n: usize) -> Result<(), RuntimeError> {
        self.charge_fuel(n)?;
        self.hold(n.saturating_mul(VALUE_BYTES))
    }

    /// A new string value with a copy of `s`.
    fn copy_str(&mut self, s: &str) -> Result<Value, RuntimeError> {
        self.charge_bytes(s.len())?;
        Ok(Value::Str(Rc::from(s)))
    }

    fn str_of(&mut self, v: &Value) -> Result<Value, RuntimeError> {
        let s = self.display_value(v)?;
        self.hold(s.len())?;
        Ok(str_value(&s))
    }

    fn print_value(&mut self, v: Option<&Value>, newline: bool) -> Result<Value, RuntimeError> {
        let s = match v {
            Some(v) => self.display_value(v)?,
            None => String::new(),
        };
        self.print_text(&s, newline);
        Ok(Value::Unit)
    }

    fn fmt_template(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let template = self.str_arg(&args[0])?;
        self.charge_bytes(template.len())?;
        let mut out = String::new();
        let mut arg_i = 1usize;
        let bytes = template.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'{' if bytes.get(i + 1) == Some(&b'{') => {
                    out.push('{');
                    i += 2;
                }
                b'}' if bytes.get(i + 1) == Some(&b'}') => {
                    out.push('}');
                    i += 2;
                }
                b'{' if bytes.get(i + 1) == Some(&b'}') => {
                    match args.get(arg_i) {
                        Some(v) => {
                            let v = v.clone();
                            let shown = self.display_value(&v)?;
                            self.hold(shown.len())?;
                            out.push_str(&shown);
                        }
                        None => {
                            return Err(self.fault("fmt: more `{}` placeholders than arguments"));
                        }
                    }
                    arg_i += 1;
                    i += 2;
                }
                // `{:spec}` — format-spec placeholder. The grammar
                // lives in wscript_core::fmt_spec, shared with the
                // checker's compile-time validation.
                b'{' if bytes.get(i + 1) == Some(&b':') => {
                    let Some(end) = template[i + 2..].find('}') else {
                        return Err(self.fault("fmt: unterminated `{:` format placeholder"));
                    };
                    let spec = match fmt_spec::parse_spec(&template[i + 2..i + 2 + end]) {
                        Ok(s) => s,
                        Err(e) => return Err(self.fault(format!("fmt: {e}"))),
                    };
                    let Some(v) = args.get(arg_i).cloned() else {
                        return Err(self.fault("fmt: more `{}` placeholders than arguments"));
                    };
                    let rendered = self.format_with_spec(&spec, &v)?;
                    self.hold(rendered.len())?;
                    out.push_str(&rendered);
                    arg_i += 1;
                    i += 2 + end + 1;
                }
                _ => {
                    let c = template[i..].chars().next().unwrap();
                    out.push(c);
                    i += c.len_utf8();
                }
            }
        }
        Ok(str_value(&out))
    }

    /// Index of the first element of `args[0]` that equals `args[1]`.
    fn list_index_of(&mut self, args: &[Value]) -> Result<Option<usize>, RuntimeError> {
        let mut i = 0;
        while let Some(item) = self.list_item(&args[0], i)? {
            if self.value_eq(&item, &args[1])? {
                return Ok(Some(i));
            }
            i += 1;
        }
        Ok(None)
    }

    fn list_sort(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let l = self.list_arg(&args[0])?;
        // Fast path for primitive elements (homogeneous by the checker);
        // structural/Ord-impl elements go through the fallible value_cmp
        // merge sort.
        let is_prim = matches!(
            l.borrow().first(),
            None | Some(
                Value::Int(_) | Value::Float(_) | Value::Char(_) | Value::Str(_) | Value::Bool(_)
            )
        );
        if is_prim {
            // By formula, not by counting comparisons: how many
            // `sort_by` makes is up to the Rust release.
            let n = l.borrow().len();
            let levels = n.checked_ilog2().map_or(0, |log| log as usize + 1);
            self.charge_fuel(n * levels)?;
            self.hold(n * VALUE_BYTES)?;
            l.borrow_mut().sort_by(prim_cmp);
        } else {
            let snapshot = self.list_snapshot(&args[0])?;
            self.hold(2 * snapshot.len() * VALUE_BYTES)?;
            let sorted = self.merge_sort(snapshot, &mut |vm, a, b| vm.value_cmp(a, b))?;
            *l.borrow_mut() = sorted;
        }
        Ok(Value::Unit)
    }

    fn list_sort_by(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let l = self.list_arg(&args[0])?;
        let f = &args[1];
        let snapshot = self.list_snapshot(&args[0])?;
        self.hold(2 * snapshot.len() * VALUE_BYTES)?;
        let sorted = self.merge_sort(snapshot, &mut |vm, a, b| match vm
            .call_function(f, vec![a.clone(), b.clone()])?
        {
            Value::Int(n) => Ok(n),
            other => Err(vm.fault(format!(
                "sort_by: comparator returned {}, expected int (negative/0/positive)",
                other.kind_name()
            ))),
        })?;
        *l.borrow_mut() = sorted;
        Ok(Value::Unit)
    }

    /// `any` and `all`: `undecided` is the result when no element decides.
    fn list_any_all(
        &mut self,
        name: &str,
        undecided: bool,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        let mut i = 0;
        while let Some(item) = self.list_item(&args[0], i)? {
            if self.call_predicate(name, &args[1], vec![item])? != undecided {
                return Ok(Value::Bool(!undecided)); // short-circuit
            }
            i += 1;
        }
        Ok(Value::Bool(undecided))
    }

    /// The first element that the predicate accepts, with its index.
    fn list_search(
        &mut self,
        name: &str,
        args: &[Value],
    ) -> Result<Option<(usize, Value)>, RuntimeError> {
        let mut i = 0;
        while let Some(item) = self.list_item(&args[0], i)? {
            if self.call_predicate(name, &args[1], vec![item.clone()])? {
                return Ok(Some((i, item)));
            }
            i += 1;
        }
        Ok(None)
    }

    fn list_count(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let mut n: i64 = 0;
        let mut i = 0;
        while let Some(item) = self.list_item(&args[0], i)? {
            if self.call_predicate("count", &args[1], vec![item])? {
                n += 1;
            }
            i += 1;
        }
        Ok(Value::Int(n))
    }

    fn list_extreme(&mut self, want_min: bool, args: &[Value]) -> Result<Value, RuntimeError> {
        let mut best: Option<Value> = None;
        for item in self.list_snapshot(&args[0])? {
            best = Some(match best {
                None => item,
                Some(cur) => {
                    let c = self.value_cmp(&item, &cur)?;
                    if (want_min && c < 0) || (!want_min && c > 0) {
                        item
                    } else {
                        cur
                    }
                }
            });
        }
        Ok(match best {
            Some(v) => some(v),
            None => none(),
        })
    }

    fn list_map_indexed(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let snapshot = self.list_snapshot(&args[0])?;
        self.hold(snapshot.len() * VALUE_BYTES)?;
        let mut out = Vec::with_capacity(snapshot.len());
        for (i, item) in snapshot.into_iter().enumerate() {
            out.push(self.call_function(&args[1], vec![Value::Int(i as i64), item])?);
        }
        Ok(Value::new_list(out))
    }

    fn list_zip_with(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let a = self.list_snapshot(&args[0])?;
        let b = self.list_snapshot(&args[1])?;
        let n = a.len().min(b.len());
        self.hold(n * VALUE_BYTES)?;
        let mut out = Vec::with_capacity(n);
        for (x, y) in a.into_iter().zip(b) {
            out.push(self.call_function(&args[2], vec![x, y])?);
        }
        Ok(Value::new_list(out))
    }

    fn list_map(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let snapshot = self.list_snapshot(&args[0])?;
        self.hold(snapshot.len() * VALUE_BYTES)?;
        let mut out = Vec::with_capacity(snapshot.len());
        for item in snapshot {
            out.push(self.call_function(&args[1], vec![item])?);
        }
        Ok(Value::new_list(out))
    }

    fn list_filter(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let mut out = Vec::new();
        for item in self.list_snapshot(&args[0])? {
            if self.call_predicate("filter", &args[1], vec![item.clone()])? {
                if out.len() == out.capacity() {
                    self.hold(out.capacity() * VALUE_BYTES)?;
                }
                out.push(item);
            }
        }
        Ok(Value::new_list(out))
    }

    fn list_fold(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let mut acc = args[1].clone();
        for item in self.list_snapshot(&args[0])? {
            acc = self.call_function(&args[2], vec![acc, item])?;
        }
        Ok(acc)
    }

    fn map_each(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        for (k, v) in self.map_snapshot(&args[0])? {
            self.call_function(&args[1], vec![k.to_value(), v])?;
        }
        Ok(Value::Unit)
    }

    fn map_map_entries(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let snapshot = self.map_snapshot(&args[0])?;
        self.hold(snapshot.len() * VALUE_BYTES)?;
        let mut out = Vec::with_capacity(snapshot.len());
        for (k, v) in snapshot {
            out.push(self.call_function(&args[1], vec![k.to_value(), v])?);
        }
        Ok(Value::new_list(out))
    }

    fn map_filter(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        let mut out = BTreeMap::new();
        for (k, v) in self.map_snapshot(&args[0])? {
            if self.call_predicate("filter", &args[1], vec![k.to_value(), v.clone()])? {
                self.hold(ENTRY_BYTES)?;
                out.insert(k, v);
            }
        }
        Ok(Value::new_map(out))
    }

    /// The payload of the `Result` in `v`, as `Err` when it is one.
    fn result_payload(&self, v: &Value) -> Result<Result<Value, Value>, RuntimeError> {
        match v {
            Value::Enum(e) => {
                let payload = e.fields.borrow()[0].clone();
                Ok(if e.tag == wscript_core::defs::TAG_OK {
                    Ok(payload)
                } else {
                    Err(payload)
                })
            }
            other => self.type_confusion("enum", other),
        }
    }

    fn result_unwrap(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        match self.result_payload(&args[0])? {
            Ok(v) => Ok(v),
            Err(err) => {
                let shown = self.display_value(&err)?;
                Err(self.fault(format!("called unwrap() on Err: {shown}")))
            }
        }
    }

    fn result_expect(&mut self, args: &[Value]) -> Result<Value, RuntimeError> {
        match self.result_payload(&args[0])? {
            Ok(v) => Ok(v),
            Err(err) => {
                // `<msg>: <err>`, as Rust's `Result::expect` reads: the
                // message names the step, the `Err` payload says why.
                let msg = self.str_arg(&args[1])?;
                let shown = self.display_value(&err)?;
                Err(self.fault(format!("{msg}: {shown}")))
            }
        }
    }

    pub(crate) fn as_key(&self, v: &Value) -> Result<Key, RuntimeError> {
        Key::from_value(v)
            .ok_or_else(|| self.fault(format!("invalid map key of type {}", v.kind_name())))
    }

    /// Stable merge sort threading a fallible, script-re-entering
    /// comparator (`Vec::sort_by` can neither fail nor take `&mut Vm`).
    /// Operates on a snapshot; callers write the result back. Ties keep
    /// the left/earlier element (stability).
    fn merge_sort(
        &mut self,
        items: Vec<Value>,
        cmp: &mut impl FnMut(&mut Vm, &Value, &Value) -> Result<i64, RuntimeError>,
    ) -> Result<Vec<Value>, RuntimeError> {
        if items.len() < 2 {
            return Ok(items);
        }
        let mid = items.len() / 2;
        let mut right = items;
        let left = self.merge_sort(right.drain(..mid).collect(), cmp)?;
        let right = self.merge_sort(right, cmp)?;
        let mut out = Vec::with_capacity(left.len() + right.len());
        let (mut li, mut ri) = (0, 0);
        while li < left.len() && ri < right.len() {
            if cmp(self, &right[ri], &left[li])? < 0 {
                out.push(right[ri].clone());
                ri += 1;
            } else {
                out.push(left[li].clone());
                li += 1;
            }
        }
        out.extend_from_slice(&left[li..]);
        out.extend_from_slice(&right[ri..]);
        Ok(out)
    }

    /// Render one value under a `{:spec}` format spec. Base conversion and
    /// precision happen here (they need the typed value); padding is the
    /// shared `fmt_spec::pad_spec`.
    fn format_with_spec(&mut self, spec: &FmtSpec, v: &Value) -> Result<String, RuntimeError> {
        let plain = if let Some(num) = spec.num {
            let Value::Int(n) = v else {
                return Err(self.fault(format!(
                    "fmt: `{{:x}}`-style base formats require an int, found {}",
                    v.kind_name()
                )));
            };
            match num {
                FmtNum::HexLower => format!("{n:x}"),
                FmtNum::HexUpper => format!("{n:X}"),
                FmtNum::Binary => format!("{n:b}"),
                FmtNum::Octal => format!("{n:o}"),
            }
        } else if let Some(p) = spec.prec {
            match v {
                Value::Float(f) => {
                    self.charge_bytes(p)?;
                    format!("{f:.p$}")
                }
                Value::Str(_) => self.display_value(v)?.chars().take(p).collect(),
                other => {
                    return Err(self.fault(format!(
                        "fmt: a `.{p}` precision requires a float or string, found {}",
                        other.kind_name()
                    )));
                }
            }
        } else {
            self.display_value(v)?
        };
        // The width is a constant of at most 100,000, but one template can
        // be formatted again and again.
        self.charge_bytes(spec.width.unwrap_or(0))?;
        let numeric = matches!(v, Value::Int(_) | Value::Float(_));
        Ok(fmt_spec::pad_spec(spec, plain, numeric))
    }
}

/// Total order over primitive values (list sort — checker restricts
/// elements to int/float/char/string).
fn prim_cmp(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Float(x), Value::Float(y)) => x.total_cmp(y),
        (Value::Char(x), Value::Char(y)) => x.cmp(y),
        (Value::Str(x), Value::Str(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => Ordering::Equal,
    }
}
