//! Recursive descent parser for device tree source.

use crate::diag::{Diagnostic, Error, Kind, Span};
use crate::lexer::{Lexer, Tok};
use crate::tree::{Labels, Mark, Node, NodeId, Property, Reservation, Tree, Value, Width};
use crate::tree::{MAX_DEPTH, ROOT};
use std::path::PathBuf;

const MAX_EXPR_DEPTH: usize = 128;

/// A problem that ends the parse.
enum Stop {
    /// Already recorded as a diagnostic.
    Syntax,
    Fatal(Error),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Stop::Fatal(e)
    }
}

type Res<T> = Result<T, Stop>;

pub(crate) struct Parser {
    lex: Lexer,
    peeked: Option<(Tok, Span)>,
    tree: Tree,
    fragments: usize,
}

pub(crate) struct Parsed {
    pub(crate) tree: Tree,
    pub(crate) diags: Vec<Diagnostic>,
    pub(crate) files: Vec<PathBuf>,
}

/// Binary operators, loosest first.
const LEVELS: &[&[&str]] = &[
    &["||"],
    &["&&"],
    &["|"],
    &["^"],
    &["&"],
    &["==", "!="],
    &["<", ">", "<=", ">="],
    &["<<", ">>"],
    &["+", "-"],
    &["*", "/", "%"],
];

impl Parser {
    pub(crate) fn new(lex: Lexer) -> Self {
        Parser {
            lex,
            peeked: None,
            tree: Tree::new(),
            fragments: 0,
        }
    }

    pub(crate) fn run(mut self) -> Result<Parsed, Error> {
        let message = match self.file() {
            Err(Stop::Fatal(mut e)) => {
                e.diagnostics = self.lex.diags;
                return Err(e);
            }
            Err(Stop::Syntax) => "Unable to parse input tree",
            Ok(()) if self.lex.diags.iter().any(Diagnostic::is_error) => {
                "Syntax error parsing input tree"
            }
            Ok(()) => {
                return Ok(Parsed {
                    tree: self.tree,
                    diags: self.lex.diags,
                    files: self.lex.files,
                })
            }
        };
        let mut e = Error::new(message);
        e.diagnostics = self.lex.diags;
        Err(e)
    }

    fn peek(&mut self) -> Res<&Tok> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lex.next()?);
        }
        Ok(self.peeked.as_ref().map_or(&Tok::Eof, |(t, _)| t))
    }

    fn next(&mut self) -> Res<(Tok, Span)> {
        match self.peeked.take() {
            Some(t) => Ok(t),
            None => Ok(self.lex.next()?),
        }
    }

    fn fail<T>(&mut self, span: &Span, message: &str) -> Res<T> {
        self.lex.error(Kind::Syntax, span, message);
        Err(Stop::Syntax)
    }

    fn at(&mut self, op: &str) -> Res<bool> {
        Ok(matches!(self.peek()?, Tok::Op(o) if *o == op))
    }

    fn expect(&mut self, op: &str) -> Res<Span> {
        match self.next()? {
            (Tok::Op(o), s) if o == op => Ok(s),
            (_, s) => self.fail(&s, "syntax error"),
        }
    }

    fn eat(&mut self, op: &str) -> Res<bool> {
        let hit = self.at(op)?;
        if hit {
            self.peeked = None;
        }
        Ok(hit)
    }

    fn labels(&mut self) -> Res<Vec<String>> {
        let mut out = Vec::new();
        while let Tok::Label(l) = self.peek()? {
            out.push(l.clone());
            self.peeked = None;
        }
        Ok(out)
    }

    fn file(&mut self) -> Res<()> {
        self.headers()?;
        loop {
            let labels = self.labels()?;
            let (tok, span) = self.next()?;
            match tok {
                Tok::MemReserve => {
                    let address = self.primary(0)?.0;
                    let size = self.primary(0)?.0;
                    self.expect(";")?;
                    self.tree.reservations.push(Reservation {
                        address,
                        size,
                        labels: Labels::from_source(labels)
                            .iter()
                            .map(str::to_owned)
                            .collect(),
                    });
                }
                Tok::Op("/") if labels.is_empty() => {
                    let id = self.node_body()?;
                    self.tree.adopt_root(id);
                    break;
                }
                Tok::Ref(target) if labels.is_empty() => {
                    self.reference_body(None, &target, &span)?;
                    break;
                }
                _ => return self.fail(&span, "syntax error"),
            }
        }
        loop {
            let (tok, span) = self.next()?;
            match tok {
                Tok::Eof => return Ok(()),
                Tok::Op("/") => self.root_body()?,
                Tok::Ref(target) => self.reference_body(None, &target, &span)?,
                Tok::Label(label) => match self.next()? {
                    (Tok::Ref(target), span) => self.reference_body(Some(label), &target, &span)?,
                    (_, span) => return self.fail(&span, "syntax error"),
                },
                Tok::DeleteNode | Tok::OmitIfNoRef => {
                    let (target, span) = match self.next()? {
                        (Tok::Ref(t), s) => (t, s),
                        (_, s) => return self.fail(&s, "syntax error"),
                    };
                    let id = self.tree.find(&target);
                    match id {
                        None => self.not_found(&target, &span),
                        Some(id) if tok == Tok::DeleteNode => self.tree.delete(id),
                        Some(id) => self.tree.node_mut(id).omit_if_unused = true,
                    }
                    self.expect(";")?;
                }
                _ => return self.fail(&span, "syntax error"),
            }
        }
    }

    fn headers(&mut self) -> Res<()> {
        let mut first = None;
        loop {
            match self.next()? {
                (Tok::V1, start) => {
                    let mut end = self.expect(";")?;
                    let mut plugin = false;
                    if *self.peek()? == Tok::Plugin {
                        self.peeked = None;
                        plugin = true;
                        end = self.expect(";")?;
                    }
                    if *first.get_or_insert(plugin) != plugin {
                        self.lex.error(
                            Kind::Syntax,
                            &start.to(&end),
                            "Header flags don't match earlier ones",
                        );
                    }
                }
                (_, span) => return self.fail(&span, "syntax error"),
            }
            if *self.peek()? != Tok::V1 {
                self.tree.overlay = first == Some(true);
                return Ok(());
            }
        }
    }

    fn not_found(&mut self, target: &str, span: &Span) {
        self.lex.error(
            Kind::Syntax,
            span,
            format!("Label or path {target} not found"),
        );
    }

    fn root_body(&mut self) -> Res<()> {
        let id = self.node_body()?;
        self.tree.merge(ROOT, id);
        Ok(())
    }

    /// `&target { ... };`
    fn reference_body(&mut self, label: Option<String>, target: &str, span: &Span) -> Res<()> {
        let labelled = label.is_some();
        let body = self.node_body()?;
        if let Some(l) = label {
            self.tree.add_label(body, &l);
        }
        let absolute = target.starts_with('/');
        let at = self.tree.node(body).spans.first().unwrap_or(span).clone();
        if self.tree.overlay && !absolute && target.contains('/') {
            self.lex.error(
                Kind::Syntax,
                &at,
                format!("Label-relative reference {target} not supported in plugin"),
            );
        }
        // In an overlay an absolute path belongs to the base tree.
        let found = if self.tree.overlay && absolute && !labelled {
            None
        } else {
            self.tree.find(target)
        };
        match found {
            Some(id) => self.tree.merge(id, body),
            None if self.tree.overlay && !labelled => self.fragment(target, body),
            None => self.not_found(target, span),
        }
        Ok(())
    }

    fn fragment(&mut self, target: &str, body: NodeId) {
        let mut prop = if target.starts_with('/') {
            Property::new("target-path", target.into())
        } else {
            let mut v = Value::new();
            v.push_phandle_ref(target);
            Property::new("target", v)
        };
        let spans = self.tree.node(body).spans.clone();
        prop.spans = spans.clone();
        let name = format!("fragment@{}", self.fragments);
        self.fragments += 1;
        let root = self.tree.alloc(Node::default());
        let fragment = self.tree.alloc(Node {
            name,
            parent: Some(root),
            props: vec![prop],
            children: vec![body],
            spans,
            ..Node::default()
        });
        self.tree.node_mut(root).children.push(fragment);
        let b = self.tree.node_mut(body);
        b.name = "__overlay__".into();
        b.parent = Some(fragment);
        self.tree.merge(ROOT, root);
    }

    /// `{ ... };`, returned as a detached node. Child nodes are kept on a stack
    /// of their own, so that their depth is not limited by the thread's stack.
    fn node_body(&mut self) -> Res<NodeId> {
        let start = self.expect("{")?;
        let top = self.tree.alloc(Node::default());
        let mut open = vec![(top, start)];
        let mut omit = false;
        while let Some((id, start)) = open.last().cloned() {
            // `/omit-if-no-ref/` may come before or after the labels.
            let mut labels = self.labels()?;
            while !omit && *self.peek()? == Tok::OmitIfNoRef {
                self.peeked = None;
                omit = true;
                labels.extend(self.labels()?);
            }
            let (tok, span) = self.next()?;
            match tok {
                Tok::Op("}") if labels.is_empty() && !omit => {
                    let end = self.expect(";")?;
                    self.tree.node_mut(id).spans.push(start.to(&end));
                    open.pop();
                }
                Tok::DeleteNode if !omit => {
                    let (Tok::Name(name), span) = self.next()? else {
                        let s = self.lex_last();
                        return self.fail(&s, "syntax error");
                    };
                    let end = self.expect(";")?;
                    let child = self.tree.alloc(Node {
                        name,
                        parent: Some(id),
                        deleted: true,
                        spans: vec![span.to(&end)],
                        ..Node::default()
                    });
                    self.tree.node_mut(id).children.push(child);
                }
                Tok::DeleteProperty if !omit => {
                    let (Tok::Name(name), _) = self.next()? else {
                        let s = self.lex_last();
                        return self.fail(&s, "syntax error");
                    };
                    let mut p = Property::new(name, Value::new());
                    p.deleted = true;
                    self.add_property(id, p, span)?;
                }
                Tok::Name(name) if self.at("{")? => {
                    let start = self.expect("{")?;
                    if open.len() >= MAX_DEPTH {
                        return self.fail(&start, "Nodes nested too deeply");
                    }
                    let child = self.tree.alloc(Node {
                        name,
                        parent: Some(id),
                        labels: Labels::from_source(labels),
                        omit_if_unused: std::mem::take(&mut omit),
                        ..Node::default()
                    });
                    self.tree.node_mut(id).children.push(child);
                    open.push((child, start));
                }
                Tok::Name(name) if !omit => {
                    let mut p = Property::new(name, Value::new());
                    if self.eat("=")? {
                        p.value = self.value()?;
                    }
                    p.labels = Labels::from_source(labels);
                    self.add_property(id, p, span)?;
                }
                Tok::Name(_) => {
                    let (_, s) = self.next()?;
                    return self.fail(&s, "syntax error");
                }
                _ => return self.fail(&span, "syntax error"),
            }
        }
        Ok(top)
    }

    fn lex_last(&mut self) -> Span {
        self.lex.last_span()
    }

    fn add_property(&mut self, id: NodeId, mut p: Property, start: Span) -> Res<()> {
        let end = self.expect(";")?;
        let span = start.to(&end);
        if !self.tree.node(id).children.is_empty() {
            return self.fail(&span, "Properties must precede subnodes");
        }
        p.spans.push(span);
        self.tree.node_mut(id).props.push(p);
        Ok(())
    }

    fn value_labels(&mut self, v: &mut Value) -> Res<()> {
        for l in self.labels()? {
            v.mark(Mark::Label(l));
        }
        Ok(())
    }

    fn value(&mut self) -> Res<Value> {
        let mut v = Value::new();
        loop {
            self.value_labels(&mut v)?;
            let (tok, span) = self.next()?;
            match tok {
                Tok::Str(s) => {
                    v.mark(Mark::Str);
                    v.push_bytes(&s).push_bytes(&[0]);
                }
                Tok::Ref(r) => {
                    v.mark(Mark::Str);
                    v.mark(Mark::Path(r));
                }
                Tok::Incbin => self.incbin(&mut v)?,
                Tok::Op("[") => {
                    v.mark(Mark::Ints(Width::U8));
                    loop {
                        self.value_labels(&mut v)?;
                        match self.next()? {
                            (Tok::Byte(b), _) => v.data.push(b),
                            (Tok::Op("]"), _) => break,
                            (_, s) => return self.fail(&s, "syntax error"),
                        }
                    }
                }
                Tok::Op("<") => self.cells(&mut v, Width::U32)?,
                Tok::Bits => {
                    let (n, span) = match self.next()? {
                        (Tok::Int(n), s) => (n, s),
                        (_, s) => return self.fail(&s, "syntax error"),
                    };
                    let width = match n {
                        8 => Width::U8,
                        16 => Width::U16,
                        32 => Width::U32,
                        64 => Width::U64,
                        _ => {
                            let m = "Array elements must be 8, 16, 32 or 64-bits";
                            self.lex.error(Kind::Syntax, &span, m);
                            Width::U32
                        }
                    };
                    self.expect("<")?;
                    self.cells(&mut v, width)?;
                }
                _ => return self.fail(&span, "syntax error"),
            }
            self.value_labels(&mut v)?;
            if !self.eat(",")? {
                return Ok(v);
            }
        }
    }

    fn cells(&mut self, v: &mut Value, width: Width) -> Res<()> {
        v.mark(Mark::Ints(width));
        loop {
            self.value_labels(v)?;
            match self.peek()? {
                Tok::Op(">") => {
                    self.peeked = None;
                    return Ok(());
                }
                Tok::Ref(_) => {
                    let (Tok::Ref(r), span) = self.next()? else {
                        continue;
                    };
                    if width != Width::U32 {
                        self.lex.error(
                            Kind::Syntax,
                            &span,
                            "References are only allowed in arrays with 32-bit elements.",
                        );
                        continue;
                    }
                    v.mark(Mark::Phandle(r));
                    v.push_bytes(&[0xff; 4]);
                }
                _ => {
                    let (n, span) = self.primary(0)?;
                    let bytes = width.bytes();
                    if bytes < 8 {
                        // Small negative numbers count as fitting.
                        let mask = (1u64 << (bytes * 8)) - 1;
                        if n > mask && n | mask != u64::MAX {
                            self.lex.error(
                                Kind::Truncation,
                                &span,
                                format!(
                                    "Value 0x{n:016x} truncated to 0x{:0w$x}",
                                    n & mask,
                                    w = bytes * 2
                                ),
                            );
                        }
                    }
                    v.push_bytes(&n.to_be_bytes()[8 - bytes..]);
                }
            }
        }
    }

    fn incbin(&mut self, v: &mut Value) -> Res<()> {
        self.expect("(")?;
        let name = match self.next()? {
            (Tok::Str(s), _) => String::from_utf8_lossy(&s).into_owned(),
            (_, s) => return self.fail(&s, "syntax error"),
        };
        let mut range = None;
        if self.eat(",")? {
            let offset = self.primary(0)?.0;
            self.expect(",")?;
            range = Some((offset, self.primary(0)?.0));
        }
        self.expect(")")?;
        let (_, data) = self.lex.open(&name)?;
        let slice = match range {
            None => &data[..],
            Some((offset, len)) => {
                let from = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(data.len());
                let len = usize::try_from(len).unwrap_or(usize::MAX);
                &data[from..from.saturating_add(len).min(data.len())]
            }
        };
        v.mark(Mark::Untyped);
        v.push_bytes(slice);
        Ok(())
    }

    /// A literal or a parenthesized expression.
    fn primary(&mut self, depth: usize) -> Res<(u64, Span)> {
        match self.next()? {
            (Tok::Int(n), s) => Ok((n, s)),
            (Tok::Op("("), s) if depth < MAX_EXPR_DEPTH => {
                let n = self.ternary(depth + 1)?.0;
                let end = self.expect(")")?;
                Ok((n, s.to(&end)))
            }
            (Tok::Op("("), s) => self.fail(&s, "Expression nested too deeply"),
            (_, s) => self.fail(&s, "syntax error"),
        }
    }

    fn ternary(&mut self, depth: usize) -> Res<(u64, Span)> {
        let (c, span) = self.binary(0, depth)?;
        if !self.eat("?")? {
            return Ok((c, span));
        }
        if depth >= MAX_EXPR_DEPTH {
            return self.fail(&span, "Expression nested too deeply");
        }
        let a = self.ternary(depth + 1)?.0;
        self.expect(":")?;
        let (b, end) = self.ternary(depth + 1)?;
        Ok((if c != 0 { a } else { b }, span.to(&end)))
    }

    /// Operators of at least the precedence `level`, all left associative.
    fn binary(&mut self, level: usize, depth: usize) -> Res<(u64, Span)> {
        let (mut a, mut span) = self.unary(depth)?;
        loop {
            let Tok::Op(op) = *self.peek()? else {
                return Ok((a, span));
            };
            let found = LEVELS.iter().position(|ops| ops.contains(&op));
            let Some(found) = found.filter(|l| *l >= level) else {
                return Ok((a, span));
            };
            self.peeked = None;
            if depth >= MAX_EXPR_DEPTH {
                return self.fail(&span, "Expression nested too deeply");
            }
            let (b, end) = self.binary(found + 1, depth + 1)?;
            span = span.to(&end);
            a = match op {
                "||" => u64::from(a != 0 || b != 0),
                "&&" => u64::from(a != 0 && b != 0),
                "|" => a | b,
                "^" => a ^ b,
                "&" => a & b,
                "==" => u64::from(a == b),
                "!=" => u64::from(a != b),
                "<" => u64::from(a < b),
                ">" => u64::from(a > b),
                "<=" => u64::from(a <= b),
                ">=" => u64::from(a >= b),
                "<<" if b < 64 => a << b,
                ">>" if b < 64 => a >> b,
                "<<" | ">>" => 0,
                "+" => a.wrapping_add(b),
                "-" => a.wrapping_sub(b),
                "*" => a.wrapping_mul(b),
                _ if b == 0 => {
                    self.lex.error(Kind::Syntax, &span, "Division by zero");
                    0
                }
                "/" => a / b,
                _ => a % b,
            };
        }
    }

    fn unary(&mut self, depth: usize) -> Res<(u64, Span)> {
        let mut ops = Vec::new();
        while let Tok::Op(o @ ("-" | "~" | "!")) = self.peek()? {
            let o = *o;
            ops.push((o, self.next()?.1));
        }
        let (mut n, mut span) = self.primary(depth)?;
        while let Some((op, s)) = ops.pop() {
            n = match op {
                "-" => n.wrapping_neg(),
                "~" => !n,
                _ => u64::from(n == 0),
            };
            span = s.to(&span);
        }
        Ok((n, span))
    }
}
