//! Conversions between Python objects and `serde_json::Value`.

use rustpython_vm::builtins::{PyDict, PyFloat, PyInt, PyList, PyStr, PyTuple};
use rustpython_vm::{AsObject, PyObjectRef, PyResult, VirtualMachine};
use serde_json::Value;

const MAX_DEPTH: usize = 64;

/// JSON value to a Python object (`dict`, `list`, `str`, `int`, `float`, `bool`, `None`).
pub fn from_json(vm: &VirtualMachine, v: &Value) -> PyObjectRef {
    match v {
        Value::Null => vm.ctx.none(),
        Value::Bool(b) => vm.ctx.new_bool(*b).into(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                vm.ctx.new_int(i).into()
            } else if let Some(u) = n.as_u64() {
                vm.ctx.new_int(u).into()
            } else {
                vm.ctx.new_float(n.as_f64().unwrap_or(f64::NAN)).into()
            }
        }
        Value::String(s) => vm.ctx.new_str(s.as_str()).into(),
        Value::Array(a) => vm
            .ctx
            .new_list(a.iter().map(|x| from_json(vm, x)).collect())
            .into(),
        Value::Object(m) => {
            let d = vm.ctx.new_dict();
            for (k, x) in m {
                // Setting a str key on a fresh dict cannot fail.
                let _ = d.set_item(k.as_str(), from_json(vm, x), vm);
            }
            d.into()
        }
    }
}

/// Python object to JSON; dict keys become strings; unsupported types raise `TypeError`.
pub fn to_json(vm: &VirtualMachine, o: &PyObjectRef) -> PyResult<Value> {
    walk(vm, o, 0)
}

fn walk(vm: &VirtualMachine, o: &PyObjectRef, depth: usize) -> PyResult<Value> {
    if depth > MAX_DEPTH {
        return Err(vm.new_value_error("value is nested too deeply to convert"));
    }
    if vm.is_none(o) {
        return Ok(Value::Null);
    }
    if o.class().is(vm.ctx.types.bool_type) {
        let b = o.clone().try_to_bool(vm)?;
        return Ok(Value::Bool(b));
    }
    if let Some(i) = o.downcast_ref::<PyInt>() {
        let big = i.as_bigint();
        return Ok(match i64::try_from(big) {
            Ok(n) => Value::from(n),
            Err(_) => match u64::try_from(big) {
                Ok(n) => Value::from(n),
                Err(_) => serde_json::Number::from_f64(f64::NAN)
                    .map(Value::Number)
                    .unwrap_or_else(|| Value::String(big.to_string())),
            },
        });
    }
    if let Some(f) = o.downcast_ref::<PyFloat>() {
        let x = f.to_f64();
        return Ok(serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number));
    }
    if let Some(s) = o.downcast_ref::<PyStr>() {
        return Ok(Value::String(s.to_string_lossy().into_owned()));
    }
    if let Some(l) = o.downcast_ref::<PyList>() {
        let items: Vec<PyObjectRef> = l.borrow_vec().to_vec();
        return items
            .iter()
            .map(|x| walk(vm, x, depth + 1))
            .collect::<PyResult<Vec<_>>>()
            .map(Value::Array);
    }
    if let Some(t) = o.downcast_ref::<PyTuple>() {
        return t
            .as_slice()
            .iter()
            .map(|x| walk(vm, x, depth + 1))
            .collect::<PyResult<Vec<_>>>()
            .map(Value::Array);
    }
    if o.downcast_ref::<PyDict>().is_some() {
        let items = vm.call_method(o, "items", ())?;
        let list = vm.ctx.new_list(vec![]);
        vm.call_method(list.as_object(), "extend", (items,))?;
        let pairs: Vec<PyObjectRef> = list.borrow_vec().to_vec();
        let mut map = serde_json::Map::new();
        for p in pairs {
            let Some(t) = p.downcast_ref::<PyTuple>() else {
                continue;
            };
            let s = t.as_slice();
            let key = match walk(vm, &s[0], depth + 1)? {
                Value::String(k) => k,
                other => other.to_string(),
            };
            map.insert(key, walk(vm, &s[1], depth + 1)?);
        }
        return Ok(Value::Object(map));
    }
    Err(vm.new_type_error(format!("{} is not JSON serializable", o.class().name())))
}
