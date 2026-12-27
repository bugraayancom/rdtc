//! Reading and writing the flattened format.

use crate::diag::{Diagnostic, Error, Kind};
use crate::tree::{Node, NodeId, Property, Reservation, Tree, Value, MAX_DEPTH, ROOT};
use std::collections::HashMap;

const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;

/// How to lay out a blob.
#[derive(Clone, Debug)]
pub struct DtbOptions {
    /// Format version: 1, 2, 3, 16 or 17.
    pub version: u32,
    /// Number of empty memory reservation entries to add.
    pub reserve: usize,
    /// Pad the blob to at least this many bytes.
    pub min_size: usize,
    /// Add this many bytes of padding.
    pub pad: usize,
    /// Pad the blob to a multiple of this. 0 means no alignment.
    pub align: usize,
}

impl Default for DtbOptions {
    fn default() -> Self {
        DtbOptions {
            version: 17,
            reserve: 0,
            min_size: 0,
            pad: 0,
            align: 0,
        }
    }
}

#[derive(Default)]
struct Strings {
    table: Vec<u8>,
    known: HashMap<String, u32>,
}

impl Strings {
    /// Returns the offset of `s`, reusing the tail of an earlier string.
    fn add(&mut self, s: &str) -> u32 {
        if let Some(o) = self.known.get(s) {
            return *o;
        }
        let mut want = s.as_bytes().to_vec();
        want.push(0);
        let mut from = 0;
        let mut found = None;
        while let Some(end) = self.table[from..].iter().position(|c| *c == 0) {
            let end = from + end + 1;
            if self.table[from..end].ends_with(&want) {
                found = Some(end - want.len());
                break;
            }
            from = end;
        }
        let at = found.unwrap_or_else(|| {
            let at = self.table.len();
            self.table.extend_from_slice(&want);
            at
        }) as u32;
        self.known.insert(s.to_owned(), at);
        at
    }
}

struct Writer<'a> {
    tree: &'a Tree,
    version: u32,
    out: Vec<u8>,
    strings: Strings,
}

impl Writer<'_> {
    fn word(&mut self, w: u32) {
        self.out.extend_from_slice(&w.to_be_bytes());
    }

    fn align(&mut self, n: usize) {
        self.out.resize(self.out.len().next_multiple_of(n), 0);
    }

    fn prop(&mut self, name: &str, data: &[u8]) {
        self.word(PROP);
        self.word(data.len() as u32);
        let at = self.strings.add(name);
        self.word(at);
        if self.version < 16 && data.len() >= 8 {
            self.align(8);
        }
        self.out.extend_from_slice(data);
        self.align(4);
    }

    fn node(&mut self, id: NodeId) {
        let n = self.tree.node(id);
        self.word(BEGIN_NODE);
        if self.version < 16 {
            let path = self.tree.path(id);
            self.out.extend_from_slice(path.as_bytes());
        } else {
            self.out.extend_from_slice(n.name.as_bytes());
        }
        self.out.push(0);
        self.align(4);
        for p in n.properties() {
            self.prop(&p.name, &p.value.data);
        }
        // Old versions need the name as a property.
        if self.version < 16 && n.property("name").is_none() {
            let mut name = n.base_name().as_bytes().to_vec();
            name.push(0);
            self.prop("name", &name);
        }
        let children: Vec<_> = self.tree.children(id).collect();
        for c in children {
            self.node(c);
        }
        self.word(END_NODE);
    }
}

impl Tree {
    /// Serializes the tree. Diagnostics are only ever warnings.
    ///
    /// References must have been resolved with [`crate::check`] first.
    pub fn to_dtb(&self, opts: &DtbOptions) -> Result<(Vec<u8>, Vec<Diagnostic>), Error> {
        let (header_len, last_comp) = match opts.version {
            1 => (7, 1),
            2 => (8, 1),
            3 => (9, 1),
            16 => (9, 16),
            17 => (10, 16),
            v => return Err(Error::new(format!("Unknown device tree blob version {v}"))),
        };
        let too_big = || Error::new("The device tree blob would be too large");

        let mut w = Writer {
            tree: self,
            version: opts.version,
            out: Vec::new(),
            strings: Strings::default(),
        };
        // A source can delete even the root node.
        if !self.node(ROOT).deleted {
            w.node(ROOT);
        }
        w.word(END);

        let rsv = (header_len * 4usize).next_multiple_of(8);
        let entries = opts
            .reserve
            .checked_add(self.reservations.len() + 1)
            .filter(|n| *n < (u32::MAX / 16) as usize)
            .ok_or_else(too_big)?;
        let structs = rsv + entries * 16;
        let strings = structs + w.out.len();
        let used = strings + w.strings.table.len();

        let mut diags = Vec::new();
        let mut total = used;
        if opts.min_size > 0 {
            if opts.min_size > used {
                total = opts.min_size;
            } else {
                let min = opts.min_size;
                diags.push(Diagnostic {
                    kind: Kind::Warning,
                    spans: Vec::new(),
                    message: format!("blob size {used} >= minimum size {min}"),
                });
            }
        }
        total = total
            .checked_add(opts.pad)
            .and_then(|t| t.checked_next_multiple_of(opts.align.max(1)))
            .filter(|t| *t <= u32::MAX as usize)
            .ok_or_else(too_big)?;

        let header = [
            MAGIC,
            total as u32,
            structs as u32,
            strings as u32,
            rsv as u32,
            opts.version,
            last_comp,
            self.boot_cpuid,
            w.strings.table.len() as u32,
            w.out.len() as u32,
        ];
        let mut out = Vec::with_capacity(total);
        for h in &header[..header_len] {
            out.extend_from_slice(&h.to_be_bytes());
        }
        out.resize(rsv, 0);
        for r in &self.reservations {
            out.extend_from_slice(&r.address.to_be_bytes());
            out.extend_from_slice(&r.size.to_be_bytes());
        }
        out.resize(structs, 0);
        out.extend_from_slice(&w.out);
        out.extend_from_slice(&w.strings.table);
        out.resize(total, 0);
        Ok((out, diags))
    }

    /// Reads a blob of any version from 1 to 17, or a later compatible one.
    /// Diagnostics are only ever warnings.
    pub fn from_dtb(blob: &[u8]) -> Result<(Tree, Vec<Diagnostic>), Error> {
        let word = |i: usize| {
            Some(u32::from_be_bytes(
                blob.get(i * 4..i * 4 + 4)?.try_into().ok()?,
            ))
        };
        let magic = word(0).ok_or_else(|| Error::new("EOF reading DT blob magic number"))?;
        if magic != MAGIC {
            return Err(Error::new("Blob has incorrect magic number"));
        }
        let total = word(1).ok_or_else(|| Error::new("EOF reading DT blob size"))? as usize;
        if total < 28 {
            return Err(Error::new(format!("DT blob size ({total}) is too small")));
        }
        let blob = blob.get(..total).ok_or_else(|| {
            Error::new(format!(
                "EOF before reading {} bytes of DT blob",
                total as i32
            ))
        })?;
        let field = |i: usize| {
            let b = blob.get(i * 4..i * 4 + 4).and_then(|b| b.try_into().ok());
            b.map(u32::from_be_bytes)
                .ok_or_else(|| Error::new("DT blob is too small for its header"))
        };
        let section = |i: usize, what: &str| {
            let at = field(i)? as usize;
            blob.get(at..)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::new(format!("{what} offset exceeds total size")))
        };
        let rsv = section(4, "Mem Reserve structure")?;
        let structs = section(2, "DT structure")?;
        // An empty string table may sit at the very end.
        let str_at = field(3)? as usize;
        let mut strings = blob
            .get(str_at..)
            .ok_or_else(|| Error::new("String table offset exceeds total size"))?;
        let version = field(5)?;
        if version >= 3 {
            let len = field(8)? as usize;
            strings = strings
                .get(..len)
                .ok_or_else(|| Error::new("String table extends past total size"))?;
        }
        // Like dtc, this accepts a size that is too small: FDT_END is what ends
        // the block.
        if version >= 17 && field(9)? as usize > structs.len() {
            return Err(Error::new("Structure block extends past total size"));
        }

        let mut tree = Tree::new();
        tree.from_blob = true;
        if version >= 2 {
            tree.boot_cpuid = field(7)?;
        }
        let mut r = Reader { data: rsv, pos: 0 };
        loop {
            let (address, size) = (r.word64()?, r.word64()?);
            if size == 0 {
                break;
            }
            tree.reservations.push(Reservation::new(address, size));
        }

        let mut r = Reader {
            data: structs,
            pos: 0,
        };
        let mut diags = Vec::new();
        r.nodes(&mut tree, strings, version, &mut diags)?;
        if r.word()? != END {
            return Err(Error::new("Device tree blob doesn't end with FDT_END"));
        }
        // Only overlays carry these tables.
        tree.overlay = ["__fixups__", "__local_fixups__"]
            .iter()
            .any(|n| tree.child(ROOT, n).is_some());
        Ok((tree, diags))
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.pos.checked_add(n);
        let b = end
            .and_then(|e| self.data.get(self.pos..e))
            .ok_or_else(|| Error::new("Premature end of data parsing flat device tree"))?;
        self.pos += n;
        Ok(b)
    }

    fn word(&mut self) -> Result<u32, Error> {
        Ok(self.bytes(4)?.iter().fold(0, |v, b| v << 8 | u32::from(*b)))
    }

    fn word64(&mut self) -> Result<u64, Error> {
        Ok(u64::from(self.word()?) << 32 | u64::from(self.word()?))
    }

    fn align(&mut self, n: usize) {
        self.pos = self.pos.next_multiple_of(n);
    }

    fn name(&mut self) -> Result<String, Error> {
        let rest = self.data.get(self.pos..).unwrap_or(&[]);
        let len = rest.iter().position(|c| *c == 0).unwrap_or(rest.len());
        let s = to_name(self.bytes(len)?)?;
        self.bytes(1)?;
        self.align(4);
        Ok(s)
    }

    fn property(&mut self, strings: &[u8], version: u32) -> Result<Property, Error> {
        let len = self.word()? as usize;
        let at = self.word()?;
        let rest = strings.get(at as usize..).unwrap_or(&[]);
        let end = rest.iter().position(|c| *c == 0).ok_or_else(|| {
            Error::new(format!("String offset {} overruns string table", at as i32))
        })?;
        let name = to_name(&rest[..end])?;
        if version < 16 && len >= 8 {
            self.align(8);
        }
        let mut value = Value::new();
        value.push_bytes(self.bytes(len)?);
        self.align(4);
        Ok(Property::new(name, value))
    }

    /// Reads the root node and everything below it.
    fn nodes(
        &mut self,
        tree: &mut Tree,
        strings: &[u8],
        version: u32,
        diags: &mut Vec<Diagnostic>,
    ) -> Result<(), Error> {
        let tag = self.word()?;
        if tag != BEGIN_NODE {
            return Err(Error::new(format!(
                "Device tree blob doesn't begin with FDT_BEGIN_NODE (begins with 0x{tag:08x})"
            )));
        }
        let name = self.name()?;
        let full = if version < 16 { "/" } else { "" };
        tree.node_mut(ROOT).name = name.strip_prefix(full).unwrap_or(&name).to_owned();
        let mut misplaced = false;
        let mut open = vec![ROOT];
        // Old versions store the full path of each node.
        let mut paths = vec![name];
        while let Some(&at) = open.last() {
            match self.word()? {
                BEGIN_NODE => {
                    let mut name = self.name()?;
                    if version < 16 {
                        let parent = paths.last().map_or("", String::as_str);
                        let Some(rest) = name.strip_prefix(parent) else {
                            return Err(Error::new(format!(
                                "Path \"{name}\" is not valid as a child of \"{parent}\""
                            )));
                        };
                        let mut rest = rest.chars();
                        if parent != "/" {
                            rest.next();
                        }
                        let rest = rest.as_str().to_owned();
                        paths.push(std::mem::replace(&mut name, rest));
                    }
                    if open.len() > MAX_DEPTH {
                        return Err(Error::new("Nodes nested too deeply"));
                    }
                    let id = tree.alloc(Node {
                        name,
                        parent: Some(at),
                        ..Node::default()
                    });
                    tree.node_mut(at).children.push(id);
                    open.push(id);
                }
                END_NODE => {
                    open.pop();
                    paths.pop();
                }
                PROP => {
                    let p = self.property(strings, version)?;
                    let n = tree.node_mut(at);
                    misplaced |= !n.children.is_empty();
                    n.props.push(p);
                }
                NOP if version < 16 => {
                    diags.push(warning("NOP tag found in flat tree version <16"));
                }
                NOP => {}
                END => return Err(Error::new("Premature FDT_END in device tree blob")),
                w => {
                    return Err(Error::new(format!(
                        "Invalid opcode word {w:08x} in device tree blob"
                    )))
                }
            }
        }
        if misplaced {
            let m = "Flat tree input has subnodes preceding a property.";
            diags.push(warning(m));
        }
        Ok(())
    }
}

fn warning(message: &str) -> Diagnostic {
    Diagnostic {
        kind: Kind::Warning,
        spans: Vec::new(),
        message: message.into(),
    }
}

fn to_name(b: &[u8]) -> Result<String, Error> {
    String::from_utf8(b.to_vec())
        .map_err(|_| Error::new("Name in device tree blob is not valid text"))
}
