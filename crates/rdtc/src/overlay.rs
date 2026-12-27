//! The `__symbols__`, `aliases`, `__fixups__` and `__local_fixups__` nodes.

use crate::check::{CheckOptions, PhandleFormat};
use crate::diag::{Diagnostic, Error, Kind};
use crate::tree::{Mark, NodeId, PhandleAllocator, Property, Tree, Value, Width, ROOT};
use std::collections::HashMap;

fn warn(diags: &mut Vec<Diagnostic>, message: String) {
    diags.push(Diagnostic {
        kind: Kind::Warning,
        spans: Vec::new(),
        message,
    });
}

/// Property names and values of a direct child of the root.
fn table(tree: &Tree, name: &str) -> Vec<(String, Value)> {
    let Some(id) = tree.child(ROOT, name) else {
        return Vec::new();
    };
    let props = tree.node(id).properties();
    props.map(|p| (p.name.clone(), p.value.clone())).collect()
}

fn mark_reference(p: &mut Property, offset: usize, target: String) {
    let marks = &mut p.value.marks;
    let at = marks.partition_point(|(o, _)| *o <= offset);
    marks.insert(at, (offset, Mark::Phandle(target)));
}

/// Turns the tables of an already compiled tree back into labels and
/// references, so that they survive another pass and print as source.
fn restore(tree: &mut Tree, diags: &mut Vec<Diagnostic>) {
    for (label, value) in table(tree, "__symbols__") {
        let path = value.data.split(|c| *c == 0).next().unwrap_or(&[]);
        let path = String::from_utf8_lossy(path).into_owned();
        let target = if path.is_empty() {
            Some(ROOT)
        } else {
            Some(path.as_str())
                .filter(|p| p.starts_with('/') && p.len() > 1)
                .and_then(|p| tree.find(p))
        };
        match target {
            Some(id) => tree.add_label(id, &label),
            None => warn(
                diags,
                format!("Path {path} referenced in property __symbols__/{label} missing"),
            ),
        }
    }

    for (label, value) in table(tree, "__fixups__") {
        if value.data.is_empty() {
            continue;
        }
        let entries = value.data.strip_suffix(&[0]).unwrap_or(&value.data);
        let mut fixed: Vec<String> = Vec::new();
        let mut same = true;
        for entry in entries.split(|c| *c == 0) {
            let entry = String::from_utf8_lossy(entry).into_owned();
            let canonical = restore_fixup(tree, &label, &entry).unwrap_or_else(|message| {
                warn(diags, message);
                entry.clone()
            });
            same &= canonical == entry;
            if !fixed.contains(&canonical) {
                fixed.push(canonical);
            }
        }
        // Offsets can be written in several ways. Entries of a blob are replaced
        // by the generated ones, those in source are kept as well.
        if !same && tree.from_blob {
            let mut v = Value::new();
            for entry in &fixed {
                v.push_str(entry);
            }
            let at = tree.child(ROOT, "__fixups__");
            if let Some(p) = at.and_then(|at| tree.node_mut(at).property_mut(&label)) {
                p.value = v;
            }
        }
    }

    let Some(root) = tree.child(ROOT, "__local_fixups__") else {
        return;
    };
    let mut by_phandle = HashMap::new();
    for id in tree.walk() {
        for name in ["phandle", "linux,phandle"] {
            if let Some(p) = tree.node(id).value(name).and_then(Value::as_u32) {
                by_phandle.entry(p).or_insert(id);
            }
        }
    }
    let mut stack = vec![(root, ROOT)];
    while let Some((table, target)) = stack.pop() {
        let props = tree.node(table).properties();
        let props: Vec<_> = props.map(|p| (p.name.clone(), p.value.clone())).collect();
        for (name, offsets) in props {
            if tree.node(target).property(&name).is_none() {
                let path = tree.path(target);
                warn(
                    diags,
                    format!("Property {name} in {path} referenced in __local_fixups__ missing"),
                );
                continue;
            }
            for i in 0..offsets.data.len() / 4 {
                let offset = offsets.cell(i).unwrap_or(0) as usize;
                let value = tree.node(target).value(&name);
                let Some(phandle) = value.and_then(|v| v.cell_at(offset)) else {
                    warn(
                        diags,
                        format!(
                            "property {name} too short to contain a phandle at offset {offset}"
                        ),
                    );
                    continue;
                };
                if value.is_some_and(|v| v.phandle_ref_at(offset).is_some()) {
                    continue;
                }
                let Some(&to) = by_phandle.get(&phandle) else {
                    warn(
                        diags,
                        format!(
                            "node referenced by phandle 0x{phandle:x} in property {name} not found"
                        ),
                    );
                    continue;
                };
                let label = tree.node(to).labels().next().map(str::to_owned);
                let label = label.unwrap_or_else(|| tree.path(to));
                if let Some(p) = tree.node_mut(target).property_mut(&name) {
                    mark_reference(p, offset, label);
                }
            }
        }
        for c in tree.children(table).collect::<Vec<_>>() {
            let name = &tree.node(c).name;
            match tree.child(target, name) {
                Some(t) => stack.push((c, t)),
                None => warn(
                    diags,
                    format!(
                        "node {}/{name} referenced in __local_fixups__ missing",
                        tree.path(target).trim_end_matches('/')
                    ),
                ),
            }
        }
    }
}

/// Reads a number as C's `strtoul` does: with a prefix for the base, and
/// ignoring what follows.
fn lenient_number(s: &str) -> usize {
    let s = s.trim_start();
    if s.starts_with('-') {
        return usize::MAX;
    }
    let s = s.strip_prefix('+').unwrap_or(s);
    let (radix, s) = match s.as_bytes() {
        [b'0', b'x' | b'X', d, ..] if d.is_ascii_hexdigit() => (16, &s[2..]),
        [b'0', ..] => (8, s),
        _ => (10, s),
    };
    let end = s.find(|c: char| !c.is_digit(radix)).unwrap_or(s.len());
    match &s[..end] {
        "" => 0,
        d => usize::from_str_radix(d, radix).unwrap_or(usize::MAX),
    }
}

/// Turns the place that `entry` names into a reference. Returns the entry as it
/// would be generated.
fn restore_fixup(tree: &mut Tree, label: &str, entry: &str) -> Result<String, String> {
    let malformed = || format!("Malformed fixup entry for label {label}");
    let mut parts = entry.splitn(3, ':');
    let (Some(path), Some(prop), Some(offset)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(malformed());
    };
    let offset = lenient_number(offset);
    let id = Some(path)
        .filter(|p| p.starts_with('/') && p.len() > 1)
        .and_then(|p| tree.find(p))
        .ok_or_else(|| format!("Label {label} references non-existing node {path}"))?;
    let p = tree.node_mut(id).property_mut(prop).ok_or_else(|| {
        format!("Label {label} references non-existing property {prop} in node {path}")
    })?;
    if p.value.cell_at(offset).is_none() {
        return Err(format!(
            "Label {label} contains invalid offset for property {prop} in node {path}"
        ));
    }
    if p.value.phandle_ref_at(offset).is_none() {
        mark_reference(p, offset, label.to_owned());
    }
    Ok(format!("{path}:{prop}:{offset}"))
}

fn root_child(tree: &mut Tree, name: &str) -> NodeId {
    tree.add_node(ROOT, name)
}

/// Gives a node a phandle if it has none, and returns it.
pub(crate) fn phandle_of(
    tree: &mut Tree,
    alloc: &mut PhandleAllocator,
    format: PhandleFormat,
    id: NodeId,
) -> u32 {
    let current = tree.node(id).phandle;
    if current != 0 {
        return current;
    }
    let phandle = alloc.allocate();
    let n = tree.node_mut(id);
    let mut add = |name: &str| {
        if n.property(name).is_none() {
            n.props.push(Property::new(name, phandle.into()));
        }
    };
    if format != PhandleFormat::Epapr {
        add("linux,phandle");
    }
    if format != PhandleFormat::Legacy {
        add("phandle");
    }
    n.phandle = phandle;
    phandle
}

/// Adds a table that maps every label to the path of its node.
pub(crate) fn add_label_table(
    tree: &mut Tree,
    table: &str,
    mut phandles: Option<(&mut PhandleAllocator, PhandleFormat)>,
    diags: &mut Vec<Diagnostic>,
) {
    let labelled: Vec<NodeId> = tree
        .walk()
        .into_iter()
        // dtc also counts nodes whose labels are all deleted.
        .filter(|id| tree.node(*id).labels.ever_any())
        .collect();
    if labelled.is_empty() {
        return;
    }
    let at = root_child(tree, table);
    for id in labelled {
        let path = tree.path(id);
        for l in tree
            .node(id)
            .labels()
            .map(str::to_owned)
            .collect::<Vec<_>>()
        {
            if tree.node(at).property(&l).is_some() {
                diags.push(Diagnostic {
                    kind: Kind::LabelTaken,
                    spans: Vec::new(),
                    message: format!("label {l} already exists in /{table}"),
                });
            } else {
                let p = Property::new(l, path.as_str().into());
                tree.node_mut(at).props.push(p);
            }
        }
        if let Some((alloc, format)) = &mut phandles {
            phandle_of(tree, alloc, *format, id);
        }
    }
}

/// Records every phandle reference: in `__fixups__` if its target is outside
/// the tree, in `__local_fixups__` otherwise.
pub(crate) fn add_fixups(tree: &mut Tree) -> Result<(), Error> {
    let labels = tree.label_map();
    let mut external = Vec::new();
    let mut local = Vec::new();
    for id in tree.walk() {
        for p in tree.node(id).properties() {
            for (offset, m) in &p.value.marks {
                let Mark::Phandle(target) = m else { continue };
                if tree.find_with(target, |l| labels.get(l).copied()).is_some() {
                    local.push((id, p.name.clone(), *offset));
                } else if target.contains('/') {
                    return Err(Error::new(format!(
                        "Can't generate fixup for reference to path &{{{target}}}"
                    )));
                } else {
                    let entry = format!("{}:{}:{offset}", tree.path(id), p.name);
                    external.push((target.clone(), entry));
                }
            }
        }
    }

    if !external.is_empty() {
        let at = root_child(tree, "__fixups__");
        for (target, entry) in external {
            let node = tree.node_mut(at);
            match node.property_mut(&target) {
                Some(p) => {
                    let mut entries = p.value.data.split(|c| *c == 0);
                    if !entries.any(|e| e == entry.as_bytes()) {
                        p.value.push_str(&entry);
                    }
                }
                None => {
                    let v = entry.as_str().into();
                    node.props.push(Property::new(target, v));
                }
            }
        }
    }

    if !local.is_empty() {
        let root = root_child(tree, "__local_fixups__");
        for (id, prop, offset) in local {
            let mut names = Vec::new();
            let mut at = id;
            while let Some(p) = tree.node(at).parent {
                names.push(tree.node(at).name.clone());
                at = p;
            }
            let at = names
                .iter()
                .rev()
                .fold(root, |at, name| tree.add_node(at, name));
            let node = tree.node_mut(at);
            let offset = offset as u32;
            match node.property_mut(&prop) {
                Some(p) => {
                    let v = &mut p.value;
                    if !(0..v.data.len() / 4).any(|i| v.cell(i) == Some(offset)) {
                        v.mark(Mark::Ints(Width::U32));
                        v.data.extend_from_slice(&offset.to_be_bytes());
                    }
                }
                None => node.props.push(Property::new(prop, offset.into())),
            }
        }
    }
    Ok(())
}

/// Reads the tables that the tree already has, then adds all tables that `opts`
/// asks for or that an overlay needs.
pub(crate) fn generate(
    tree: &mut Tree,
    opts: &CheckOptions,
    alloc: &mut PhandleAllocator,
    diags: &mut Vec<Diagnostic>,
) -> Result<(), Error> {
    if opts.auto_alias {
        add_label_table(tree, "aliases", None, diags);
    }
    restore(tree, diags);
    if opts.symbols {
        let phandles = Some((alloc, opts.phandle_format));
        add_label_table(tree, "__symbols__", phandles, diags);
    }
    if tree.overlay || opts.local_fixups {
        add_fixups(tree)?;
    }
    Ok(())
}
