//! A node-free reader for the Core marker exports (council p20, noevia#2836): the planning decision of
//! 2026-11-14 22:18Z is that the Rust assembler starts no node child. [`core_marker`]'s `node:vm` evaluation
//! is replaced by reading the module's tokens (the crate's Core tokenizer, [`crate::core_requires`]).
//!
//! The reader is stricter than the shell, never looser: for every module its verdict is the shell's verdict or
//! `invalid` (a refusal with a reason). It decides only these shapes and refuses the rest:
//! - the export: `module.exports = { … }` (shorthand `NAME`, `NAME: <value>`, `'NAME': <value>`, methods),
//!   `module.exports.NAME = <value>`, `module.exports['NAME'] = <value>` and `exports.NAME = <value>` while
//!   `exports` is still `module.exports`; later statements win, as they do when node runs them;
//! - the value: a string literal, a template without substitutions, or a top-level `const`/`let`/`var`
//!   declared earlier with such a literal (a computed value such as `'a' + 'b'` is refused: the accepted
//!   tightening);
//! - the code that runs while the module loads, which must be unable to throw in the shell's vm: `'use
//!   strict'`, function and class declarations (no `static` members), declarations whose initialisers use only
//!   literals, operators, earlier bindings, `require(…)` results (the shell stubs them), function and arrow
//!   expressions (not called), object and array literals, and a short list of built-ins (`Object.freeze`,
//!   `new Set([…])`, …), and the export statements above.
//!
//! Anything else at load time (a call of a local function, `process`, an assignment, `if`, a spread or
//! computed key or `__proto__` in the export object, `Object.assign(module.exports, …)`, a shadowed
//! `module`/`exports`/`require`) is a refusal, so the shell's `T`/`N` answers can never come out as a version.
//! Named difference: syntax the tokenizer accepts but node rejects (for example a stray keyword inside a
//! function body the reader skips, a legacy octal number such as `010` in a strict file, a BigInt or Symbol
//! conversion, two statements on one line without `;`, or `<!--` comments) is read by its tokens; Core's own
//! CI loads every module, so such a module cannot reach a release. Legacy octal escapes in a strict-mode
//! file, a `#!` line, and lone CR/U+2028/U+2029 line terminators are refused outright.

use crate::core_marker::{decide, Eval, Spec};
use crate::core_requires::{tokens, Tok};
use std::collections::HashMap;
use std::path::Path;

/// The reader's answer for one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read {
    /// What the shell's evaluation would have given (`Undefined`, `NotString` or `Str`).
    Decided(Eval),
    /// The reader cannot decide; the assembler refuses with this reason.
    Refused(String),
}

/// A verdict word and, for a refusal by the reader, its reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub word: &'static str,
    pub reason: Option<String>,
}

/// The static replacement of [`core_marker::version`](crate::core_marker::version).
pub fn version(spec: &Spec, file: &Path) -> Verdict {
    if !file.is_file() {
        return Verdict { word: "none", reason: None };
    }
    let Ok(bytes) = std::fs::read(file) else {
        return Verdict { word: "invalid", reason: Some(format!("{}: unreadable", spec.file)) };
    };
    version_of(spec, &bytes)
}

/// [`version`] over a file's bytes.
pub fn version_of(spec: &Spec, bytes: &[u8]) -> Verdict {
    let src = String::from_utf8_lossy(bytes);
    match read(&src, spec.export) {
        Read::Decided(eval) => Verdict { word: decide(spec, &src, &eval), reason: None },
        Read::Refused(why) => Verdict {
            word: "invalid",
            reason: Some(format!(
                "{}: the static reader cannot decide {} ({why}); write it as `const {} = '<marker>';` and `module.exports = {{ {}, … }};`",
                spec.file, spec.export, spec.export, spec.export
            )),
        },
    }
}

/// The verdict for the spec's file in an assembled tree.
pub fn tree_version(spec: &Spec, tree: &Path) -> Verdict {
    version(spec, &tree.join(spec.file))
}

/// Reads export `name` of the module source `src`.
pub fn read(src: &str, name: &str) -> Read {
    let mut s: Vec<u16> = src.encode_utf16().collect();
    if s.first() == Some(&0xfeff) {
        s.remove(0);
    }
    // The shell runs the source inside a function body: a `#!` line is a syntax error there. A lone CR, LS
    // or PS ends a line comment in JavaScript but not in the tokenizer, so they are refused outright.
    if s.first() == Some(&u16::from(b'#')) {
        return Read::Refused("a #! line (a syntax error inside the shell's function wrapper)".into());
    }
    let lone_cr = s.windows(2).any(|p| p.first() == Some(&0x0d) && p.get(1) != Some(&0x0a)) || s.last() == Some(&0x0d);
    if lone_cr || s.iter().any(|&c| c == 0x2028 || c == 0x2029) {
        return Read::Refused("a lone CR, U+2028 or U+2029 line terminator".into());
    }
    if src.contains("use strict") && legacy_octal(src) {
        return Read::Refused("a legacy octal escape in a strict-mode file".into());
    }
    let Ok(toks) = tokens(s) else {
        return Read::Refused("unterminated comment, string, template or regex".into());
    };
    let mut p = Parser { t: &toks, i: 0, dead: 0, binds: HashMap::new(), exports: Exports::fresh(), aliased: true, depth: 0, prologue: true };
    match p.program() {
        Err(why) => Read::Refused(why),
        Ok(()) => p.exports.value(name),
    }
}

/// `\1`..`\9` or `\0` followed by a digit anywhere: a legacy octal (or `\8`/`\9`) escape, a syntax error in
/// strict code. Comments and regexes are included, which only refuses more.
fn legacy_octal(src: &str) -> bool {
    let b = src.as_bytes();
    let mut run = 0usize;
    for (k, &c) in b.iter().enumerate() {
        if c == b'\\' {
            run += 1;
            continue;
        }
        let escaped = run % 2 == 1;
        run = 0;
        if escaped
            && (matches!(c, b'1'..=b'9') || (c == b'0' && b.get(k + 1).is_some_and(u8::is_ascii_digit)))
        {
            return true;
        }
    }
    false
}

/// Whether a value may be the require stub (whose conversion to a primitive throws).
fn may_be_stub(k: &K) -> bool {
    matches!(k, K::Stub | K::Unknown)
}

/// What a value is known to be.
#[derive(Clone, Debug, PartialEq, Eq)]
enum K {
    /// A string whose value is known.
    Str(Vec<u16>),
    /// A string whose value is not known (a template with substitutions, `String(…)`, a `+` of strings).
    SomeStr,
    /// Not a string and not nullish (number, boolean, object, function, regex, class).
    Thing,
    /// An array literal (not a string, not nullish; the one iterable `new Set(…)` is given).
    Array,
    /// `null` or `undefined`.
    Nullish,
    /// The shell's require stub (or anything reached from it): never throws.
    Stub,
    /// A built-in global or one of its members, by dotted name.
    Global(String),
    /// Nothing is known (it may be anything, including nullish).
    Unknown,
}

/// A top-level binding.
#[derive(Clone, Debug)]
struct Bind {
    kind: K,
}

/// One export property as the reader knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Prop {
    Value(K),
    /// A getter or anything whose read cannot be known.
    Opaque,
}

#[derive(Clone, Debug)]
struct Exports {
    props: HashMap<Vec<u16>, Prop>,
    /// A spread, computed key or `__proto__` may have supplied names not listed.
    tainted: bool,
}

impl Exports {
    fn fresh() -> Exports {
        Exports { props: HashMap::new(), tainted: false }
    }

    fn value(&self, name: &str) -> Read {
        let key: Vec<u16> = name.encode_utf16().collect();
        match self.props.get(&key) {
            None if self.tainted => Read::Refused("a spread, computed key or __proto__ in module.exports".into()),
            None => Read::Decided(Eval::Undefined),
            Some(Prop::Opaque) => Read::Refused("a getter or computed property".into()),
            Some(Prop::Value(k)) => match k {
                K::Str(v) => Read::Decided(Eval::Str(String::from_utf16_lossy(v))),
                K::Nullish => Read::Refused("a nullish value".into()),
                K::Thing | K::Array | K::Global(_) => Read::Decided(Eval::NotString),
                K::SomeStr => Read::Refused("a computed string".into()),
                K::Stub | K::Unknown => Read::Refused("a value only known at run time".into()),
            },
        }
    }
}

/// Built-ins the shell's empty vm context has, as identifiers the reader lets load-time code name.
const GLOBALS: &[&str] = &[
    "Object", "Array", "Set", "Map", "WeakMap", "WeakSet", "Symbol", "Number", "String", "Boolean", "Math",
    "Error", "TypeError", "RangeError", "Promise", "JSON", "Date", "RegExp", "Infinity", "NaN",
];

/// Built-in calls (or `new`) that cannot throw for the arguments the reader allows, and what they give.
fn builtin_call(name: &str, args: &[K], is_new: bool) -> Option<K> {
    let plain = |a: &K| !matches!(a, K::Nullish | K::Unknown);
    // Converted to a string or number by the call: the require stub's conversion throws.
    let primitive = |a: &K| !may_be_stub(a);
    match name {
        "Object.freeze" if !is_new && args.iter().all(plain) => Some(args.first().cloned().unwrap_or(K::Nullish)),
        // `Object.assign`, `values` and `entries` run the sources' getters, so only `keys` is listed.
        "Object.keys" if !is_new && args.len() == 1 && args.iter().all(plain) => Some(K::Array),
        "Error" | "TypeError" | "RangeError" if args.iter().all(primitive) => Some(K::Thing),
        "Symbol" if !is_new && args.iter().all(primitive) => Some(K::Thing),
        "String" if !is_new && args.iter().all(|a| matches!(a, K::Str(_) | K::SomeStr)) => Some(K::SomeStr),
        // `new Set()` / `new Set([…])`: an array literal is the only iterable the reader admits (any values
        // are set members). The maps and weak sets need entries or objects, so only the empty form.
        "Set" if is_new && args.len() <= 1 && args.iter().all(|a| *a == K::Array) => Some(K::Thing),
        "Map" | "WeakMap" | "WeakSet" if is_new && args.is_empty() => Some(K::Thing),
        "Math.min" | "Math.max" | "Math.floor" | "Math.ceil" | "Math.round" | "Math.abs"
            if !is_new && args.iter().all(primitive) =>
        {
            Some(K::Thing)
        }
        _ => None,
    }
}

struct Parser<'a> {
    t: &'a [Tok],
    i: usize,
    /// Above zero inside code that does not run at load (arrow expression bodies): grammar only, no checks.
    dead: u32,
    binds: HashMap<Vec<u16>, Bind>,
    exports: Exports,
    /// `exports` is still the object `module.exports` points at.
    aliased: bool,
    /// Expression nesting: past [`MAX_DEPTH`] the reader refuses rather than recurse further.
    depth: u32,
    /// Still in the directive prologue (only `'use strict'`-style strings so far).
    prologue: bool,
}

/// Deeper expression nesting than any Core module has; a refusal, not a stack overflow.
const MAX_DEPTH: u32 = 200;

type R<T> = Result<T, String>;

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

impl<'a> Parser<'a> {
    fn peek(&self, k: usize) -> Option<&'a Tok> {
        self.t.get(self.i + k)
    }

    fn is_p(&self, k: usize, c: u8) -> bool {
        self.peek(k) == Some(&Tok::P(u16::from(c)))
    }

    fn is_id(&self, k: usize, s: &str) -> bool {
        matches!(self.peek(k), Some(Tok::Id(v)) if *v == w(s))
    }

    fn at(&self) -> String {
        format!("token {}", self.i)
    }

    /// The punctuator starting here (the tokenizer gives one code unit each), longest known first.
    fn op(&self) -> Option<&'static str> {
        const OPS: &[&str] = &[
            ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=", "<=",
            ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "**", "<<",
            ">>", "=", "+", "-", "*", "/", "%", "<", ">", "!", "~", "&", "|", "^", "?", ":", ",", ".", ";",
        ];
        OPS.iter().copied().find(|o| {
            o.bytes()
                .enumerate()
                .all(|(k, b)| self.is_p(k, b))
                // `?.` followed by a digit is a conditional, not optional chaining.
                && !(*o == "?." && matches!(self.peek(2), Some(Tok::N)))
        })
    }

    fn eat_op(&mut self, o: &str) -> bool {
        if self.op() == Some(o) {
            self.i += o.len();
            true
        } else {
            false
        }
    }

    fn expect_p(&mut self, c: u8) -> R<()> {
        if self.is_p(0, c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("expected '{}' at {}", c as char, self.at()))
        }
    }

    /// Skips a balanced `(…)`, `[…]` or `{…}` starting here.
    fn skip_group(&mut self) -> R<()> {
        let mut depth = 0i64;
        loop {
            let Some(t) = self.peek(0) else {
                return Err("unbalanced brackets".into());
            };
            self.i += 1;
            if let Tok::P(c) = t {
                match u8::try_from(*c).unwrap_or(0) {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(());
                        }
                        if depth < 0 {
                            return Err("unbalanced brackets".into());
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn refuse<T>(&self, what: &str) -> R<T> {
        Err(format!("{what} at {}", self.at()))
    }

    // ---- statements ----

    fn program(&mut self) -> R<()> {
        while self.i < self.t.len() {
            self.statement()?;
        }
        Ok(())
    }

    fn end_statement(&mut self) {
        if self.is_p(0, b';') {
            self.i += 1;
        }
    }

    fn statement(&mut self) -> R<()> {
        if self.is_p(0, b';') {
            self.i += 1;
            return Ok(());
        }
        // A directive only in the prologue (elsewhere a string can be a tagged template's tail).
        if self.prologue && matches!(self.peek(0), Some(Tok::S(v)) if *v == w("use strict")) {
            self.i += 1;
            self.end_statement();
            return Ok(());
        }
        self.prologue = false;
        if self.is_id(0, "function") || (self.is_id(0, "async") && self.is_id(1, "function")) {
            let name = self.function()?;
            let Some(name) = name else {
                return self.refuse("a function statement without a name");
            };
            self.bind(name, K::Thing)?;
            return Ok(());
        }
        if self.is_id(0, "class") {
            let name = self.class()?;
            let Some(name) = name else {
                return self.refuse("a class statement without a name");
            };
            self.bind(name, K::Thing)?;
            return Ok(());
        }
        if self.is_id(0, "const") || self.is_id(0, "let") || self.is_id(0, "var") {
            let is_const = self.is_id(0, "const");
            self.i += 1;
            return self.declarations(is_const);
        }
        if self.is_id(0, "module") && self.is_p(1, b'.') && self.is_id(2, "exports") {
            return self.module_exports();
        }
        if self.is_id(0, "exports") && !self.binds.contains_key(&w("exports")) {
            return self.exports_dot();
        }
        self.refuse("a load-time statement the reader does not decide")
    }

    fn bind(&mut self, name: Vec<u16>, kind: K) -> R<()> {
        if name == w("module") || name == w("exports") || name == w("require") {
            return self.refuse("a top-level binding shadows module, exports or require");
        }
        let text = String::from_utf16_lossy(&name);
        if text == "undefined" || GLOBALS.contains(&text.as_str()) {
            // Earlier load-time code read it as the built-in (a hoisted function or a TDZ differs).
            return self.refuse("a top-level binding shadows a built-in");
        }
        if self.binds.insert(name, Bind { kind }).is_some() {
            return self.refuse("a duplicate top-level binding");
        }
        Ok(())
    }

    fn ident(&mut self) -> R<Vec<u16>> {
        match self.peek(0) {
            Some(Tok::Id(v)) => {
                self.i += 1;
                Ok(v.clone())
            }
            _ => self.refuse("expected a name"),
        }
    }

    fn declarations(&mut self, is_const: bool) -> R<()> {
        loop {
            if self.is_p(0, b'{') {
                // `{ a, b: c } = <stub>`: names only, every value is the stub.
                let names = self.object_pattern()?;
                if !self.eat_op("=") {
                    return self.refuse("a destructuring without an initialiser");
                }
                let k = self.assign()?;
                if k != K::Stub {
                    return self.refuse("a destructuring of something other than a require result");
                }
                for n in names {
                    self.bind(n, K::Stub)?;
                }
            } else {
                let name = self.ident()?;
                let k = if self.eat_op("=") {
                    self.assign()?
                } else if is_const {
                    return self.refuse("a const without an initialiser");
                } else {
                    K::Nullish
                };
                self.bind(name, k)?;
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.end_statement();
        Ok(())
    }

    /// `{ a, b: c, d = …? }`: shorthand and renamed names only (defaults and nesting are refused).
    fn object_pattern(&mut self) -> R<Vec<Vec<u16>>> {
        self.expect_p(b'{')?;
        let mut out = Vec::new();
        while !self.is_p(0, b'}') {
            let key = self.ident()?;
            if self.eat_op(":") {
                out.push(self.ident()?);
            } else {
                out.push(key);
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_p(b'}')?;
        Ok(out)
    }

    /// `module.exports …` at the top level.
    fn module_exports(&mut self) -> R<()> {
        self.i += 3;
        if self.eat_op("=") {
            if !self.is_p(0, b'{') {
                return self.refuse("module.exports assigned something other than an object literal");
            }
            let (props, tainted) = self.object_literal()?;
            self.exports = Exports { props, tainted };
            self.aliased = false;
            self.end_statement();
            return Ok(());
        }
        let key = self.member_key()?;
        self.assign_export(key)
    }

    /// `exports.NAME = …` at the top level.
    fn exports_dot(&mut self) -> R<()> {
        self.i += 1;
        let key = self.member_key()?;
        if !self.aliased {
            // `exports` is the old object once module.exports was replaced: the write does not reach it.
            if !self.eat_op("=") {
                return self.refuse("an exports use other than an assignment");
            }
            self.assign()?;
            self.end_statement();
            return Ok(());
        }
        self.assign_export(key)
    }

    /// `.NAME` or `['NAME']` after `module.exports` / `exports`.
    fn member_key(&mut self) -> R<Vec<u16>> {
        if self.eat_op(".") {
            return self.ident();
        }
        if self.is_p(0, b'[') {
            if let (Some(Tok::S(v)), true) = (self.peek(1), self.is_p(2, b']')) {
                let v = v.clone();
                self.i += 3;
                return Ok(v);
            }
        }
        self.refuse("a module.exports use other than a property assignment")
    }

    fn assign_export(&mut self, key: Vec<u16>) -> R<()> {
        if !self.eat_op("=") {
            return self.refuse("a module.exports use other than a property assignment");
        }
        let k = self.assign()?;
        // Writing over an accessor (or a setter the prototype may hold) runs or drops the write.
        if self.exports.tainted || self.exports.props.get(&key) == Some(&Prop::Opaque) {
            return self.refuse("an export written over an accessor, spread or __proto__");
        }
        if key == w("__proto__") {
            self.exports.tainted = true;
        } else {
            self.exports.props.insert(key, Prop::Value(k));
        }
        self.end_statement();
        Ok(())
    }

    // ---- functions and classes (bodies are not run at load) ----

    /// `[async] function [*] [name] (…) {…}`; returns the name.
    fn function(&mut self) -> R<Option<Vec<u16>>> {
        if self.is_id(0, "async") {
            self.i += 1;
        }
        self.i += 1; // function
        if self.is_p(0, b'*') {
            self.i += 1;
        }
        let name = match self.peek(0) {
            Some(Tok::Id(v)) => {
                self.i += 1;
                Some(v.clone())
            }
            _ => None,
        };
        if !self.is_p(0, b'(') {
            return self.refuse("a function without parameters");
        }
        self.skip_group()?;
        if !self.is_p(0, b'{') {
            return self.refuse("a function without a body");
        }
        self.skip_group()?;
        Ok(name)
    }

    /// `class [name] [extends <expr>] {…}`; a `static` member (run at load) is refused.
    fn class(&mut self) -> R<Option<Vec<u16>>> {
        self.i += 1;
        let name = match self.peek(0) {
            Some(Tok::Id(v)) if *v != w("extends") => {
                self.i += 1;
                Some(v.clone())
            }
            _ => None,
        };
        if self.is_id(0, "extends") {
            self.i += 1;
            let k = self.unary()?;
            let constructor = match &k {
                K::Stub => true,
                K::Global(g) => ["Object", "Array", "Set", "Map", "Error", "TypeError", "RangeError"].contains(&g.as_str()),
                _ => false,
            };
            if !constructor && self.dead == 0 {
                return self.refuse("a class extending a value not known to be a constructor");
            }
        }
        if !self.is_p(0, b'{') {
            return self.refuse("a class without a body");
        }
        let start = self.i;
        self.skip_group()?;
        let body = self.t.get(start..self.i).unwrap_or_default();
        // Static members and computed member keys run while the class is defined.
        if self.dead == 0 && body.iter().any(|t| *t == Tok::Id(w("static")) || *t == Tok::P(u16::from(b'['))) {
            return self.refuse("a static or computed class member");
        }
        Ok(name)
    }

    /// An arrow function starting here, if there is one: skipped (its body does not run at load).
    fn try_arrow(&mut self) -> R<bool> {
        let start = self.i;
        if self.is_id(0, "async") && !self.is_p(1, b'(') && !matches!(self.peek(1), Some(Tok::Id(_))) {
            return Ok(false);
        }
        if self.is_id(0, "async") {
            self.i += 1;
        }
        let params = match self.peek(0) {
            Some(Tok::Id(_)) => {
                self.i += 1;
                true
            }
            Some(Tok::P(c)) if *c == u16::from(b'(') => {
                self.skip_group()?;
                true
            }
            _ => false,
        };
        if !params || self.op() != Some("=>") {
            self.i = start;
            return Ok(false);
        }
        self.i += 2;
        if self.is_p(0, b'{') {
            self.skip_group()?;
        } else {
            self.dead += 1;
            let r = self.assign();
            self.dead -= 1;
            r?;
        }
        Ok(true)
    }

    // ---- expressions ----

    fn assign(&mut self) -> R<K> {
        self.nested(Self::assign_inner)
    }

    /// Runs one nesting level of the expression reader under [`MAX_DEPTH`].
    fn nested(&mut self, f: fn(&mut Self) -> R<K>) -> R<K> {
        if self.depth >= MAX_DEPTH {
            return self.refuse("expressions nested too deeply");
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    fn assign_inner(&mut self) -> R<K> {
        if self.try_arrow()? {
            return Ok(K::Thing);
        }
        let k = self.conditional()?;
        const ASSIGN: &[&str] =
            &["=", "+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "|=", "^=", "&&=", "||=", "??="];
        if let Some(o) = self.op().filter(|o| ASSIGN.contains(o)) {
            if self.dead == 0 {
                return self.refuse("an assignment at load time");
            }
            self.i += o.len();
            self.assign()?;
        }
        Ok(k)
    }

    fn conditional(&mut self) -> R<K> {
        let k = self.binary()?;
        if self.op() == Some("?") {
            self.i += 1;
            let a = self.assign()?;
            if !self.eat_op(":") {
                return self.refuse("a conditional without ':'");
            }
            let b = self.assign()?;
            return Ok(if a == b { a } else { K::Unknown });
        }
        Ok(k)
    }

    fn binary(&mut self) -> R<K> {
        const BIN: &[&str] = &[
            "===", "!==", "==", "!=", "<=", ">=", "&&", "||", "??", "**", "<<", ">>>", ">>", "+", "-", "*", "/",
            "%", "<", ">", "&", "|", "^",
        ];
        let mut k = self.unary()?;
        loop {
            if let Some(o) = self.op().filter(|o| BIN.contains(o)) {
                self.i += o.len();
                let r = self.unary()?;
                // Every operator but the strict comparisons and the logical ones converts its operands;
                // converting the require stub (or what may be it) throws in the shell's vm.
                let converts = !matches!(o, "===" | "!==" | "&&" | "||" | "??");
                if self.dead == 0 && converts && (may_be_stub(&k) || may_be_stub(&r)) {
                    return self.refuse("an operator converting a value that may be the require stub");
                }
                k = match o {
                    "+" => match (&k, &r) {
                        (K::Str(_) | K::SomeStr, _) | (_, K::Str(_) | K::SomeStr) => K::SomeStr,
                        _ => K::Unknown,
                    },
                    "&&" | "||" | "??" => K::Unknown,
                    _ => K::Thing,
                };
                continue;
            }
            if self.is_id(0, "in") || self.is_id(0, "instanceof") {
                if self.dead == 0 {
                    return self.refuse("'in' or 'instanceof' at load time");
                }
                self.i += 1;
                self.unary()?;
                continue;
            }
            return Ok(k);
        }
    }

    fn unary(&mut self) -> R<K> {
        self.nested(Self::unary_inner)
    }

    fn unary_inner(&mut self) -> R<K> {
        if let Some(o) = self.op().filter(|o| ["!", "~", "+", "-"].contains(o)) {
            self.i += o.len();
            let k = self.unary()?;
            if self.dead == 0 && o != "!" && may_be_stub(&k) {
                return self.refuse("an operator converting a value that may be the require stub");
            }
            return Ok(K::Thing);
        }
        if self.is_id(0, "typeof") {
            self.i += 1;
            self.unary()?;
            return Ok(K::SomeStr);
        }
        if self.is_id(0, "void") {
            self.i += 1;
            self.unary()?;
            return Ok(K::Nullish);
        }
        if self.op().is_some_and(|o| o == "++" || o == "--")
            || self.is_id(0, "delete")
            || self.is_id(0, "await")
            || self.is_id(0, "yield")
        {
            if self.dead == 0 {
                return self.refuse("an update, delete, await or yield at load time");
            }
            self.i += if self.op().is_some_and(|o| o == "++" || o == "--") { 2 } else { 1 };
            self.unary()?;
            return Ok(K::Unknown);
        }
        self.postfix()
    }

    fn args(&mut self) -> R<Vec<K>> {
        self.expect_p(b'(')?;
        let mut out = Vec::new();
        while !self.is_p(0, b')') {
            if self.op() == Some("...") {
                if self.dead == 0 {
                    return self.refuse("a spread argument at load time");
                }
                self.i += 3;
            }
            out.push(self.assign()?);
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_p(b')')?;
        Ok(out)
    }

    fn postfix(&mut self) -> R<K> {
        let mut is_new = false;
        if self.is_id(0, "new") {
            self.i += 1;
            is_new = true;
        }
        let mut k = self.primary()?;
        if is_new {
            // `new X` / `new X.y(…)`: the member chain, then the arguments.
            while self.op() == Some(".") {
                self.i += 1;
                let m = self.ident()?;
                k = self.member(k, &m)?;
            }
            let args = if self.is_p(0, b'(') { self.args()? } else { Vec::new() };
            k = self.call(k, &args, true)?;
        }
        loop {
            match self.op() {
                Some(".") | Some("?.") => {
                    let o = self.op().unwrap_or(".");
                    self.i += o.len();
                    if o == "?." && self.is_p(0, b'(') {
                        let args = self.args()?;
                        k = self.call(k, &args, false)?;
                        continue;
                    }
                    if o == "?." && self.is_p(0, b'[') {
                        k = self.computed(k)?;
                        continue;
                    }
                    let m = self.ident()?;
                    k = self.member(k, &m)?;
                }
                _ if self.is_p(0, b'[') => k = self.computed(k)?,
                _ if self.is_p(0, b'(') => {
                    let args = self.args()?;
                    k = self.call(k, &args, false)?;
                }
                _ if matches!(self.peek(0), Some(Tok::T)) => {
                    // A tagged template, or a template with several substitutions (the tokenizer gives each
                    // `${…}` as a group, so they read as calls): refused at load time.
                    if self.dead == 0 {
                        return self.refuse("a tagged template or several substitutions at load time");
                    }
                    self.i += 1;
                    k = K::SomeStr;
                }
                _ => return Ok(k),
            }
        }
    }

    fn computed(&mut self, k: K) -> R<K> {
        self.expect_p(b'[')?;
        let key = self.assign()?;
        if self.dead == 0 && may_be_stub(&key) {
            return self.refuse("a computed member key that may be the require stub");
        }
        self.expect_p(b']')?;
        self.member(k, &w("[]"))
    }

    fn member(&self, k: K, m: &[u16]) -> R<K> {
        if self.dead > 0 {
            return Ok(K::Unknown);
        }
        Ok(match k {
            K::Stub => K::Stub,
            // One level only (`Object.freeze`): a member of a member may read a property of `undefined`.
            K::Global(g) if !g.contains('.') && m != w("[]").as_slice() => {
                K::Global(format!("{g}.{}", String::from_utf16_lossy(m)))
            }
            K::Global(_) => return self.refuse("a nested or computed member of a built-in"),
            K::Str(_) | K::SomeStr | K::Thing | K::Array => K::Unknown,
            K::Nullish | K::Unknown => return self.refuse("a property read of a value that may be nullish"),
        })
    }

    fn call(&self, k: K, args: &[K], is_new: bool) -> R<K> {
        if self.dead > 0 {
            return Ok(K::Unknown);
        }
        match k {
            K::Stub => Ok(K::Stub),
            K::Global(g) => match builtin_call(&g, args, is_new) {
                Some(r) => Ok(r),
                None => self.refuse(&format!("a call of {g} at load time")),
            },
            _ => self.refuse("a call at load time of something other than require or a listed built-in"),
        }
    }

    fn primary(&mut self) -> R<K> {
        let Some(t) = self.peek(0) else {
            return self.refuse("an expression ended early");
        };
        match t {
            Tok::N => {
                self.i += 1;
                Ok(K::Thing)
            }
            Tok::S(v) => {
                self.i += 1;
                Ok(K::Str(v.clone()))
            }
            Tok::R => {
                self.i += 1;
                Ok(K::Thing)
            }
            Tok::T => self.refuse("a template tail without its head"),
            Tok::P(c) if *c == u16::from(b'(') => {
                self.i += 1;
                let k = self.assign()?;
                let mut k = k;
                while self.eat_op(",") {
                    k = self.assign()?;
                }
                self.expect_p(b')')?;
                if matches!(self.peek(0), Some(Tok::T)) {
                    // `${…}` of a template with substitutions: converting the stub throws.
                    if self.dead == 0 && may_be_stub(&k) {
                        return self.refuse("a template substitution of a value that may be the require stub");
                    }
                    self.i += 1;
                    return Ok(K::SomeStr);
                }
                Ok(k)
            }
            Tok::P(c) if *c == u16::from(b'[') => {
                self.i += 1;
                // Converting an array converts its elements: one that may run code makes the array unknown.
                let mut unsafe_elem = false;
                while !self.is_p(0, b']') {
                    if self.op() == Some("...") {
                        if self.dead == 0 {
                            return self.refuse("a spread in an array at load time");
                        }
                        self.i += 3;
                    }
                    if self.is_p(0, b',') {
                        self.i += 1;
                        continue;
                    }
                    let e = self.assign()?;
                    unsafe_elem |= may_be_stub(&e);
                    if !self.eat_op(",") {
                        break;
                    }
                }
                self.expect_p(b']')?;
                Ok(if unsafe_elem { K::Unknown } else { K::Array })
            }
            Tok::P(c) if *c == u16::from(b'{') => {
                let (props, tainted) = self.object_literal()?;
                // An object whose conversion may run its own code (`toString`, `valueOf`, or a computed key
                // that may be `Symbol.toPrimitive`) is unknown, so no operator converts it.
                // An accessor runs when the object is spread or copied.
                let converts = tainted
                    || props.contains_key(&w("toString"))
                    || props.contains_key(&w("valueOf"))
                    || props.values().any(|p| *p == Prop::Opaque);
                Ok(if converts { K::Unknown } else { K::Thing })
            }
            Tok::P(_) => self.refuse("an unexpected punctuator"),
            Tok::Id(v) => {
                let v = v.clone();
                match String::from_utf16_lossy(&v).as_str() {
                    "function" | "async" if self.is_id(0, "function") || self.is_id(1, "function") => {
                        self.function()?;
                        Ok(K::Thing)
                    }
                    "class" => {
                        self.class()?;
                        Ok(K::Thing)
                    }
                    "true" | "false" => {
                        self.i += 1;
                        Ok(K::Thing)
                    }
                    "null" => {
                        self.i += 1;
                        Ok(K::Nullish)
                    }
                    "require" if !self.binds.contains_key(&v) => {
                        self.i += 1;
                        if self.dead == 0 && !self.is_p(0, b'(') {
                            return self.refuse("require used other than as a call");
                        }
                        Ok(K::Stub)
                    }
                    _ => {
                        self.i += 1;
                        self.reference(&v)
                    }
                }
            }
        }
    }

    fn reference(&self, v: &[u16]) -> R<K> {
        if self.dead > 0 {
            return Ok(K::Unknown);
        }
        if let Some(b) = self.binds.get(v) {
            return Ok(b.kind.clone());
        }
        let name = String::from_utf16_lossy(v);
        if name == "undefined" {
            return Ok(K::Nullish);
        }
        if GLOBALS.contains(&name.as_str()) {
            return Ok(K::Global(name));
        }
        // A name not yet declared: a `const`/`let` later is a TDZ error and `process`, `console`, … do not
        // exist in the shell's vm, so both throw there.
        self.refuse(&format!("'{name}' is not a known binding at load time"))
    }

    /// `{ … }`: the properties whose values are known, and whether a spread, computed key or `__proto__` may
    /// add others.
    fn object_literal(&mut self) -> R<(HashMap<Vec<u16>, Prop>, bool)> {
        self.expect_p(b'{')?;
        let mut props = HashMap::new();
        let mut tainted = false;
        while !self.is_p(0, b'}') {
            if self.op() == Some("...") {
                self.i += 3;
                let k = self.assign()?;
                if self.dead == 0 && matches!(k, K::Unknown) {
                    return self.refuse("a spread of an unknown value");
                }
                // Names the spread brings are not known; earlier names may be overwritten.
                tainted = true;
                props.clear();
            } else if self.is_p(0, b'[') {
                // The key expression runs at load.
                self.i += 1;
                let key = self.assign()?;
                if self.dead == 0 && may_be_stub(&key) {
                    return self.refuse("a computed key that may be the require stub");
                }
                self.expect_p(b']')?;
                if self.eat_op(":") {
                    self.assign()?;
                } else {
                    self.method_rest()?;
                }
                tainted = true;
                props.clear();
            } else {
                // A getter, setter, async or generator method prefix.
                let prefixed = matches!(self.peek(1), Some(Tok::Id(_) | Tok::S(_)) | Some(Tok::N));
                let getter = prefixed && (self.is_id(0, "get") || self.is_id(0, "set"));
                let accessor = getter || (prefixed && self.is_id(0, "async"));
                let star = self.is_p(0, b'*');
                if accessor || star {
                    self.i += 1;
                }
                let named = matches!(self.peek(0), Some(Tok::Id(_)));
                let key = match self.peek(0) {
                    Some(Tok::Id(v)) | Some(Tok::S(v)) => {
                        let v = v.clone();
                        self.i += 1;
                        v
                    }
                    Some(Tok::N) => {
                        self.i += 1;
                        w("#number")
                    }
                    _ => return self.refuse("an object key the reader does not read"),
                };
                let value = if accessor || star || self.is_p(0, b'(') {
                    self.method_rest()?;
                    if getter { Prop::Opaque } else { Prop::Value(K::Thing) }
                } else if self.eat_op(":") {
                    Prop::Value(self.assign()?)
                } else if named {
                    // Shorthand `NAME`: a reference to the binding.
                    Prop::Value(self.reference(&key)?)
                } else {
                    return self.refuse("a quoted or numeric key without a value");
                };
                if key == w("__proto__") {
                    tainted = true;
                    props.clear();
                } else {
                    props.insert(key, value);
                }
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_p(b'}')?;
        Ok((props, tainted))
    }

    /// `(…) {…}` of a method.
    fn method_rest(&mut self) -> R<()> {
        if !self.is_p(0, b'(') {
            return self.refuse("a method without parameters");
        }
        self.skip_group()?;
        if !self.is_p(0, b'{') {
            return self.refuse("a method without a body");
        }
        self.skip_group()
    }
}
