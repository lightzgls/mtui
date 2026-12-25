//! The functions every script expects to find.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::value::{Atom, Atoms, Obj, Str, Value, number_text, words::*};
use super::regex::Spans;
use super::{Fault, Key, Kind, Native, Object, Objects, Protos, Res, Source, Stop, TIME, Vm};

fn arg(args: &[Value], index: usize) -> Value { args.get(index).cloned().unwrap_or(Value::Undefined) }
fn text(units: Vec<u16>) -> Value { Value::Str(Rc::new(units)) }
fn is_space(unit: &u16) -> bool { matches!(unit, 9..=13 | 32 | 160 | 0xfeff | 0x2028 | 0x2029) }

fn position(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() { return Some(from.min(haystack.len())); }
    haystack.get(from..)?.windows(needle.len()).position(|part| part == needle).map(|at| at + from)
}

/// Where a position that may count from the end is.
fn place(at: f64, length: usize) -> usize {
    let at = if at.is_nan() { 0.0 } else { at.trunc() };
    (if at < 0.0 { at + length as f64 } else { at }).clamp(0.0, length as f64) as usize
}

fn now() -> f64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |time| time.as_millis() as f64) }

/// Days since 1970 of a date, and back.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let (year, month) = (year + month.div_euclid(12), month.rem_euclid(12) + 1);
    let year = if month <= 2 { year - 1 } else { year };
    let (era, of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year + day - 719_469
}

fn date(time: f64) -> [i64; 8] {
    let ms = time as i64;
    let (day, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let z = day + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 2 } else { mp - 10 };
    [yoe + era * 400 + i64::from(month < 2), month, doy - (153 * mp + 2) / 5 + 1, rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000, (day + 4).rem_euclid(7)]
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// Reads the date formats browsers do, as far as they agree on them.
fn read_date(source: &str) -> f64 {
    let source = source.trim();
    let (mut numbers, mut clock, mut zone, mut month, mut noon) = (Vec::new(), None, None, None, None);
    let bytes = source.as_bytes();
    let mut at = 0;
    let digits = |at: usize| bytes[at..].iter().take_while(|byte| byte.is_ascii_digit()).count();
    while at < bytes.len() {
        let count = digits(at);
        if count > 0 {
            let value: i64 = source[at..at + count].parse().unwrap_or(0);
            let sign = at.checked_sub(1).map(|before| bytes[before]).filter(|byte| matches!(byte, b'+' | b'-'));
            if let Some(sign) = sign.filter(|_| clock.is_some()) {
                at += count;
                let minutes = if count > 2 { value / 100 * 60 + value % 100 } else if bytes.get(at) == Some(&b':') {
                    let count = digits(at + 1);
                    let minutes = source[at + 1..at + 1 + count].parse::<i64>().unwrap_or(0);
                    at += 1 + count;
                    value * 60 + minutes
                } else { value * 60 };
                zone = Some(if sign == b'-' { -minutes } else { minutes });
                continue;
            }
            at += count;
            if clock.is_none() && bytes.get(at) == Some(&b':') {
                let mut parts = vec![value as f64];
                while bytes.get(at) == Some(&b':') {
                    let end = at + 1 + bytes[at + 1..].iter().take_while(|byte| byte.is_ascii_digit() || **byte == b'.').count();
                    parts.push(source[at + 1..end].parse().unwrap_or(f64::NAN));
                    at = end;
                }
                clock = Some(parts);
            } else {
                numbers.push((value, count));
            }
        } else if bytes[at].is_ascii_alphabetic() {
            let end = at + bytes[at..].iter().take_while(|byte| byte.is_ascii_alphabetic()).count();
            let word = &source[at..end];
            let named = word.get(..3).and_then(|short| MONTHS.iter().position(|month| month.eq_ignore_ascii_case(short)));
            match word.to_ascii_uppercase().as_str() {
                "AM" => noon = Some(0.0),
                "PM" => noon = Some(12.0),
                "Z" | "UTC" | "GMT" => zone = zone.or(Some(0)),
                "EST" | "CDT" => zone = Some(-300),
                "EDT" => zone = Some(-240),
                "CST" | "MDT" => zone = Some(-360),
                "MST" | "PDT" => zone = Some(-420),
                "PST" => zone = Some(-480),
                "T" => {}
                _ if named.is_some() => month = named,
                _ if word.get(..3).is_some_and(|short| WEEKDAYS.iter().any(|day| day.eq_ignore_ascii_case(short))) => {}
                _ => return f64::NAN,
            }
            at = end;
        } else {
            at += 1;
        }
    }
    let numbers: Vec<_> = numbers.into_iter().map(|(value, count)| if count <= 2 && value < 100 { (value, true) } else { (value, false) }).collect();
    let (year, month, day) = match (month, numbers.as_slice()) {
        (Some(month), [(a, _), (b, short)]) if *a <= 31 => (if *short { b + if *b < 50 { 2000 } else { 1900 } } else { *b }, month as i64, *a),
        (Some(month), [(year, _), (day, _)]) => (*year, month as i64, *day),
        (None, [(year, false), (month, _), (day, _)]) => (*year, month - 1, *day),
        (None, [(year, false), (month, _)]) => (*year, month - 1, 1),
        (None, [(year, false)]) => (*year, 0, 1),
        (None, [(month, _), (day, _), (year, short)]) => (if *short { year + if *year < 50 { 2000 } else { 1900 } } else { *year }, month - 1, *day),
        _ => return f64::NAN,
    };
    let clock = clock.unwrap_or_default();
    let part = |index: usize| clock.get(index).copied().unwrap_or(0.0);
    let hour = noon.map_or(part(0), |noon| part(0) % 12.0 + noon);
    days(year, month, day) as f64 * 86_400_000.0 + hour * 3_600_000.0 + (part(1) - zone.unwrap_or(0) as f64) * 60_000.0 + (part(2) * 1000.0).round()
}

fn encode(units: &[u16], keep: &str) -> Option<String> {
    let mut out = String::new();
    for c in char::decode_utf16(units.iter().copied()) {
        let c = c.ok()?;
        if c.is_ascii_alphanumeric() || keep.contains(c) { out.push(c); continue; }
        for byte in c.encode_utf8(&mut [0; 4]).bytes() { out += &format!("%{byte:02X}"); }
    }
    Some(out)
}

fn decode(units: &[u16], keep: &str) -> Option<Vec<u16>> {
    let source = String::from_utf16_lossy(units);
    let (mut out, mut rest) = (Vec::new(), source.as_str());
    while let Some(at) = rest.find('%') {
        out.extend(rest[..at].encode_utf16());
        let mut bytes = Vec::new();
        let mut end = at;
        loop {
            bytes.push(u8::from_str_radix(rest.get(end + 1..end + 3)?, 16).ok()?);
            end += 3;
            let length = match bytes[0] { 0..=0x7f => 1, 0xc0..=0xdf => 2, 0xe0..=0xef => 3, 0xf0..=0xf7 => 4, _ => return None };
            if bytes.len() == length { break; }
            if rest.as_bytes().get(end) != Some(&b'%') { return None; }
        }
        let c = std::str::from_utf8(&bytes).ok()?;
        out.extend(if keep.contains(c) { &rest[at..end] } else { c }.encode_utf16());
        rest = &rest[end..];
    }
    out.extend(rest.encode_utf16());
    Some(out)
}

const URI_WORD: &str = "-_.!~*'()";
const URI_ALL: &str = "-_.!~*'();/?:@&=+$,#";

fn radix_text(mut value: f64, radix: u32) -> String {
    let minus = value < 0.0;
    value = value.abs();
    let (mut whole, mut part) = (value.trunc(), value.fract());
    let mut digits = Vec::new();
    while whole >= 1.0 {
        digits.push(char::from_digit((whole % f64::from(radix)) as u32, radix).unwrap_or('0'));
        whole = (whole / f64::from(radix)).trunc();
    }
    if digits.is_empty() { digits.push('0'); }
    if minus { digits.push('-'); }
    let mut out: String = digits.iter().rev().collect();
    if part > 0.0 {
        out.push('.');
        let mut left = 52.0 / f64::from(radix).log2();
        while part > 0.0 && left > 0.0 {
            part *= f64::from(radix);
            out.push(char::from_digit(part.trunc() as u32, radix).unwrap_or('0'));
            part = part.fract();
            left -= 1.0;
        }
    }
    out
}

impl Vm {
    pub(super) fn new(script: Source) -> Self {
        let mut vm = Self {
            src: script, atoms: Atoms::new(), objs: Objects::default(), scopes: Vec::new(), accessors: Vec::new(),
            bodies: HashMap::new(), protos: Protos::default(), global: 0, page: 0, constructing: false, depth: 0, joining: Vec::new(), steps: 0,
            until: Instant::now() + TIME, skipped: Vec::new(),
        };
        // What everything inherits from is the first of them.
        vm.objs.push(Object { proto: None, table: None, kind: Kind::Plain });
        vm.protos.function = vm.create(0, Kind::Native(|_, _, _| Ok(Value::Undefined)));
        vm.global = vm.plain();
        vm.page = vm.create(0, Kind::Page);
        vm.protos.array = vm.create(0, Kind::List(Box::default(), true));
        vm.protos.string = vm.create(0, Kind::Wrapped("".into()));
        for proto in [|vm: &mut Self| &mut vm.protos.number, |vm| &mut vm.protos.boolean, |vm| &mut vm.protos.date, |vm| &mut vm.protos.regex] as [fn(&mut Self) -> &mut Obj; 4] {
            let made = vm.plain();
            *proto(&mut vm) = made;
        }
        vm.objects();
        vm.functions();
        vm.lists();
        vm.texts();
        vm.numbers();
        vm.dates();
        vm.patterns();
        vm.errors();
        vm.surroundings();
        vm
    }

    fn native(&mut self, run: Native) -> Value { Value::Obj(self.create(self.protos.function, Kind::Native(run))) }

    fn add(&mut self, object: Obj, functions: &[(&str, Native)]) {
        for (name, run) in functions {
            let name = self.atoms.intern_str(name);
            let function = self.native(*run);
            self.define(object, name, function, true);
        }
    }

    /// A class whose instances inherit from `proto`.
    fn class(&mut self, name: &str, proto: Obj, make: Native, functions: &[(&str, Native)]) -> Obj {
        let class = self.create(self.protos.function, Kind::Native(make));
        self.define(class, PROTOTYPE, Value::Obj(proto), true);
        self.define(class, NAME, name.into(), true);
        self.define(proto, CONSTRUCTOR, Value::Obj(class), true);
        self.add(class, functions);
        self.constant(self.global, name, Value::Obj(class));
        class
    }

    fn constant(&mut self, object: Obj, name: &str, value: Value) {
        let name = self.atoms.intern_str(name);
        self.define(object, name, value, true);
    }

    fn object_of(&mut self, value: &Value) -> Res<Obj> {
        match value {
            Value::Obj(object) => Ok(*object),
            Value::Undefined | Value::Null | Value::Accessor(_) => self.fail(Fault::Type, "nothing cannot become an object"),
            _ => {
                let proto = match value { Value::Str(_) => self.protos.string, Value::Num(_) => self.protos.number, _ => self.protos.boolean };
                Ok(self.create(proto, Kind::Wrapped(value.clone())))
            }
        }
    }

    fn describe(&mut self, object: Obj, name: Atom, description: &Value) -> Res<()> {
        let field = |vm: &mut Self, field: Atom| -> Res<Option<Value>> {
            let Value::Obj(from) = description else { return Ok(None) };
            if vm.has(*from, Key::Name(field)) { vm.get(description, Key::Name(field)).map(Some) } else { Ok(None) }
        };
        let hidden = !field(self, ENUMERABLE)?.is_some_and(|value| Self::truthy(&value));
        let (get, set) = (field(self, GET)?, field(self, SET)?);
        if get.is_some() || set.is_some() {
            self.accessor(object, name, get, set, hidden);
            return Ok(());
        }
        let key = { let text = self.atoms.text(name).to_vec(); self.key_of(&text) };
        let old = self.own(object, key);
        let value = field(self, VALUE)?.or(old).unwrap_or(Value::Undefined);
        if let (Kind::List(..), Key::Index(_)) = (&self.at(object).kind, key) { return self.put(&Value::Obj(object), key, value); }
        self.define(object, name, value, hidden);
        Ok(())
    }

    fn pairs(&mut self, value: &Value) -> Res<Vec<(Value, Value)>> {
        let object = self.object_of(value)?;
        self.keys(object, false).into_iter().map(|name| { let key = self.key(&name)?; Ok((name, self.get(value, key)?)) }).collect()
    }

    fn objects(&mut self) {
        let proto = self.protos.object;
        self.class("Object", proto, |vm, _, args| match arg(args, 0) {
            Value::Undefined | Value::Null => Ok(Value::Obj(vm.plain())),
            value => vm.object_of(&value).map(Value::Obj),
        }, &[
            ("keys", |vm, _, args| { let object = vm.object_of(&arg(args, 0))?; let keys = vm.keys(object, false); Ok(vm.list(keys)) }),
            ("getOwnPropertyNames", |vm, _, args| { let object = vm.object_of(&arg(args, 0))?; let keys = vm.keys(object, true); Ok(vm.list(keys)) }),
            ("values", |vm, _, args| { let list = vm.pairs(&arg(args, 0))?.into_iter().map(|pair| pair.1).collect(); Ok(vm.list(list)) }),
            ("entries", |vm, _, args| { let list = vm.pairs(&arg(args, 0))?.into_iter().map(|pair| vm.list(vec![pair.0, pair.1])).collect(); Ok(vm.list(list)) }),
            ("assign", |vm, _, args| {
                let target = arg(args, 0);
                for source in args.iter().skip(1).filter(|source| !matches!(source, Value::Undefined | Value::Null)) {
                    for (name, value) in vm.pairs(source)? { let key = vm.key(&name)?; vm.put(&target, key, value)?; }
                }
                Ok(target)
            }),
            ("create", |vm, _, args| {
                let made = vm.plain();
                vm.at_mut(made).proto = if let Value::Obj(proto) = arg(args, 0) { Some(proto) } else { None };
                if args.len() > 1 { for (name, how) in vm.pairs(&args[1])? { let key = vm.key(&name)?; let name = vm.name_of(key); vm.describe(made, name, &how)?; } }
                Ok(Value::Obj(made))
            }),
            ("defineProperty", |vm, _, args| {
                let object = vm.object_of(&arg(args, 0))?;
                let key = vm.key(&arg(args, 1))?;
                let name = vm.name_of(key);
                vm.describe(object, name, &arg(args, 2))?;
                Ok(arg(args, 0))
            }),
            ("defineProperties", |vm, _, args| {
                let object = vm.object_of(&arg(args, 0))?;
                for (name, how) in vm.pairs(&arg(args, 1))? { let key = vm.key(&name)?; let name = vm.name_of(key); vm.describe(object, name, &how)?; }
                Ok(arg(args, 0))
            }),
            ("getOwnPropertyDescriptor", |vm, _, args| {
                let object = vm.object_of(&arg(args, 0))?;
                let key = vm.key(&arg(args, 1))?;
                let Some(value) = vm.own(object, key) else { return Ok(Value::Undefined) };
                let name = vm.name_of(key);
                let hidden = vm.table(object).is_some_and(|table| table.entries().any(|entry| entry.key == name && entry.hidden));
                let made = vm.plain();
                if let Value::Accessor(at) = value {
                    let (get, set) = vm.accessors[at as usize].clone();
                    vm.define(made, GET, get, false);
                    vm.define(made, SET, set, false);
                } else {
                    vm.define(made, VALUE, value, false);
                    vm.constant(made, "writable", Value::Bool(true));
                }
                vm.define(made, ENUMERABLE, Value::Bool(!hidden), false);
                vm.constant(made, "configurable", Value::Bool(true));
                Ok(Value::Obj(made))
            }),
            ("getPrototypeOf", |vm, _, args| { let object = vm.object_of(&arg(args, 0))?; Ok(vm.at(object).proto.map_or(Value::Null, Value::Obj)) }),
            ("setPrototypeOf", |vm, _, args| { vm.put(&arg(args, 0), Key::Name(PROTO), arg(args, 1))?; Ok(arg(args, 0)) }),
            ("freeze", |vm, _, args| { if let Value::Obj(object) = arg(args, 0) && object != vm.page { vm.at_mut(object).table.get_or_insert_default().frozen = true; } Ok(arg(args, 0)) }),
            ("seal", |_, _, args| Ok(arg(args, 0))),
            ("preventExtensions", |_, _, args| Ok(arg(args, 0))),
            ("isFrozen", |vm, _, args| Ok(Value::Bool(!matches!(arg(args, 0), Value::Obj(object) if !vm.frozen(object))))),
            ("isSealed", |vm, _, args| Ok(Value::Bool(!matches!(arg(args, 0), Value::Obj(object) if !vm.frozen(object))))),
            ("isExtensible", |vm, _, args| Ok(Value::Bool(matches!(arg(args, 0), Value::Obj(object) if !vm.frozen(object))))),
            ("is", |_, _, args| Ok(Value::Bool(match (arg(args, 0), arg(args, 1)) {
                (Value::Num(a), Value::Num(b)) => a.is_nan() && b.is_nan() || a == b && a.is_sign_negative() == b.is_sign_negative(),
                (a, b) => Self::same(&a, &b),
            }))),
        ]);
        self.add(proto, &[
            ("hasOwnProperty", |vm, this, args| { let object = vm.object_of(this)?; let key = vm.key(&arg(args, 0))?; Ok(Value::Bool(vm.own(object, key).is_some())) }),
            ("propertyIsEnumerable", |vm, this, args| {
                let object = vm.object_of(this)?;
                let name = vm.text_of(&arg(args, 0))?;
                Ok(Value::Bool(vm.keys(object, false).iter().any(|key| matches!(key, Value::Str(key) if *key == name))))
            }),
            ("isPrototypeOf", |vm, this, args| {
                let mut at = if let Value::Obj(object) = arg(args, 0) { vm.at(object).proto } else { None };
                while let Some(object) = at { if matches!(this, Value::Obj(this) if *this == object) { return Ok(Value::Bool(true)); } at = vm.at(object).proto; }
                Ok(Value::Bool(false))
            }),
            ("valueOf", |_, this, _| Ok(this.clone())),
            ("toLocaleString", |vm, this, _| vm.text_of(this).map(Value::Str)),
            ("toString", |vm, this, _| {
                let kind = match this {
                    Value::Undefined | Value::Accessor(_) => "Undefined",
                    Value::Null => "Null",
                    Value::Bool(_) => "Boolean",
                    Value::Num(_) => "Number",
                    Value::Str(_) => "String",
                    Value::Obj(object) => match &vm.at(*object).kind {
                        Kind::List(_, true) => "Array",
                        Kind::List(_, false) => "Arguments",
                        Kind::Func { .. } | Kind::Native(_) | Kind::Bound(_) | Kind::Page => "Function",
                        Kind::Wrapped(Value::Str(_)) => "String",
                        Kind::Wrapped(Value::Num(_)) => "Number",
                        Kind::Wrapped(_) => "Boolean",
                        Kind::Date(_) => "Date",
                        Kind::Regex(_) => "RegExp",
                        Kind::Error => "Error",
                        Kind::Plain => "Object",
                    },
                };
                Ok(format!("[object {kind}]").as_str().into())
            }),
        ]);
    }

    fn functions(&mut self) {
        let proto = self.protos.function;
        self.class("Function", proto, |vm, _, _| vm.fail(Fault::Type, "code from text is not supported"), &[]);
        self.add(proto, &[
            ("call", |vm, this, args| vm.call(this, arg(args, 0), args.get(1..).unwrap_or(&[]))),
            ("apply", |vm, this, args| { let list = vm.items(&arg(args, 1))?; vm.call(this, arg(args, 0), &list) }),
            ("bind", |vm, this, args| {
                let bound = Kind::Bound(Box::new((this.clone(), arg(args, 0), args.get(1..).unwrap_or(&[]).to_vec())));
                Ok(Value::Obj(vm.create(vm.protos.function, bound)))
            }),
            ("toString", |vm, this, _| {
                let Value::Obj(object) = this else { return vm.fail(Fault::Type, "this is not a function") };
                let Kind::Func { start, end, name, .. } = vm.at(*object).kind else { return Ok("function () { [native code] }".into()) };
                let Ok((_, text)) = vm.src.part(start as usize, end as usize) else { return Err(Stop::End("could not be read")) };
                let source = String::from_utf8_lossy(&text);
                Ok(format!("function {}{source}", String::from_utf16_lossy(vm.atoms.text(name))).as_str().into())
            }),
        ]);
    }

    /// The list behind `this`, to change it.
    fn own_list(&mut self, this: &Value) -> Res<&mut Vec<Value>> {
        if let Value::Obj(object) = this && let Kind::List(..) = self.at(*object).kind {
            let Kind::List(list, _) = &mut self.at_mut(*object).kind else { unreachable!("just checked") };
            return Ok(list);
        }
        self.fail(Fault::Type, "this is not a list")
    }

    fn length(&mut self, this: &Value) -> Res<u32> {
        let length = self.get(this, Key::Name(LENGTH))?;
        Ok(self.number(&length)?.clamp(0.0, 1e6) as u32)
    }

    /// Calls `args[0]` for each item until `found` says it has seen enough.
    fn each(&mut self, this: &Value, args: &[Value], backwards: bool, found: &mut dyn FnMut(&mut Self, u32, Value, Value) -> bool) -> Res<()> {
        let count = self.length(this)?;
        for step in 0..count {
            let index = if backwards { count - 1 - step } else { step };
            let item = self.get(this, Key::Index(index))?;
            let result = self.call(&arg(args, 0), arg(args, 1), &[item.clone(), Value::Num(f64::from(index)), this.clone()])?;
            if found(self, index, item, result) { break; }
        }
        Ok(())
    }

    fn fold(&mut self, this: &Value, args: &[Value], backwards: bool) -> Res {
        let count = self.length(this)?;
        let mut order: Vec<_> = (0..count).collect();
        if backwards { order.reverse(); }
        let mut order = order.into_iter();
        let mut sum = match (args.get(1), order.len()) {
            (Some(first), _) => first.clone(),
            (None, 0) => return self.fail(Fault::Type, "nothing to combine"),
            _ => { let first = order.next().unwrap_or(0); self.get(this, Key::Index(first))? }
        };
        for index in order {
            let item = self.get(this, Key::Index(index))?;
            sum = self.call(&arg(args, 0), Value::Undefined, &[sum, item, Value::Num(f64::from(index)), this.clone()])?;
        }
        Ok(sum)
    }

    fn sorted(&mut self, mut list: Vec<Value>, by: &Value) -> Res<Vec<Value>> {
        if list.len() < 2 { return Ok(list); }
        let right = list.split_off(list.len() / 2);
        let (left, right) = (self.sorted(list, by)?, self.sorted(right, by)?);
        let (mut left, mut right) = (left.into_iter().peekable(), right.into_iter().peekable());
        let mut out = Vec::with_capacity(left.len() + right.len());
        while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
            let swap = match (a, b) {
                (Value::Undefined, _) => !matches!(b, Value::Undefined),
                (_, Value::Undefined) => false,
                _ if matches!(by, Value::Undefined) => self.text_of(b)? < self.text_of(a)?,
                _ => { let order = self.call(by, Value::Undefined, &[a.clone(), b.clone()])?; self.number(&order)? > 0.0 }
            };
            out.extend(if swap { right.next() } else { left.next() });
        }
        out.extend(left);
        out.extend(right);
        Ok(out)
    }

    fn join(&mut self, this: &Value, between: &[u16]) -> Res {
        let object = self.object_of(this)?;
        if self.joining.contains(&object) { return Ok("".into()); }
        self.joining.push(object);
        let joined = self.join_items(this, between);
        self.joining.pop();
        joined.map(text)
    }

    fn join_items(&mut self, this: &Value, between: &[u16]) -> Res<Vec<u16>> {
        let mut out = Vec::new();
        for (index, item) in self.items(this)?.iter().enumerate() {
            if index > 0 { out.extend_from_slice(between); }
            if !matches!(item, Value::Undefined | Value::Null) { out.extend_from_slice(&self.text_of(item)?); }
            if out.len() > 4_000_000 { return Err(Stop::End("needs too much memory")); }
        }
        Ok(out)
    }

    fn is_list(&self, value: &Value) -> bool { matches!(value, Value::Obj(object) if matches!(self.at(*object).kind, Kind::List(_, true))) }

    fn lists(&mut self) {
        let proto = self.protos.array;
        let make: Native = |vm, _, args| match args {
            [Value::Num(length)] if *length >= 0.0 && *length <= 1e6 => Ok(vm.list(vec![Value::Undefined; *length as usize])),
            [Value::Num(_)] => vm.fail(Fault::Range, "invalid length"),
            _ => Ok(vm.list(args.to_vec())),
        };
        self.class("Array", proto, make, &[
            ("isArray", |vm, _, args| Ok(Value::Bool(vm.is_list(&arg(args, 0))))),
            ("of", |vm, _, args| Ok(vm.list(args.to_vec()))),
            ("from", |vm, _, args| {
                let mut list = vm.items(&arg(args, 0))?;
                if vm.callable(&arg(args, 1)) { for (index, item) in list.iter_mut().enumerate() { *item = vm.call(&args[1], Value::Undefined, &[item.clone(), Value::Num(index as f64)])?; } }
                Ok(vm.list(list))
            }),
        ]);
        self.add(proto, &[
            ("push", |vm, this, args| {
                if !matches!(this, Value::Obj(object) if matches!(vm.at(*object).kind, Kind::List(..))) {
                    let count = vm.length(this)?;
                    for (index, item) in args.iter().enumerate() { vm.put(this, Key::Index(count + index as u32), item.clone())?; }
                    let count = Value::Num(f64::from(count) + args.len() as f64);
                    vm.put(this, Key::Name(LENGTH), count.clone())?;
                    return Ok(count);
                }
                let list = vm.own_list(this)?;
                if list.len() > 1_000_000 { return Err(Stop::End("needs too much memory")); }
                list.extend_from_slice(args);
                Ok(Value::Num(list.len() as f64))
            }),
            ("pop", |vm, this, _| Ok(vm.own_list(this)?.pop().unwrap_or(Value::Undefined))),
            ("shift", |vm, this, _| { let list = vm.own_list(this)?; Ok(if list.is_empty() { Value::Undefined } else { list.remove(0) }) }),
            ("unshift", |vm, this, args| { let list = vm.own_list(this)?; list.splice(0..0, args.iter().cloned()); Ok(Value::Num(list.len() as f64)) }),
            ("reverse", |vm, this, _| { vm.own_list(this)?.reverse(); Ok(this.clone()) }),
            ("slice", |vm, this, args| {
                let list = vm.items(this)?;
                let from = place(vm.number(&arg(args, 0))?, list.len());
                let to = if let Value::Undefined = arg(args, 1) { list.len() } else { place(vm.number(&args[1])?, list.len()) };
                Ok(vm.list(list.get(from..to).unwrap_or(&[]).to_vec()))
            }),
            ("splice", |vm, this, args| {
                let length = vm.own_list(this)?.len();
                let from = place(vm.number(&arg(args, 0))?, length);
                let count = match args.len() { 0 => 0, 1 => length - from, _ => vm.number(&args[1])?.clamp(0.0, (length - from) as f64) as usize };
                let removed = vm.own_list(this)?.splice(from..from + count, args.iter().skip(2).cloned()).collect();
                Ok(vm.list(removed))
            }),
            ("concat", |vm, this, args| {
                let mut list = Vec::new();
                for part in std::iter::once(this).chain(args) { if vm.is_list(part) { list.extend(vm.items(part)?); } else { list.push(part.clone()); } }
                Ok(vm.list(list))
            }),
            ("join", |vm, this, args| { let between = if let Value::Undefined = arg(args, 0) { Rc::new(vec![44]) } else { vm.text_of(&args[0])? }; vm.join(this, &between) }),
            ("toString", |vm, this, _| vm.join(this, &[44])),
            ("sort", |vm, this, args| { let list = std::mem::take(vm.own_list(this)?); let list = vm.sorted(list, &arg(args, 0))?; *vm.own_list(this)? = list; Ok(this.clone()) }),
            ("indexOf", |vm, this, args| {
                let list = vm.items(this)?;
                let from = place(vm.number(&arg(args, 1))?, list.len());
                Ok(Value::Num(list[from..].iter().position(|item| Self::same(item, &arg(args, 0))).map_or(-1.0, |at| (at + from) as f64)))
            }),
            ("lastIndexOf", |vm, this, args| Ok(Value::Num(vm.items(this)?.iter().rposition(|item| Self::same(item, &arg(args, 0))).map_or(-1.0, |at| at as f64)))),
            ("includes", |vm, this, args| Ok(Value::Bool(vm.items(this)?.iter().any(|item| Self::same(item, &arg(args, 0)) || matches!((item, args.first()), (Value::Num(a), Some(Value::Num(b))) if a.is_nan() && b.is_nan()))))),
            ("fill", |vm, this, args| {
                let length = vm.own_list(this)?.len();
                let from = place(vm.number(&arg(args, 1))?, length);
                let to = if let Value::Undefined = arg(args, 2) { length } else { place(vm.number(&args[2])?, length) };
                if from < to { vm.own_list(this)?[from..to].fill(arg(args, 0)); }
                Ok(this.clone())
            }),
            ("forEach", |vm, this, args| { vm.each(this, args, false, &mut |_, _, _, _| false)?; Ok(Value::Undefined) }),
            ("map", |vm, this, args| { let mut list = Vec::new(); vm.each(this, args, false, &mut |_, _, _, result| { list.push(result); false })?; Ok(vm.list(list)) }),
            ("filter", |vm, this, args| { let mut list = Vec::new(); vm.each(this, args, false, &mut |_, _, item, result| { if Self::truthy(&result) { list.push(item); } false })?; Ok(vm.list(list)) }),
            ("some", |vm, this, args| { let mut any = false; vm.each(this, args, false, &mut |_, _, _, result| { any = Self::truthy(&result); any })?; Ok(Value::Bool(any)) }),
            ("every", |vm, this, args| { let mut all = true; vm.each(this, args, false, &mut |_, _, _, result| { all = Self::truthy(&result); !all })?; Ok(Value::Bool(all)) }),
            ("find", |vm, this, args| { let mut hit = Value::Undefined; vm.each(this, args, false, &mut |_, _, item, result| { let found = Self::truthy(&result); if found { hit = item; } found })?; Ok(hit) }),
            ("findIndex", |vm, this, args| { let mut hit = -1.0; vm.each(this, args, false, &mut |_, index, _, result| { let found = Self::truthy(&result); if found { hit = f64::from(index); } found })?; Ok(Value::Num(hit)) }),
            ("reduce", |vm, this, args| vm.fold(this, args, false)),
            ("reduceRight", |vm, this, args| vm.fold(this, args, true)),
        ]);
        // Bytes and the like behave as lists of numbers here.
        for name in ["Uint8Array", "Int8Array", "Uint8ClampedArray", "Uint16Array", "Int16Array", "Uint32Array", "Int32Array", "Float32Array", "Float64Array"] {
            let proto = self.create(self.protos.array, Kind::Plain);
            self.class(name, proto, |vm, _, args| match arg(args, 0) {
                Value::Num(length) if (0.0..=1e6).contains(&length) => Ok(vm.list(vec![Value::Num(0.0); length as usize])),
                other => { let list = vm.items(&other)?; Ok(vm.list(list)) }
            }, &[]);
        }
        self.add(proto, &[
            ("subarray", |vm, this, args| { let slice = vm.atoms.intern_str("slice"); let slice = vm.get(this, Key::Name(slice))?; vm.call(&slice, this.clone(), args) }),
            ("set", |vm, this, args| {
                let from = vm.number(&arg(args, 1))?.max(0.0) as u32;
                for (index, item) in vm.items(&arg(args, 0))?.into_iter().enumerate() { vm.put(this, Key::Index(from + index as u32), item)?; }
                Ok(Value::Undefined)
            }),
        ]);
    }

    fn unwrapped(&self, this: &Value) -> Value {
        match this { Value::Obj(object) => match &self.at(*object).kind { Kind::Wrapped(value) => value.clone(), _ => this.clone() }, _ => this.clone() }
    }

    fn pattern_of(&self, value: &Value) -> Option<Rc<super::Pattern>> {
        match value { Value::Obj(object) => match &self.at(*object).kind { Kind::Regex(pattern) => Some(pattern.clone()), _ => None }, _ => None }
    }

    /// Finds the next match, minding where a repeated search has got to.
    fn next_match(&mut self, this: &Value, subject: &Str) -> Res<Option<Spans>> {
        let Some(pattern) = self.pattern_of(this) else { return self.fail(Fault::Type, "this is not a pattern") };
        let again = pattern.flags.contains('g') || pattern.flags.contains('y');
        let last = self.get(this, Key::Name(LAST_INDEX))?;
        let from = if again { self.number(&last)?.max(0.0) as usize } else { 0 };
        let found = if from > subject.len() { None } else { pattern.regex.find(subject, from) };
        if again {
            let end = found.as_ref().and_then(|spans| spans[0]).map_or(0, |(_, end)| end);
            self.put(this, Key::Name(LAST_INDEX), Value::Num(end as f64))?;
        }
        Ok(found)
    }

    fn matched(&mut self, subject: &Str, spans: &[Option<(usize, usize)>]) -> Value {
        let items = spans.iter().map(|span| span.map_or(Value::Undefined, |(from, to)| text(subject[from..to].to_vec()))).collect();
        let list = self.list(items);
        if let Value::Obj(object) = list {
            self.define(object, INDEX, Value::Num(spans[0].map_or(0, |span| span.0) as f64), false);
            self.define(object, INPUT, Value::Str(subject.clone()), false);
        }
        list
    }

    fn all_matches(&self, pattern: &super::Pattern, subject: &[u16], all: bool) -> Vec<Spans> {
        let (mut out, mut from) = (Vec::new(), 0);
        while let Some(spans) = pattern.regex.find(subject, from) {
            let (start, end) = spans[0].unwrap_or((from, from));
            from = if end == start { end + 1 } else { end };
            out.push(spans);
            if !all || from > subject.len() { break; }
        }
        out
    }

    fn replace(&mut self, this: &Value, args: &[Value], all: bool) -> Res {
        let subject = self.text_of(this)?;
        let matches = match self.pattern_of(&arg(args, 0)) {
            Some(pattern) => self.all_matches(&pattern, &subject, pattern.flags.contains('g')),
            None => {
                let wanted = self.text_of(&arg(args, 0))?;
                let (mut out, mut from) = (Vec::new(), 0);
                while let Some(at) = position(&subject, &wanted, from) {
                    out.push(vec![Some((at, at + wanted.len()))]);
                    from = at + wanted.len().max(1);
                    if !all || from > subject.len() { break; }
                }
                out
            }
        };
        let with = arg(args, 1);
        let template = if self.callable(&with) { None } else { Some(self.text_of(&with)?) };
        let (mut out, mut done) = (Vec::new(), 0);
        for spans in matches {
            let (start, end) = spans[0].unwrap_or((0, 0));
            out.extend_from_slice(&subject[done..start]);
            done = end;
            let Some(template) = &template else {
                let mut args: Vec<_> = spans.iter().map(|span| span.map_or(Value::Undefined, |(from, to)| text(subject[from..to].to_vec()))).collect();
                args.push(Value::Num(start as f64));
                args.push(Value::Str(subject.clone()));
                let made = self.call(&with, Value::Undefined, &args)?;
                out.extend_from_slice(&self.text_of(&made)?);
                continue;
            };
            let mut at = 0;
            while at < template.len() {
                let next = template.get(at + 1).copied().unwrap_or(0);
                let digit = |at: usize| template.get(at).filter(|unit| (48..58).contains(*unit)).map(|unit| usize::from(*unit) - 48);
                if template[at] != 36 { out.push(template[at]); at += 1; continue; }
                at += 2;
                match (next, digit(at - 1)) {
                    (36, _) => out.push(36),
                    (38, _) => out.extend_from_slice(&subject[start..end]),
                    (96, _) => out.extend_from_slice(&subject[..start]),
                    (39, _) => out.extend_from_slice(&subject[end..]),
                    (_, Some(first)) => {
                        let two = digit(at).map(|second| first * 10 + second).filter(|number| (1..spans.len()).contains(number));
                        at += usize::from(two.is_some());
                        let number = two.unwrap_or(first);
                        if (1..spans.len()).contains(&number) { if let Some((from, to)) = spans[number] { out.extend_from_slice(&subject[from..to]); } }
                        else { out.extend_from_slice(&template[at - 2..at]); }
                    }
                    _ => { out.push(36); at -= 1; }
                }
            }
        }
        out.extend_from_slice(&subject[done..]);
        Ok(text(out))
    }

    fn split(&mut self, this: &Value, args: &[Value]) -> Res {
        let subject = self.text_of(this)?;
        let limit = if let Value::Undefined = arg(args, 1) { usize::MAX } else { self.number(&args[1])?.max(0.0) as usize };
        let mut parts = Vec::new();
        if let Some(pattern) = self.pattern_of(&arg(args, 0)) {
            let mut done = 0;
            for spans in self.all_matches(&pattern, &subject, true) {
                let (start, end) = spans[0].unwrap_or((0, 0));
                if end == start && (start == done || start == subject.len()) { continue; }
                parts.push(text(subject[done..start].to_vec()));
                parts.extend(spans[1..].iter().map(|span| span.map_or(Value::Undefined, |(from, to)| text(subject[from..to].to_vec()))));
                done = end;
            }
            parts.push(text(subject[done..].to_vec()));
        } else if let Value::Undefined = arg(args, 0) {
            parts.push(Value::Str(subject));
        } else {
            let by = self.text_of(&args[0])?;
            if by.is_empty() {
                parts.extend(subject.iter().map(|unit| text(vec![*unit])));
            } else {
                let mut done = 0;
                while let Some(at) = position(&subject, &by, done) { parts.push(text(subject[done..at].to_vec())); done = at + by.len(); }
                parts.push(text(subject[done..].to_vec()));
            }
        }
        parts.truncate(limit);
        Ok(self.list(parts))
    }

    fn padded(&mut self, this: &Value, args: &[Value], before: bool) -> Res {
        let subject = self.text_of(this)?;
        let length = self.number(&arg(args, 0))?.clamp(0.0, 1e6) as usize;
        let with = if let Value::Undefined = arg(args, 1) { Rc::new(vec![32]) } else { self.text_of(&args[1])? };
        let padding: Vec<_> = with.iter().copied().cycle().take(if with.is_empty() { 0 } else { length.saturating_sub(subject.len()) }).collect();
        Ok(text(if before { [&padding[..], &subject[..]] } else { [&subject[..], &padding[..]] }.concat()))
    }

    fn texts(&mut self) {
        let proto = self.protos.string;
        self.class("String", proto, |vm, _, args| {
            let new = vm.constructing;
            let value = Value::Str(if args.is_empty() { Rc::default() } else { vm.text_of(&args[0])? });
            if new { vm.object_of(&value).map(Value::Obj) } else { Ok(value) }
        }, &[
            ("fromCharCode", |vm, _, args| Ok(text(args.iter().map(|code| vm.int(code).map(|code| code as u16)).collect::<Res<_>>()?))),
            ("fromCodePoint", |vm, _, args| {
                let mut out = Vec::new();
                for code in args { let c = char::from_u32(vm.int(code)? as u32).unwrap_or('\u{fffd}'); out.extend_from_slice(c.encode_utf16(&mut [0; 2])); }
                Ok(text(out))
            }),
        ]);
        self.add(proto, &[
            ("toString", |vm, this, _| Ok(vm.unwrapped(this))),
            ("valueOf", |vm, this, _| Ok(vm.unwrapped(this))),
            ("charAt", |vm, this, args| { let at = vm.number(&arg(args, 0))?.max(0.0) as usize; Ok(text(vm.text_of(this)?.get(at).map(|unit| vec![*unit]).unwrap_or_default())) }),
            ("charCodeAt", |vm, this, args| {
                let at = vm.number(&arg(args, 0))?;
                let subject = vm.text_of(this)?;
                Ok(Value::Num(if at <= -1.0 { None } else { subject.get(at as usize) }.map_or(f64::NAN, |unit| f64::from(*unit))))
            }),
            ("codePointAt", |vm, this, args| {
                let at = vm.number(&arg(args, 0))?.max(0.0) as usize;
                let subject = vm.text_of(this)?;
                let Some(rest) = subject.get(at..).filter(|rest| !rest.is_empty()) else { return Ok(Value::Undefined) };
                Ok(Value::Num(match char::decode_utf16(rest.iter().copied()).next() { Some(Ok(c)) => f64::from(u32::from(c)), _ => f64::from(rest[0]) }))
            }),
            ("indexOf", |vm, this, args| {
                let (subject, wanted) = (vm.text_of(this)?, vm.text_of(&arg(args, 0))?);
                let from = vm.number(&arg(args, 1))?.max(0.0) as usize;
                Ok(Value::Num(position(&subject, &wanted, from.min(subject.len())).map_or(-1.0, |at| at as f64)))
            }),
            ("lastIndexOf", |vm, this, args| {
                let (subject, wanted) = (vm.text_of(this)?, vm.text_of(&arg(args, 0))?);
                let until = vm.number(&arg(args, 1))?;
                let until = if until.is_nan() { usize::MAX } else { until.max(0.0) as usize };
                let at = (0..=subject.len().saturating_sub(wanted.len()).min(until)).rev().find(|at| subject[*at..].starts_with(&wanted));
                Ok(Value::Num(at.map_or(-1.0, |at| at as f64)))
            }),
            ("includes", |vm, this, args| { let (subject, wanted) = (vm.text_of(this)?, vm.text_of(&arg(args, 0))?); Ok(Value::Bool(position(&subject, &wanted, 0).is_some())) }),
            ("startsWith", |vm, this, args| {
                let (subject, wanted) = (vm.text_of(this)?, vm.text_of(&arg(args, 0))?);
                let from = (vm.number(&arg(args, 1))?.max(0.0) as usize).min(subject.len());
                Ok(Value::Bool(subject[from..].starts_with(&wanted)))
            }),
            ("endsWith", |vm, this, args| {
                let (subject, wanted) = (vm.text_of(this)?, vm.text_of(&arg(args, 0))?);
                let to = if let Value::Undefined = arg(args, 1) { subject.len() } else { place(vm.number(&args[1])?, subject.len()) };
                Ok(Value::Bool(subject[..to].ends_with(&wanted)))
            }),
            ("slice", |vm, this, args| {
                let subject = vm.text_of(this)?;
                let from = place(vm.number(&arg(args, 0))?, subject.len());
                let to = if let Value::Undefined = arg(args, 1) { subject.len() } else { place(vm.number(&args[1])?, subject.len()) };
                Ok(text(subject.get(from..to).unwrap_or(&[]).to_vec()))
            }),
            ("substring", |vm, this, args| {
                let subject = vm.text_of(this)?;
                let from = place(vm.number(&arg(args, 0))?.max(0.0), subject.len());
                let to = if let Value::Undefined = arg(args, 1) { subject.len() } else { place(vm.number(&args[1])?.max(0.0), subject.len()) };
                Ok(text(subject[from.min(to)..from.max(to)].to_vec()))
            }),
            ("substr", |vm, this, args| {
                let subject = vm.text_of(this)?;
                let from = place(vm.number(&arg(args, 0))?, subject.len());
                let count = if let Value::Undefined = arg(args, 1) { subject.len() } else { vm.number(&args[1])?.max(0.0) as usize };
                Ok(text(subject[from..].iter().take(count).copied().collect()))
            }),
            ("split", |vm, this, args| vm.split(this, args)),
            ("replace", |vm, this, args| vm.replace(this, args, false)),
            ("replaceAll", |vm, this, args| vm.replace(this, args, true)),
            ("concat", |vm, this, args| { let mut out = vm.text_of(this)?.to_vec(); for part in args { out.extend_from_slice(&vm.text_of(part)?); } Ok(text(out)) }),
            ("repeat", |vm, this, args| {
                let (subject, count) = (vm.text_of(this)?, vm.number(&arg(args, 0))?.max(0.0) as usize);
                if subject.len().saturating_mul(count) > 1_000_000 { return vm.fail(Fault::Range, "too long"); }
                Ok(text(subject.repeat(count)))
            }),
            ("toLowerCase", |vm, this, _| Ok(String::from_utf16_lossy(&vm.text_of(this)?).to_lowercase().as_str().into())),
            ("toUpperCase", |vm, this, _| Ok(String::from_utf16_lossy(&vm.text_of(this)?).to_uppercase().as_str().into())),
            ("trim", |vm, this, _| {
                let subject = vm.text_of(this)?;
                let from = subject.iter().position(|unit| !is_space(unit)).unwrap_or(subject.len());
                let to = subject.iter().rposition(|unit| !is_space(unit)).map_or(from, |at| at + 1);
                Ok(text(subject[from..to].to_vec()))
            }),
            ("padStart", |vm, this, args| vm.padded(this, args, true)),
            ("padEnd", |vm, this, args| vm.padded(this, args, false)),
            ("normalize", |vm, this, _| vm.text_of(this).map(Value::Str)),
            ("localeCompare", |vm, this, args| { let order = vm.text_of(this)?.cmp(&vm.text_of(&arg(args, 0))?); Ok(Value::Num(f64::from(order as i8))) }),
            ("search", |vm, this, args| {
                let subject = vm.text_of(this)?;
                let found = vm.pattern_of(&arg(args, 0)).and_then(|pattern| pattern.regex.find(&subject, 0)).and_then(|spans| spans[0]);
                Ok(Value::Num(found.map_or(-1.0, |(start, _)| start as f64)))
            }),
            ("match", |vm, this, args| {
                let subject = vm.text_of(this)?;
                let value = if vm.pattern_of(&arg(args, 0)).is_some() { args[0].clone() } else { let source = vm.text_of(&arg(args, 0))?; vm.pattern(source, "")? };
                let Some(pattern) = vm.pattern_of(&value) else { return Ok(Value::Null) };
                let all = pattern.flags.contains('g');
                let found = vm.all_matches(&pattern, &subject, all);
                if found.is_empty() { return Ok(Value::Null); }
                if !all { return Ok(vm.matched(&subject, &found[0])); }
                let list = found.iter().filter_map(|spans| spans[0]).map(|(from, to)| text(subject[from..to].to_vec())).collect();
                Ok(vm.list(list))
            }),
        ]);
    }

    fn numbers(&mut self) {
        let proto = self.protos.number;
        let class = self.class("Number", proto, |vm, _, args| {
            let new = vm.constructing;
            let value = Value::Num(if args.is_empty() { 0.0 } else { vm.number(&args[0])? });
            if new { vm.object_of(&value).map(Value::Obj) } else { Ok(value) }
        }, &[
            ("isNaN", |_, _, args| Ok(Value::Bool(matches!(arg(args, 0), Value::Num(value) if value.is_nan())))),
            ("isFinite", |_, _, args| Ok(Value::Bool(matches!(arg(args, 0), Value::Num(value) if value.is_finite())))),
            ("isInteger", |_, _, args| Ok(Value::Bool(matches!(arg(args, 0), Value::Num(value) if value.fract() == 0.0)))),
            ("isSafeInteger", |_, _, args| Ok(Value::Bool(matches!(arg(args, 0), Value::Num(value) if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0)))),
        ]);
        for (name, value) in [("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0), ("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0), ("MAX_VALUE", f64::MAX), ("MIN_VALUE", 5e-324), ("EPSILON", f64::EPSILON), ("POSITIVE_INFINITY", f64::INFINITY), ("NEGATIVE_INFINITY", f64::NEG_INFINITY), ("NaN", f64::NAN)] {
            self.constant(class, name, Value::Num(value));
        }
        self.add(proto, &[
            ("valueOf", |vm, this, _| Ok(vm.unwrapped(this))),
            ("toLocaleString", |vm, this, _| { let value = vm.unwrapped(this); vm.text_of(&value).map(Value::Str) }),
            ("toString", |vm, this, args| {
                let Value::Num(value) = vm.unwrapped(this) else { return Ok("0".into()) };
                let radix = if let Value::Undefined = arg(args, 0) { 10 } else { vm.int(&args[0])? };
                if !(2..=36).contains(&radix) { return vm.fail(Fault::Range, "invalid base"); }
                Ok(if radix == 10 || !value.is_finite() { number_text(value) } else { radix_text(value, radix as u32) }.as_str().into())
            }),
            ("toFixed", |vm, this, args| { let digits = vm.number(&arg(args, 0))?.clamp(0.0, 100.0); let value = vm.unwrapped(this); let value = vm.number(&value)?; Ok(format!("{value:.0$}", if digits.is_nan() { 0 } else { digits as usize }).as_str().into()) }),
            ("toPrecision", |vm, this, args| {
                let value = vm.unwrapped(this);
                let (value, digits) = (vm.number(&value)?, vm.number(&arg(args, 0))?);
                if digits.is_nan() || value == 0.0 { return Ok(number_text(value).as_str().into()); }
                let after = digits as i32 - 1 - value.abs().log10().floor() as i32;
                Ok(format!("{value:.0$}", after.clamp(0, 100) as usize).as_str().into())
            }),
        ]);
        let proto = self.protos.boolean;
        self.class("Boolean", proto, |vm, _, args| {
            let new = vm.constructing;
            let value = Value::Bool(Self::truthy(&arg(args, 0)));
            if new { vm.object_of(&value).map(Value::Obj) } else { Ok(value) }
        }, &[]);
        self.add(proto, &[("valueOf", |vm, this, _| Ok(vm.unwrapped(this))), ("toString", |vm, this, _| { let value = vm.unwrapped(this); vm.text_of(&value).map(Value::Str) })]);

        let math = self.plain();
        self.constant(self.global, "Math", Value::Obj(math));
        for (name, value) in [("PI", std::f64::consts::PI), ("E", std::f64::consts::E), ("LN2", std::f64::consts::LN_2), ("LN10", std::f64::consts::LN_10), ("LOG2E", std::f64::consts::LOG2_E), ("LOG10E", std::f64::consts::LOG10_E), ("SQRT2", std::f64::consts::SQRT_2), ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2)] {
            self.constant(math, name, Value::Num(value));
        }
        macro_rules! math { ($($name:literal => $run:expr),* $(,)?) => { self.add(math, &[$(($name, |vm, _, args| { let run: fn(f64) -> f64 = $run; Ok(Value::Num(run(vm.number(&arg(args, 0))?))) })),*]) }; }
        math! {
            "abs" => f64::abs, "floor" => f64::floor, "ceil" => f64::ceil, "round" => |value| (value + 0.5).floor(), "trunc" => f64::trunc,
            "sqrt" => f64::sqrt, "cbrt" => f64::cbrt, "exp" => f64::exp, "log" => f64::ln, "log2" => f64::log2, "log10" => f64::log10, "log1p" => f64::ln_1p, "expm1" => f64::exp_m1,
            "sin" => f64::sin, "cos" => f64::cos, "tan" => f64::tan, "asin" => f64::asin, "acos" => f64::acos, "atan" => f64::atan, "sinh" => f64::sinh, "cosh" => f64::cosh, "tanh" => f64::tanh,
            "sign" => |value| if value == 0.0 || value.is_nan() { value } else { value.signum() }, "fround" => |value| f64::from(value as f32),
        }
        self.add(math, &[
            ("pow", |vm, _, args| Ok(Value::Num(vm.number(&arg(args, 0))?.powf(vm.number(&arg(args, 1))?)))),
            ("atan2", |vm, _, args| Ok(Value::Num(vm.number(&arg(args, 0))?.atan2(vm.number(&arg(args, 1))?)))),
            ("imul", |vm, _, args| Ok(Value::Num(f64::from(vm.int(&arg(args, 0))?.wrapping_mul(vm.int(&arg(args, 1))?))))),
            ("clz32", |vm, _, args| Ok(Value::Num(f64::from(vm.int(&arg(args, 0))?.leading_zeros())))),
            ("max", |vm, _, args| args.iter().try_fold(f64::NEG_INFINITY, |top, value| { let value = vm.number(value)?; Ok(if top.is_nan() || value.is_nan() { f64::NAN } else { top.max(value) }) }).map(Value::Num)),
            ("min", |vm, _, args| args.iter().try_fold(f64::INFINITY, |low, value| { let value = vm.number(value)?; Ok(if low.is_nan() || value.is_nan() { f64::NAN } else { low.min(value) }) }).map(Value::Num)),
            ("hypot", |vm, _, args| args.iter().try_fold(0.0, |sum, value| Ok(sum + vm.number(value)?.powi(2))).map(|sum: f64| Value::Num(sum.sqrt()))),
            ("random", |vm, _, _| { vm.steps = vm.steps.wrapping_add(1); Ok(Value::Num(f64::from((Instant::now().elapsed().subsec_nanos() ^ vm.steps).wrapping_mul(0x9e37_79b9)) / 4_294_967_296.0)) }),
        ]);
        self.add(self.global, &[
            ("parseInt", |vm, _, args| {
                let source = String::from_utf16_lossy(&vm.text_of(&arg(args, 0))?);
                let source = source.trim();
                let (minus, digits) = match source.as_bytes().first() { Some(b'-') => (true, &source[1..]), Some(b'+') => (false, &source[1..]), _ => (false, source) };
                let radix = vm.int(&arg(args, 1))?;
                let hex = digits.get(..2).is_some_and(|start| start.eq_ignore_ascii_case("0x"));
                let (digits, radix) = if hex && matches!(radix, 0 | 16) { (&digits[2..], 16) } else { (digits, if radix == 0 { 10 } else { radix }) };
                if !(2..=36).contains(&radix) { return Ok(Value::Num(f64::NAN)); }
                let mut any = false;
                let value = digits.chars().map_while(|c| c.to_digit(radix as u32)).fold(0.0, |sum, digit| { any = true; sum * f64::from(radix) + f64::from(digit) });
                Ok(Value::Num(if !any { f64::NAN } else if minus { -value } else { value }))
            }),
            ("parseFloat", |vm, _, args| {
                let source = String::from_utf16_lossy(&vm.text_of(&arg(args, 0))?);
                let source = source.trim();
                if source.trim_start_matches(['+', '-']).starts_with("Infinity") { return Ok(Value::Num(if source.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY })); }
                let end = source.bytes().take_while(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-')).count();
                Ok(Value::Num((1..=end).rev().find_map(|end| source[..end].parse().ok()).unwrap_or(f64::NAN)))
            }),
            ("isNaN", |vm, _, args| Ok(Value::Bool(vm.number(&arg(args, 0))?.is_nan()))),
            ("isFinite", |vm, _, args| Ok(Value::Bool(vm.number(&arg(args, 0))?.is_finite()))),
            ("encodeURIComponent", |vm, _, args| { let source = vm.text_of(&arg(args, 0))?; match encode(&source, URI_WORD) { Some(out) => Ok(out.as_str().into()), None => vm.fail(Fault::Uri, "unreadable text") } }),
            ("encodeURI", |vm, _, args| { let source = vm.text_of(&arg(args, 0))?; match encode(&source, URI_ALL) { Some(out) => Ok(out.as_str().into()), None => vm.fail(Fault::Uri, "unreadable text") } }),
            ("decodeURIComponent", |vm, _, args| { let source = vm.text_of(&arg(args, 0))?; match decode(&source, "") { Some(out) => Ok(text(out)), None => vm.fail(Fault::Uri, "unreadable text") } }),
            ("decodeURI", |vm, _, args| { let source = vm.text_of(&arg(args, 0))?; match decode(&source, ";/?:@&=+$,#") { Some(out) => Ok(text(out)), None => vm.fail(Fault::Uri, "unreadable text") } }),
        ]);
    }

    fn dates(&mut self) {
        let proto = self.protos.date;
        self.class("Date", proto, |vm, _, args| {
            if !vm.constructing { return Ok(vm.date_text(now()).as_str().into()); }
            let time = match args {
                [] => now(),
                [one] => match vm.primitive(one, false)? { Value::Str(text) => read_date(&String::from_utf16_lossy(&text)), _ => vm.number(one)? },
                parts => vm.date_from(parts)?,
            };
            Ok(Value::Obj(vm.create(vm.protos.date, Kind::Date(time.trunc()))))
        }, &[
            ("now", |_, _, _| Ok(Value::Num(now()))),
            ("parse", |vm, _, args| Ok(Value::Num(read_date(&String::from_utf16_lossy(&vm.text_of(&arg(args, 0))?))))),
            ("UTC", |vm, _, args| vm.date_from(args).map(Value::Num)),
        ]);
        fn time(vm: &mut Vm, this: &Value) -> Res<f64> {
            if let Value::Obj(object) = this && let Kind::Date(time) = vm.at(*object).kind { return Ok(time); }
            vm.fail(Fault::Type, "this is not a date")
        }
        macro_rules! parts { ($($local:literal, $world:literal => $index:literal),*) => { self.add(proto, &[$(
            ($local, |vm, this, _| { let time = time(vm, this)?; Ok(Value::Num(if time.is_nan() { time } else { date(time)[$index] as f64 })) }),
            ($world, |vm, this, _| { let time = time(vm, this)?; Ok(Value::Num(if time.is_nan() { time } else { date(time)[$index] as f64 })) }),
        )*]) }; }
        parts!("getFullYear", "getUTCFullYear" => 0, "getMonth", "getUTCMonth" => 1, "getDate", "getUTCDate" => 2, "getHours", "getUTCHours" => 3, "getMinutes", "getUTCMinutes" => 4, "getSeconds", "getUTCSeconds" => 5, "getMilliseconds", "getUTCMilliseconds" => 6, "getDay", "getUTCDay" => 7);
        self.add(proto, &[
            ("getTime", |vm, this, _| time(vm, this).map(Value::Num)),
            ("valueOf", |vm, this, _| time(vm, this).map(Value::Num)),
            ("getTimezoneOffset", |_, _, _| Ok(Value::Num(0.0))),
            ("setTime", |vm, this, args| { let time = vm.number(&arg(args, 0))?; if let Value::Obj(object) = this { vm.at_mut(*object).kind = Kind::Date(time); } Ok(Value::Num(time)) }),
            ("toISOString", |vm, this, _| {
                let time = time(vm, this)?;
                if time.is_nan() { return vm.fail(Fault::Range, "invalid date"); }
                let [year, month, day, hour, minute, second, ms, _] = date(time);
                Ok(format!("{year:04}-{:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z", month + 1).as_str().into())
            }),
            ("toString", |vm, this, _| { let time = time(vm, this)?; Ok(vm.date_text(time).as_str().into()) }),
            ("toUTCString", |vm, this, _| { let time = time(vm, this)?; Ok(vm.date_text(time).as_str().into()) }),
        ]);
    }

    fn date_text(&self, time: f64) -> String {
        if time.is_nan() { return "Invalid Date".into(); }
        let [year, month, day, hour, minute, second, _, weekday] = date(time);
        format!("{} {} {day:02} {year} {hour:02}:{minute:02}:{second:02} GMT+0000 (Coordinated Universal Time)", WEEKDAYS[weekday as usize], MONTHS[month as usize])
    }

    fn date_from(&mut self, parts: &[Value]) -> Res<f64> {
        let mut all = [1970.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
        for (part, value) in all.iter_mut().zip(parts) { *part = self.number(value)?.trunc(); }
        if all.iter().any(|part| !part.is_finite()) { return Ok(f64::NAN); }
        if (0.0..100.0).contains(&all[0]) { all[0] += 1900.0; }
        Ok((days(all[0] as i64, all[1] as i64, 1) as f64 + all[2] - 1.0) * 86_400_000.0 + all[3] * 3_600_000.0 + all[4] * 60_000.0 + all[5] * 1000.0 + all[6])
    }

    fn patterns(&mut self) {
        let proto = self.protos.regex;
        self.class("RegExp", proto, |vm, _, args| {
            let (source, flags) = match vm.pattern_of(&arg(args, 0)) {
                Some(pattern) => (pattern.source.clone(), pattern.flags.clone()),
                None => (if let Value::Undefined = arg(args, 0) { Rc::new("(?:)".encode_utf16().collect()) } else { vm.text_of(&args[0])? }, String::new()),
            };
            let flags = if let Value::Undefined = arg(args, 1) { flags } else { String::from_utf16_lossy(&vm.text_of(&args[1])?) };
            vm.pattern(source, &flags)
        }, &[]);
        self.add(proto, &[
            ("exec", |vm, this, args| { let subject = vm.text_of(&arg(args, 0))?; Ok(match vm.next_match(this, &subject)? { Some(spans) => vm.matched(&subject, &spans), None => Value::Null }) }),
            ("test", |vm, this, args| { let subject = vm.text_of(&arg(args, 0))?; Ok(Value::Bool(vm.next_match(this, &subject)?.is_some())) }),
            ("toString", |vm, this, _| { let Some(pattern) = vm.pattern_of(this) else { return Ok("/(?:)/".into()) }; Ok(format!("/{}/{}", String::from_utf16_lossy(&pattern.source), pattern.flags).as_str().into()) }),
        ]);
        let about: [(&str, Native); 3] = [
            ("source", |vm, this, _| Ok(vm.pattern_of(this).map_or(Value::Undefined, |pattern| Value::Str(pattern.source.clone())))),
            ("flags", |vm, this, _| Ok(vm.pattern_of(this).map_or(Value::Undefined, |pattern| pattern.flags.as_str().into()))),
            ("global", |vm, this, _| Ok(vm.pattern_of(this).map_or(Value::Undefined, |pattern| Value::Bool(pattern.flags.contains('g'))))),
        ];
        for (name, run) in about { let name = self.atoms.intern_str(name); let get = self.native(run); self.accessor(proto, name, Some(get), None, true); }
    }

    fn errors(&mut self) {
        let mut base = self.protos.object;
        // One maker for all of them would not know which it is making.
        const MAKERS: [(&str, Native); 6] = [
            ("Error", |vm, _, args| vm.error(Fault::Error, args)), ("TypeError", |vm, _, args| vm.error(Fault::Type, args)),
            ("RangeError", |vm, _, args| vm.error(Fault::Range, args)), ("ReferenceError", |vm, _, args| vm.error(Fault::Reference, args)),
            ("SyntaxError", |vm, _, args| vm.error(Fault::Syntax, args)), ("URIError", |vm, _, args| vm.error(Fault::Uri, args)),
        ];
        for (index, (name, make)) in MAKERS.into_iter().enumerate() {
            let proto = self.create(base, Kind::Plain);
            if index == 0 {
                base = proto;
                self.add(proto, &[("toString", |vm, this, _| {
                    let (name, message) = (vm.get(this, Key::Name(NAME))?, vm.get(this, Key::Name(MESSAGE))?);
                    let (name, message) = (vm.text_of(&name)?, vm.text_of(&message)?);
                    Ok(format!("{}: {}", String::from_utf16_lossy(&name), String::from_utf16_lossy(&message)).as_str().into())
                })]);
            }
            self.define(proto, NAME, name.into(), true);
            self.define(proto, MESSAGE, "".into(), true);
            self.protos.errors[index] = proto;
            self.class(name, proto, make, &[]);
        }
    }

    fn error(&mut self, fault: Fault, args: &[Value]) -> Res {
        let made = self.create(self.protos.errors[fault as usize], Kind::Error);
        self.define(made, STACK, "".into(), true);
        if !matches!(arg(args, 0), Value::Undefined) { let message = self.text_of(&args[0])?; self.define(made, MESSAGE, Value::Str(message), true); }
        Ok(Value::Obj(made))
    }

    /// The little a script sees of where it runs.
    fn surroundings(&mut self) {
        let global = self.global;
        for name in ["window", "self", "globalThis"] { self.constant(global, name, Value::Obj(global)); }
        for (name, value) in [("undefined", Value::Undefined), ("NaN", Value::Num(f64::NAN)), ("Infinity", Value::Num(f64::INFINITY))] { self.constant(global, name, value); }
        for name in ["document", "console", "XMLHttpRequest", "HTMLElement", "HTMLVideoElement", "Element", "Node", "MediaSource", "Audio", "Event", "Image"] { self.constant(global, name, Value::Obj(self.page)); }
        let nothing: Native = |_, _, _| Ok(Value::Num(0.0));
        self.add(global, &["setTimeout", "setInterval", "clearTimeout", "clearInterval", "requestAnimationFrame", "addEventListener", "removeEventListener", "postMessage"].map(|name| (name, nothing)));
        let place = self.plain();
        for (name, value) in [("href", "https://www.youtube.com/watch?v=x"), ("protocol", "https:"), ("hostname", "www.youtube.com"), ("host", "www.youtube.com"), ("origin", "https://www.youtube.com"), ("pathname", "/watch"), ("search", "?v=x"), ("hash", "")] {
            self.constant(place, name, value.into());
        }
        self.constant(global, "location", Value::Obj(place));
        let browser = self.plain();
        for (name, value) in [("userAgent", ""), ("platform", ""), ("language", "en"), ("vendor", ""), ("appVersion", ""), ("product", "Gecko")] { self.constant(browser, name, value.into()); }
        self.constant(global, "navigator", Value::Obj(browser));
        let clock = self.plain();
        self.add(clock, &[("now", |_, _, _| Ok(Value::Num(now() % 1e9)))]);
        self.constant(global, "performance", Value::Obj(clock));
        let json = self.plain();
        self.add(json, &[
            ("stringify", |vm, _, args| Ok(match vm.write_json(&arg(args, 0), 0)? { Some(out) => out.as_str().into(), None => Value::Undefined })),
            ("parse", |vm, _, args| {
                let source = String::from_utf16_lossy(&vm.text_of(&arg(args, 0))?);
                match serde_json::from_str(&source) { Ok(value) => Ok(vm.read_json(&value)), Err(_) => vm.fail(Fault::Syntax, "unreadable JSON") }
            }),
        ]);
        self.constant(global, "JSON", Value::Obj(json));
    }

    fn write_json(&mut self, value: &Value, depth: u32) -> Res<Option<String>> {
        if depth > 50 { return self.fail(Fault::Type, "endless object"); }
        let quote = |text: &[u16]| serde_json::to_string(&String::from_utf16_lossy(text)).unwrap_or_default();
        let value = self.unwrapped(value);
        Ok(Some(match &value {
            Value::Undefined | Value::Accessor(_) => return Ok(None),
            Value::Null => "null".into(),
            Value::Bool(value) => value.to_string(),
            Value::Num(value) => if value.is_finite() { number_text(*value) } else { "null".into() },
            Value::Str(text) => quote(text),
            Value::Obj(_) if self.callable(&value) => return Ok(None),
            Value::Obj(_) => {
                let own = self.get(&value, Key::Name(TO_JSON))?;
                if self.callable(&own) { let simple = self.call(&own, value.clone(), &[])?; return self.write_json(&simple, depth + 1); }
                let mut parts = Vec::new();
                if self.is_list(&value) {
                    for item in self.items(&value)? { parts.push(self.write_json(&item, depth + 1)?.unwrap_or_else(|| "null".into())); }
                    format!("[{}]", parts.join(","))
                } else {
                    for (name, item) in self.pairs(&value)? {
                        if let (Value::Str(name), Some(item)) = (&name, self.write_json(&item, depth + 1)?) { parts.push(format!("{}:{item}", quote(name))); }
                    }
                    format!("{{{}}}", parts.join(","))
                }
            }
        }))
    }

    fn read_json(&mut self, value: &serde_json::Value) -> Value {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(value) => Value::Bool(*value),
            serde_json::Value::Number(value) => Value::Num(value.as_f64().unwrap_or(f64::NAN)),
            serde_json::Value::String(text) => text.as_str().into(),
            serde_json::Value::Array(list) => { let list = list.iter().map(|item| self.read_json(item)).collect(); self.list(list) }
            serde_json::Value::Object(map) => {
                let object = self.plain();
                for (name, item) in map { let item = self.read_json(item); let name = self.atoms.intern_str(name); self.define(object, name, item, false); }
                Value::Obj(object)
            }
        }
    }
}
