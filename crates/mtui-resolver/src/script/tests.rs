use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// Counts what is in use, so that the runner can be held to its promise.
struct Counting;
static USED: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let used = USED.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        MOST.fetch_max(used, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        USED.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn source(text: impl Into<Vec<u8>>) -> Source { Source::new(Box::new(std::io::Cursor::new(text.into()))).unwrap() }

/// What `code` comes to, as text.
fn run(code: &str) -> String {
    let code = code.to_string();
    stack::run(move || result_of(&code)).unwrap().unwrap()
}

fn result_of(code: &str) -> String {
    let mut vm = Vm::new(source(format!("var result; result = (function () {{ {code} }})();")));
    if let Err(error) = vm.run() { return error.to_string(); }
    let name = vm.atoms.intern_str("result");
    let value = vm.own(vm.global, Key::Name(name)).unwrap_or(Value::Undefined);
    vm.text_of(&value).map(|text| String::from_utf16_lossy(&text)).unwrap_or_else(|stop| vm.explain(stop).to_string())
}

#[test]
#[ignore = "needs the player script in MTUI_TEST_SCRIPT"]
fn unlocks_with_a_saved_script() {
    let path = std::env::var("MTUI_TEST_SCRIPT").unwrap();
    let open = move || Source::new(Box::new(std::fs::File::open(&path)?));
    let puzzles = std::env::var("MTUI_TEST_PUZZLES").unwrap();
    // One at a time is how MTUI does it; a file of them only checks answers.
    if let Ok(list) = std::fs::read_to_string(&puzzles) {
        stack::run(move || {
            let mut vm = Vm::new(open().unwrap());
            vm.run().unwrap();
            for puzzle in list.trim().split(',') { println!("{puzzle} {}", vm.answer(puzzle).unwrap_or_else(|error| format!("FAILED {error}"))); }
        }).unwrap().unwrap();
        return;
    }
    for puzzle in puzzles.split(',') { println!("{puzzle} {}", unlock(open.clone(), puzzle).unwrap_or_else(|error| format!("FAILED {error}"))); }
    println!("stack in use: at most {} KB", stack::MOST.load(Ordering::Relaxed) >> 10);
}

#[test]
#[ignore = "needs the player script in MTUI_TEST_SCRIPT"]
fn shows_what_a_saved_script_lacks() {
    let script = Source::new(Box::new(std::fs::File::open(std::env::var("MTUI_TEST_SCRIPT").unwrap()).unwrap())).unwrap();
    println!("object {} table {} scope {} expr {} stmt {}", size_of::<Object>(), size_of::<Table>(), size_of::<Scope>(), size_of::<Expr>(), size_of::<Stmt>());
    let before = USED.load(Ordering::Relaxed);
    MOST.store(USED.load(Ordering::Relaxed), Ordering::Relaxed);
    let mut vm = Vm::new(script);
    let started = Instant::now();
    println!("{:?} after {:?}", vm.run().map_err(|error| error.to_string()), started.elapsed());
    println!("objects {} scopes {} functions read {} names {}", vm.objs.len(), vm.scopes.len(), vm.bodies.len(), vm.atoms.intern_str("mtui-last"));
    println!("{:?}", vm.answer("pTyGJMuHbEL31IeL"));
    let kib = |bytes: usize| bytes.saturating_sub(before) >> 10;
    println!("used {} KB, at most {} KB, script {} KB", kib(USED.load(Ordering::Relaxed)), kib(MOST.load(Ordering::Relaxed)), vm.src.len() >> 10);
    let mut last = USED.load(Ordering::Relaxed);
    let mut freed = |what: &str| { let now = USED.load(Ordering::Relaxed); println!("{what}: {} KB", last.saturating_sub(now) >> 10); last = now; };
    vm.bodies = HashMap::new(); freed("read functions");
    let count = |test: &dyn Fn(&Object) -> bool| vm.objs.0.iter().flatten().filter(|object| test(object)).count();
    println!("functions {} plain {} lists {} tables {}", count(&|o| matches!(o.kind, Kind::Func { .. })), count(&|o| matches!(o.kind, Kind::Plain)), count(&|o| matches!(o.kind, Kind::List(..))), count(&|o| o.table.is_some()));
    for object in vm.objs.0.iter_mut().flatten() { object.table = None; } freed("tables");
    for object in vm.objs.0.iter_mut().flatten() { object.kind = Kind::Plain; } freed("lists and texts");
    vm.objs = Objects::default(); freed("objects");
    vm.scopes = Vec::new(); freed("scopes");
    vm.atoms = Atoms::default(); freed("names");
    for line in &vm.skipped { println!("{line}"); }
}

fn check(cases: &[(&str, &str)]) {
    for (code, expected) in cases {
        assert_eq!(run(&format!("return {code}")), *expected, "{code}");
    }
}

#[test]
fn expressions_follow_the_language() {
    check(&[
        ("1+2*3-4/2%3", "5"), ("'1'+2+3", "123"), ("1+2+'3'", "33"), ("'5'*'2'", "10"), ("-'3'", "-3"), ("+true", "1"),
        ("7>>>1", "3"), ("-7>>>28", "15"), ("-7>>1", "-4"), ("1<<33", "2"), ("4294967297|0", "1"), ("~5", "-6"), ("5&3|8^1", "9"),
        ("1<2<3", "true"), ("3>2>1", "false"), ("'b'>'a'", "true"), ("'10'<'9'", "true"), ("'10'<9", "false"), ("NaN==NaN", "false"),
        ("null==undefined", "true"), ("null===undefined", "false"), ("null==0", "false"), ("'1'==1", "true"), ("[1]==1", "true"),
        ("a=1,b=2,a+b", "3"), ("0||'x'", "x"), ("0&&x", "0"), ("true?1:2", "1"), ("false?1:true?.5:3", "0.5"), ("typeof nothing", "undefined"),
        ("typeof null", "object"), ("typeof function(){}", "function"), ("void 0", "undefined"), ("'a' in {a:1}", "true"), ("[] instanceof Array", "true"),
        ("0.1+0.2", "0.30000000000000004"), ("1e21", "1e+21"), ("1/3", "0.3333333333333333"), ("0x1F", "31"), ("123456789012345680000", "123456789012345680000"),
        ("1e-7", "1e-7"), ("0.000001", "0.000001"), ("-1/0", "-Infinity"), ("(25).toString(36)", "p"), ("(255).toString(2)", "11111111"), ("1.5.toFixed(2)+1..toString()", "1.501"),
        ("'\\x41\\u0042\\n'.length", "3"),
    ]);
    assert_eq!(run("var o={n:1}; o.n+=2; o['n']++; var p=o.n--; return p+','+o.n+','+--o.n"), "4,3,2");
    assert_eq!(run("var a=5; a<<=2; a%=7; a|=8; return a"), "14");
}

#[test]
fn statements_follow_the_language() {
    let cases = [
        ("var s=''; for(var i=0;i<5;i++){ if(i==1) continue; if(i==4) break; s+=i } return s", "023"),
        ("a: for(var i=0;i<3;i++) for(var j=0;j<3;j++){ if(j==1) continue a; if(i==2) break a; } return i+''+j", "20"),
        ("var s=''; for(var k in {b:1,a:2,1:3}) s+=k; return s", "1ba"),
        ("var i=0; do i++; while(i<3) return i", "3"),
        ("switch(3){case 1: return 'a'; default: var x='d'; case 2: x+='b'; break; case 4: x='c'} return x", "db"),
        ("try { nothing() } catch(e) { return e.name+(e instanceof ReferenceError)+(e instanceof Error) } finally { }", "ReferenceErrortruetrue"),
        ("function f(){ try { return 1 } finally { return 2 } } return f()", "2"),
        ("try { try { throw 1 } finally { var x=5 } } catch(e) { return e+x }", "6"),
        ("return f(3); function f(n){ return n<2?1:n*f(n-1) }", "6"),
        ("var f=function g(n){ return n?g(n-1)+1:0 }; return f(9)", "9"),
        ("function c(){ var n=0; return function(){ return ++n } } var a=c(), b=c(); a(); a(); return a()+b()", "4"),
        ("var l=[]; for(var i=0;i<3;i++) (function(i){ l.push(function(){ return i }) })(i); return l[0]()+l[2]()", "2"),
        ("function f(){ return arguments.length+arguments[1] } return f(1,5,3)", "8"),
        ("function f(a,a2){ a2=a2===void 0?7:a2; return a+a2 } return f(1)+f(1,1)+f.length", "12"),
        ("var x=1\nvar y=2\nx\n++y\nreturn x+','+y", "1,3"),
        ("if(1) var a=1; else a=2; return a", "1"),
        ("var r=1; r=r/2/1; return /[/]/.test('/')+'-'+r", "true-0.5"),
        ("var o={get v(){ return this.x*2 }, set v(n){ this.x=n }, 'q r':1, 5:2, if:3}; o.v=4; return o.v+o['q r']+o[5]+o.if", "14"),
        ("var o={a:1}; delete o.a; return 'a' in o", "false"),
        ("return function(){ return typeof this }()", "object"),
    ];
    for (code, expected) in cases { assert_eq!(run(code), expected, "{code}"); }
}

#[test]
fn classes_inherit() {
    assert_eq!(run("function A(n){ this.n=n } A.prototype.get=function(){ return this.n }; function B(){ A.call(this,4) }
        B.prototype=Object.create(A.prototype); B.prototype.constructor=B; var b=new B;
        return b.get()+','+(b instanceof A)+','+b.hasOwnProperty('n')+','+b.hasOwnProperty('get')+','+(b.constructor===B)"), "4,true,true,false,true");
    assert_eq!(run("var o={}; Object.defineProperty(o,'h',{value:1}); Object.defineProperty(o,'g',{get:function(){return 2},enumerable:true}); return JSON.stringify(o)+o.h"), r#"{"g":2}1"#);
    assert_eq!(run("var f=function(a,b){ return this.x+a+b }.bind({x:1},2); return f(3)+Math.max.apply(null,[1,9,3])"), "15");
    assert_eq!(run("return Object.prototype.toString.call([])+Object.prototype.toString.call(null)"), "[object Array][object Null]");
}

#[test]
fn lists_work() {
    check(&[
        ("[3,1,10,2].sort()", "1,10,2,3"), ("[3,1,10,2].sort(function(a,b){return b-a})", "10,3,2,1"), ("[1,2,3,4].slice(-3,-1)", "2,3"),
        ("[1,[2,[3]]].concat(4,[5])+''", "1,2,3,4,5"), ("[1,2,3].indexOf(3)", "2"), ("[1,,3].length", "3"), ("[1,2].join()", "1,2"), ("[null,1,undefined].join('-')", "-1-"),
        ("[1,2,3].map(function(n){return n*2}).filter(function(n){return n>2}).reduce(function(a,b){return a+b})", "10"),
        ("[1,2,3].some(function(n){return n>2})+''+[1,2].every(function(n){return n>1})", "truefalse"), ("Array(3).join('x')", "xx"), ("[1,2,3].reverse()", "3,2,1"),
        ("new Array(5,6)", "5,6"), ("[5,6,7].forEach(function(){})", "undefined"), ("Array.isArray([])", "true"), ("[0,0,0].fill(7,1)", "0,7,7"), ("[1,2,3].lastIndexOf(9)", "-1"),
    ]);
    assert_eq!(run("var a=[1,2,3,4,5]; var r=a.splice(1,2,'x','y','z'); return a+'|'+r+'|'+a.length"), "1,x,y,z,4,5|2,3|6");
    assert_eq!(run("var a=[]; a[3]=1; a.length=2; a.unshift(9); return a.length+','+a.shift()+','+a.pop()"), "3,9,undefined");
    assert_eq!(run("var a=[1]; a.push(a,2); var b=[a,a]; return a+'|'+b"), "1,,2|1,,2,1,,2", "a list may contain itself");
}

#[test]
fn text_works() {
    check(&[
        ("'hello'.slice(-3,-1)", "ll"), ("'hello'.substring(3,1)", "el"), ("'hello'.substr(-2)", "lo"), ("'a,b,,c'.split(',').length", "4"), ("'abc'.split('')", "a,b,c"),
        ("'a1b22c'.split(/\\d+/)", "a,b,c"), ("'a1b'.split(/(\\d)/)", "a,1,b"), ("'abcabc'.lastIndexOf('b')", "4"), ("'abc'.charCodeAt(1)", "98"), ("'abc'.charCodeAt(9)", "NaN"),
        ("String.fromCharCode(72,105)", "Hi"), ("'aXbX'.replace('X','-')", "a-bX"), ("'aXbX'.replace(/x/gi,'-')", "a-b-"), ("'john smith'.replace(/(\\w+) (\\w+)/,'$2 $1 $$ $&')", "smith john $ john smith"),
        ("'abc'.replace(/b/,function(m,i){return m.toUpperCase()+i})", "aB1c"), ("' x '.trim()+'|'", "x|"), ("'aab'.match(/a/g).length", "2"), ("'aab'.match(/x/)", "null"),
        ("/(a)(b)?/.exec('ac')[2]", "undefined"), ("/b/.exec('abc').index", "1"), ("encodeURIComponent('a b&\\u00e9')", "a%20b%26%C3%A9"), ("decodeURIComponent('a%20b%C3%A9')", "a b\u{e9}"),
        ("'abc'.search(/c/)", "2"), ("'%'.concat('a',1)", "%a1"), ("parseInt('12px')+parseInt('0x1f')+parseInt('z',36)", "78"), ("parseFloat('3.5abc')", "3.5"), ("Number('')+Number(' 12 ')", "12"), ("Number('1x')", "NaN"),
    ]);
    assert_eq!(run("var r=/a/g, n=0; while(r.exec('aXaXa')) n++; return n+','+r.lastIndex"), "3,0");
}

#[test]
fn patterns_match_like_a_browser() {
    let find = |pattern: &str, flags: &str, text: &str| {
        let units = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        let text = units(text);
        regex::Regex::new(&units(pattern), flags).unwrap().find(&text, 0)
            .map(|spans| spans.iter().map(|span| span.map_or("-".into(), |(from, to)| String::from_utf16_lossy(&text[from..to]))).collect::<Vec<_>>().join("|"))
    };
    for (pattern, flags, text, expected) in [
        ("a+?b", "", "caaab", Some("aaab")), ("(a|ab)(c|bcd)(d*)", "", "abcd", Some("abcd|a|bcd|")), ("^(?:(\\d+)|x)$", "", "x", Some("x|-")),
        ("(?!foo)...", "", "foobar", Some("oob")), ("(?=b)b", "", "ab", Some("b")), ("(.)\\1", "", "abccd", Some("cc|c")), ("[^a-c]+", "", "abcxyz", Some("xyz")),
        ("\\bcat\\b", "", "a cat!", Some("cat")), ("^b", "m", "a\nb", Some("b")), ("^b", "", "a\nb", None), ("A{2,3}", "i", "aaaa", Some("aaa")), ("x{a}", "", "x{a}", Some("x{a}")),
        ("(a*)*b", "", "aaab", Some("aaab|aaa")), ("(?:a*)*$", "", "aab", Some("")), ("[\\w-]+", "", "+a-b_c", Some("a-b_c")), ("\\u0041\\x42", "", "AB", Some("AB")), ("(z)((a+)?(b+)?(c))*", "", "zaacbbbcac", Some("zaacbbbcac|z|ac|a|-|c")),
    ] {
        assert_eq!(find(pattern, flags, text).as_deref(), expected, "/{pattern}/{flags} on {text}");
    }
    let started = Instant::now();
    assert_eq!(find("(a+)+$", "", &format!("{}!", "a".repeat(60))), None);
    assert!(started.elapsed() < Duration::from_secs(5), "endless work is given up");
}

#[test]
fn dates_are_read_the_way_browsers_do() {
    check(&[
        ("Date.UTC(2024,1,29)", "1709164800000"), ("new Date(0).toISOString()", "1970-01-01T00:00:00.000Z"), ("Date.parse('2024-02-29T12:30:15.250Z')", "1709209815250"),
        ("Date.parse('1969-12-31T17:46:45.000-06:15')", "105000"), ("Date.parse('Thu, 01 Jan 1970 00:00:10 GMT')", "10000"), ("Date.parse('December 31 1969 19:33:30 EST')", "2010000"),
        ("Date.parse('nonsense')", "NaN"), ("new Date(2024,0,31).getMonth()", "0"), ("new Date(-1).getUTCFullYear()", "1969"),
    ]);
}

#[test]
fn a_script_can_reach_nothing() {
    for name in ["require", "process", "Deno", "fetch", "WebSocket", "importScripts", "eval", "WebAssembly"] {
        assert_eq!(run(&format!("return typeof {name}")), "undefined", "{name}");
    }
    assert_eq!(run("return document.cookie+document.body.x.y().z"), "", "a page is only pretended");
    assert!(run("return Function('return 1')()").contains("not supported"));
}

#[test]
fn a_script_that_goes_wrong_is_stopped() {
    assert!(run("function f(){ return f() } return f()").contains("too many calls"));
    assert!(run("var a=[]; for(;;) a.push({})").contains("too much memory"));
    assert!(run("var a='x'; for(;;) a+=a").contains("too much memory"));
    assert!(run("return (").contains("unreadable"));
    for (nested, ends) in [("(", ")"), ("!", ""), ("[", "]"), ("{", "}"), ("if(1)", ""), ("a+", ""), ("a.b(", ")")] {
        let code = format!("var a; {}1{}", nested.repeat(200_000), ends.repeat(200_000));
        let result = run(&code);
        assert!(["unreadable", "could not be read", "too deeply"].iter().any(|why| result.contains(why)), "{nested}: {result}");
    }
    let long = "ab".repeat(100_000);
    assert_eq!(run(&format!("return /^(?:ab|c)*$/.test('{long}')")), "false", "given up");
    assert_eq!(run("return /^(?:ab|c)*$/.test('ababcab')"), "true");
    assert!(run("var o={toString:function(){return ''+o}}; return ''+o").contains("too many calls"));
    assert!(unlock(|| Ok(source("var x = {")), "abc").is_err());
    assert!(unlock(|| Ok(source("var _yt_player = {};")), "abc").unwrap_err().to_string().contains("did not unlock"));
    assert!(unlock(|| Ok(source("")), "../x").unwrap_err().to_string().contains("unreadable address"));
}

#[test]
fn a_puzzle_is_unlocked_by_what_the_class_does() {
    let script = "var _yt_player={};(function(g){ g.a=function(){}; g.b=function(){ throw 1 }; g.b.prototype.get=g.b.prototype.set=g.a;
        g.c=function(url,on){ this.n=on&&/[?&]n=([^&]*)/.exec(url)[1] }; g.c.prototype.set=function(k,v){ this[k]=v };
        g.c.prototype.get=function(k){ return k=='n'?this.alr+this.n.split('').reverse().join(''):null } })(_yt_player);";
    assert_eq!(unlock(move || Ok(source(script)), "abc-1").unwrap(), "yes1-cba");
    assert_eq!(timestamp(&mut source("x={signatureTimestamp:20802,y")), Some(20802));
    assert_eq!(timestamp(&mut source("nothing")), None);
}

#[test]
fn a_long_script_is_read_in_pieces() {
    // Every statement is as long as the last few pieces' worth of text, or tiny.
    let filler = |index: usize| format!("g.f{index}=function(a){{return \"{}\"+a}};g.n+=g.f{index}('x').length;", "}".repeat(index * 7919 % 150_000));
    let body: String = (0..40).map(filler).collect();
    let expected: usize = (0..40).map(|index| index * 7919 % 150_000 + 1).sum();
    let script = format!("var out={{n:0}};(function(g){{var k='\u{e9}';{body}nowhere();g.last=k+late();function late(){{return g.n}}}})(out);");
    assert!(script.len() > WHOLE as usize);
    let mut vm = Vm::new(source(script));
    vm.run().unwrap();
    let mut read = |name: &str| { let out = vm.atoms.intern_str("out"); let name = vm.atoms.intern_str(name); let out = vm.own(vm.global, Key::Name(out)).unwrap(); let value = vm.get(&out, Key::Name(name)).unwrap_or(Value::Null); vm.text_of(&value).map(|text| String::from_utf16_lossy(&text)).unwrap_or_default() };
    assert_eq!(read("n"), expected.to_string());
    assert_eq!(read("last"), format!("\u{e9}{expected}"));
    assert_eq!(vm.skipped.len(), 1, "a statement that fails is skipped");
}
