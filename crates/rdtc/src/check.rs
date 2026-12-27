//! Tree checks, and the reference resolution that depends on them.

use crate::diag::{Diagnostic, Error, Kind, Span};
use crate::overlay;
use crate::rules;
use crate::tree::{Mark, NodeId, PhandleAllocator, Tree};
use std::collections::HashMap;

/// Which properties an automatically assigned phandle is stored in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhandleFormat {
    /// Only `phandle`.
    #[default]
    Epapr,
    /// Only `linux,phandle`.
    Legacy,
    /// Both.
    Both,
}

/// Settings for [`check`].
#[derive(Clone, Debug)]
pub struct CheckOptions {
    /// Add `__symbols__`, like `dtc -@`.
    pub symbols: bool,
    /// Add labels to `aliases`, like `dtc -A`.
    pub auto_alias: bool,
    /// Add fixup tables even if the tree is not an overlay, like `dtc -L`.
    pub local_fixups: bool,
    /// Where new phandles are stored.
    pub phandle_format: PhandleFormat,
    /// Carry on when a check reports an error, like `dtc -f`.
    pub force: bool,
    levels: Vec<(bool, bool)>,
}

impl Default for CheckOptions {
    fn default() -> Self {
        CheckOptions {
            symbols: false,
            auto_alias: false,
            local_fixups: false,
            phandle_format: PhandleFormat::default(),
            force: false,
            levels: rules::RULES.iter().map(|r| (r.warn, r.error)).collect(),
        }
    }
}

fn index(name: &str) -> Option<usize> {
    rules::RULES.iter().position(|r| r.name == name)
}

impl CheckOptions {
    /// Names of all checks.
    pub fn check_names() -> impl Iterator<Item = &'static str> {
        rules::RULES.iter().map(|r| r.name)
    }

    /// Turns a check on or off as a warning, like `dtc -W name` and
    /// `-W no-name`. Turning one on also turns on the checks it depends on.
    /// Turning one off also turns off the checks that depend on it.
    pub fn set_warning(&mut self, name: &str, on: bool) -> Result<(), Error> {
        self.set(name, true, false, on)
    }

    /// Like [`Self::set_warning`], for `dtc -E`.
    pub fn set_error(&mut self, name: &str, on: bool) -> Result<(), Error> {
        self.set(name, false, true, on)
    }

    fn set(&mut self, name: &str, warn: bool, error: bool, on: bool) -> Result<(), Error> {
        let i =
            index(name).ok_or_else(|| Error::new(format!("Unrecognized check name \"{name}\"")))?;
        let mut stack = vec![i];
        while let Some(i) = stack.pop() {
            let level = &mut self.levels[i];
            level.0 = if warn { on } else { level.0 };
            level.1 = if error { on } else { level.1 };
            for (j, r) in rules::RULES.iter().enumerate() {
                let linked = if on {
                    rules::RULES[i].needs.contains(&r.name)
                } else {
                    r.needs.contains(&rules::RULES[i].name)
                };
                let (w, e) = self.levels[j];
                if linked && ((warn && w != on) || (error && e != on)) {
                    stack.push(j);
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Status {
    NotRun,
    Passed,
    Failed,
}

/// The kind of bus a node is the bridge of.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Bus {
    Pci,
    Simple,
    I2c,
    Spi,
}

/// What the rules work on.
pub(crate) struct Ctx<'a> {
    pub(crate) tree: &'a mut Tree,
    pub(crate) opts: &'a CheckOptions,
    pub(crate) alloc: PhandleAllocator,
    pub(crate) labels: HashMap<String, NodeId>,
    /// `#address-cells` and `#size-cells`, where present.
    pub(crate) cells: Vec<(Option<u32>, Option<u32>)>,
    pub(crate) bus: Vec<Option<Bus>>,
    pub(crate) phandles: HashMap<u32, NodeId>,
    /// Main use of each label, with a description.
    pub(crate) label_uses: HashMap<String, (LabelPlace, String)>,
    failures: Vec<(Vec<Span>, String)>,
}

/// Something that can carry a label: a node, a property, or its value.
#[derive(Clone, PartialEq)]
pub(crate) enum LabelPlace {
    Node(NodeId),
    Property(NodeId, usize),
    Value(NodeId, usize, usize),
}

impl Ctx<'_> {
    pub(crate) fn fail(&mut self, id: NodeId, message: impl AsRef<str>) {
        let spans = self.tree.node(id).spans.clone();
        let text = format!("{}: {}", self.tree.path(id), message.as_ref());
        self.failures.push((spans, text));
    }

    pub(crate) fn fail_prop(&mut self, id: NodeId, prop: &str, message: impl AsRef<str>) {
        let n = self.tree.node(id);
        let spans = n.property(prop).map_or(Vec::new(), |p| p.spans.clone());
        self.fail_spans(id, prop, spans, message);
    }

    pub(crate) fn fail_spans(
        &mut self,
        id: NodeId,
        prop: &str,
        spans: Vec<Span>,
        message: impl AsRef<str>,
    ) {
        let text = format!("{}:{prop}: {}", self.tree.path(id), message.as_ref());
        self.failures.push((spans, text));
    }

    pub(crate) fn resolve(&self, target: &str) -> Option<NodeId> {
        self.tree.find_with(target, |l| self.labels.get(l).copied())
    }

    pub(crate) fn addr_cells(&self, id: NodeId) -> u32 {
        self.cells[id.0].0.unwrap_or(2)
    }

    pub(crate) fn size_cells(&self, id: NodeId) -> u32 {
        self.cells[id.0].1.unwrap_or(1)
    }

    /// The node with this phandle, unless it was omitted.
    pub(crate) fn node_by_phandle(&self, phandle: u32) -> Option<NodeId> {
        let id = self.phandles.get(&phandle).copied();
        id.filter(|id| self.tree.is_attached(*id))
    }

    pub(crate) fn phandle_of(&mut self, id: NodeId) -> u32 {
        let p = overlay::phandle_of(self.tree, &mut self.alloc, self.opts.phandle_format, id);
        self.phandles.insert(p, id);
        p
    }
}

struct Runner<'a, 'b> {
    ctx: Ctx<'a>,
    status: Vec<Status>,
    diags: &'b mut Vec<Diagnostic>,
}

impl Runner<'_, '_> {
    fn report(&mut self, rule: usize, spans: Vec<Span>, message: String) {
        let (warn, error) = self.ctx.opts.levels[rule];
        let name = rules::RULES[rule].name;
        let kind = match (warn, error) {
            (_, true) => Kind::CheckError(name),
            (true, _) => Kind::CheckWarning(name),
            _ => return,
        };
        self.diags.push(Diagnostic {
            kind,
            spans,
            message,
        });
    }

    /// Runs a rule after the ones it needs. Returns whether an error came up.
    fn run(&mut self, i: usize) -> bool {
        let is_error = self.ctx.opts.levels[i].1;
        if self.status[i] != Status::NotRun {
            return self.status[i] != Status::Passed && is_error;
        }
        let rule = &rules::RULES[i];
        let mut error = false;
        let mut blocked = false;
        for need in rule.needs {
            let Some(j) = index(need) else { continue };
            error = error || self.run(j);
            if self.status[j] != Status::Passed {
                blocked = true;
                if !error {
                    self.report(i, Vec::new(), format!("Failed prerequisite '{need}'"));
                }
            }
        }
        if blocked {
            self.status[i] = Status::Failed;
        } else {
            if let Some(prepare) = rule.prepare {
                prepare(&mut self.ctx);
            }
            for id in self.ctx.tree.walk() {
                if !self.ctx.tree.node(id).deleted {
                    (rule.run)(&mut self.ctx, id);
                }
            }
            let failures = std::mem::take(&mut self.ctx.failures);
            self.status[i] = if failures.is_empty() {
                Status::Passed
            } else {
                Status::Failed
            };
            for (spans, message) in failures {
                self.report(i, spans, message);
            }
        }
        error || (self.status[i] != Status::Passed && is_error)
    }
}

/// Checks a parsed tree, assigns phandles, fills in references, drops unused
/// `/omit-if-no-ref/` nodes, and adds the tables that `opts` asks for.
///
/// Run this once on every tree before writing it out. The returned diagnostics
/// are warnings, plus the errors that `force` skipped over.
pub fn check(tree: &mut Tree, opts: &CheckOptions) -> Result<Vec<Diagnostic>, Error> {
    let mut diags = Vec::new();
    let count = tree.nodes.len();
    let mut runner = Runner {
        ctx: Ctx {
            alloc: PhandleAllocator::new(tree),
            labels: tree.label_map(),
            cells: vec![(None, None); count],
            bus: vec![None; count],
            phandles: HashMap::new(),
            label_uses: HashMap::new(),
            failures: Vec::new(),
            tree,
            opts,
        },
        status: vec![Status::NotRun; rules::RULES.len()],
        diags: &mut diags,
    };
    let enabled = |i: &usize| opts.levels[*i].0 || opts.levels[*i].1;
    // The first rule with an error ends the run.
    let failed = (0..rules::RULES.len())
        .filter(enabled)
        .any(|i| runner.run(i));
    let mut alloc = runner.ctx.alloc;
    if failed {
        if !opts.force {
            let mut e = Error::new("Input tree has errors, aborting (use -f to force output)");
            e.diagnostics = diags;
            e.checks_failed = true;
            return Err(e);
        }
        diags.push(Diagnostic {
            kind: Kind::Warning,
            spans: Vec::new(),
            message: "Input tree has errors, output forced".into(),
        });
    }
    match overlay::generate(tree, opts, &mut alloc, &mut diags) {
        Ok(()) => Ok(diags),
        Err(mut e) => {
            e.diagnostics.splice(0..0, diags);
            Err(e)
        }
    }
}

/// Inserts the text of a path reference, moving everything after it.
pub(crate) fn fill_path(tree: &mut Tree, id: NodeId, prop: usize, mark: usize, path: &str) {
    let v = &mut tree.node_mut(id).props[prop].value;
    let at = v.marks[mark].0;
    v.data
        .splice(at..at, path.bytes().chain(std::iter::once(0)));
    for (o, _) in &mut v.marks[mark + 1..] {
        *o += path.len() + 1;
    }
    v.marks[mark].1 = Mark::Str;
}
