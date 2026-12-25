//! Runs the part of YouTube's player script that unlocks a stream's address.
//!
//! A browser engine would take more memory than all of MTUI. This one knows
//! just the old language the script is written in, reads a function only when
//! it is called, never collects garbage because it lives for a moment, and
//! gives the script nothing to reach: no files, no network, no page.

mod builtins;
mod parse;
mod regex;
mod source;
mod stack;
mod value;

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

pub use source::Source;

use parse::{Body, Expr, Func, Op, Parser, Role, Stmt, Unary};
use value::{Atom, Atoms, Obj, Str, Table, Value, number_text, text_number, words::*};

/// Longest a script may run, and the most things it may create.
const TIME: Duration = Duration::from_secs(20);
const THINGS: usize = 60_000;
/// Calls within calls, which each take some of the thread's stack.
const DEPTH: u32 = 400;
/// A function longer than this is the script itself. It is read and run one
/// statement at a time, and goes on when one fails for want of a real page.
const WHOLE: u32 = 1 << 19;

enum Stop { Throw(Value), End(&'static str) }
const UNREADABLE: Stop = Stop::End("could not be read");
const TOO_DEEP: Stop = Stop::End("is nested too deeply");
/// The variables and functions of a statement.
type Declared = (Vec<Atom>, Vec<(Atom, Func)>);
type Res<T = Value> = std::result::Result<T, Stop>;
/// Makes the new value of a place, and the result, out of the old value.
type Change<'a> = &'a mut dyn FnMut(&mut Vm, Value) -> Res<(Value, Value)>;
type Native = fn(&mut Vm, &Value, &[Value]) -> Res;

#[derive(Clone, Copy)]
enum Key { Name(Atom), Index(u32) }

/// Lists are boxed to keep every other object small.
#[allow(clippy::box_collection)]
enum Kind {
    Plain,
    /// `false` for a function's `arguments`.
    List(Box<Vec<Value>>, bool),
    Func { start: u32, end: u32, scope: u32, name: Atom },
    Native(Native),
    Bound(Box<(Value, Value, Vec<Value>)>),
    Wrapped(Value),
    Date(f64),
    Regex(Rc<Pattern>),
    Error,
    /// Stands for everything of a page: any part of it, or what it returns, is
    /// itself again.
    Page,
}

struct Pattern { regex: regex::Regex, source: Str, flags: String }

struct Object { proto: Option<Obj>, table: Option<Box<Table>>, kind: Kind }

/// Every object, in groups. One long list would need twice the room while it
/// grows.
#[derive(Default)]
struct Objects(Vec<Vec<Object>>);
const GROUP: usize = 1024;

impl Objects {
    fn len(&self) -> usize { self.0.last().map_or(0, |last| (self.0.len() - 1) * GROUP + last.len()) }

    fn push(&mut self, object: Object) {
        if self.0.last().is_none_or(|last| last.len() == GROUP) { self.0.push(Vec::with_capacity(GROUP)); }
        if let Some(last) = self.0.last_mut() { last.push(object); }
    }
}

struct Scope { parent: u32, captured: bool, vars: Table }
const GLOBAL: u32 = u32::MAX;

struct Place { scope: u32, this: Value }

enum Flow { Next, Break(Atom), Continue(Atom), Return(Value) }

#[derive(Clone, Copy)]
enum Fault { Error, Type, Range, Reference, Syntax, Uri }

#[derive(Default)]
struct Protos { object: Obj, function: Obj, array: Obj, string: Obj, number: Obj, boolean: Obj, date: Obj, regex: Obj, errors: [Obj; 6] }

struct Vm {
    src: Source,
    atoms: Atoms,
    objs: Objects,
    scopes: Vec<Scope>,
    accessors: Vec<(Value, Value)>,
    bodies: HashMap<u32, Rc<Body>>,
    protos: Protos,
    global: Obj,
    page: Obj,
    constructing: bool,
    depth: u32,
    /// Lists being turned into text right now, since one may contain itself.
    joining: Vec<Obj>,
    steps: u32,
    until: Instant,
    /// Statements of the script itself that failed.
    skipped: Vec<String>,
}

/// Unlocks `puzzle`, the `n` in a stream's address, with the player script.
/// `open` is called on the thread that runs it.
pub fn unlock(open: impl FnOnce() -> std::io::Result<Source> + Send + 'static, puzzle: &str) -> Result<String> {
    if puzzle.is_empty() || !puzzle.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) {
        bail!("YouTube sent an unreadable address");
    }
    let puzzle = puzzle.to_string();
    let work = move || {
        let mut vm = Vm::new(open()?);
        vm.run()?;
        vm.answer(&puzzle)
    };
    stack::run(work)?.context("YouTube's player script could not be read")?
}

/// What the player tells YouTube to get addresses this script can unlock.
pub fn timestamp(script: &mut Source) -> Option<u32> {
    script.digits(&[b"signatureTimestamp:", b"sts:"]).ok()?
}

impl Vm {
    fn run(&mut self) -> Result<()> {
        // Nothing else exists yet, so all of the text may for a moment.
        let all = self.src.part(0, self.src.len())?;
        let program = Parser::new(all, 0, &mut self.atoms).and_then(Parser::program);
        let program = program.map_err(|bad| anyhow::anyhow!("YouTube's player script could not be read at {}", bad.0))?;
        let context = Place { scope: GLOBAL, this: Value::Obj(self.global) };
        for name in &program.vars { self.define(self.global, *name, Value::Undefined, false); }
        for (name, func) in &program.funcs {
            let value = self.function(*func, GLOBAL);
            self.define(self.global, *name, value, false);
        }
        self.block(&program.code, &context).map(drop).map_err(|stop| self.explain(stop))?;
        // What set everything up is not needed again.
        self.bodies = HashMap::new();
        Ok(())
    }

    /// Finds the script's address reader by what it does, since its name
    /// changes with every version, and lets it unlock the puzzle.
    fn answer(&mut self, puzzle: &str) -> Result<String> {
        let player = self.atoms.intern_str("_yt_player");
        let Some(Value::Obj(player)) = self.own(self.global, Key::Name(player)) else { bail!("YouTube's player script has no player") };
        let address = Value::from(format!("https://x.googlevideo.com/videoplayback?expire=1&n={puzzle}&itag=140").as_str());
        let classes: Vec<_> = self.table(player).map(|table| table.entries().map(|entry| entry.value.clone()).collect()).unwrap_or_default();
        for class in classes {
            let Value::Obj(object) = class else { continue };
            if !matches!(self.at(object).kind, Kind::Func { .. }) { continue; }
            let Some(Value::Obj(proto)) = self.own(object, Key::Name(PROTOTYPE)) else { continue };
            if self.own(proto, Key::Name(GET)).is_none() || self.own(proto, Key::Name(SET)).is_none() { continue; }
            match self.read(&class, &address) {
                Ok(Value::Str(text)) => {
                    let text = String::from_utf16_lossy(&text);
                    if text != puzzle && !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) { return Ok(text); }
                }
                Err(Stop::End(why)) => bail!("YouTube's player script {why}"),
                _ => {}
            }
        }
        bail!("YouTube's player script did not unlock the song")
    }

    fn read(&mut self, class: &Value, address: &Value) -> Res {
        let url = self.construct(class, &[address.clone(), Value::Bool(true)])?;
        let set = self.get(&url, Key::Name(SET))?;
        self.call(&set, url.clone(), &["alr".into(), "yes".into()])?;
        let get = self.get(&url, Key::Name(GET))?;
        self.call(&get, url, &["n".into()])
    }

    fn explain(&mut self, stop: Stop) -> anyhow::Error {
        match stop {
            Stop::End(why) => anyhow::anyhow!("YouTube's player script {why}"),
            Stop::Throw(value) => {
                let text = self.text_of(&value).unwrap_or_default();
                anyhow::anyhow!("YouTube's player script failed: {}", String::from_utf16_lossy(&text))
            }
        }
    }

    // Objects

    fn at(&self, object: Obj) -> &Object { &self.objs.0[object as usize / GROUP][object as usize % GROUP] }
    fn at_mut(&mut self, object: Obj) -> &mut Object { &mut self.objs.0[object as usize / GROUP][object as usize % GROUP] }
    fn frozen(&self, object: Obj) -> bool { self.table(object).is_some_and(|table| table.frozen) }
    fn table(&self, object: Obj) -> Option<&Table> { self.at(object).table.as_deref() }

    fn create(&mut self, proto: Obj, kind: Kind) -> Obj {
        self.objs.push(Object { proto: Some(proto), table: None, kind });
        self.objs.len() as Obj - 1
    }

    fn plain(&mut self) -> Obj { self.create(self.protos.object, Kind::Plain) }
    fn list(&mut self, items: Vec<Value>) -> Value { Value::Obj(self.create(self.protos.array, Kind::List(Box::new(items), true))) }

    fn function(&mut self, func: Func, scope: u32) -> Value {
        if scope != GLOBAL { self.scopes[scope as usize].captured = true; }
        Value::Obj(self.create(self.protos.function, Kind::Func { start: func.start, end: func.end, scope, name: func.name }))
    }

    fn text(&self, atom: Atom) -> Value { Value::Str(Rc::new(self.atoms.text(atom).to_vec())) }

    fn fail<T>(&mut self, fault: Fault, message: &str) -> Res<T> {
        let error = self.create(self.protos.errors[fault as usize], Kind::Error);
        self.define(error, MESSAGE, message.into(), true);
        self.define(error, STACK, message.into(), true);
        Err(Stop::Throw(Value::Obj(error)))
    }

    fn define(&mut self, object: Obj, name: Atom, value: Value, hidden: bool) {
        self.at_mut(object).table.get_or_insert_default().set(name, value, hidden);
    }

    fn key_of(&mut self, text: &[u16]) -> Key {
        let digits = (1..=9).contains(&text.len()) && text.iter().all(|unit| (48..58).contains(unit)) && (text[0] != 48 || text.len() == 1);
        if digits { Key::Index(text.iter().fold(0, |sum, unit| sum * 10 + u32::from(*unit) - 48)) } else { Key::Name(self.atoms.intern(text)) }
    }

    fn key(&mut self, value: &Value) -> Res<Key> {
        Ok(match value {
            Value::Num(number) if *number >= 0.0 && *number < 1e9 && number.fract() == 0.0 => Key::Index(*number as u32),
            Value::Str(text) => self.key_of(text),
            _ => { let text = self.text_of(value)?; self.key_of(&text) }
        })
    }

    fn name_of(&mut self, key: Key) -> Atom {
        match key { Key::Name(name) => name, Key::Index(index) => self.atoms.intern_str(&index.to_string()) }
    }

    fn own(&mut self, object: Obj, key: Key) -> Option<Value> {
        let unit = |text: &Str, index: u32| text.get(index as usize).map(|unit| Value::Str(Rc::new(vec![*unit])));
        match (&self.at(object).kind, key) {
            (Kind::Page, Key::Name(LENGTH)) => return Some(Value::Num(0.0)),
            (Kind::Page, _) => return Some(Value::Obj(object)),
            (Kind::List(list, _), Key::Index(index)) => return list.get(index as usize).cloned(),
            (Kind::List(list, _), Key::Name(LENGTH)) => return Some(Value::Num(list.len() as f64)),
            (Kind::Wrapped(Value::Str(text)), Key::Index(index)) => return unit(text, index),
            (Kind::Wrapped(Value::Str(text)), Key::Name(LENGTH)) => return Some(Value::Num(text.len() as f64)),
            _ => {}
        }
        let name = self.name_of(key);
        if let Some(found) = self.table(object).and_then(|table| table.get(name)) { return Some(found.clone()); }
        let Kind::Func { start, name: own, .. } = self.at(object).kind else { return None };
        match name {
            PROTOTYPE => {
                let proto = self.plain();
                self.define(proto, CONSTRUCTOR, Value::Obj(object), true);
                self.define(object, PROTOTYPE, Value::Obj(proto), true);
                Some(Value::Obj(proto))
            }
            LENGTH => {
                // No list of parameters is longer than this.
                let (_, text) = self.src.part(start as usize + 1, start as usize + 1024).ok()?;
                let params: Vec<_> = text.iter().take_while(|byte| **byte != b')').copied().collect();
                let empty = params.iter().all(u8::is_ascii_whitespace);
                Some(Value::Num(if empty { 0.0 } else { params.iter().filter(|byte| **byte == b',').count() as f64 + 1.0 }))
            }
            NAME => Some(self.text(own)),
            _ => None,
        }
    }

    /// Looks for `key` in `object` and what it inherits from.
    fn find(&mut self, object: Obj, key: Key) -> Option<Value> {
        let mut at = Some(object);
        while let Some(object) = at {
            if let Some(found) = self.own(object, key) { return Some(found); }
            at = self.at(object).proto;
        }
        None
    }

    fn get(&mut self, base: &Value, key: Key) -> Res {
        let object = match base {
            Value::Obj(object) => *object,
            Value::Str(text) => match key {
                Key::Index(index) => return Ok(text.get(index as usize).map_or(Value::Undefined, |unit| Value::Str(Rc::new(vec![*unit])))),
                Key::Name(LENGTH) => return Ok(Value::Num(text.len() as f64)),
                _ => self.protos.string,
            },
            Value::Num(_) => self.protos.number,
            Value::Bool(_) => self.protos.boolean,
            _ => {
                let name = self.name_of(key);
                let message = format!("cannot read {} of nothing", String::from_utf16_lossy(self.atoms.text(name)));
                return self.fail(Fault::Type, &message);
            }
        };
        if let Key::Name(PROTO) = key { return Ok(self.at(object).proto.map_or(Value::Null, Value::Obj)); }
        match self.find(object, key) {
            Some(Value::Accessor(at)) => match self.accessors[at as usize].0.clone() {
                Value::Undefined => Ok(Value::Undefined),
                getter => self.call(&getter, base.clone(), &[]),
            },
            found => Ok(found.unwrap_or(Value::Undefined)),
        }
    }

    fn put(&mut self, base: &Value, key: Key, value: Value) -> Res<()> {
        let object = match base {
            Value::Obj(object) => *object,
            Value::Undefined | Value::Null => return self.fail(Fault::Type, "cannot change nothing"),
            _ => return Ok(()),
        };
        match (&mut self.at_mut(object).kind, key) {
            (Kind::Page, _) => return Ok(()),
            (Kind::List(list, _), Key::Index(index)) => {
                let index = index as usize;
                if index >= list.len() {
                    if index > list.len() + 100_000 { return Err(Stop::End("needs too much memory")); }
                    list.resize(index + 1, Value::Undefined);
                }
                list[index] = value;
                return Ok(());
            }
            (Kind::List(list, _), Key::Name(LENGTH)) => {
                if let Value::Num(length) = value { list.resize((length.max(0.0) as usize).min(1_000_000), Value::Undefined); }
                return Ok(());
            }
            _ => {}
        }
        let name = self.name_of(key);
        if name == PROTO {
            self.at_mut(object).proto = if let Value::Obj(proto) = value { Some(proto) } else { None };
            return Ok(());
        }
        if let Some(table) = &mut self.at_mut(object).table {
            let frozen = table.frozen;
            if let Some(found) = table.get_mut(name) && !matches!(found, Value::Accessor(_)) {
                if !frozen { *found = value; }
                return Ok(());
            }
        }
        if let Some(Value::Accessor(at)) = self.find(object, key) {
            let setter = self.accessors[at as usize].1.clone();
            return if matches!(setter, Value::Undefined) { Ok(()) } else { self.call(&setter, base.clone(), &[value]).map(drop) };
        }
        if !self.frozen(object) { self.define(object, name, value, false); }
        Ok(())
    }

    fn has(&mut self, object: Obj, key: Key) -> bool { !matches!(self.at(object).kind, Kind::Page) && self.find(object, key).is_some() }

    /// An object's own names: numbers first, as scripts expect.
    fn keys(&mut self, object: Obj, hidden: bool) -> Vec<Value> {
        let count = match &self.at(object).kind { Kind::List(list, _) => list.len(), Kind::Wrapped(Value::Str(text)) => text.len(), _ => 0 };
        let mut names: Vec<_> = self.table(object).map(|table| table.entries().filter(|entry| hidden || !entry.hidden).map(|entry| entry.key).collect()).unwrap_or_default();
        let number = |vm: &mut Self, name: Atom| { let text = vm.atoms.text(name).to_vec(); if let Key::Index(index) = vm.key_of(&text) { index } else { u32::MAX } };
        let mut order: Vec<_> = names.drain(..).map(|name| (number(self, name), name)).collect();
        if order.iter().any(|(index, _)| *index != u32::MAX) { order.sort_by_key(|(index, _)| *index); }
        (0..count).map(|index| index.to_string().as_str().into()).chain(order.into_iter().map(|(_, name)| self.text(name))).collect()
    }

    fn items(&mut self, value: &Value) -> Res<Vec<Value>> {
        match value {
            Value::Undefined | Value::Null => return Ok(Vec::new()),
            Value::Obj(object) => if let Kind::List(list, _) = &self.at(*object).kind { return Ok(list.to_vec()); },
            _ => {}
        }
        let length = self.get(value, Key::Name(LENGTH))?;
        let length = self.number(&length)?.clamp(0.0, 1e6) as u32;
        (0..length).map(|index| self.get(value, Key::Index(index))).collect()
    }

    // Conversions

    fn truthy(value: &Value) -> bool {
        match value {
            Value::Undefined | Value::Null => false,
            Value::Bool(value) => *value,
            Value::Num(value) => *value != 0.0 && !value.is_nan(),
            Value::Str(text) => !text.is_empty(),
            _ => true,
        }
    }

    fn primitive(&mut self, value: &Value, text_first: bool) -> Res {
        let Value::Obj(object) = value else { return Ok(value.clone()) };
        if matches!(self.at(*object).kind, Kind::Page) { return Ok("".into()); }
        let text_first = text_first || matches!(self.at(*object).kind, Kind::Date(_));
        for name in if text_first { [TO_STRING, VALUE_OF] } else { [VALUE_OF, TO_STRING] } {
            let method = self.get(value, Key::Name(name))?;
            if self.callable(&method) {
                let result = self.call(&method, value.clone(), &[])?;
                if !matches!(result, Value::Obj(_)) { return Ok(result); }
            }
        }
        self.fail(Fault::Type, "an object has no simple value")
    }

    fn number(&mut self, value: &Value) -> Res<f64> {
        Ok(match value {
            Value::Num(value) => *value,
            Value::Undefined | Value::Accessor(_) => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(value) => f64::from(u8::from(*value)),
            Value::Str(text) => text_number(text),
            Value::Obj(_) => {
                if let Value::Obj(object) = value && let Kind::Date(time) = self.at(*object).kind { return Ok(time); }
                let simple = self.primitive(value, false)?;
                return self.number(&simple);
            }
        })
    }

    fn int(&mut self, value: &Value) -> Res<i32> {
        let number = self.number(value)?;
        if number.is_finite() && number.abs() < 2_147_483_648.0 { return Ok(number as i32); }
        Ok(if number.is_finite() { number.trunc().rem_euclid(4_294_967_296.0) as u32 as i32 } else { 0 })
    }

    fn text_of(&mut self, value: &Value) -> Res<Str> {
        let text = match value {
            Value::Str(text) => return Ok(text.clone()),
            Value::Undefined | Value::Accessor(_) => "undefined".into(),
            Value::Null => "null".into(),
            Value::Bool(value) => value.to_string(),
            Value::Num(value) => number_text(*value),
            Value::Obj(_) => { let simple = self.primitive(value, true)?; return self.text_of(&simple); }
        };
        Ok(Rc::new(text.encode_utf16().collect()))
    }

    fn callable(&self, value: &Value) -> bool {
        matches!(value, Value::Obj(object) if matches!(self.at(*object).kind, Kind::Func { .. } | Kind::Native(_) | Kind::Bound(_) | Kind::Page))
    }

    fn same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Num(a), Value::Num(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Obj(a), Value::Obj(b)) => a == b,
            _ => false,
        }
    }

    fn equal(&mut self, a: &Value, b: &Value) -> Res<bool> {
        Ok(match (a, b) {
            (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
            (Value::Undefined | Value::Null, _) | (_, Value::Undefined | Value::Null) => false,
            (Value::Obj(_), Value::Obj(_)) | (Value::Str(_), Value::Str(_)) => Self::same(a, b),
            (Value::Obj(_), _) => { let a = self.primitive(a, false)?; return self.equal(&a, b); }
            (_, Value::Obj(_)) => { let b = self.primitive(b, false)?; return self.equal(a, &b); }
            _ => self.number(a)? == self.number(b)?,
        })
    }

    fn binary(&mut self, op: Op, a: &Value, b: &Value) -> Res {
        if let (Value::Num(a), Value::Num(b)) = (a, b) {
            match op {
                Op::Add => return Ok(Value::Num(a + b)),
                Op::Sub => return Ok(Value::Num(a - b)),
                Op::Lt => return Ok(Value::Bool(a < b)),
                Op::Gt => return Ok(Value::Bool(a > b)),
                _ => {}
            }
        }
        Ok(match op {
            Op::Add => {
                let (a, b) = (self.primitive(a, false)?, self.primitive(b, false)?);
                if matches!(a, Value::Str(_)) || matches!(b, Value::Str(_)) {
                    let (a, b) = (self.text_of(&a)?, self.text_of(&b)?);
                    if a.len() + b.len() > 4_000_000 { return Err(Stop::End("needs too much memory")); }
                    let mut sum = Vec::with_capacity(a.len() + b.len());
                    sum.extend_from_slice(&a);
                    sum.extend_from_slice(&b);
                    Value::Str(Rc::new(sum))
                } else {
                    Value::Num(self.number(&a)? + self.number(&b)?)
                }
            }
            Op::Sub => Value::Num(self.number(a)? - self.number(b)?),
            Op::Mul => Value::Num(self.number(a)? * self.number(b)?),
            Op::Div => Value::Num(self.number(a)? / self.number(b)?),
            Op::Rem => Value::Num(self.number(a)? % self.number(b)?),
            Op::Shl => Value::Num(f64::from(self.int(a)?.wrapping_shl(self.int(b)? as u32))),
            Op::Shr => Value::Num(f64::from(self.int(a)?.wrapping_shr(self.int(b)? as u32))),
            Op::UShr => Value::Num(f64::from((self.int(a)? as u32).wrapping_shr(self.int(b)? as u32))),
            Op::And => Value::Num(f64::from(self.int(a)? & self.int(b)?)),
            Op::Or => Value::Num(f64::from(self.int(a)? | self.int(b)?)),
            Op::Xor => Value::Num(f64::from(self.int(a)? ^ self.int(b)?)),
            Op::Lt | Op::Gt | Op::Le | Op::Ge => {
                let (a, b) = (self.primitive(a, false)?, self.primitive(b, false)?);
                let order = if let (Value::Str(a), Value::Str(b)) = (&a, &b) { Some(a.cmp(b)) } else { self.number(&a)?.partial_cmp(&self.number(&b)?) };
                Value::Bool(order.is_some_and(|order| match op { Op::Lt => order.is_lt(), Op::Gt => order.is_gt(), Op::Le => order.is_le(), _ => order.is_ge() }))
            }
            Op::Eq => Value::Bool(self.equal(a, b)?),
            Op::Ne => Value::Bool(!self.equal(a, b)?),
            Op::Same => Value::Bool(Self::same(a, b)),
            Op::NotSame => Value::Bool(!Self::same(a, b)),
            Op::In => {
                let Value::Obj(object) = b else { return self.fail(Fault::Type, "cannot look inside a simple value") };
                let key = self.key(a)?;
                Value::Bool(self.has(*object, key))
            }
            Op::InstanceOf => {
                if !self.callable(b) { return self.fail(Fault::Type, "instanceof needs a function"); }
                let class = if let Value::Obj(object) = b && let Kind::Bound(bound) = &self.at(*object).kind { bound.0.clone() } else { b.clone() };
                let proto = self.get(&class, Key::Name(PROTOTYPE))?;
                let mut at = if let Value::Obj(object) = a { self.at(*object).proto } else { None };
                while let Some(object) = at {
                    if matches!(proto, Value::Obj(proto) if proto == object) { return Ok(Value::Bool(true)); }
                    at = self.at(object).proto;
                }
                Value::Bool(false)
            }
        })
    }

    // Functions

    fn call(&mut self, function: &Value, this: Value, args: &[Value]) -> Res {
        let Value::Obj(object) = function else { return self.fail(Fault::Type, "this is not a function") };
        match &self.at(*object).kind {
            Kind::Func { start, end, scope, name } => {
                let func = Func { start: *start, end: *end, name: *name };
                self.enter(func, *scope, function, this, args)
            }
            Kind::Native(run) => { let run = *run; self.constructing = false; run(self, &this, args) }
            Kind::Bound(bound) => {
                let (target, this, mut all) = (bound.0.clone(), bound.1.clone(), bound.2.clone());
                all.extend_from_slice(args);
                self.call(&target, this, &all)
            }
            Kind::Page => Ok(function.clone()),
            _ => self.fail(Fault::Type, "this is not a function"),
        }
    }

    fn construct(&mut self, class: &Value, args: &[Value]) -> Res {
        let Value::Obj(object) = class else { return self.fail(Fault::Type, "this is not a class") };
        match &self.at(*object).kind {
            Kind::Func { .. } => {
                let proto = if let Value::Obj(proto) = self.get(class, Key::Name(PROTOTYPE))? { proto } else { self.protos.object };
                let made = Value::Obj(self.create(proto, Kind::Plain));
                let result = self.call(class, made.clone(), args)?;
                Ok(if matches!(result, Value::Obj(_)) { result } else { made })
            }
            Kind::Native(run) => { let run = *run; self.constructing = true; run(self, &Value::Undefined, args) }
            Kind::Bound(bound) => {
                let (target, mut all) = (bound.0.clone(), bound.2.clone());
                all.extend_from_slice(args);
                self.construct(&target, &all)
            }
            Kind::Page => Ok(class.clone()),
            _ => self.fail(Fault::Type, "this is not a class"),
        }
    }

    fn enter(&mut self, func: Func, parent: u32, function: &Value, this: Value, args: &[Value]) -> Res {
        if self.depth >= DEPTH { return self.fail(Fault::Range, "too many calls within calls"); }
        let this = if matches!(this, Value::Undefined | Value::Null) { Value::Obj(self.global) } else { this };
        let whole = func.end - func.start > WHOLE;
        let body = match self.bodies.get(&func.start) {
            Some(body) => body.clone(),
            None => {
                let body = self.parse(func, whole)?;
                self.bodies.insert(func.start, body.clone());
                body
            }
        };
        let mut vars = Table::default();
        if func.name != EMPTY { vars.set(func.name, function.clone(), false); }
        if body.uses_arguments { vars.set(ARGUMENTS, Value::Obj(self.create(self.protos.object, Kind::List(Box::new(args.to_vec()), false))), false); }
        for (index, name) in body.params.iter().enumerate() { vars.set(*name, args.get(index).cloned().unwrap_or(Value::Undefined), false); }
        for name in &body.vars { if vars.get(*name).is_none() || *name == func.name && !body.params.contains(name) { vars.set(*name, Value::Undefined, false); } }
        let scope = self.scopes.len() as u32;
        self.scopes.push(Scope { parent, captured: false, vars });
        for (name, func) in &body.funcs {
            let value = self.function(*func, scope);
            self.scopes[scope as usize].vars.set(*name, value, false);
        }
        self.depth += 1;
        let context = Place { scope, this };
        let result = if whole { self.stream(func, &context) } else { self.block(&body.code, &context) };
        self.depth -= 1;
        // Nothing can see these variables any more.
        if scope as usize + 1 == self.scopes.len() && !self.scopes[scope as usize].captured { self.scopes.pop(); }
        Ok(if let Flow::Return(value) = result? { value } else { Value::Undefined })
    }

    fn parse(&mut self, func: Func, whole: bool) -> Res<Rc<Body>> {
        if whole { return self.declarations(func).map(Rc::new); }
        let Ok(text) = self.src.part(func.start as usize, func.end as usize) else { return Err(UNREADABLE) };
        match Parser::new(text, func.start as usize, &mut self.atoms).and_then(Parser::function) {
            Ok(body) => Ok(Rc::new(body)),
            Err(bad) => self.fail(Fault::Syntax, &format!("unreadable at {}", bad.0)),
        }
    }

    /// Reads a long function without keeping more than what it declares.
    fn declarations(&mut self, func: Func) -> Res<Body> {
        let (mut vars, mut funcs) = (Vec::new(), Vec::new());
        let (params, mut at) = self.opening(func)?;
        while let Some((_, declared, next)) = self.next_statement(at)? {
            vars.extend(declared.0);
            funcs.extend(declared.1);
            at = next;
        }
        Ok(Body { params, vars, funcs, code: Vec::new(), uses_arguments: false })
    }

    /// The parameters of a function, and where its first statement starts.
    fn opening(&mut self, func: Func) -> Res<(Vec<Atom>, usize)> {
        let start = func.start as usize;
        let Ok(text) = self.src.around(start, false) else { return Err(UNREADABLE) };
        Parser::new(text, start, &mut self.atoms).and_then(|mut parser| {
            let params = parser.params()?;
            parser.expect("{")?;
            Ok((params, parser.at()))
        }).map_err(|_| UNREADABLE)
    }

    /// Reads the statement at `at`, what it declares, and where the next one
    /// starts. `None` at the end of the function.
    fn next_statement(&mut self, at: usize) -> Res<Option<(Stmt, Declared, usize)>> {
        let mut longer = false;
        loop {
            let Ok(text) = self.src.around(at, longer) else { return Err(UNREADABLE) };
            let (end, last) = (text.0 + text.1.len(), self.src.ends(&text));
            let read = Parser::new(text, at, &mut self.atoms).and_then(|mut parser| {
                if parser.is("}") { return Ok(None); }
                let code = parser.statement()?;
                Ok(Some((code, (std::mem::take(&mut parser.vars), std::mem::take(&mut parser.funcs)), parser.at())))
            });
            match read {
                Ok(None) => return Ok(None),
                // Close to the edge the next word may be cut, and mean another.
                Ok(Some(found)) if last || found.2 + 64 < end => return Ok(Some(found)),
                Err(_) if last => return Err(UNREADABLE),
                _ => longer = true,
            }
        }
    }

    /// Runs a long function while reading it.
    fn stream(&mut self, func: Func, context: &Place) -> Res<Flow> {
        let (_, mut at) = self.opening(func)?;
        while let Some((code, _, next)) = self.next_statement(at)? {
            match self.exec(&code, context, EMPTY) {
                Err(Stop::Throw(error)) => {
                    let why = self.explain(Stop::Throw(error));
                    if self.skipped.len() < 50 { self.skipped.push(format!("{at}: {why}")); }
                }
                Ok(Flow::Return(value)) => return Ok(Flow::Return(value)),
                Err(end) => return Err(end),
                Ok(_) => {}
            }
            at = next;
        }
        Ok(Flow::Next)
    }

    // Statements

    fn tick(&mut self) -> Res<()> {
        self.steps = self.steps.wrapping_add(1);
        if self.steps & 0xfff == 0 {
            if self.objs.len() > THINGS || self.scopes.len() > THINGS { return Err(Stop::End("needs too much memory")); }
            if Instant::now() > self.until { return Err(Stop::End("takes too long")); }
        }
        Ok(())
    }

    fn block(&mut self, code: &[Stmt], context: &Place) -> Res<Flow> {
        for statement in code {
            match self.exec(statement, context, EMPTY)? { Flow::Next => {} flow => return Ok(flow) }
        }
        Ok(Flow::Next)
    }

    fn exec(&mut self, statement: &Stmt, context: &Place, label: Atom) -> Res<Flow> {
        self.tick()?;
        if stack::is_full() { return Err(TOO_DEEP); }
        // What a loop does after its body: go on, or end with this.
        let after = |flow: Flow| match flow {
            Flow::Next | Flow::Continue(EMPTY) => None,
            Flow::Continue(to) if to == label => None,
            Flow::Break(EMPTY) => Some(Flow::Next),
            Flow::Break(to) if to == label => Some(Flow::Next),
            flow => Some(flow),
        };
        match statement {
            Stmt::Empty => {}
            Stmt::Expr(expr) => { self.eval(expr, context)?; }
            Stmt::Var(list) => for (name, value) in list {
                let value = self.eval(value, context)?;
                self.assign(context.scope, *name, value)?;
            },
            Stmt::Block(code) => return self.block(code, context),
            Stmt::If(test, then, other) => {
                if Self::truthy(&self.eval(test, context)?) { return self.exec(then, context, EMPTY); }
                if let Some(other) = other { return self.exec(other, context, EMPTY); }
            }
            Stmt::For(parts) => {
                let (first, test, step, body) = &**parts;
                self.exec(first, context, EMPTY)?;
                loop {
                    if let Some(test) = test && !Self::truthy(&self.eval(test, context)?) { break; }
                    if let Some(end) = after(self.exec(body, context, EMPTY)?) { return Ok(end); }
                    if let Some(step) = step { self.eval(step, context)?; }
                }
            }
            Stmt::ForIn(parts) => {
                let (target, object, body) = &**parts;
                let object = self.eval(object, context)?;
                let mut at = match object { Value::Obj(object) if !matches!(self.at(object).kind, Kind::Page) => Some(object), _ => None };
                let mut seen = Vec::new();
                while let Some(object) = at {
                    for name in self.keys(object, false) {
                        if seen.iter().any(|seen| Self::same(seen, &name)) { continue; }
                        let key = self.key(&name)?;
                        if self.own(object, key).is_none() { continue; }
                        if self.at(object).proto.is_some_and(|proto| proto != self.protos.object) || !seen.is_empty() { seen.push(name.clone()); }
                        self.store(target, name, context)?;
                        if let Some(end) = after(self.exec(body, context, EMPTY)?) { return Ok(end); }
                    }
                    at = self.at(object).proto;
                }
            }
            Stmt::While(test, body) => while Self::truthy(&self.eval(test, context)?) {
                if let Some(end) = after(self.exec(body, context, EMPTY)?) { return Ok(end); }
            },
            Stmt::DoWhile(body, test) => loop {
                if let Some(end) = after(self.exec(body, context, EMPTY)?) { return Ok(end); }
                if !Self::truthy(&self.eval(test, context)?) { break; }
            },
            Stmt::Return(value) => return Ok(Flow::Return(self.eval(value, context)?)),
            Stmt::Break(label) => return Ok(Flow::Break(*label)),
            Stmt::Continue(label) => return Ok(Flow::Continue(*label)),
            Stmt::Throw(value) => return Err(Stop::Throw(self.eval(value, context)?)),
            Stmt::Try(parts) => {
                let (code, catch, last) = &**parts;
                let mut result = self.block(code, context);
                if let (Err(Stop::Throw(error)), Some((name, code))) = (&result, catch) {
                    let mut vars = Table::default();
                    vars.set(*name, error.clone(), false);
                    let scope = self.scopes.len() as u32;
                    self.scopes.push(Scope { parent: context.scope, captured: false, vars });
                    result = self.block(code, &Place { scope, this: context.this.clone() });
                    if scope as usize + 1 == self.scopes.len() && !self.scopes[scope as usize].captured { self.scopes.pop(); }
                }
                if !matches!(result, Err(Stop::End(_))) {
                    match self.block(last, context)? { Flow::Next => {} flow => return Ok(flow) }
                }
                return result;
            }
            Stmt::Switch(value, cases) => {
                let value = self.eval(value, context)?;
                let mut start = None;
                for (index, (test, _)) in cases.iter().enumerate() {
                    if let Some(test) = test && Self::same(&self.eval(test, context)?, &value) { start = Some(index); break; }
                }
                let start = start.or_else(|| cases.iter().position(|(test, _)| test.is_none())).unwrap_or(cases.len());
                for (_, code) in &cases[start..] {
                    match self.block(code, context)? {
                        Flow::Next => {}
                        Flow::Break(to) if to == EMPTY || to == label => return Ok(Flow::Next),
                        flow => return Ok(flow),
                    }
                }
            }
            Stmt::Labeled(label, body) => return Ok(match self.exec(body, context, *label)? {
                Flow::Break(to) if to == *label => Flow::Next,
                flow => flow,
            }),
        }
        Ok(Flow::Next)
    }

    // Expressions

    fn lookup(&mut self, mut scope: u32, name: Atom) -> Option<Value> {
        while scope != GLOBAL {
            let at = &self.scopes[scope as usize];
            if let Some(value) = at.vars.get(name) { return Some(value.clone()); }
            scope = at.parent;
        }
        self.own(self.global, Key::Name(name))
    }

    fn assign(&mut self, mut scope: u32, name: Atom, value: Value) -> Res<()> {
        while scope != GLOBAL {
            let at = &mut self.scopes[scope as usize];
            if let Some(place) = at.vars.get_mut(name) { *place = value; return Ok(()); }
            scope = at.parent;
        }
        self.put(&Value::Obj(self.global), Key::Name(name), value)
    }

    fn store(&mut self, target: &Expr, value: Value, context: &Place) -> Res<()> {
        match target {
            Expr::Name(name) => self.assign(context.scope, *name, value),
            Expr::Member(base, name) => { let base = self.eval(base, context)?; self.put(&base, Key::Name(*name), value) }
            Expr::Index(pair) => {
                let (base, key) = (self.eval(&pair.0, context)?, self.eval(&pair.1, context)?);
                let key = self.key(&key)?;
                self.put(&base, key, value)
            }
            _ => self.fail(Fault::Reference, "this cannot be changed"),
        }
    }

    fn arguments(&mut self, list: &[Expr], context: &Place) -> Res<Vec<Value>> { list.iter().map(|expr| self.eval(expr, context)).collect() }

    /// Changes a place by what `change` makes of its value.
    fn update(&mut self, target: &Expr, context: &Place, change: Change<'_>) -> Res {
        let (base, key) = match target {
            Expr::Name(name) => {
                let old = self.eval(target, context)?;
                let (new, result) = change(self, old)?;
                self.assign(context.scope, *name, new)?;
                return Ok(result);
            }
            Expr::Member(base, name) => (self.eval(base, context)?, Key::Name(*name)),
            Expr::Index(pair) => {
                let (base, key) = (self.eval(&pair.0, context)?, self.eval(&pair.1, context)?);
                (base, self.key(&key)?)
            }
            _ => return self.fail(Fault::Reference, "this cannot be changed"),
        };
        let old = self.get(&base, key)?;
        let (new, result) = change(self, old)?;
        self.put(&base, key, new)?;
        Ok(result)
    }

    fn eval(&mut self, expr: &Expr, context: &Place) -> Res {
        if stack::is_full() { return Err(TOO_DEEP); }
        Ok(match expr {
            Expr::Undefined => Value::Undefined,
            Expr::Null => Value::Null,
            Expr::This => context.this.clone(),
            Expr::Bool(value) => Value::Bool(*value),
            Expr::Num(value) => Value::Num(*value),
            Expr::Str(text) => Value::Str(text.clone()),
            Expr::Name(name) => match self.lookup(context.scope, *name) {
                Some(Value::Accessor(_)) => return self.get(&Value::Obj(self.global), Key::Name(*name)),
                Some(value) => value,
                None => {
                    let message = format!("{} is not defined", String::from_utf16_lossy(self.atoms.text(*name)));
                    return self.fail(Fault::Reference, &message);
                }
            },
            Expr::Regex(source, flags) => return self.pattern(source.clone(), &String::from_utf16_lossy(flags)),
            Expr::Array(list) => { let items = self.arguments(list, context)?; self.list(items) }
            Expr::Object(list) => {
                let object = self.plain();
                for (name, role, value) in list {
                    let value = self.eval(value, context)?;
                    match role {
                        Role::Value => { let text = self.atoms.text(*name).to_vec(); let key = self.key_of(&text); let name = self.name_of(key); self.define(object, name, value, false); }
                        Role::Get => self.accessor(object, *name, Some(value), None, false),
                        Role::Set => self.accessor(object, *name, None, Some(value), false),
                    }
                }
                Value::Obj(object)
            }
            Expr::Func(func) => self.function(*func, context.scope),
            Expr::Unary(op, target) => return self.unary(*op, target, context),
            Expr::Step(by, new, target) => return self.update(target, context, &mut |vm, old| {
                let old = vm.number(&old)?;
                Ok((Value::Num(old + by), Value::Num(if *new { old + by } else { old })))
            }),
            Expr::Binary(op, pair) => {
                let (a, b) = (self.eval(&pair.0, context)?, self.eval(&pair.1, context)?);
                return self.binary(*op, &a, &b);
            }
            Expr::Both(pair) => { let first = self.eval(&pair.0, context)?; if Self::truthy(&first) { return self.eval(&pair.1, context); } first }
            Expr::Either(pair) => { let first = self.eval(&pair.0, context)?; if !Self::truthy(&first) { return self.eval(&pair.1, context); } first }
            Expr::Assign(None, pair) => match &pair.0 {
                Expr::Name(name) => { let value = self.eval(&pair.1, context)?; self.assign(context.scope, *name, value.clone())?; value }
                Expr::Member(base, name) => {
                    let base = self.eval(base, context)?;
                    let value = self.eval(&pair.1, context)?;
                    self.put(&base, Key::Name(*name), value.clone())?;
                    value
                }
                Expr::Index(place) => {
                    let (base, key) = (self.eval(&place.0, context)?, self.eval(&place.1, context)?);
                    let value = self.eval(&pair.1, context)?;
                    let key = self.key(&key)?;
                    self.put(&base, key, value.clone())?;
                    value
                }
                _ => return self.fail(Fault::Reference, "this cannot be changed"),
            },
            Expr::Assign(Some(op), pair) => return self.update(&pair.0, context, &mut |vm, old| {
                let by = vm.eval(&pair.1, context)?;
                let new = vm.binary(*op, &old, &by)?;
                Ok((new.clone(), new))
            }),
            Expr::Cond(parts) => {
                let test = Self::truthy(&self.eval(&parts.0, context)?);
                return self.eval(if test { &parts.1 } else { &parts.2 }, context);
            }
            Expr::Call(callee, args) => {
                self.tick()?;
                let (function, this) = match &**callee {
                    Expr::Member(base, name) => { let base = self.eval(base, context)?; (self.get(&base, Key::Name(*name))?, base) }
                    Expr::Index(pair) => {
                        let (base, key) = (self.eval(&pair.0, context)?, self.eval(&pair.1, context)?);
                        let key = self.key(&key)?;
                        (self.get(&base, key)?, base)
                    }
                    other => (self.eval(other, context)?, Value::Undefined),
                };
                let args = self.arguments(args, context)?;
                if !self.callable(&function) && let Expr::Member(_, name) | Expr::Name(name) = &**callee {
                    let message = format!("{} is not a function", String::from_utf16_lossy(self.atoms.text(*name)));
                    return self.fail(Fault::Type, &message);
                }
                return self.call(&function, this, &args);
            }
            Expr::New(class, args) => {
                let class = self.eval(class, context)?;
                let args = self.arguments(args, context)?;
                return self.construct(&class, &args);
            }
            Expr::Member(base, name) => { let base = self.eval(base, context)?; return self.get(&base, Key::Name(*name)); }
            Expr::Index(pair) => {
                let (base, key) = (self.eval(&pair.0, context)?, self.eval(&pair.1, context)?);
                let key = self.key(&key)?;
                return self.get(&base, key);
            }
            Expr::Seq(list) => { let mut last = Value::Undefined; for expr in list { last = self.eval(expr, context)?; } last }
        })
    }

    fn unary(&mut self, op: Unary, target: &Expr, context: &Place) -> Res {
        if op == Unary::TypeOf && let Expr::Name(name) = target && self.lookup(context.scope, *name).is_none() { return Ok("undefined".into()); }
        if op == Unary::Delete {
            let (base, key) = match target {
                Expr::Member(base, name) => (self.eval(base, context)?, Key::Name(*name)),
                Expr::Index(pair) => { let (base, key) = (self.eval(&pair.0, context)?, self.eval(&pair.1, context)?); (base, self.key(&key)?) }
                _ => return Ok(Value::Bool(true)),
            };
            if let Value::Obj(object) = base {
                let name = self.name_of(key);
                if self.frozen(object) { return Ok(Value::Bool(false)); }
                if let (Kind::List(list, _), Key::Index(index)) = (&mut self.at_mut(object).kind, key) && let Some(item) = list.get_mut(index as usize) { *item = Value::Undefined; }
                if let Some(table) = &mut self.at_mut(object).table { table.remove(name); }
            }
            return Ok(Value::Bool(true));
        }
        let value = self.eval(target, context)?;
        Ok(match op {
            Unary::Not => Value::Bool(!Self::truthy(&value)),
            Unary::BitNot => Value::Num(f64::from(!self.int(&value)?)),
            Unary::Plus => Value::Num(self.number(&value)?),
            Unary::Minus => Value::Num(-self.number(&value)?),
            Unary::TypeOf => match value {
                Value::Undefined => "undefined",
                Value::Bool(_) => "boolean",
                Value::Num(_) => "number",
                Value::Str(_) => "string",
                _ if self.callable(&value) => "function",
                _ => "object",
            }.into(),
            Unary::Void | Unary::Delete => Value::Undefined,
        })
    }

    fn accessor(&mut self, object: Obj, name: Atom, get: Option<Value>, set: Option<Value>, hidden: bool) {
        let old = match self.table(object).and_then(|table| table.get(name)) {
            Some(Value::Accessor(at)) => self.accessors[*at as usize].clone(),
            _ => (Value::Undefined, Value::Undefined),
        };
        self.accessors.push((get.unwrap_or(old.0), set.unwrap_or(old.1)));
        self.define(object, name, Value::Accessor(self.accessors.len() as u32 - 1), hidden);
    }

    fn pattern(&mut self, source: Str, flags: &str) -> Res {
        let Some(regex) = regex::Regex::new(&source, flags) else { return self.fail(Fault::Syntax, "unreadable pattern") };
        let object = self.create(self.protos.regex, Kind::Regex(Rc::new(Pattern { regex, source, flags: flags.into() })));
        self.define(object, LAST_INDEX, Value::Num(0.0), true);
        Ok(Value::Obj(object))
    }
}

#[cfg(test)]
mod tests;
