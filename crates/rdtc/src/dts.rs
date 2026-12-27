//! Printing a tree as source.

use crate::tree::{Mark, NodeId, Tree, Value, Width, ROOT};
use std::fmt::Write;

impl Tree {
    /// Formats the tree as device tree source. Properties that carry no type
    /// information, such as those read from a blob, are printed as strings,
    /// cells or bytes depending on what they look like.
    pub fn to_dts(&self) -> String {
        let mut out = String::from("/dts-v1/;\n");
        if self.overlay {
            out.push_str("/plugin/;\n");
        }
        out.push('\n');
        for r in &self.reservations {
            for l in &r.labels {
                let _ = write!(out, "{l}: ");
            }
            let _ = writeln!(out, "/memreserve/\t0x{:016x} 0x{:016x};", r.address, r.size);
        }
        self.print_node(ROOT, 0, &mut out);
        out
    }

    fn print_node(&self, id: NodeId, depth: usize, out: &mut String) {
        let n = self.node(id);
        let indent = |out: &mut String, by: usize| out.extend(std::iter::repeat('\t').take(by));
        indent(out, depth);
        for l in n.labels() {
            let _ = write!(out, "{l}: ");
        }
        out.push_str(if n.name.is_empty() { "/" } else { &n.name });
        out.push_str(" {\n");
        for p in n.properties() {
            indent(out, depth + 1);
            for l in p.labels() {
                let _ = write!(out, "{l}: ");
            }
            // Names that start like a directive need no escape here, since the
            // grammar only accepts a name in this position.
            out.push_str(&p.name);
            print_value(&p.value, out);
            out.push_str(";\n");
        }
        for c in self.children(id) {
            out.push('\n');
            self.print_node(c, depth + 1, out);
        }
        indent(out, depth);
        out.push_str("};\n");
    }
}

#[derive(Clone, Copy)]
enum Type {
    Ints(Width),
    Str,
    /// Several strings, split at the NULs.
    StrList,
}

struct Segment<'a> {
    ty: Option<Type>,
    start: usize,
    end: usize,
    before: Vec<&'a str>,
    inner: Vec<&'a (usize, Mark)>,
}

fn is_text(c: u8) -> bool {
    matches!(c, 0x20..=0x7e | 0x07..=0x0d)
}

fn guess(b: &[u8]) -> Type {
    let nuls = b.iter().filter(|c| **c == 0).count();
    let text = b.iter().all(|c| *c == 0 || is_text(*c));
    if b.last() == Some(&0) && text && nuls <= b.len() - nuls {
        Type::StrList
    } else if b.len() % 4 == 0 {
        Type::Ints(Width::U32)
    } else {
        Type::Ints(Width::U8)
    }
}

fn split(v: &Value) -> (Vec<Segment<'_>>, Vec<&str>) {
    let mut segs: Vec<Segment> = Vec::new();
    let mut starts: Vec<(usize, Option<Type>, usize)> = Vec::new();
    for (i, (at, m)) in v.marks.iter().enumerate() {
        match m {
            Mark::Ints(w) => starts.push((*at, Some(Type::Ints(*w)), i)),
            Mark::Str => starts.push((*at, Some(Type::Str), i)),
            Mark::Untyped => starts.push((*at, None, i)),
            // A reference in a value without types stands alone.
            Mark::Phandle(_) if !v.has_types() => {
                starts.push((*at, Some(Type::Ints(Width::U32)), i));
                starts.push((*at + 4, None, i + 1));
            }
            _ => {}
        }
    }
    if starts.first().map_or(true, |s| s.0 > 0) {
        starts.insert(0, (0, None, 0));
    }
    let mut pending: Vec<&str> = v.marks[..starts[0].2].iter().filter_map(label).collect();
    for (i, (start, ty, mark)) in starts.iter().enumerate() {
        let (end, next) = starts
            .get(i + 1)
            .map_or((v.data.len(), v.marks.len()), |s| (s.0, s.2));
        let marks = &v.marks[*mark..next.max(*mark)];
        if end <= *start {
            pending.extend(marks.iter().filter_map(label));
            continue;
        }
        let (inner, after): (Vec<_>, Vec<_>) = marks.iter().partition(|(at, _)| *at < end);
        segs.push(Segment {
            ty: *ty,
            start: *start,
            end,
            before: std::mem::take(&mut pending),
            inner,
        });
        pending = after.into_iter().filter_map(label).collect();
    }
    (segs, pending)
}

fn label((_, m): &(usize, Mark)) -> Option<&str> {
    match m {
        Mark::Label(l) => Some(l),
        _ => None,
    }
}

fn print_value(v: &Value, out: &mut String) {
    if v.data.is_empty() {
        return;
    }
    out.push_str(" =");
    let (segs, after) = split(v);
    for (i, s) in segs.iter().enumerate() {
        out.push_str(if i > 0 { "," } else { "" });
        for l in &s.before {
            let _ = write!(out, " {l}:");
        }
        out.push(' ');
        let b = &v.data[s.start..s.end];
        match s.ty.unwrap_or_else(|| guess(b)) {
            Type::Str if b.last() == Some(&0) => print_str(&b[..b.len() - 1], out),
            Type::StrList => {
                for (i, part) in b[..b.len() - 1].split(|c| *c == 0).enumerate() {
                    out.push_str(if i > 0 { ", " } else { "" });
                    print_str(part, out);
                }
            }
            Type::Ints(w) if b.len() % w.bytes() == 0 => print_ints(b, w, s, out),
            _ => print_ints(b, Width::U8, s, out),
        }
    }
    for l in after {
        let _ = write!(out, " {l}:");
    }
}

fn print_ints(b: &[u8], width: Width, s: &Segment, out: &mut String) {
    let bytes = width == Width::U8;
    match width {
        Width::U16 => out.push_str("/bits/ 16 "),
        Width::U64 => out.push_str("/bits/ 64 "),
        _ => {}
    }
    out.push(if bytes { '[' } else { '<' });
    let mut marks = s.inner.iter().peekable();
    for (i, chunk) in b.chunks(width.bytes()).enumerate() {
        let at = s.start + i * width.bytes();
        let mut reference = None;
        let mut labels = String::new();
        while let Some((_, m)) = marks.next_if(|(o, _)| *o < at + width.bytes()) {
            match m {
                Mark::Label(l) => {
                    let _ = write!(labels, " {l}:");
                }
                Mark::Phandle(r) if width == Width::U32 => reference = Some(r),
                _ => {}
            }
        }
        if i > 0 && !(bytes && !labels.is_empty()) {
            out.push(' ');
        }
        out.push_str(&labels);
        let value = chunk.iter().fold(0u64, |v, b| v << 8 | u64::from(*b));
        let _ = match reference {
            Some(r) if r.contains('/') => write!(out, "&{{{r}}}"),
            Some(r) => write!(out, "&{r}"),
            None if bytes => write!(out, "{value:02x}"),
            None => write!(out, "0x{value:02x}"),
        };
    }
    out.push(if bytes { ']' } else { '>' });
}

fn print_str(s: &[u8], out: &mut String) {
    out.push('"');
    for (i, c) in s.iter().enumerate() {
        match c {
            7 => out.push_str("\\a"),
            8 => out.push_str("\\b"),
            9 => out.push_str("\\t"),
            10 => out.push_str("\\n"),
            11 => out.push_str("\\v"),
            12 => out.push_str("\\f"),
            13 => out.push_str("\\r"),
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            // A digit after `\0` would become part of the escape.
            0 if !s.get(i + 1).is_some_and(u8::is_ascii_digit) => out.push_str("\\0"),
            0x20..=0x7e => out.push(char::from(*c)),
            c => {
                let _ = write!(out, "\\x{c:02x}");
            }
        }
    }
    out.push('"');
}
