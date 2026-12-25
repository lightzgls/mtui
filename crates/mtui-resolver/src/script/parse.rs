//! Reads ECMAScript 5. The body of a function is only skipped at first and read
//! when the function is called, because most of YouTube's script never is.

use std::rc::Rc;

use super::stack;
use super::value::{Atom, Atoms, Str, words::*};

/// A function that has not been read yet: from its `(` to after its `}`.
#[derive(Clone, Copy)]
pub struct Func {
    pub start: u32,
    pub end: u32,
    pub name: Atom,
}

pub struct Body {
    pub params: Vec<Atom>,
    pub vars: Vec<Atom>,
    /// Declared functions. Unlike the name of a function expression, theirs
    /// belongs to the code around them.
    pub funcs: Vec<(Atom, Func)>,
    pub code: Vec<Stmt>,
    pub uses_arguments: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Op {
    Add, Sub, Mul, Div, Rem, Shl, Shr, UShr, And, Or, Xor,
    Lt, Gt, Le, Ge, Eq, Ne, Same, NotSame, In, InstanceOf,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Unary { Not, BitNot, Plus, Minus, TypeOf, Void, Delete }

#[derive(Clone, Copy, PartialEq)]
pub enum Role { Value, Get, Set }

pub enum Expr {
    Undefined,
    Null,
    This,
    Bool(bool),
    Num(f64),
    Str(Str),
    Name(Atom),
    Regex(Str, Str),
    Array(Vec<Expr>),
    Object(Vec<(Atom, Role, Expr)>),
    Func(Func),
    Unary(Unary, Box<Expr>),
    /// `true` when the new value is the result.
    Step(f64, bool, Box<Expr>),
    Binary(Op, Box<(Expr, Expr)>),
    Both(Box<(Expr, Expr)>),
    Either(Box<(Expr, Expr)>),
    Assign(Option<Op>, Box<(Expr, Expr)>),
    Cond(Box<(Expr, Expr, Expr)>),
    Call(Box<Expr>, Vec<Expr>),
    New(Box<Expr>, Vec<Expr>),
    Member(Box<Expr>, Atom),
    Index(Box<(Expr, Expr)>),
    Seq(Vec<Expr>),
}

pub enum Stmt {
    Empty,
    Expr(Expr),
    Var(Vec<(Atom, Expr)>),
    Block(Vec<Stmt>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    For(Box<(Stmt, Option<Expr>, Option<Expr>, Stmt)>),
    ForIn(Box<(Expr, Expr, Stmt)>),
    While(Expr, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    Return(Expr),
    Break(Atom),
    Continue(Atom),
    Throw(Expr),
    Try(Box<Try>),
    Switch(Expr, Vec<(Option<Expr>, Vec<Stmt>)>),
    Labeled(Atom, Box<Stmt>),
}

/// What is tried, what follows an error with its name, and what comes last.
pub type Try = (Vec<Stmt>, Option<(Atom, Vec<Stmt>)>, Vec<Stmt>);

/// Where reading failed.
#[derive(Debug)]
pub struct Bad(pub usize);
type Res<T> = Result<T, Bad>;

#[derive(Clone, Copy, PartialEq)]
enum Token { End, Word(Atom), Num(f64), Str, Sign(u32) }

/// Up to four characters packed into a number.
const fn sign(text: &str) -> u32 {
    let (text, mut packed, mut i) = (text.as_bytes(), 0, 0);
    while i < text.len() {
        packed |= (text[i] as u32) << (8 * i);
        i += 1;
    }
    packed
}

const LONG_SIGNS: [&str; 26] = [
    ">>>=", "===", "!==", ">>>", "<<=", ">>=", "==", "!=", "<=", ">=", "&&", "||", "++", "--",
    "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<", ">>", "=>", "**",
];

fn in_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'\\' | 0x80..)
}

/// How many operators or calls may follow each other in one expression. Each
/// contains the one before.
const CHAIN: usize = 10_000;

pub struct Parser<'a> {
    /// The part of the script being read, and where in the script it starts.
    src: Rc<Vec<u8>>,
    base: usize,
    atoms: &'a mut Atoms,
    token: Token,
    start: usize,
    end: usize,
    new_line: bool,
    no_in: bool,
    pub vars: Vec<Atom>,
    pub funcs: Vec<(Atom, Func)>,
    uses_arguments: bool,
}

impl<'a> Parser<'a> {
    /// Starts at `at`, counted from the start of the script like every place
    /// that goes in or out of here.
    pub fn new((base, src): (usize, Rc<Vec<u8>>), at: usize, atoms: &'a mut Atoms) -> Res<Self> {
        let at = at - base;
        let mut parser = Self {
            src, base, atoms, token: Token::End, start: at, end: at, new_line: false, no_in: false,
            vars: Vec::new(), funcs: Vec::new(), uses_arguments: false,
        };
        parser.next().map_err(|bad| Bad(bad.0 + base))?;
        Ok(parser)
    }

    pub fn program(mut self) -> Res<Body> {
        let mut code = Vec::new();
        while self.token != Token::End { code.push(self.statement()?); }
        Ok(self.finish(Vec::new(), code))
    }

    /// Reads a function starting at its `(`.
    pub fn function(mut self) -> Res<Body> {
        let params = self.params()?;
        let mut code = Vec::new();
        self.expect("{")?;
        while !self.is("}") { code.push(self.statement()?); }
        Ok(self.finish(params, code))
    }

    fn finish(self, params: Vec<Atom>, code: Vec<Stmt>) -> Body {
        Body { params, vars: self.vars, funcs: self.funcs, code, uses_arguments: self.uses_arguments }
    }

    pub fn params(&mut self) -> Res<Vec<Atom>> {
        let mut params = Vec::new();
        self.expect("(")?;
        while !self.take(")")? {
            params.push(self.name()?);
            self.take(",")?;
        }
        Ok(params)
    }

    /// Where the current token starts.
    pub fn at(&self) -> usize { self.base + self.start }
    pub fn is(&self, text: &str) -> bool { self.token == Token::Sign(sign(text)) }
    fn word(&self, word: Atom) -> bool { self.token == Token::Word(word) }
    fn bad<T>(&self) -> Res<T> { Err(Bad(self.start)) }

    pub fn take(&mut self, text: &str) -> Res<bool> {
        let found = self.is(text);
        if found { self.next()?; }
        Ok(found)
    }

    fn take_word(&mut self, word: Atom) -> Res<bool> {
        let found = self.word(word);
        if found { self.next()?; }
        Ok(found)
    }

    pub fn expect(&mut self, text: &str) -> Res<()> {
        if self.take(text)? { Ok(()) } else { self.bad() }
    }

    fn name(&mut self) -> Res<Atom> {
        match self.token {
            Token::Word(word) if word > LAST_KEYWORD => { self.next()?; Ok(word) }
            _ => self.bad(),
        }
    }

    fn semicolon(&mut self) -> Res<()> {
        if self.take(";")? || self.new_line || self.is("}") || self.token == Token::End { Ok(()) } else { self.bad() }
    }

    // Tokens

    fn byte(&self, at: usize) -> u8 { self.src.get(at).copied().unwrap_or(0) }

    fn next(&mut self) -> Res<()> {
        let (mut at, mut new_line) = (self.end, false);
        loop {
            match self.byte(at) {
                b'\n' | b'\r' => { new_line = true; at += 1; }
                b' ' | b'\t' | 0x0b | 0x0c => at += 1,
                b'/' if matches!(self.byte(at + 1), b'/' | b'*') => {
                    let end = comment(&self.src, at);
                    new_line |= self.src[at..end].contains(&b'\n');
                    at = end;
                }
                _ => break,
            }
        }
        (self.start, self.new_line) = (at, new_line);
        let first = self.byte(at);
        self.token = if at >= self.src.len() {
            Token::End
        } else if first.is_ascii_digit() || first == b'.' && self.byte(at + 1).is_ascii_digit() {
            return self.number(at);
        } else if in_word(first) {
            while in_word(self.byte(at)) { at += 1; }
            let text = std::str::from_utf8(&self.src[self.start..at]).map_err(|_| Bad(at))?;
            Token::Word(self.atoms.intern_str(text))
        } else if matches!(first, b'"' | b'\'') {
            at = string_end(&self.src, at).ok_or(Bad(at))?;
            Token::Str
        } else {
            let rest = &self.src[at..self.src.len().min(at + 4)];
            let long = LONG_SIGNS.iter().find(|long| rest.starts_with(long.as_bytes()));
            at += long.map_or(1, |long| long.len());
            Token::Sign(long.map_or(u32::from(first), |long| sign(long)))
        };
        self.end = at;
        Ok(())
    }

    fn number(&mut self, mut at: usize) -> Res<()> {
        let start = at;
        let radix = match self.byte(at + 1) | 32 { b'x' => 16, b'o' => 8, b'b' => 2, _ => 10 };
        let value = if self.byte(at) == b'0' && radix != 10 {
            at += 2;
            let mut value = 0.0;
            while let Some(digit) = char::from(self.byte(at)).to_digit(radix) {
                value = value * f64::from(radix) + f64::from(digit);
                at += 1;
            }
            value
        } else {
            while self.byte(at).is_ascii_digit() { at += 1; }
            if self.byte(at) == b'.' {
                at += 1;
                while self.byte(at).is_ascii_digit() { at += 1; }
            }
            if self.byte(at) | 32 == b'e' {
                at += 1 + usize::from(matches!(self.byte(at + 1), b'+' | b'-'));
                while self.byte(at).is_ascii_digit() { at += 1; }
            }
            std::str::from_utf8(&self.src[start..at]).ok().and_then(|text| text.parse().ok()).ok_or(Bad(start))?
        };
        (self.token, self.end) = (Token::Num(value), at);
        Ok(())
    }

    fn text(&self) -> Res<Str> {
        unescape(&self.src[self.start + 1..self.end - 1]).map(Rc::new).ok_or(Bad(self.start))
    }

    // Statements

    fn block(&mut self) -> Res<Vec<Stmt>> {
        self.expect("{")?;
        let mut code = Vec::new();
        while !self.take("}")? { code.push(self.statement()?); }
        Ok(code)
    }

    fn condition(&mut self) -> Res<Expr> {
        self.expect("(")?;
        let test = self.expression()?;
        self.expect(")")?;
        Ok(test)
    }

    fn declare(&mut self, name: Atom) {
        if !self.vars.contains(&name) || self.vars.len() > 64 { self.vars.push(name); }
    }

    fn var(&mut self) -> Res<Stmt> {
        let mut list = Vec::new();
        loop {
            let name = self.name()?;
            self.declare(name);
            if self.take("=")? { list.push((name, self.assignment()?)); }
            if !self.take(",")? { return Ok(Stmt::Var(list)); }
        }
    }

    pub fn statement(&mut self) -> Res<Stmt> {
        if stack::is_full() { return self.bad(); }
        let word = match self.token {
            Token::Sign(s) if s == sign("{") => return Ok(Stmt::Block(self.block()?)),
            Token::Sign(s) if s == sign(";") => { self.next()?; return Ok(Stmt::Empty); }
            Token::Word(word) => word,
            _ => EMPTY,
        };
        if word == EMPTY || word > LAST_KEYWORD || matches!(word, THIS | NEW | TYPEOF | VOID | DELETE | NULL | TRUE | FALSE) {
            let expr = self.expression()?;
            if let Expr::Name(label) = expr && self.take(":")? {
                return Ok(Stmt::Labeled(label, Box::new(self.statement()?)));
            }
            self.semicolon()?;
            return Ok(Stmt::Expr(expr));
        }
        self.next()?;
        Ok(match word {
            VAR => { let var = self.var()?; self.semicolon()?; var }
            FUNCTION => { let name = self.name()?; let func = self.skip(EMPTY)?; self.funcs.push((name, func)); Stmt::Empty }
            IF => {
                let test = self.condition()?;
                let then = Box::new(self.statement()?);
                let other = if self.take_word(ELSE)? { Some(Box::new(self.statement()?)) } else { None };
                Stmt::If(test, then, other)
            }
            FOR => self.for_loop()?,
            WHILE => { let test = self.condition()?; Stmt::While(test, Box::new(self.statement()?)) }
            DO => {
                let body = Box::new(self.statement()?);
                if !self.take_word(WHILE)? { return self.bad(); }
                let test = self.condition()?;
                self.take(";")?;
                Stmt::DoWhile(body, test)
            }
            RETURN | THROW => {
                let done = self.new_line || self.is(";") || self.is("}") || self.token == Token::End;
                let value = if done { Expr::Undefined } else { self.expression()? };
                self.semicolon()?;
                if word == RETURN { Stmt::Return(value) } else { Stmt::Throw(value) }
            }
            BREAK | CONTINUE => {
                let label = if self.new_line { EMPTY } else { self.name().unwrap_or(EMPTY) };
                self.semicolon()?;
                if word == BREAK { Stmt::Break(label) } else { Stmt::Continue(label) }
            }
            TRY => {
                let code = self.block()?;
                let catch = if self.take_word(CATCH)? {
                    self.expect("(")?;
                    let name = self.name()?;
                    self.expect(")")?;
                    Some((name, self.block()?))
                } else { None };
                let last = if self.take_word(FINALLY)? { self.block()? } else { Vec::new() };
                Stmt::Try(Box::new((code, catch, last)))
            }
            SWITCH => {
                let value = self.condition()?;
                let mut cases = Vec::new();
                self.expect("{")?;
                while !self.take("}")? {
                    let test = if self.take_word(DEFAULT)? { None }
                        else if self.take_word(CASE)? { Some(self.expression()?) }
                        else { return self.bad(); };
                    self.expect(":")?;
                    let mut code = Vec::new();
                    while !(self.word(CASE) || self.word(DEFAULT) || self.is("}")) { code.push(self.statement()?); }
                    cases.push((test, code));
                }
                Stmt::Switch(value, cases)
            }
            _ => return self.bad(),
        })
    }

    fn for_loop(&mut self) -> Res<Stmt> {
        self.expect("(")?;
        self.no_in = true;
        let first = if self.is(";") { Ok(Stmt::Empty) }
            else if self.take_word(VAR)? { self.var().map(|var| self.lone_name(var)) }
            else { self.expression().map(Stmt::Expr) };
        self.no_in = false;
        let first = first?;
        if self.take_word(IN)? {
            let Stmt::Expr(target) = first else { return self.bad() };
            let object = self.expression()?;
            self.expect(")")?;
            return Ok(Stmt::ForIn(Box::new((target, object, self.statement()?))));
        }
        self.expect(";")?;
        let test = if self.is(";") { None } else { Some(self.expression()?) };
        self.expect(";")?;
        let step = if self.is(")") { None } else { Some(self.expression()?) };
        self.expect(")")?;
        Ok(Stmt::For(Box::new((first, test, step, self.statement()?))))
    }

    /// `var x` in `for (var x in y)` is only a target.
    fn lone_name(&self, var: Stmt) -> Stmt {
        match (&var, self.word(IN)) {
            (Stmt::Var(list), true) if list.is_empty() => Stmt::Expr(Expr::Name(self.last_name())),
            _ => var,
        }
    }

    /// The word before the current token.
    fn last_name(&self) -> Atom {
        let mut end = self.start;
        while end > 0 && !in_word(self.src[end - 1]) { end -= 1; }
        let mut start = end;
        while start > 0 && in_word(self.src[start - 1]) { start -= 1; }
        self.atoms.find(std::str::from_utf8(&self.src[start..end]).unwrap_or("")).unwrap_or(EMPTY)
    }

    /// Skips a function after its `function`.
    fn func(&mut self) -> Res<Func> {
        let name = if self.is("(") { EMPTY } else { self.name()? };
        self.skip(name)
    }

    fn skip(&mut self, name: Atom) -> Res<Func> {
        if !self.is("(") { return self.bad(); }
        let start = self.start;
        let open = start + self.src[start..].iter().position(|byte| *byte == b'{').ok_or(Bad(start))?;
        self.end = block_end(&self.src, open).ok_or(Bad(open))?;
        let func = Func { start: (self.base + start) as u32, end: (self.base + self.end) as u32, name };
        self.next()?;
        Ok(func)
    }

    // Expressions

    pub fn expression(&mut self) -> Res<Expr> {
        let first = self.assignment()?;
        if !self.is(",") { return Ok(first); }
        let mut list = vec![first];
        while self.take(",")? { list.push(self.assignment()?); }
        Ok(Expr::Seq(list))
    }

    fn assignment(&mut self) -> Res<Expr> {
        let left = self.conditional()?;
        let Token::Sign(found) = self.token else { return Ok(left) };
        const ASSIGN: [(u32, Option<Op>); 12] = [
            (sign("="), None), (sign("+="), Some(Op::Add)), (sign("-="), Some(Op::Sub)), (sign("*="), Some(Op::Mul)),
            (sign("/="), Some(Op::Div)), (sign("%="), Some(Op::Rem)), (sign("<<="), Some(Op::Shl)), (sign(">>="), Some(Op::Shr)),
            (sign(">>>="), Some(Op::UShr)), (sign("&="), Some(Op::And)), (sign("|="), Some(Op::Or)), (sign("^="), Some(Op::Xor)),
        ];
        let Some((_, op)) = ASSIGN.iter().find(|(text, _)| *text == found) else { return Ok(left) };
        if !matches!(left, Expr::Name(_) | Expr::Member(..) | Expr::Index(_)) { return self.bad(); }
        self.next()?;
        Ok(Expr::Assign(*op, Box::new((left, self.assignment()?))))
    }

    fn conditional(&mut self) -> Res<Expr> {
        let test = self.binary(1)?;
        if !self.take("?")? { return Ok(test); }
        let no_in = std::mem::replace(&mut self.no_in, false);
        let then = self.assignment()?;
        self.no_in = no_in;
        self.expect(":")?;
        Ok(Expr::Cond(Box::new((test, then, self.assignment()?))))
    }

    fn operator(&self) -> Option<(u8, Op)> {
        const OPS: [(u32, u8, Op); 20] = [
            (sign("|"), 3, Op::Or), (sign("^"), 4, Op::Xor), (sign("&"), 5, Op::And),
            (sign("=="), 6, Op::Eq), (sign("!="), 6, Op::Ne), (sign("==="), 6, Op::Same), (sign("!=="), 6, Op::NotSame),
            (sign("<"), 7, Op::Lt), (sign(">"), 7, Op::Gt), (sign("<="), 7, Op::Le), (sign(">="), 7, Op::Ge),
            (sign("<<"), 8, Op::Shl), (sign(">>"), 8, Op::Shr), (sign(">>>"), 8, Op::UShr),
            (sign("+"), 9, Op::Add), (sign("-"), 9, Op::Sub),
            (sign("*"), 10, Op::Mul), (sign("/"), 10, Op::Div), (sign("%"), 10, Op::Rem), (0, 0, Op::Add),
        ];
        match self.token {
            Token::Word(IN) if !self.no_in => Some((7, Op::In)),
            Token::Word(INSTANCEOF) => Some((7, Op::InstanceOf)),
            Token::Sign(found) => OPS.iter().find(|(text, ..)| *text == found).map(|(_, level, op)| (*level, *op)),
            _ => None,
        }
    }

    fn binary(&mut self, level: u8) -> Res<Expr> {
        let mut left = self.unary()?;
        for _ in 0..CHAIN {
            if level <= 2 && self.is("&&") {
                self.next()?;
                left = Expr::Both(Box::new((left, self.binary(3)?)));
            } else if level <= 1 && self.is("||") {
                self.next()?;
                left = Expr::Either(Box::new((left, self.binary(2)?)));
            } else if let Some((strength, op)) = self.operator().filter(|(strength, _)| *strength >= level) {
                self.next()?;
                left = Expr::Binary(op, Box::new((left, self.binary(strength + 1)?)));
            } else {
                return Ok(left);
            }
        }
        self.bad()
    }

    fn unary(&mut self) -> Res<Expr> {
        if stack::is_full() { return self.bad(); }
        let op = match self.token {
            Token::Word(TYPEOF) => Unary::TypeOf,
            Token::Word(VOID) => Unary::Void,
            Token::Word(DELETE) => Unary::Delete,
            Token::Sign(s) if s == sign("!") => Unary::Not,
            Token::Sign(s) if s == sign("~") => Unary::BitNot,
            Token::Sign(s) if s == sign("+") => Unary::Plus,
            Token::Sign(s) if s == sign("-") => Unary::Minus,
            Token::Sign(s) if s == sign("++") || s == sign("--") => {
                self.next()?;
                let by = if s == sign("++") { 1.0 } else { -1.0 };
                return Ok(Expr::Step(by, true, Box::new(self.unary()?)));
            }
            _ => {
                let expr = self.postfix()?;
                let by = if self.is("++") { 1.0 } else if self.is("--") { -1.0 } else { return Ok(expr) };
                if self.new_line { return Ok(expr); }
                self.next()?;
                return Ok(Expr::Step(by, false, Box::new(expr)));
            }
        };
        self.next()?;
        Ok(match (op, self.unary()?) {
            (Unary::Minus, Expr::Num(value)) => Expr::Num(-value),
            (_, expr) => Expr::Unary(op, Box::new(expr)),
        })
    }

    fn postfix(&mut self) -> Res<Expr> {
        let mut expr = if self.take_word(NEW)? { self.new_object()? } else { self.primary()? };
        for _ in 0..CHAIN {
            expr = if self.is("(") { Expr::Call(Box::new(expr), self.arguments()?) }
                else if let Some(member) = self.member(&mut expr)? { member }
                else { return Ok(expr) };
        }
        self.bad()
    }

    fn member(&mut self, base: &mut Expr) -> Res<Option<Expr>> {
        let mut take = || Box::new(std::mem::replace(base, Expr::Null));
        if self.take(".")? {
            let Token::Word(name) = self.token else { return self.bad() };
            let base = take();
            self.next()?;
            Ok(Some(Expr::Member(base, name)))
        } else if self.take("[")? {
            let base = *take();
            let no_in = std::mem::replace(&mut self.no_in, false);
            let index = self.expression()?;
            self.no_in = no_in;
            self.expect("]")?;
            Ok(Some(Expr::Index(Box::new((base, index)))))
        } else {
            Ok(None)
        }
    }

    fn new_object(&mut self) -> Res<Expr> {
        let mut class = if self.take_word(NEW)? { self.new_object()? } else { self.primary()? };
        while let Some(member) = self.member(&mut class)? { class = member; }
        let arguments = if self.is("(") { self.arguments()? } else { Vec::new() };
        Ok(Expr::New(Box::new(class), arguments))
    }

    fn arguments(&mut self) -> Res<Vec<Expr>> {
        self.expect("(")?;
        self.list(")")
    }

    fn list(&mut self, end: &str) -> Res<Vec<Expr>> {
        let no_in = std::mem::replace(&mut self.no_in, false);
        let mut list = Vec::new();
        while !self.take(end)? {
            if self.take(",")? { list.push(Expr::Undefined); continue; }
            list.push(self.assignment()?);
            if !self.is(end) { self.expect(",")?; }
        }
        self.no_in = no_in;
        Ok(list)
    }

    fn primary(&mut self) -> Res<Expr> {
        let expr = match self.token {
            Token::Num(value) => Expr::Num(value),
            Token::Str => Expr::Str(self.text()?),
            Token::Word(FUNCTION) => { self.next()?; return Ok(Expr::Func(self.func()?)); }
            Token::Word(THIS) => Expr::This,
            Token::Word(NULL) => Expr::Null,
            Token::Word(TRUE) => Expr::Bool(true),
            Token::Word(FALSE) => Expr::Bool(false),
            Token::Word(name) if name > LAST_KEYWORD => { self.uses_arguments |= name == ARGUMENTS; Expr::Name(name) }
            Token::Sign(s) if s == sign("(") => {
                self.next()?;
                let no_in = std::mem::replace(&mut self.no_in, false);
                let expr = self.expression()?;
                self.no_in = no_in;
                self.expect(")")?;
                return Ok(expr);
            }
            Token::Sign(s) if s == sign("[") => { self.next()?; return Ok(Expr::Array(self.list("]")?)); }
            Token::Sign(s) if s == sign("{") => return self.object(),
            Token::Sign(s) if s == sign("/") || s == sign("/=") => {
                let close = regex_end(&self.src, self.start).ok_or(Bad(self.start))?;
                let mut end = close;
                while in_word(self.byte(end)) { end += 1; }
                let part = |from: usize, to: usize| Rc::new(String::from_utf8_lossy(&self.src[from..to]).encode_utf16().collect::<Vec<_>>());
                let regex = Expr::Regex(part(self.start + 1, close - 1), part(close, end));
                self.end = end;
                regex
            }
            _ => return self.bad(),
        };
        self.next()?;
        Ok(expr)
    }

    fn key(&mut self) -> Res<Atom> {
        let key = match self.token {
            Token::Word(word) => word,
            Token::Str => { let text = self.text()?; self.atoms.intern(&text) }
            Token::Num(value) => self.atoms.intern_str(&super::value::number_text(value)),
            _ => return self.bad(),
        };
        self.next()?;
        Ok(key)
    }

    fn object(&mut self) -> Res<Expr> {
        self.expect("{")?;
        let no_in = std::mem::replace(&mut self.no_in, false);
        let mut list = Vec::new();
        while !self.take("}")? {
            let key = self.key()?;
            if self.take(":")? {
                list.push((key, Role::Value, self.assignment()?));
            } else if key == GET || key == SET {
                let role = if key == GET { Role::Get } else { Role::Set };
                let key = self.key()?;
                list.push((key, role, Expr::Func(self.skip(EMPTY)?)));
            } else {
                return self.bad();
            }
            if !self.is("}") { self.expect(",")?; }
        }
        self.no_in = no_in;
        Ok(Expr::Object(list))
    }
}

fn comment(src: &[u8], at: usize) -> usize {
    let rest = &src[at..];
    let length = if rest[1] == b'/' { rest.iter().position(|byte| *byte == b'\n') }
        else { rest.windows(2).skip(2).position(|pair| pair == b"*/").map(|at| at + 4) };
    at + length.unwrap_or(rest.len())
}

fn string_end(src: &[u8], at: usize) -> Option<usize> {
    let mut i = at + 1;
    while *src.get(i)? != src[at] { i += 1 + usize::from(src[i] == b'\\'); }
    Some(i + 1)
}

fn regex_end(src: &[u8], at: usize) -> Option<usize> {
    let (mut i, mut class) = (at + 1, false);
    loop {
        match *src.get(i)? {
            b'\\' => i += 1,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => return Some(i + 1),
            b'\n' => return None,
            _ => {}
        }
        i += 1;
    }
}

/// Finds the end of the block that opens at `at` without understanding it.
fn block_end(src: &[u8], at: usize) -> Option<usize> {
    let (mut i, mut depth) = (at, 0_usize);
    // Whether a `/` here would start a pattern rather than divide.
    let mut fresh = true;
    // Whether the last word was one that a condition in brackets follows.
    let mut heads = Vec::new();
    let mut head = false;
    loop {
        let byte = *src.get(i)?;
        let was_head = std::mem::replace(&mut head, false);
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' => { head = was_head; i += 1; continue; }
            b'"' | b'\'' => { i = string_end(src, i)?; fresh = false; continue; }
            b'/' if matches!(src.get(i + 1), Some(b'/' | b'*')) => { i = comment(src, i); continue; }
            b'/' if fresh => {
                i = regex_end(src, i)?;
                while in_word(*src.get(i)?) { i += 1; }
                fresh = false;
                continue;
            }
            b'(' => { heads.push(was_head); fresh = true; }
            b')' => fresh = heads.pop()?,
            b'{' => { depth += 1; fresh = true; }
            b'}' => {
                depth -= 1;
                if depth == 0 { return Some(i + 1); }
                fresh = true;
            }
            b']' => fresh = false,
            _ if in_word(byte) => {
                let start = i;
                while in_word(*src.get(i)?) { i += 1; }
                let word = &src[start..i];
                let property = start > 0 && src[start - 1] == b'.';
                head = !property && matches!(word, b"if" | b"while" | b"for");
                fresh = !property && matches!(word, b"return" | b"typeof" | b"case" | b"in" | b"delete" | b"void" | b"throw" | b"new" | b"else" | b"do" | b"instanceof");
                continue;
            }
            _ => fresh = true,
        }
        i += 1;
    }
}

fn unescape(raw: &[u8]) -> Option<Vec<u16>> {
    let text = std::str::from_utf8(raw).ok()?;
    if !raw.contains(&b'\\') { return Some(text.encode_utf16().collect()); }
    let mut out = Vec::with_capacity(text.len());
    let mut chars = text.chars();
    let mut buffer = [0; 2];
    while let Some(next) = chars.next() {
        if next != '\\' { out.extend_from_slice(next.encode_utf16(&mut buffer)); continue; }
        let code = |chars: &mut std::str::Chars<'_>, length| u16::from_str_radix(&chars.by_ref().take(length).collect::<String>(), 16).ok();
        match chars.next()? {
            'n' => out.push(10),
            'r' => out.push(13),
            't' => out.push(9),
            'b' => out.push(8),
            'f' => out.push(12),
            'v' => out.push(11),
            '0' => out.push(0),
            'x' => out.push(code(&mut chars, 2)?),
            'u' => out.push(code(&mut chars, 4)?),
            '\n' => {}
            other => out.extend_from_slice(other.encode_utf16(&mut buffer)),
        }
    }
    Some(out)
}
