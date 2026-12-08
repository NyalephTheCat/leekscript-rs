//! Shared helpers: a test host whose "user functions" are Rust closures.

#![allow(dead_code)]

use std::rc::Rc;

use leekscript_runtime::render::{export, to_lstr};
use leekscript_runtime::value::{Array, Function, FunctionName, Map, Set};
use leekscript_runtime::{Ctx, Host, RuntimeError, Value, Version};

pub type UserFn = Box<dyn Fn(&mut Ctx, &[Value]) -> Result<Value, RuntimeError>>;

pub struct TestHost {
    pub ctx: Ctx,
    pub fns: Vec<UserFn>,
    pub calls: usize,
}

impl TestHost {
    pub fn new(version: Version) -> Self {
        TestHost {
            ctx: Ctx::new(version),
            fns: Vec::new(),
            calls: 0,
        }
    }

    pub fn v4() -> Self {
        TestHost::new(Version::V4)
    }

    /// Registers a closure and returns a function value calling it (entry charge `C(1)`).
    pub fn func(
        &mut self,
        f: impl Fn(&mut Ctx, &[Value]) -> Result<Value, RuntimeError> + 'static,
    ) -> Value {
        self.fns.push(Box::new(f));
        Value::Function(Rc::new(Function {
            id: (self.fns.len() - 1) as u64,
            name: FunctionName::Anonymous,
            receiver: None,
            payload: None,
        }))
    }

    pub fn call_fn(&mut self, name: &str, args: &[Value]) -> Value {
        leekscript_runtime::stdlib::call(self, name, args).unwrap()
    }

    pub fn try_call(&mut self, name: &str, args: &[Value]) -> Result<Value, RuntimeError> {
        leekscript_runtime::stdlib::call(self, name, args)
    }

    pub fn s(&mut self, v: &Value) -> String {
        to_lstr(self, v).unwrap().to_string_lossy()
    }

    pub fn ex(&mut self, v: &Value) -> String {
        export(self, v).unwrap().to_string_lossy()
    }

    pub fn arr(&self, items: Vec<Value>) -> Value {
        Value::Array(Array::from_vec(&self.ctx.ram, items).unwrap())
    }

    pub fn ints(&self, items: &[i64]) -> Value {
        self.arr(items.iter().map(|&i| Value::Int(i)).collect())
    }

    pub fn map(&self, entries: Vec<(Value, Value)>) -> Value {
        Value::Map(Map::from_entries(&self.ctx.ram, entries).unwrap())
    }

    pub fn set(&self, items: Vec<Value>) -> Value {
        Value::Set(Set::from_values(&self.ctx.ram, items).unwrap())
    }

    pub fn ops(&self) -> i64 {
        self.ctx.ops.operations()
    }
}

impl Host for TestHost {
    fn ctx(&mut self) -> &mut Ctx {
        &mut self.ctx
    }

    fn call(&mut self, f: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
        match f {
            Value::Function(func) => match func.name {
                FunctionName::System(name) => {
                    leekscript_runtime::stdlib::call_value(self, name, args)
                }
                _ => {
                    self.calls += 1;
                    self.ctx.charge(1)?;
                    let id = func.id as usize;
                    let fns = std::mem::take(&mut self.fns);
                    let r = fns[id](&mut self.ctx, args);
                    self.fns = fns;
                    r
                }
            },
            _ => Ok(Value::Null),
        }
    }
}

pub fn s(v: &str) -> Value {
    Value::from(v)
}
