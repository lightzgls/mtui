//! ECMAScript 5 patterns, matched by backtracking.

use std::cell::Cell;

use super::stack;

/// Where a match and its groups start and end.
pub type Spans = Vec<Option<(usize, usize)>>;
type Next<'a> = &'a mut dyn FnMut(usize, &mut Spans) -> bool;

/// Attempts before a pattern is given up as not matching. One that nests too
/// deeply is given up as well.
const FUEL: u32 = 5_000_000;

pub struct Regex {
    root: Node,
    pub groups: usize,
    ignore_case: bool,
    multiline: bool,
}

enum Node {
    Char(u16),
    Set(bool, Vec<(u16, u16)>),
    Start,
    End,
    Boundary(bool),
    Group(Box<Node>, Option<usize>),
    Ahead(bool, Box<Node>),
    Back(usize),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Repeat { node: Box<Node>, min: u32, max: u32, greedy: bool, groups: (usize, usize) },
}

struct Reader<'a> { text: &'a [u16], at: usize, groups: usize }

const DIGIT: &[(u16, u16)] = &[(48, 57)];
const WORD: &[(u16, u16)] = &[(48, 57), (65, 90), (95, 95), (97, 122)];
const SPACE: &[(u16, u16)] = &[(9, 13), (32, 32), (160, 160), (0x1680, 0x1680), (0x2000, 0x200a), (0x2028, 0x2029), (0x202f, 0x202f), (0x205f, 0x205f), (0x3000, 0x3000), (0xfeff, 0xfeff)];

fn inverse(set: &[(u16, u16)]) -> Vec<(u16, u16)> {
    let (mut out, mut from) = (Vec::new(), 0_u32);
    for (low, high) in set {
        if u32::from(*low) > from { out.push((from as u16, low - 1)); }
        from = u32::from(*high) + 1;
    }
    if from <= 0xffff { out.push((from as u16, 0xffff)); }
    out
}

fn lower(unit: u16) -> u16 {
    char::from_u32(u32::from(unit)).and_then(|c| { let mut low = c.to_lowercase(); low.next().filter(|_| low.next().is_none()) })
        .and_then(|c| u16::try_from(u32::from(c)).ok()).unwrap_or(unit)
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> { self.text.get(self.at).map(|unit| char::from_u32(u32::from(*unit)).unwrap_or('\u{fffd}')) }
    fn take(&mut self, wanted: char) -> bool { let found = self.peek() == Some(wanted); self.at += usize::from(found); found }

    fn alternatives(&mut self) -> Option<Node> {
        if stack::is_full() { return None; }
        let mut list = vec![self.sequence()?];
        while self.take('|') { list.push(self.sequence()?); }
        Some(if list.len() == 1 { list.pop()? } else { Node::Alt(list) })
    }

    fn sequence(&mut self) -> Option<Node> {
        let mut list = Vec::new();
        while !matches!(self.peek(), None | Some('|' | ')')) {
            let before = self.groups;
            let node = self.atom()?;
            list.push(self.repeated(node, before)?);
        }
        Some(Node::Seq(list))
    }

    fn repeated(&mut self, node: Node, before: usize) -> Option<Node> {
        let start = self.at;
        let (min, max) = match self.peek() {
            Some('*') => (0, u32::MAX),
            Some('+') => (1, u32::MAX),
            Some('?') => (0, 1),
            Some('{') => {
                self.at += 1;
                let min = self.number();
                let max = if self.take(',') { if self.peek() == Some('}') { Some(u32::MAX) } else { self.number() } } else { min };
                match (min, max) {
                    (Some(min), Some(max)) if self.peek() == Some('}') => (min, max),
                    _ => { self.at = start; return Some(node); }
                }
            }
            _ => return Some(node),
        };
        self.at += 1;
        let greedy = !self.take('?');
        Some(Node::Repeat { node: Box::new(node), min, max, greedy, groups: (before, self.groups) })
    }

    fn number(&mut self) -> Option<u32> {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) { self.at += 1; }
        String::from_utf16_lossy(&self.text[start..self.at]).parse().ok()
    }

    fn atom(&mut self) -> Option<Node> {
        let unit = self.text[self.at];
        let next = self.peek()?;
        self.at += 1;
        Some(match next {
            '^' => Node::Start,
            '$' => Node::End,
            '.' => Node::Set(true, vec![(10, 10), (13, 13), (0x2028, 0x2029)]),
            '(' => {
                let group = if self.take('?') {
                    match self.peek()? {
                        ':' => { self.at += 1; Node::Group(Box::new(self.alternatives()?), None) }
                        kind @ ('=' | '!') => { self.at += 1; Node::Ahead(kind == '!', Box::new(self.alternatives()?)) }
                        _ => return None,
                    }
                } else {
                    self.groups += 1;
                    let number = self.groups;
                    Node::Group(Box::new(self.alternatives()?), Some(number))
                };
                if !self.take(')') { return None; }
                group
            }
            '[' => self.set()?,
            '\\' => match self.peek()? {
                kind @ ('b' | 'B') => { self.at += 1; Node::Boundary(kind == 'b') }
                '1'..='9' => Node::Back(self.number()? as usize),
                _ => match self.escape()? { Ok(unit) => Node::Char(unit), Err(set) => Node::Set(false, set) },
            },
            '*' | '+' | '?' => return None,
            _ => Node::Char(unit),
        })
    }

    /// One character, or the class that `\d` and the like stand for.
    fn escape(&mut self) -> Option<Result<u16, Vec<(u16, u16)>>> {
        let unit = self.text[self.at];
        let kind = self.peek()?;
        self.at += 1;
        Some(match kind {
            'd' => Err(DIGIT.to_vec()),
            'w' => Err(WORD.to_vec()),
            's' => Err(SPACE.to_vec()),
            'D' => Err(inverse(DIGIT)),
            'W' => Err(inverse(WORD)),
            'S' => Err(inverse(SPACE)),
            'n' => Ok(10),
            'r' => Ok(13),
            't' => Ok(9),
            'f' => Ok(12),
            'v' => Ok(11),
            '0' => Ok(0),
            'c' => { let letter = *self.text.get(self.at)?; self.at += 1; Ok(letter & 31) }
            'x' | 'u' => {
                let end = self.at + if kind == 'x' { 2 } else { 4 };
                let code = self.text.get(self.at..end).and_then(|digits| u16::from_str_radix(&String::from_utf16_lossy(digits), 16).ok());
                Ok(match code { Some(code) => { self.at = end; code } None => unit })
            }
            _ => Ok(unit),
        })
    }

    fn set(&mut self) -> Option<Node> {
        let negative = self.take('^');
        let mut set = Vec::new();
        while !self.take(']') {
            let low = match self.member()? { Ok(unit) => unit, Err(class) => { set.extend(class); continue; } };
            if self.peek() == Some('-') && self.text.get(self.at + 1) != Some(&u16::from(b']')) {
                self.at += 1;
                match self.member()? {
                    Ok(high) => set.push((low, high)),
                    Err(class) => { set.push((low, low)); set.push((45, 45)); set.extend(class); }
                }
            } else {
                set.push((low, low));
            }
        }
        Some(Node::Set(negative, set))
    }

    fn member(&mut self) -> Option<Result<u16, Vec<(u16, u16)>>> {
        let unit = *self.text.get(self.at)?;
        self.at += 1;
        if unit != u16::from(b'\\') { return Some(Ok(unit)); }
        if self.take('b') { return Some(Ok(8)); }
        self.escape()
    }
}

impl Regex {
    pub fn new(source: &[u16], flags: &str) -> Option<Self> {
        let mut reader = Reader { text: source, at: 0, groups: 0 };
        let root = reader.alternatives()?;
        (reader.at == source.len()).then(|| Self {
            root, groups: reader.groups, ignore_case: flags.contains('i'), multiline: flags.contains('m'),
        })
    }

    /// The first match at or after `from`: the whole of it, then its groups.
    pub fn find(&self, text: &[u16], from: usize) -> Option<Spans> {
        let run = Run { regex: self, text, fuel: Cell::new(FUEL) };
        (from..=text.len()).find_map(|start| {
            let mut spans = vec![None; self.groups + 1];
            let mut end = None;
            run.step(&self.root, start, &mut spans, &mut |at, _| { end = Some(at); true }).then(|| {
                spans[0] = Some((start, end.unwrap_or(start)));
                spans
            })
        })
    }
}

struct Run<'a> { regex: &'a Regex, text: &'a [u16], fuel: Cell<u32> }

impl Run<'_> {
    fn same(&self, a: u16, b: u16) -> bool { a == b || self.regex.ignore_case && lower(a) == lower(b) }

    /// Whether a node that always takes one character takes the one at `at`.
    fn single(&self, node: &Node, at: usize) -> Option<bool> {
        let unit = self.text.get(at).copied();
        match node {
            Node::Char(wanted) => Some(unit.is_some_and(|unit| self.same(*wanted, unit))),
            Node::Set(negative, set) => Some(unit.is_some_and(|unit| {
                let has = |unit: u16| set.iter().any(|(low, high)| (*low..=*high).contains(&unit));
                let upper = || char::from_u32(u32::from(unit)).and_then(|c| c.to_uppercase().next()).and_then(|c| u16::try_from(u32::from(c)).ok()).unwrap_or(unit);
                (has(unit) || self.regex.ignore_case && (has(lower(unit)) || has(upper()))) != *negative
            })),
            _ => None,
        }
    }

    fn step(&self, node: &Node, at: usize, spans: &mut Spans, next: Next<'_>) -> bool {
        if stack::is_full() { self.fuel.set(0); }
        let Some(fuel) = self.fuel.get().checked_sub(1) else { return false };
        self.fuel.set(fuel);
        let line_end = |unit: &u16| matches!(unit, 10 | 13 | 0x2028 | 0x2029);
        let word = |at: Option<usize>| at.and_then(|at| self.text.get(at)).is_some_and(|unit| WORD.iter().any(|(low, high)| (*low..=*high).contains(unit)));
        match node {
            Node::Char(_) | Node::Set(..) => self.single(node, at) == Some(true) && next(at + 1, spans),
            Node::Start => (at == 0 || self.regex.multiline && line_end(&self.text[at - 1])) && next(at, spans),
            Node::End => (at == self.text.len() || self.regex.multiline && line_end(&self.text[at])) && next(at, spans),
            Node::Boundary(wanted) => (word(at.checked_sub(1)) != word(Some(at))) == *wanted && next(at, spans),
            Node::Group(inner, None) => self.step(inner, at, spans, next),
            Node::Group(inner, Some(number)) => {
                let old = spans[*number];
                self.step(inner, at, spans, &mut |end, spans| {
                    let before = spans[*number].replace((at, end));
                    next(end, spans) || { spans[*number] = before; false }
                }) || { spans[*number] = old; false }
            }
            Node::Ahead(negative, inner) => {
                let old = spans.clone();
                let found = self.step(inner, at, spans, &mut |_, _| true);
                if found == *negative { *spans = old; return false; }
                if *negative { *spans = old.clone(); }
                next(at, spans) || { *spans = old; false }
            }
            Node::Back(number) => match spans.get(*number).copied().flatten() {
                None => next(at, spans),
                Some((start, end)) => {
                    let length = end - start;
                    at + length <= self.text.len() && (0..length).all(|i| self.same(self.text[start + i], self.text[at + i])) && next(at + length, spans)
                }
            },
            Node::Seq(list) => self.sequence(list, at, spans, next),
            Node::Alt(list) => list.iter().any(|node| self.step(node, at, spans, next)),
            Node::Repeat { node, min, max, greedy, groups } => {
                if self.single(node, at).is_some() { return self.run_of(node, (*min, *max, *greedy), at, spans, next); }
                self.repeat(node, (*min, *max, *greedy), *groups, 0, at, spans, next)
            }
        }
    }

    fn sequence(&self, list: &[Node], at: usize, spans: &mut Spans, next: Next<'_>) -> bool {
        match list.split_first() {
            None => next(at, spans),
            Some((first, rest)) => self.step(first, at, spans, &mut |at, spans| self.sequence(rest, at, spans, next)),
        }
    }

    fn run_of(&self, node: &Node, (min, max, greedy): (u32, u32, bool), at: usize, spans: &mut Spans, next: Next<'_>) -> bool {
        let (min, max) = (min as usize, max as usize);
        let fits = |count: usize| count < max && self.single(node, at + count) == Some(true);
        let mut count = 0;
        while count < min || greedy { if !fits(count) { break; } count += 1; }
        if count < min { return false; }
        loop {
            if next(at + count, spans) { return true; }
            if greedy { if count == min { return false; } count -= 1; } else { if !fits(count) { return false; } count += 1; }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat(&self, node: &Node, limits: (u32, u32, bool), groups: (usize, usize), count: u32, at: usize, spans: &mut Spans, next: Next<'_>) -> bool {
        let (min, max, greedy) = limits;
        if count >= min && !greedy && next(at, spans) { return true; }
        if count < max {
            let old = spans.clone();
            for span in &mut spans[groups.0 + 1..=groups.1] { *span = None; }
            let more = self.step(node, at, spans, &mut |end, spans| {
                // Taking nothing again and again would never end.
                (end != at || count < min) && self.repeat(node, limits, groups, count + 1, end, spans, next)
            });
            if more { return true; }
            *spans = old;
        }
        count >= min && greedy && next(at, spans)
    }
}
