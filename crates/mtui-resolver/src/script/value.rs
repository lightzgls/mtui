//! What scripts compute with.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

pub type Atom = u32;
pub type Obj = u32;
/// Text as scripts see it: numbered 16-bit units.
pub type Str = Rc<Vec<u16>>;

#[derive(Clone, Debug)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(Str),
    Obj(Obj),
    /// Only inside a [`Table`]: a getter and a setter.
    Accessor(u32),
}

impl From<&str> for Value {
    fn from(text: &str) -> Self { Self::Str(Rc::new(text.encode_utf16().collect())) }
}

macro_rules! words {
    ($($name:ident = $text:literal),* $(,)?) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        #[repr(u32)]
        enum Word { $($name),* }
        pub mod words {
            use super::{Atom, Word};
            $(pub const $name: Atom = Word::$name as Atom;)*
            pub const LAST_KEYWORD: Atom = FALSE;
            pub(super) const ALL: &[&str] = &[$($text),*];
        }
    };
}

words! {
    EMPTY = "", VAR = "var", FUNCTION = "function", IF = "if", ELSE = "else", FOR = "for", WHILE = "while", DO = "do",
    RETURN = "return", BREAK = "break", CONTINUE = "continue", THROW = "throw", TRY = "try", CATCH = "catch",
    FINALLY = "finally", SWITCH = "switch", CASE = "case", DEFAULT = "default", NEW = "new", TYPEOF = "typeof",
    VOID = "void", DELETE = "delete", IN = "in", INSTANCEOF = "instanceof", THIS = "this", NULL = "null", TRUE = "true", FALSE = "false",
    ARGUMENTS = "arguments", GET = "get", SET = "set", LENGTH = "length", PROTOTYPE = "prototype", CONSTRUCTOR = "constructor",
    VALUE = "value", ENUMERABLE = "enumerable", NAME = "name", MESSAGE = "message", STACK = "stack", TO_STRING = "toString",
    VALUE_OF = "valueOf", INDEX = "index", INPUT = "input", LAST_INDEX = "lastIndex", TO_JSON = "toJSON", PROTO = "__proto__",
}

/// Every name in the script once, numbered.
#[derive(Default)]
pub struct Atoms { pool: Vec<u16>, ends: Vec<u32>, map: HashMap<u64, Atom, Plain> }

impl Atoms {
    pub fn new() -> Self {
        let mut atoms = Self::default();
        for word in words::ALL { atoms.intern_str(word); }
        atoms
    }

    fn place(&self, text: impl Iterator<Item = u16> + Clone) -> Result<Atom, u64> {
        let mut hash = text.clone().fold(0xcbf2_9ce4_8422_2325_u64, |hash, unit| (hash ^ u64::from(unit)).wrapping_mul(0x0100_0000_01b3));
        loop {
            match self.map.get(&hash) {
                Some(atom) if self.text(*atom).iter().copied().eq(text.clone()) => return Ok(*atom),
                Some(_) => hash = hash.wrapping_add(1),
                None => return Err(hash),
            }
        }
    }

    fn add(&mut self, text: impl Iterator<Item = u16> + Clone) -> Atom {
        self.place(text.clone()).unwrap_or_else(|hash| {
            let atom = self.ends.len() as Atom;
            self.pool.extend(text);
            self.ends.push(self.pool.len() as u32);
            self.map.insert(hash, atom);
            atom
        })
    }

    pub fn intern(&mut self, text: &[u16]) -> Atom { self.add(text.iter().copied()) }
    pub fn intern_str(&mut self, text: &str) -> Atom { self.add(text.encode_utf16()) }
    pub fn find(&self, text: &str) -> Option<Atom> { self.place(text.encode_utf16()).ok() }

    pub fn text(&self, atom: Atom) -> &[u16] {
        let atom = atom as usize;
        let start = atom.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.pool[start as usize..self.ends[atom] as usize]
    }
}

/// Keys here are numbers already; mixing them is enough.
#[derive(Default)]
pub struct Mix(u64);
type Plain = BuildHasherDefault<Mix>;

impl Hasher for Mix {
    fn finish(&self) -> u64 { self.0 }
    fn write(&mut self, bytes: &[u8]) { for byte in bytes { self.write_u64(u64::from(*byte)); } }
    fn write_u32(&mut self, value: u32) { self.write_u64(u64::from(value)); }
    fn write_u64(&mut self, value: u64) { self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15); self.0 ^= self.0 >> 32; }
}

pub struct Entry { pub key: Atom, pub hidden: bool, pub value: Value }

/// Boxed because most tables are too small to have one.
#[allow(clippy::box_collection)]
type Index = Option<Box<HashMap<Atom, u32, Plain>>>;

/// Named values in the order they were added.
#[derive(Default)]
pub struct Table { list: Vec<Entry>, index: Index, pub frozen: bool }

/// From this size on an index is quicker than looking through the list.
const INDEXED: usize = 12;
const REMOVED: Atom = Atom::MAX;

impl Table {
    fn find(&self, key: Atom) -> Option<usize> {
        match &self.index {
            Some(index) => index.get(&key).map(|at| *at as usize),
            None => self.list.iter().position(|entry| entry.key == key),
        }
    }

    pub fn get(&self, key: Atom) -> Option<&Value> { self.find(key).map(|at| &self.list[at].value) }
    pub fn get_mut(&mut self, key: Atom) -> Option<&mut Value> { self.find(key).map(|at| &mut self.list[at].value) }
    pub fn entries(&self) -> impl Iterator<Item = &Entry> { self.list.iter().filter(|entry| entry.key != REMOVED) }

    pub fn set(&mut self, key: Atom, value: Value, hidden: bool) {
        if let Some(at) = self.find(key) {
            (self.list[at].value, self.list[at].hidden) = (value, hidden);
            return;
        }
        if let Some(index) = &mut self.index { index.insert(key, self.list.len() as u32); }
        // Most hold one or two, which would otherwise get room for four.
        if self.list.len() == self.list.capacity() { self.list.reserve_exact(self.list.len().max(1)); }
        self.list.push(Entry { key, hidden, value });
        if self.index.is_none() && self.list.len() > INDEXED {
            self.index = Some(Box::new(self.list.iter().enumerate().map(|(at, entry)| (entry.key, at as u32)).filter(|(key, _)| *key != REMOVED).collect()));
        }
    }

    pub fn remove(&mut self, key: Atom) {
        if let Some(at) = self.find(key) {
            (self.list[at].key, self.list[at].value) = (REMOVED, Value::Undefined);
            if let Some(index) = &mut self.index { index.remove(&key); }
        }
    }
}

pub fn number_text(value: f64) -> String {
    if value.is_nan() { return "NaN".into(); }
    if value.is_infinite() { return if value > 0.0 { "Infinity" } else { "-Infinity" }.into(); }
    if value == 0.0 { return "0".into(); }
    if value.fract() == 0.0 && value.abs() < 1e15 { return format!("{}", value as i64); }
    let text = format!("{value:e}");
    let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let (minus, digits) = digits.strip_prefix('-').map_or(("", digits), |digits| ("-", digits));
    let (digits, point) = (digits.replace('.', ""), exponent.parse::<i32>().unwrap_or(0) + 1);
    let count = digits.len() as i32;
    let body = if (count..=21).contains(&point) {
        digits + &"0".repeat((point - count) as usize)
    } else if (1..=21).contains(&point) {
        format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
    } else if (-5..=0).contains(&point) {
        format!("0.{}{digits}", "0".repeat(-point as usize))
    } else {
        let rest = if count > 1 { format!(".{}", &digits[1..]) } else { String::new() };
        format!("{}{rest}e{}{}", &digits[..1], if point > 0 { "+" } else { "-" }, (point - 1).abs())
    };
    format!("{minus}{body}")
}

pub fn text_number(text: &[u16]) -> f64 {
    let text = String::from_utf16_lossy(text);
    let text = text.trim();
    let radix = |digits: &str, radix| if digits.is_empty() { f64::NAN } else {
        digits.chars().try_fold(0.0, |sum, c| c.to_digit(radix).map(|digit| sum * f64::from(radix) + f64::from(digit))).unwrap_or(f64::NAN)
    };
    match text {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ => match text.get(..2) {
            Some("0x" | "0X") => radix(&text[2..], 16),
            Some("0b" | "0B") => radix(&text[2..], 2),
            Some("0o" | "0O") => radix(&text[2..], 8),
            _ if text.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-')) => text.parse().unwrap_or(f64::NAN),
            _ => f64::NAN,
        },
    }
}
