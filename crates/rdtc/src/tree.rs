//! The in-memory device tree.

use crate::diag::Span;
use std::collections::{HashMap, HashSet};

/// Node nesting deeper than this is rejected by the parsers, so that walking a
/// tree can never exhaust the stack.
pub(crate) const MAX_DEPTH: usize = 512;

/// Width of the integers in a property value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    /// 8 bits.
    U8,
    /// 16 bits.
    U16,
    /// 32 bits, a cell.
    U32,
    /// 64 bits.
    U64,
}

impl Width {
    pub(crate) fn bytes(self) -> usize {
        match self {
            Width::U8 => 1,
            Width::U16 => 2,
            Width::U32 => 4,
            Width::U64 => 8,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    /// A run of integers starts here.
    Ints(Width),
    /// A string starts here.
    Str,
    /// Bytes of unknown type start here.
    Untyped,
    /// The four bytes here are the phandle of the named node.
    Phandle(String),
    /// The path of the named node belongs here.
    Path(String),
    Label(String),
}

/// The bytes of a property, plus what the source said about their meaning.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Value {
    pub(crate) data: Vec<u8>,
    /// Sorted by offset. Marks at one offset keep their source order.
    pub(crate) marks: Vec<(usize, Mark)>,
}

impl Value {
    /// An empty value.
    pub fn new() -> Self {
        Self::default()
    }

    /// The raw bytes. References are only filled in once the tree has been
    /// through [`crate::check`].
    pub fn bytes(&self) -> &[u8] {
        &self.data
    }

    /// Appends raw bytes with no type information.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.data.extend_from_slice(bytes);
        self
    }

    /// Appends a string and its terminating NUL.
    pub fn push_str(&mut self, s: &str) -> &mut Self {
        self.mark(Mark::Str);
        self.data.extend_from_slice(s.as_bytes());
        self.data.push(0);
        self
    }

    /// Appends a list of 32-bit cells.
    pub fn push_cells(&mut self, cells: &[u32]) -> &mut Self {
        self.mark(Mark::Ints(Width::U32));
        for c in cells {
            self.data.extend_from_slice(&c.to_be_bytes());
        }
        self
    }

    /// Appends a cell holding the phandle of `target`, a label or a full path.
    pub fn push_phandle_ref(&mut self, target: &str) -> &mut Self {
        self.mark(Mark::Ints(Width::U32));
        self.mark(Mark::Phandle(target.to_owned()));
        self.data.extend_from_slice(&[0xff; 4]);
        self
    }

    /// The value as a single string, if it is one.
    pub fn as_str(&self) -> Option<&str> {
        let (last, rest) = self.data.split_last()?;
        if *last != 0 || rest.contains(&0) {
            return None;
        }
        std::str::from_utf8(rest).ok()
    }

    /// The value as a single cell, if it is four bytes long.
    pub fn as_u32(&self) -> Option<u32> {
        Some(u32::from_be_bytes(self.data.as_slice().try_into().ok()?))
    }

    pub(crate) fn mark(&mut self, mark: Mark) {
        self.marks.push((self.data.len(), mark));
    }

    /// Reads the cell at a byte offset.
    pub(crate) fn cell_at(&self, offset: usize) -> Option<u32> {
        let b = self.data.get(offset..offset.checked_add(4)?)?;
        Some(u32::from_be_bytes(b.try_into().ok()?))
    }

    pub(crate) fn cell(&self, index: usize) -> Option<u32> {
        self.cell_at(index.checked_mul(4)?)
    }

    pub(crate) fn set_cell_at(&mut self, offset: usize, v: u32) {
        if let Some(b) = self.data.get_mut(offset..offset + 4) {
            b.copy_from_slice(&v.to_be_bytes());
        }
    }

    pub(crate) fn phandle_ref_at(&self, offset: usize) -> Option<&str> {
        self.marks.iter().find_map(|(o, m)| match m {
            Mark::Phandle(r) if *o == offset => Some(r.as_str()),
            _ => None,
        })
    }

    pub(crate) fn has_types(&self) -> bool {
        self.marks
            .iter()
            .any(|(_, m)| matches!(m, Mark::Ints(_) | Mark::Str))
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        let mut v = Value::new();
        v.push_str(s);
        v
    }
}

impl From<u32> for Value {
    fn from(c: u32) -> Self {
        let mut v = Value::new();
        v.push_cells(&[c]);
        v
    }
}

/// Labels keep their slot when deleted, because a label that comes back takes
/// its old position and that decides the order of `__symbols__`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Labels(Vec<(String, bool)>);

impl Labels {
    pub(crate) fn from_source(names: Vec<String>) -> Self {
        let mut l = Labels::default();
        for n in names.iter().rev() {
            l.add(n);
        }
        l
    }

    pub(crate) fn add(&mut self, name: &str) {
        match self.0.iter_mut().find(|(n, _)| n == name) {
            Some((_, live)) => *live = true,
            None => self.0.insert(0, (name.to_owned(), true)),
        }
    }

    pub(crate) fn merge(&mut self, new: &Labels) {
        for n in new.iter() {
            self.add(n);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.0.iter_mut().for_each(|(_, live)| *live = false);
    }

    /// Whether there are labels, counting deleted ones.
    pub(crate) fn ever_any(&self) -> bool {
        !self.0.is_empty()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().filter(|(_, l)| *l).map(|(n, _)| n.as_str())
    }
}

/// A named property.
#[derive(Clone, Debug)]
pub struct Property {
    pub(crate) name: String,
    pub(crate) value: Value,
    pub(crate) labels: Labels,
    pub(crate) deleted: bool,
    pub(crate) spans: Vec<Span>,
}

impl Property {
    pub(crate) fn new(name: impl Into<String>, value: Value) -> Self {
        Property {
            name: name.into(),
            value,
            labels: Labels::default(),
            deleted: false,
            spans: Vec::new(),
        }
    }

    /// The property name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The property value.
    pub fn value(&self) -> &Value {
        &self.value
    }

    /// Labels in front of the property name.
    pub fn labels(&self) -> impl Iterator<Item = &str> {
        self.labels.iter()
    }
}

/// Identifies a node within its [`Tree`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub(crate) usize);

/// A device tree node. Get one with [`Tree::node`].
#[derive(Clone, Debug, Default)]
pub struct Node {
    pub(crate) name: String,
    pub(crate) parent: Option<NodeId>,
    pub(crate) props: Vec<Property>,
    pub(crate) children: Vec<NodeId>,
    pub(crate) labels: Labels,
    pub(crate) deleted: bool,
    pub(crate) omit_if_unused: bool,
    pub(crate) referenced: bool,
    pub(crate) phandle: u32,
    pub(crate) spans: Vec<Span>,
}

impl Node {
    /// The name including the unit address. Empty for the root node.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The name without the unit address.
    pub fn base_name(&self) -> &str {
        self.name.split('@').next().unwrap_or("")
    }

    /// The part of the name after `@`.
    pub fn unit_address(&self) -> Option<&str> {
        self.name.split_once('@').map(|(_, u)| u)
    }

    /// The parent, or `None` for the root node.
    pub fn parent(&self) -> Option<NodeId> {
        self.parent
    }

    /// The labels, in output order.
    pub fn labels(&self) -> impl Iterator<Item = &str> {
        self.labels.iter()
    }

    /// The properties, in output order.
    pub fn properties(&self) -> impl Iterator<Item = &Property> {
        self.props.iter().filter(|p| !p.deleted)
    }

    /// Looks up a property.
    pub fn property(&self, name: &str) -> Option<&Property> {
        self.properties().find(|p| p.name == name)
    }

    pub(crate) fn value(&self, name: &str) -> Option<&Value> {
        self.property(name).map(|p| &p.value)
    }

    pub(crate) fn property_mut(&mut self, name: &str) -> Option<&mut Property> {
        self.props.iter_mut().find(|p| !p.deleted && p.name == name)
    }
}

/// An entry of the memory reservation block.
#[derive(Clone, Debug)]
pub struct Reservation {
    /// Start address.
    pub address: u64,
    /// Length in bytes.
    pub size: u64,
    pub(crate) labels: Vec<String>,
}

impl Reservation {
    /// Creates an entry.
    pub fn new(address: u64, size: u64) -> Self {
        Reservation {
            address,
            size,
            labels: Vec::new(),
        }
    }
}

/// A device tree, with its memory reservations and boot CPU.
#[derive(Clone, Debug)]
pub struct Tree {
    pub(crate) nodes: Vec<Node>,
    /// Memory reservations, in output order.
    pub reservations: Vec<Reservation>,
    /// Physical id of the boot CPU, for the blob header.
    pub boot_cpuid: u32,
    /// Whether this is an overlay (`/plugin/;`), in which references may stay
    /// unresolved.
    pub overlay: bool,
    /// Whether the tree was read from a blob.
    pub(crate) from_blob: bool,
}

pub(crate) const ROOT: NodeId = NodeId(0);

impl Default for Tree {
    fn default() -> Self {
        Self::new()
    }
}

impl Tree {
    /// A tree with only an empty root node.
    pub fn new() -> Self {
        Tree {
            nodes: vec![Node::default()],
            reservations: Vec::new(),
            boot_cpuid: 0,
            overlay: false,
            from_blob: false,
        }
    }

    /// The root node.
    pub fn root(&self) -> NodeId {
        ROOT
    }

    /// Returns a node.
    ///
    /// # Panics
    /// If `id` comes from a different, larger tree.
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.0]
    }

    pub(crate) fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id.0]
    }

    /// The child nodes, in output order.
    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let c = &self.node(id).children;
        c.iter().copied().filter(|c| !self.node(*c).deleted)
    }

    /// Finds a direct child by its full name.
    pub fn child(&self, id: NodeId, name: &str) -> Option<NodeId> {
        self.children(id).find(|c| self.node(*c).name == name)
    }

    /// All nodes, parents before their children.
    pub fn walk(&self) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![ROOT];
        while let Some(id) = stack.pop() {
            out.push(id);
            let at = stack.len();
            stack.extend(self.children(id));
            stack[at..].reverse();
        }
        out
    }

    /// The full path of a node.
    pub fn path(&self, id: NodeId) -> String {
        let mut parts = Vec::new();
        let mut at = id;
        while let Some(p) = self.node(at).parent {
            parts.push(self.node(at).name.as_str());
            at = p;
        }
        if parts.is_empty() {
            return "/".into();
        }
        parts.reverse();
        format!("/{}", parts.join("/"))
    }

    /// Finds a node by full path (`/soc/uart@0`), by label (`uart0`), or by
    /// label and relative path (`soc/uart@0`).
    pub fn find(&self, target: &str) -> Option<NodeId> {
        self.find_with(target, |l| self.find_label(l))
    }

    pub(crate) fn find_with(
        &self,
        target: &str,
        by_label: impl Fn(&str) -> Option<NodeId>,
    ) -> Option<NodeId> {
        let (start, rest) = match target.split_once('/') {
            Some(("", rest)) => (ROOT, rest),
            Some((label, rest)) => (by_label(label)?, rest),
            None => return by_label(target),
        };
        rest.split('/')
            .filter(|p| !p.is_empty())
            .try_fold(start, |at, part| self.child(at, part))
    }

    fn find_label(&self, label: &str) -> Option<NodeId> {
        // Checked in storage order first: most labels are unique, and walking
        // the tree for each lookup would make large sources slow.
        let mut hits = (0..self.nodes.len())
            .map(NodeId)
            .filter(|id| self.node(*id).labels.iter().any(|l| l == label))
            .filter(|id| self.is_attached(*id));
        let first = hits.next()?;
        if hits.next().is_none() {
            return Some(first);
        }
        self.walk()
            .into_iter()
            .find(|id| self.node(*id).labels.iter().any(|l| l == label))
    }

    pub(crate) fn is_attached(&self, mut id: NodeId) -> bool {
        loop {
            let n = self.node(id);
            if n.deleted {
                return false;
            }
            match n.parent {
                Some(p) => id = p,
                None => return id == ROOT,
            }
        }
    }

    pub(crate) fn label_map(&self) -> HashMap<String, NodeId> {
        let mut m = HashMap::new();
        for id in self.walk() {
            for l in self.node(id).labels.iter() {
                m.entry(l.to_owned()).or_insert(id);
            }
        }
        m
    }

    pub(crate) fn alloc(&mut self, node: Node) -> NodeId {
        self.nodes.push(node);
        NodeId(self.nodes.len() - 1)
    }

    /// Adds an empty child node after the existing ones, or returns the child
    /// that already has this name.
    pub fn add_node(&mut self, parent: NodeId, name: &str) -> NodeId {
        if let Some(c) = self.child(parent, name) {
            return c;
        }
        let id = self.alloc(Node {
            name: name.to_owned(),
            parent: Some(parent),
            ..Node::default()
        });
        self.node_mut(parent).children.push(id);
        id
    }

    /// Adds a label to a node.
    pub fn add_label(&mut self, id: NodeId, label: &str) {
        self.node_mut(id).labels.add(label);
    }

    /// Sets a property. A new property goes after the existing ones, an existing
    /// one keeps its place.
    pub fn set_property(&mut self, id: NodeId, name: &str, value: impl Into<Value>) {
        let node = self.node_mut(id);
        match node.property_mut(name) {
            Some(p) => p.value = value.into(),
            None => node.props.push(Property::new(name, value.into())),
        }
        if name == "phandle" || name == "linux,phandle" {
            self.node_mut(id).phandle = 0;
        }
    }

    /// Removes a property. Does nothing if there is none.
    pub fn remove_property(&mut self, id: NodeId, name: &str) {
        if let Some(p) = self.node_mut(id).property_mut(name) {
            p.deleted = true;
            p.labels.clear();
        }
        if name == "phandle" || name == "linux,phandle" {
            self.node_mut(id).phandle = 0;
        }
    }

    /// Removes a node and everything below it. Removing the root node only
    /// empties it.
    pub fn remove_node(&mut self, id: NodeId) {
        self.delete(id);
        self.node_mut(ROOT).deleted = false;
    }

    /// As [`remove_node`](Self::remove_node), but for the source statements,
    /// which can delete the root node as well.
    pub(crate) fn delete(&mut self, id: NodeId) {
        let mut stack = vec![id];
        while let Some(id) = stack.pop() {
            let n = self.node_mut(id);
            n.deleted = true;
            n.labels.clear();
            for p in &mut n.props {
                p.deleted = true;
                p.labels.clear();
            }
            stack.extend(n.children.iter().copied());
        }
    }

    /// Makes the detached node `new` the root node.
    pub(crate) fn adopt_root(&mut self, new: NodeId) {
        let n = std::mem::take(self.node_mut(new));
        for c in &n.children {
            self.node_mut(*c).parent = Some(ROOT);
        }
        *self.node_mut(ROOT) = n;
    }

    /// Merges the detached node `new` into `old`, as a repeated definition does.
    pub(crate) fn merge(&mut self, old: NodeId, new: NodeId) {
        let mut stack = vec![(old, new)];
        while let Some((old, new)) = stack.pop() {
            let n = std::mem::take(self.node_mut(new));
            let o = self.node_mut(old);
            o.deleted = false;
            o.labels.merge(&n.labels);
            o.omit_if_unused |= n.omit_if_unused;
            o.spans.extend(n.spans);
            for np in n.props {
                let op = o.props.iter_mut().find(|p| p.name == np.name);
                match (op, np.deleted) {
                    (Some(op), true) => {
                        op.deleted = true;
                        op.labels.clear();
                    }
                    (None, true) => {}
                    (Some(op), false) => {
                        op.labels.merge(&np.labels);
                        op.value = np.value;
                        op.deleted = false;
                        op.spans = np.spans;
                    }
                    (None, false) => o.props.push(np),
                }
            }
            // Children are matched one at a time, so that two definitions of
            // one child inside `new` end up in the same node.
            let mut index: HashMap<String, NodeId> = HashMap::new();
            for c in self.node(old).children.clone() {
                index.entry(self.node(c).name.clone()).or_insert(c);
            }
            let mut pending = Vec::new();
            for nc in n.children {
                let name = self.node(nc).name.clone();
                match (index.get(&name), self.node(nc).deleted) {
                    (Some(oc), true) => {
                        let oc = *oc;
                        // Merges already queued for this child must land first.
                        self.run_pending(&mut pending);
                        self.remove_node(oc);
                    }
                    (None, true) => {}
                    (Some(oc), false) => pending.push((*oc, nc)),
                    (None, false) => {
                        self.node_mut(nc).parent = Some(old);
                        self.node_mut(old).children.push(nc);
                        index.insert(name, nc);
                    }
                }
            }
            stack.extend(pending.into_iter().rev());
        }
    }

    fn run_pending(&mut self, pending: &mut Vec<(NodeId, NodeId)>) {
        for (o, n) in std::mem::take(pending) {
            self.merge(o, n);
        }
    }

    /// Orders reservations, properties and nodes by name, like `dtc -s`.
    pub fn sort(&mut self) {
        self.reservations.sort_by_key(|r| (r.address, r.size));
        for i in 0..self.nodes.len() {
            let mut n = std::mem::take(&mut self.nodes[i]);
            n.props.sort_by(|a, b| a.name.cmp(&b.name));
            n.children
                .sort_by(|a, b| self.nodes[a.0].name.cmp(&self.nodes[b.0].name));
            self.nodes[i] = n;
        }
    }

    /// The boot CPU that dtc derives from the first node below `/cpus`.
    pub(crate) fn guess_boot_cpuid(&self) -> u32 {
        self.child(ROOT, "cpus")
            .and_then(|c| self.children(c).next())
            .and_then(|c| self.node(c).value("reg")?.as_u32())
            .unwrap_or(0)
    }
}

/// Hands out phandle numbers.
pub(crate) struct PhandleAllocator {
    next: u32,
    used: HashSet<u32>,
}

impl PhandleAllocator {
    pub(crate) fn new(tree: &Tree) -> Self {
        PhandleAllocator {
            next: 1,
            used: tree
                .walk()
                .iter()
                .map(|n| tree.node(*n).phandle)
                .filter(|p| *p != 0)
                .collect(),
        }
    }

    pub(crate) fn allocate(&mut self) -> u32 {
        while self.used.contains(&self.next) {
            self.next += 1;
        }
        self.used.insert(self.next);
        self.next
    }
}
