//! Hand-written tokenizer.
//!
//! The meaning of a character sequence depends on where it occurs: `a-1` is one
//! property name after a `;` but three tokens inside an expression, and `10` is
//! a byte inside `[ ]`. The lexer tracks that context itself from the tokens it
//! has produced.

use crate::diag::{Diagnostic, Error, Kind, Span};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_INCLUDE_DEPTH: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Tok {
    V1,
    Plugin,
    MemReserve,
    Bits,
    DeleteNode,
    DeleteProperty,
    OmitIfNoRef,
    Incbin,
    Int(u64),
    Label(String),
    /// `&label` or `&{path}`.
    Ref(String),
    Str(Vec<u8>),
    Byte(u8),
    Name(String),
    Op(&'static str),
    Unknown,
    Eof,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Before `/dts-v1/`.
    Start,
    /// Values and expressions.
    Value,
    /// Where a node or property name may appear.
    Name,
    /// Inside `[ ]`.
    Bytes,
}

struct Source {
    text: Vec<u8>,
    pos: usize,
    line: u32,
    col: u32,
    name: Arc<str>,
    dir: PathBuf,
}

pub(crate) struct Lexer {
    stack: Vec<Source>,
    mode: Mode,
    last: Span,
    include_paths: Vec<PathBuf>,
    /// Every file that was opened, in order.
    pub(crate) files: Vec<PathBuf>,
    pub(crate) diags: Vec<Diagnostic>,
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn is_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b",._+*#?@-".contains(&c)
}

fn is_path(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b",._+*#?@-/".contains(&c)
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn is_blank(c: u8) -> bool {
    is_space(c) && c != b'\n'
}

fn run(text: &[u8], f: impl Fn(u8) -> bool) -> usize {
    text.iter().position(|c| !f(*c)).unwrap_or(text.len())
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Length of the string literal at the start of `t`, with its quotes.
fn string_len(t: &[u8]) -> Option<usize> {
    if t.first() != Some(&b'"') {
        return None;
    }
    let mut i = 1;
    loop {
        match t.get(i)? {
            b'"' => return Some(i + 1),
            b'\\' if *t.get(i + 1)? == b'\n' => return None,
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
}

/// Length of the character literal at the start of `t`, with its quotes.
fn char_len(t: &[u8]) -> Option<usize> {
    let mut best = None;
    let mut i = 1;
    loop {
        match t.get(i) {
            None => return best,
            // An escaped quote may also be a backslash and the closing quote.
            // The longest reading wins.
            Some(b'\'') if t[i - 1] == b'\\' && i > 1 => best = Some(i + 1),
            Some(b'\'') => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
}

const NO_HEX: &str = "\\x used with no following hex digits";

pub(crate) fn unescape(s: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        i += 1;
        if c != b'\\' || i == s.len() {
            out.push(c);
            continue;
        }
        let c = s[i];
        i += 1;
        out.push(match c {
            b'a' => 7,
            b'b' => 8,
            b't' => 9,
            b'n' => 10,
            b'v' => 11,
            b'f' => 12,
            b'r' => 13,
            b'0'..=b'7' => {
                let n = run(&s[i - 1..s.len().min(i + 2)], |c| {
                    (b'0'..=b'7').contains(&c)
                });
                let v = s[i - 1..i - 1 + n]
                    .iter()
                    .fold(0u32, |v, d| v * 8 + u32::from(d - b'0'));
                i += n - 1;
                v as u8
            }
            b'x' => {
                let n = run(&s[i..s.len().min(i + 2)], |c| c.is_ascii_hexdigit());
                if n == 0 {
                    return Err(Error::new(NO_HEX));
                }
                let v = u8::from_str_radix(&text(&s[i..i + n]), 16).unwrap_or(0);
                i += n;
                v
            }
            c => c,
        });
    }
    Ok(out)
}

const KEYWORDS: &[(&[u8], Tok)] = &[
    (b"/dts-v1/", Tok::V1),
    (b"/plugin/", Tok::Plugin),
    (b"/memreserve/", Tok::MemReserve),
    (b"/bits/", Tok::Bits),
    (b"/delete-node/", Tok::DeleteNode),
    (b"/delete-property/", Tok::DeleteProperty),
    (b"/omit-if-no-ref/", Tok::OmitIfNoRef),
    (b"/incbin/", Tok::Incbin),
];

const OPS: &[&str] = &[
    "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "{", "}", "<", ">", "[", "]", "(", ")", ";",
    ":", ",", "=", "/", "&", "|", "^", "~", "!", "+", "-", "*", "%", "?",
];

impl Lexer {
    pub(crate) fn new(name: &str, dir: PathBuf, source: Vec<u8>, include: Vec<PathBuf>) -> Self {
        let name: Arc<str> = name.into();
        Lexer {
            last: Span {
                file: name.clone(),
                line: 1,
                col: 1,
                end_line: 1,
                end_col: 1,
            },
            stack: vec![Source {
                text: source,
                pos: 0,
                line: 1,
                col: 1,
                name,
                dir,
            }],
            mode: Mode::Start,
            include_paths: include,
            files: Vec::new(),
            diags: Vec::new(),
        }
    }

    pub(crate) fn error(&mut self, kind: Kind, span: &Span, message: impl Into<String>) {
        self.diags.push(Diagnostic {
            kind,
            spans: vec![span.clone()],
            message: message.into(),
        });
    }

    /// Location of the most recent token.
    pub(crate) fn last_span(&self) -> Span {
        self.last.clone()
    }

    fn lexical(&mut self, message: impl Into<String>) {
        let at = self.last.clone();
        self.error(Kind::Lexical, &at, message);
    }

    fn rest(&self) -> &[u8] {
        self.stack.last().map_or(&[], |s| &s.text[s.pos..])
    }

    /// Consumes `n` bytes and records them as the current location.
    fn take(&mut self, n: usize) -> Vec<u8> {
        let Some(s) = self.stack.last_mut() else {
            return Vec::new();
        };
        let taken = s.text[s.pos..s.pos + n].to_vec();
        let (line, col) = (s.line, s.col);
        s.pos += n;
        for c in &taken {
            if *c == b'\n' {
                s.line += 1;
                s.col = 1;
            } else {
                s.col += 1;
            }
        }
        self.last = Span {
            file: s.name.clone(),
            line,
            col,
            end_line: s.line,
            end_col: s.col,
        };
        taken
    }

    /// Reads a file named in the source: first next to the including file, then
    /// along the include paths.
    pub(crate) fn open(&mut self, name: &str) -> Result<(PathBuf, Vec<u8>), Error> {
        let mut dirs = Vec::new();
        if !Path::new(name).is_absolute() {
            dirs.extend(self.stack.last().map(|s| s.dir.clone()));
            dirs.extend(self.include_paths.iter().cloned());
        } else {
            dirs.push(PathBuf::new());
        }
        let mut problem = None;
        for d in dirs {
            let path = d.join(name);
            match std::fs::read(&path) {
                Ok(data) => {
                    self.files.push(path.clone());
                    return Ok((path, data));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => problem = problem.or(Some(e)),
                Err(e) => return Err(open_error(name, &e)),
            }
        }
        Err(match problem {
            Some(e) => open_error(name, &e),
            None => Error::new(format!("Couldn't open \"{name}\"")),
        })
    }

    fn include(&mut self, name: &[u8]) -> Result<(), Error> {
        if self.stack.len() >= MAX_INCLUDE_DEPTH {
            return Err(Error::new("Includes nested too deeply"));
        }
        let name = text(name);
        let (path, text) = self.open(&name)?;
        self.stack.push(Source {
            text,
            pos: 0,
            line: 1,
            col: 1,
            name: path.to_string_lossy().into(),
            dir: path.parent().unwrap_or(Path::new("")).to_owned(),
        });
        Ok(())
    }

    /// Length of a `# <line> "<file>" <flags>` marker, with its line number and
    /// the range of the quoted file name.
    fn line_marker(&self) -> Option<(usize, u32, usize, usize)> {
        let s = self.stack.last()?;
        let t = &s.text[s.pos..];
        if t.first() != Some(&b'#') || s.col != 1 {
            return None;
        }
        let mut i = if t[1..].starts_with(b"line") { 5 } else { 1 };
        let gap = run(&t[i..], is_blank);
        i += gap;
        let digits = run(&t[i..], |c| c.is_ascii_digit());
        let line = text(&t[i..i + digits]).parse::<u32>().unwrap_or(u32::MAX);
        i += digits;
        let gap2 = run(&t[i..], is_blank);
        i += gap2;
        if gap == 0 || digits == 0 || gap2 == 0 {
            return None;
        }
        let name = i;
        i += string_len(&t[i..])?;
        let name_end = i;
        loop {
            let gap = run(&t[i..], is_blank);
            let digits = run(&t[i + gap..], |c| c.is_ascii_digit());
            if gap == 0 || digits == 0 {
                return Some((i, line, name, name_end));
            }
            i += gap + digits;
        }
    }

    pub(crate) fn next(&mut self) -> Result<(Tok, Span), Error> {
        loop {
            let t = self.rest();
            if t.is_empty() {
                if self.stack.len() > 1 {
                    self.stack.pop();
                    continue;
                }
                return Ok((Tok::Eof, self.last.clone()));
            }
            let spaces = run(t, is_space);
            if spaces > 0 {
                self.take(spaces);
                continue;
            }
            if t.starts_with(b"//") {
                let n = run(t, |c| c != b'\n');
                self.take(n);
                continue;
            }
            if t.starts_with(b"/*") {
                if let Some(n) = t[2..].windows(2).position(|w| w == b"*/") {
                    self.take(n + 4);
                    continue;
                }
            }
            if let Some((len, line, from, to)) = self.line_marker() {
                let m = self.take(len);
                let name = unescape(&m[from + 1..to - 1])?;
                if name.contains(&0) {
                    self.lexical("nul in line number directive");
                    continue;
                }
                if let Some(s) = self.stack.last_mut() {
                    s.name = text(&name).into();
                    self.last.file = s.name.clone();
                    // The marker describes the line after it.
                    s.line = line.saturating_sub(1);
                }
                continue;
            }
            if t.starts_with(b"/include/") {
                let gap = 9 + run(&t[9..], is_space);
                if let Some(n) = string_len(&t[gap..]) {
                    let m = self.take(gap + n);
                    self.include(&m[gap + 1..m.len() - 1])?;
                    continue;
                }
            }
            let tok = self.token()?;
            return Ok((tok, self.last.clone()));
        }
    }

    fn token(&mut self) -> Result<Tok, Error> {
        let t = self.rest();
        // A NUL ends the input, as it does for dtc.
        if t[0] == 0 {
            return Ok(Tok::Eof);
        }
        if let Some(n) = string_len(t) {
            let m = self.take(n);
            return Ok(Tok::Str(unescape(&m[1..n - 1])?));
        }
        if let Some((k, tok)) = KEYWORDS.iter().find(|(k, _)| t.starts_with(k)) {
            self.take(k.len());
            self.mode = match tok {
                Tok::DeleteNode | Tok::DeleteProperty | Tok::OmitIfNoRef => Mode::Name,
                Tok::V1 | Tok::MemReserve | Tok::Bits => Mode::Value,
                _ => self.mode,
            };
            return Ok(tok.clone());
        }

        let word = run(t, is_word);
        let label = !t[0].is_ascii_digit() && word > 0 && t.get(word) == Some(&b':');
        if self.mode == Mode::Name {
            let esc = usize::from(t[0] == b'\\');
            let n = run(&t[esc..], is_name);
            if n > 0 && !(label && word + 1 > n) {
                let m = self.take(esc + n);
                self.mode = Mode::Value;
                return Ok(Tok::Name(text(&m[esc..])));
            }
        }
        if label {
            let mut m = self.take(word + 1);
            m.pop();
            return Ok(Tok::Label(text(&m)));
        }
        if t[0] == b'&' {
            let n = run(&t[1..], is_word);
            if n > 0 && !t[1].is_ascii_digit() {
                let m = self.take(n + 1);
                return Ok(Tok::Ref(text(&m[1..])));
            }
            if t.get(1) == Some(&b'{') {
                let n = run(&t[2..], is_path);
                if t.get(n + 2) == Some(&b'}') {
                    let m = self.take(n + 3);
                    return Ok(Tok::Ref(text(&m[2..n + 2])));
                }
            }
        }
        if self.mode == Mode::Bytes {
            if t.len() > 1 && t[0].is_ascii_hexdigit() && t[1].is_ascii_hexdigit() {
                let m = self.take(2);
                return Ok(Tok::Byte(u8::from_str_radix(&text(&m), 16).unwrap_or(0)));
            }
        } else if self.mode == Mode::Start {
            // Only punctuation is valid here.
        } else if t[0].is_ascii_digit() {
            return Ok(self.integer());
        } else if t[0] == b'\'' {
            if let Some(n) = char_len(t) {
                let m = self.take(n);
                let c = unescape(&m[1..n - 1])?;
                match c.as_slice() {
                    [c] => return Ok(Tok::Int(u64::from(*c))),
                    [] => self.lexical("Empty character literal"),
                    c => self.lexical(format!(
                        "Character literal has {} characters instead of 1",
                        c.len()
                    )),
                }
                return Ok(Tok::Int(0));
            }
        } else if word > 0 {
            let m = self.take(word);
            self.lexical(format!("Unexpected '{}'", text(&m)));
            return Ok(Tok::Int(0));
        }

        let Some(op) = OPS.iter().find(|o| t.starts_with(o.as_bytes())) else {
            self.take(1);
            return Ok(Tok::Unknown);
        };
        self.take(op.len());
        match *op {
            ";" | "{" => self.mode = Mode::Name,
            "[" => self.mode = Mode::Bytes,
            "]" => self.mode = Mode::Value,
            _ => {}
        }
        Ok(Tok::Op(op))
    }

    fn integer(&mut self) -> Tok {
        let t = self.rest();
        let hex =
            t.len() > 2 && t[0] == b'0' && matches!(t[1], b'x' | b'X') && t[2].is_ascii_hexdigit();
        let digits = if hex {
            2 + run(&t[2..], |c| c.is_ascii_hexdigit())
        } else {
            run(t, |c| c.is_ascii_digit())
        };
        let suffix = [&b"ULL"[..], b"UL", b"LL", b"U", b"L"]
            .iter()
            .find(|s| t[digits..].starts_with(s))
            .map_or(0, |s| s.len());
        let m = self.take(digits + suffix);
        let lit = text(&m);
        let (radix, body) = if hex {
            (16, &m[2..digits])
        } else if m[0] == b'0' {
            (8, &m[..digits])
        } else {
            (10, &m[..digits])
        };
        if radix == 8 && body.iter().any(|c| *c > b'7') {
            self.lexical(format!("Bad integer literal '{lit}'"));
            return Tok::Int(0);
        }
        match u64::from_str_radix(&text(body), radix) {
            Ok(v) => Tok::Int(v),
            Err(_) => {
                self.lexical(format!("Integer literal '{lit}' out of range"));
                Tok::Int(u64::MAX)
            }
        }
    }
}

pub(crate) fn open_error(name: &str, e: &std::io::Error) -> Error {
    let s = e.to_string();
    let reason = s.split(" (os error").next().unwrap_or("").to_owned();
    Error::new(format!("Couldn't open \"{name}\": {reason}"))
}
