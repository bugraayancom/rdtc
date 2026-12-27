//! The individual checks, in the order they run.

use crate::check::{fill_path, Bus, Ctx, LabelPlace};
use crate::tree::{Mark, NodeId, PhandleAllocator, Value, ROOT};

type Run = fn(&mut Ctx, NodeId);

pub(crate) struct Rule {
    pub(crate) name: &'static str,
    pub(crate) warn: bool,
    pub(crate) error: bool,
    /// Rules that must pass first.
    pub(crate) needs: &'static [&'static str],
    pub(crate) prepare: Option<fn(&mut Ctx)>,
    pub(crate) run: Run,
}

// A macro because old compilers do not allow such function pointers in `const fn`.
macro_rules! rule {
    ($name:expr, $level:expr, $needs:expr, $run:expr $(,)?) => {
        Rule {
            name: $name,
            warn: $level.0,
            error: $level.1,
            needs: $needs,
            prepare: None,
            run: $run,
        }
    };
}

const OFF: (bool, bool) = (false, false);
const W: (bool, bool) = (true, false);
const E: (bool, bool) = (false, true);

macro_rules! cell {
    ($name:literal, $prop:literal) => {
        rule!($name, W, &[], |c, id| is_cell(c, id, $prop))
    };
}

macro_rules! string {
    ($name:literal, $prop:literal) => {
        rule!($name, W, &[], |c, id| is_string(c, id, $prop))
    };
}

/// A property holding phandles with arguments, and the check that the provider's
/// `#...-cells` property is a cell.
macro_rules! provider {
    ($name:literal, $prop:literal, $is_cell:literal, $cells:literal, $optional:literal) => {
        rule!($name, W, &[$is_cell, "phandle_references"], |c, id| {
            phandle_args(c, id, $prop, $cells, $optional)
        })
    };
}

pub(crate) const RULES: &[Rule] = &[
    rule!("duplicate_node_names", E, &[], duplicate_node_names),
    rule!("duplicate_property_names", E, &[], duplicate_property_names),
    rule!("node_name_chars", E, &[], |c, id| {
        let name = c.tree.node(id).name.clone();
        let ok = |ch: char| ch.is_ascii_alphanumeric() || ",._+-@".contains(ch);
        if let Some(bad) = name.chars().find(|ch| !ok(*ch)) {
            c.fail(id, format!("Bad character '{bad}' in node name"));
        }
    }),
    rule!("node_name_format", E, &["node_name_chars"], |c, id| {
        if c.tree.node(id).name.matches('@').count() > 1 {
            c.fail(id, "multiple '@' characters in node name");
        }
    }),
    rule!("node_name_not_empty", E, &["node_name_chars"], |c, id| {
        if id != ROOT && c.tree.node(id).base_name().is_empty() {
            c.fail(id, "Empty node name");
        }
    }),
    rule!("property_name_chars", E, &[], |c, id| {
        let ok = |ch: char| ch.is_ascii_alphanumeric() || ",._+*#?-".contains(ch);
        bad_property_char(c, id, ok);
    }),
    rule!("name_is_string", E, &[], |c, id| is_string(c, id, "name")),
    rule!("name_properties", E, &["name_is_string"], name_properties),
    rule!("node_name_vs_property_name", W, &[], |c, id| {
        let Some(parent) = c.tree.node(id).parent else {
            return;
        };
        if c.tree
            .node(parent)
            .property(&c.tree.node(id).name)
            .is_some()
        {
            c.fail(id, "node name and property name conflict");
        }
    }),
    Rule {
        name: "duplicate_label",
        warn: false,
        error: true,
        needs: &[],
        prepare: Some(find_labels),
        run: duplicate_label,
    },
    Rule {
        name: "explicit_phandles",
        warn: false,
        error: true,
        needs: &[],
        prepare: Some(|c| {
            c.phandles.clear();
            for n in &mut c.tree.nodes {
                n.phandle = 0;
            }
        }),
        run: explicit_phandles,
    },
    Rule {
        name: "phandle_references",
        warn: false,
        error: true,
        needs: &["duplicate_node_names", "explicit_phandles"],
        prepare: Some(|c| c.alloc = PhandleAllocator::new(c.tree)),
        run: phandle_references,
    },
    rule!(
        "path_references",
        E,
        &["duplicate_node_names"],
        path_references,
    ),
    rule!(
        "omit_unused_nodes",
        E,
        &["phandle_references", "path_references"],
        |c, id| {
            let n = c.tree.node(id);
            // Labelled nodes can be referenced from overlays later.
            let exported = c.opts.symbols && n.labels.ever_any();
            if n.omit_if_unused && !n.referenced && !exported {
                c.tree.delete(id);
            }
        },
    ),
    cell!("address_cells_is_cell", "#address-cells"),
    cell!("size_cells_is_cell", "#size-cells"),
    string!("device_type_is_string", "device_type"),
    string!("model_is_string", "model"),
    string!("status_is_string", "status"),
    string!("label_is_string", "label"),
    rule!("compatible_is_string_list", W, &[], |c, id| {
        is_string_list(c, id, "compatible")
    }),
    rule!("names_is_string_list", W, &[], |c, id| {
        for name in prop_names(c, id, |n| n.ends_with("-names")) {
            is_string_list(c, id, &name);
        }
    }),
    rule!("property_name_chars_strict", OFF, &[], |c, id| {
        // Too well established to complain about.
        for name in prop_names(c, id, |name| name != "device_type") {
            let strict = |ch: char| ch.is_ascii_alphanumeric() || ch == ',' || ch == '-';
            let Some(at) = name.find(|ch| !strict(ch)) else {
                continue;
            };
            // `#` may start the name, or follow a vendor prefix.
            let mut rest = &name[at..];
            if rest.starts_with('#') && (at == 0 || name[..at].ends_with(',')) {
                rest = rest[1..].trim_start_matches(strict);
            }
            if let Some(bad) = rest.chars().next() {
                let m = format!("Character '{bad}' not recommended in property name");
                c.fail_prop(id, &name, m);
            }
        }
    }),
    rule!("node_name_chars_strict", OFF, &[], |c, id| {
        let name = c.tree.node(id).base_name().to_owned();
        let ok = |ch: char| ch.is_ascii_alphanumeric() || ",-".contains(ch);
        if let Some(bad) = name.chars().find(|ch| !ok(*ch)) {
            let m = format!("Character '{bad}' not recommended in node name");
            c.fail(id, m);
        }
    }),
    rule!(
        "addr_size_cells",
        W,
        &["address_cells_is_cell", "size_cells_is_cell"],
        |c, id| {
            let get = |n: &str| c.tree.node(id).value(n).and_then(Value::as_u32);
            c.cells[id.0] = (get("#address-cells"), get("#size-cells"));
        },
    ),
    rule!("reg_format", W, &["addr_size_cells"], reg_format),
    rule!("ranges_format", W, &["addr_size_cells"], |c, id| {
        ranges_format(c, id, "ranges")
    }),
    rule!("dma_ranges_format", W, &["addr_size_cells"], |c, id| {
        ranges_format(c, id, "dma-ranges")
    }),
    rule!("unit_address_vs_reg", W, &[], unit_address_vs_reg),
    rule!(
        "unit_address_format",
        W,
        &["node_name_format", "pci_bridge", "simple_bus_bridge"],
        unit_address_format,
    ),
    rule!(
        "pci_bridge",
        W,
        &["device_type_is_string", "addr_size_cells"],
        pci_bridge,
    ),
    rule!(
        "simple_bus_bridge",
        W,
        &["addr_size_cells", "compatible_is_string_list"],
        |c, id| {
            if has_compatible(c, id, "simple-bus") {
                c.bus[id.0] = Some(Bus::Simple);
            }
        },
    ),
    rule!(
        "pci_device_reg",
        W,
        &["reg_format", "pci_bridge"],
        pci_device_reg,
    ),
    rule!(
        "pci_device_bus_num",
        W,
        &["reg_format", "pci_bridge"],
        pci_device_bus_num,
    ),
    rule!(
        "simple_bus_reg",
        W,
        &["reg_format", "simple_bus_bridge"],
        simple_bus_reg,
    ),
    rule!("i2c_bus_bridge", W, &["addr_size_cells"], i2c_bus_bridge),
    rule!(
        "i2c_bus_reg",
        W,
        &["reg_format", "i2c_bus_bridge"],
        i2c_bus_reg,
    ),
    rule!("spi_bus_bridge", W, &["addr_size_cells"], spi_bus_bridge),
    rule!(
        "spi_bus_reg",
        W,
        &["reg_format", "spi_bus_bridge"],
        spi_bus_reg,
    ),
    rule!(
        "avoid_default_addr_size",
        W,
        &["addr_size_cells"],
        avoid_default_addr_size,
    ),
    rule!(
        "avoid_unnecessary_addr_size",
        W,
        &["avoid_default_addr_size"],
        avoid_unnecessary_addr_size,
    ),
    rule!(
        "unique_unit_address",
        W,
        &["avoid_default_addr_size"],
        |c, id| unique_unit_address(c, id, false),
    ),
    rule!(
        "unique_unit_address_if_enabled",
        OFF,
        &["avoid_default_addr_size"],
        |c, id| unique_unit_address(c, id, true),
    ),
    rule!("obsolete_chosen_interrupt_controller", W, &[], |c, id| {
        if id != ROOT {
            return;
        }
        let chosen = c.tree.child(ROOT, "chosen").map(|n| c.tree.node(n));
        if let Some(p) = chosen.and_then(|n| n.property("interrupt-controller")) {
            let spans = p.spans.clone();
            let m = "/chosen has obsolete \"interrupt-controller\" property";
            c.fail_spans(id, "interrupt-controller", spans, m);
        }
    }),
    rule!("chosen_node_is_root", W, &[], |c, id| {
        let n = c.tree.node(id);
        if n.name == "chosen" && n.parent != Some(ROOT) {
            c.fail(id, "chosen node must be at root node");
        }
    }),
    rule!("chosen_node_bootargs", W, &[], |c, id| {
        if c.tree.node(id).name == "chosen" {
            is_string(c, id, "bootargs");
        }
    }),
    rule!("chosen_node_stdout_path", W, &[], |c, id| {
        if c.tree.node(id).name != "chosen" {
            return;
        }
        if c.tree.node(id).property("stdout-path").is_some() {
            is_string(c, id, "stdout-path");
        } else if c.tree.node(id).property("linux,stdout-path").is_some() {
            c.fail_prop(id, "linux,stdout-path", "Use 'stdout-path' instead");
        }
    }),
    provider!(
        "clocks_property",
        "clocks",
        "clocks_is_cell",
        "#clock-cells",
        false
    ),
    cell!("clocks_is_cell", "#clock-cells"),
    provider!(
        "cooling_device_property",
        "cooling-device",
        "cooling_device_is_cell",
        "#cooling-cells",
        false
    ),
    cell!("cooling_device_is_cell", "#cooling-cells"),
    provider!("dmas_property", "dmas", "dmas_is_cell", "#dma-cells", false),
    cell!("dmas_is_cell", "#dma-cells"),
    provider!(
        "hwlocks_property",
        "hwlocks",
        "hwlocks_is_cell",
        "#hwlock-cells",
        false
    ),
    cell!("hwlocks_is_cell", "#hwlock-cells"),
    provider!(
        "interrupts_extended_property",
        "interrupts-extended",
        "interrupts_extended_is_cell",
        "#interrupt-cells",
        false
    ),
    cell!("interrupts_extended_is_cell", "#interrupt-cells"),
    provider!(
        "io_channels_property",
        "io-channels",
        "io_channels_is_cell",
        "#io-channel-cells",
        false
    ),
    cell!("io_channels_is_cell", "#io-channel-cells"),
    provider!(
        "iommus_property",
        "iommus",
        "iommus_is_cell",
        "#iommu-cells",
        false
    ),
    cell!("iommus_is_cell", "#iommu-cells"),
    provider!(
        "mboxes_property",
        "mboxes",
        "mboxes_is_cell",
        "#mbox-cells",
        false
    ),
    cell!("mboxes_is_cell", "#mbox-cells"),
    provider!(
        "msi_parent_property",
        "msi-parent",
        "msi_parent_is_cell",
        "#msi-cells",
        true
    ),
    cell!("msi_parent_is_cell", "#msi-cells"),
    provider!(
        "mux_controls_property",
        "mux-controls",
        "mux_controls_is_cell",
        "#mux-control-cells",
        false
    ),
    cell!("mux_controls_is_cell", "#mux-control-cells"),
    provider!("phys_property", "phys", "phys_is_cell", "#phy-cells", false),
    cell!("phys_is_cell", "#phy-cells"),
    provider!(
        "power_domains_property",
        "power-domains",
        "power_domains_is_cell",
        "#power-domain-cells",
        false
    ),
    cell!("power_domains_is_cell", "#power-domain-cells"),
    provider!("pwms_property", "pwms", "pwms_is_cell", "#pwm-cells", false),
    cell!("pwms_is_cell", "#pwm-cells"),
    provider!(
        "resets_property",
        "resets",
        "resets_is_cell",
        "#reset-cells",
        false
    ),
    cell!("resets_is_cell", "#reset-cells"),
    provider!(
        "sound_dai_property",
        "sound-dai",
        "sound_dai_is_cell",
        "#sound-dai-cells",
        false
    ),
    cell!("sound_dai_is_cell", "#sound-dai-cells"),
    provider!(
        "thermal_sensors_property",
        "thermal-sensors",
        "thermal_sensors_is_cell",
        "#thermal-sensor-cells",
        false
    ),
    cell!("thermal_sensors_is_cell", "#thermal-sensor-cells"),
    rule!("deprecated_gpio_property", OFF, &[], |c, id| {
        for name in prop_names(c, id, |n| is_gpio(n) && n.ends_with("gpio")) {
            c.fail_prop(
                id,
                &name,
                "'[*-]gpio' is deprecated, use '[*-]gpios' instead",
            );
        }
    }),
    rule!("gpios_property", W, &["phandle_references"], |c, id| {
        // The property that marks a GPIO hog has other contents.
        if c.tree.node(id).property("gpio-hog").is_some() {
            return;
        }
        for name in prop_names(c, id, is_gpio) {
            phandle_args(c, id, &name, "#gpio-cells", false);
        }
    }),
    rule!(
        "interrupts_property",
        W,
        &["phandle_references"],
        interrupts_property,
    ),
    rule!(
        "interrupt_provider",
        W,
        &["interrupts_extended_is_cell"],
        interrupt_provider,
    ),
    rule!(
        "interrupt_map",
        W,
        &[
            "phandle_references",
            "addr_size_cells",
            "interrupt_provider",
        ],
        interrupt_map,
    ),
    rule!("alias_paths", W, &[], alias_paths),
    rule!("graph_nodes", W, &[], graph_nodes),
    rule!("graph_port", W, &["graph_nodes"], graph_port),
    rule!("graph_endpoint", W, &["graph_nodes"], graph_endpoint),
    rule!("always_fail", OFF, &[], |c, id| {
        c.fail(id, "always_fail check");
    }),
];

fn prop_names(c: &Ctx, id: NodeId, f: impl Fn(&str) -> bool) -> Vec<String> {
    let props = c.tree.node(id).properties();
    props
        .filter(|p| f(&p.name))
        .map(|p| p.name.clone())
        .collect()
}

fn value(c: &Ctx, id: NodeId, name: &str) -> Option<Value> {
    c.tree.node(id).value(name).cloned()
}

fn has(c: &Ctx, id: NodeId, name: &str) -> bool {
    c.tree.node(id).property(name).is_some()
}

fn children(c: &Ctx, id: NodeId) -> Vec<NodeId> {
    c.tree.children(id).collect()
}

fn is_cell(c: &mut Ctx, id: NodeId, name: &str) {
    if c.tree
        .node(id)
        .value(name)
        .is_some_and(|v| v.data.len() != 4)
    {
        c.fail_prop(id, name, "property is not a single cell");
    }
}

fn one_string(v: &Value) -> bool {
    let nul = v.data.iter().position(|b| *b == 0);
    nul.is_some_and(|n| n + 1 == v.data.len())
}

fn is_string(c: &mut Ctx, id: NodeId, name: &str) {
    if c.tree.node(id).value(name).is_some_and(|v| !one_string(v)) {
        c.fail_prop(id, name, "property is not a string");
    }
}

fn is_string_list(c: &mut Ctx, id: NodeId, name: &str) {
    let v = c.tree.node(id).value(name);
    if v.is_some_and(|v| v.data.last().is_some_and(|b| *b != 0)) {
        c.fail_prop(id, name, "property is not a string list");
    }
}

fn has_compatible(c: &Ctx, id: NodeId, want: &str) -> bool {
    let v = c.tree.node(id).value("compatible");
    v.is_some_and(|v| v.data.split(|b| *b == 0).any(|s| s == want.as_bytes()))
}

fn bad_property_char(c: &mut Ctx, id: NodeId, ok: impl Fn(char) -> bool) {
    for name in prop_names(c, id, |_| true) {
        if let Some(bad) = name.chars().find(|ch| !ok(*ch)) {
            let m = format!("Bad character '{bad}' in property name");
            c.fail_prop(id, &name, m);
        }
    }
}

fn duplicate_node_names(c: &mut Ctx, id: NodeId) {
    // A `/delete-node/` in the same block as the node counts as a duplicate, so
    // this looks at deleted nodes too.
    let all = c.tree.node(id).children.clone();
    let mut names = std::collections::HashMap::<String, Vec<usize>>::new();
    for (i, n) in all.iter().enumerate() {
        let name = c.tree.node(*n).name.clone();
        names.entry(name).or_default().push(i);
    }
    for (i, n) in all.iter().enumerate() {
        if c.tree.node(*n).deleted {
            continue;
        }
        let same = names
            .get(&c.tree.node(*n).name)
            .cloned()
            .unwrap_or_default();
        for j in same.into_iter().filter(|j| *j > i) {
            c.fail(all[j], "Duplicate node name");
        }
    }
}

fn duplicate_property_names(c: &mut Ctx, id: NodeId) {
    let props: Vec<_> = c.tree.node(id).properties().cloned().collect();
    let mut left = std::collections::HashMap::<&str, usize>::new();
    for p in &props {
        *left.entry(&p.name).or_default() += 1;
    }
    for p in &props {
        // Every copy is reported once, except the last.
        let n = left.entry(&p.name).or_default();
        *n -= 1;
        if *n == 0 {
            continue;
        }
        c.fail_spans(id, &p.name, p.spans.clone(), "Duplicate property name");
    }
}

fn name_properties(c: &mut Ctx, id: NodeId) {
    let Some(v) = value(c, id, "name") else {
        return;
    };
    let base = c.tree.node(id).base_name().as_bytes();
    let given = v.data.strip_suffix(&[0]).unwrap_or(&v.data);
    if given == base {
        // The name is implied by the node, so the property is redundant.
        c.tree.remove_property(id, "name");
    } else {
        let given = String::from_utf8_lossy(given).into_owned();
        let m = format!("\"name\" property is incorrect (\"{given}\" instead of base node name)");
        c.fail(id, m);
    }
}

/// Everything in a node that carries a label.
fn label_uses(c: &Ctx, id: NodeId) -> Vec<(String, LabelPlace, String)> {
    let mut uses = Vec::new();
    let path = c.tree.path(id);
    let n = c.tree.node(id);
    for l in n.labels() {
        uses.push((l.to_owned(), LabelPlace::Node(id), path.clone()));
    }
    for (i, p) in n.props.iter().enumerate().filter(|(_, p)| !p.deleted) {
        let text = format!("'{}' in {path}", p.name);
        for l in p.labels() {
            uses.push((l.to_owned(), LabelPlace::Property(id, i), text.clone()));
        }
        for (j, (_, m)) in p.value.marks.iter().enumerate() {
            if let Mark::Label(l) = m {
                let text = format!("value of {text}");
                uses.push((l.clone(), LabelPlace::Value(id, i, j), text));
            }
        }
    }
    uses
}

/// Finds the main use of each label: nodes come before properties, and those
/// before values.
fn find_labels(c: &mut Ctx) {
    let walk = c.tree.walk();
    let uses: Vec<_> = walk.iter().flat_map(|id| label_uses(c, *id)).collect();
    let kinds: [fn(&LabelPlace) -> bool; 3] = [
        |p| matches!(p, LabelPlace::Node(_)),
        |p| matches!(p, LabelPlace::Property(..)),
        |p| matches!(p, LabelPlace::Value(..)),
    ];
    for kind in kinds {
        for (label, place, text) in uses.iter().filter(|u| kind(&u.1)) {
            if !c.label_uses.contains_key(label) {
                let main = (place.clone(), text.clone());
                c.label_uses.insert(label.clone(), main);
            }
        }
    }
}

fn duplicate_label(c: &mut Ctx, id: NodeId) {
    for (label, place, text) in label_uses(c, id) {
        let other = c.label_uses.get(&label).filter(|(p, _)| *p != place);
        if let Some((_, other)) = other {
            let m = format!("Duplicate label '{label}' on {text} and {other}");
            c.fail(id, m);
        }
    }
}

fn explicit_phandles(c: &mut Ctx, id: NodeId) {
    let phandle = explicit_phandle(c, id, "phandle");
    let legacy = explicit_phandle(c, id, "linux,phandle");
    let value = match (phandle, legacy) {
        (0, 0) => return,
        (a, 0) => a,
        (0, b) => b,
        (a, b) if a != b => {
            c.fail(id, "mismatching 'phandle' and 'linux,phandle' properties");
            a
        }
        (a, _) => a,
    };
    if let Some(other) = c.phandles.get(&value) {
        let other = c.tree.path(*other);
        c.fail(
            id,
            format!("duplicated phandle 0x{value:x} (seen before at {other})"),
        );
        return;
    }
    c.phandles.insert(value, id);
    c.tree.node_mut(id).phandle = value;
}

fn explicit_phandle(c: &mut Ctx, id: NodeId, name: &str) -> u32 {
    let Some(v) = value(c, id, name) else {
        return 0;
    };
    let Some(cell) = v.as_u32() else {
        let m = format!("bad length ({}) {name} property", v.data.len());
        c.fail_prop(id, name, m);
        return 0;
    };
    if let Some(target) = v.phandle_ref_at(0) {
        // A node may refer to itself to ask for a phandle.
        if c.resolve(target) != Some(id) {
            c.fail(id, format!("{name} is a reference to another node"));
        }
        return 0;
    }
    if cell == 0 || cell == u32::MAX {
        c.fail_prop(
            id,
            name,
            format!("bad value (0x{cell:x}) in {name} property"),
        );
        return 0;
    }
    cell
}

fn phandle_references(c: &mut Ctx, id: NodeId) {
    for i in 0..c.tree.node(id).props.len() {
        let p = &c.tree.node(id).props[i];
        if p.deleted {
            continue;
        }
        let refs = p.value.marks.iter().filter_map(|(o, m)| match m {
            Mark::Phandle(r) => Some((*o, r.clone())),
            _ => None,
        });
        let refs: Vec<(usize, String)> = refs.collect();
        for (offset, target) in refs {
            let Some(to) = c.resolve(&target) else {
                if !c.tree.overlay {
                    let m = format!("Reference to non-existent node or label \"{target}\"\n");
                    c.fail(id, m);
                }
                continue;
            };
            let phandle = c.phandle_of(to);
            c.tree.node_mut(to).referenced = true;
            c.tree.node_mut(id).props[i]
                .value
                .set_cell_at(offset, phandle);
        }
    }
}

fn path_references(c: &mut Ctx, id: NodeId) {
    for i in 0..c.tree.node(id).props.len() {
        if c.tree.node(id).props[i].deleted {
            continue;
        }
        for j in 0..c.tree.node(id).props[i].value.marks.len() {
            let Mark::Path(target) = &c.tree.node(id).props[i].value.marks[j].1 else {
                continue;
            };
            let target = target.clone();
            match c.resolve(&target) {
                None => {
                    let m = format!("Reference to non-existent node or label \"{target}\"\n");
                    c.fail(id, m);
                }
                Some(to) => {
                    c.tree.node_mut(to).referenced = true;
                    let path = c.tree.path(to);
                    fill_path(c.tree, id, i, j, &path);
                }
            }
        }
    }
}

fn reg_format(c: &mut Ctx, id: NodeId) {
    let Some(v) = value(c, id, "reg") else {
        return;
    };
    let Some(parent) = c.tree.node(id).parent else {
        c.fail(id, "Root node has a \"reg\" property");
        return;
    };
    if v.data.is_empty() {
        c.fail_prop(id, "reg", "property is empty");
    }
    let (ac, sc) = (c.addr_cells(parent), c.size_cells(parent));
    if !fits(v.data.len(), &[ac, sc]) {
        let len = v.data.len();
        let m = format!(
            "property has invalid length ({len} bytes) (#address-cells == {ac}, #size-cells == {sc})"
        );
        c.fail_prop(id, "reg", m);
    }
}

/// Whether `len` bytes hold a whole number of entries with this many cells.
fn fits(len: usize, cells: &[u32]) -> bool {
    let entry = cells.iter().map(|c| u64::from(*c)).sum::<u64>() * 4;
    entry != 0 && len as u64 % entry == 0
}

fn ranges_format(c: &mut Ctx, id: NodeId, name: &str) {
    let Some(v) = value(c, id, name) else {
        return;
    };
    let Some(parent) = c.tree.node(id).parent else {
        c.fail_prop(id, name, format!("Root node has a \"{name}\" property"));
        return;
    };
    let (pac, psc) = (c.addr_cells(parent), c.size_cells(parent));
    let (cac, csc) = (c.addr_cells(id), c.size_cells(id));
    let len = v.data.len();
    if len == 0 {
        let path = c.tree.path(parent);
        for (what, own, theirs) in [("address", cac, pac), ("size", csc, psc)] {
            if own != theirs {
                let m = format!(
                    "empty \"{name}\" property but its #{what}-cells ({own}) differs from {path} ({theirs})"
                );
                c.fail_prop(id, name, m);
            }
        }
    } else if !fits(len, &[pac, cac, csc]) {
        let m = format!(
            "\"{name}\" property has invalid length ({len} bytes) (parent #address-cells == {pac}, child #address-cells == {cac}, #size-cells == {csc})"
        );
        c.fail_prop(id, name, m);
    }
}

fn unit_address_vs_reg(c: &mut Ctx, id: NodeId) {
    // Overlay fragments are numbered like unit addresses.
    if c.tree.child(id, "__overlay__").is_some() {
        return;
    }
    let ranges = c.tree.node(id).value("ranges");
    let addressed = has(c, id, "reg") || ranges.is_some_and(|v| !v.data.is_empty());
    let unit = c.tree.node(id).unit_address().unwrap_or("");
    if addressed && unit.is_empty() {
        c.fail(id, "node has a reg or ranges property, but no unit name");
    } else if !addressed && !unit.is_empty() {
        c.fail(id, "node has a unit name, but no reg or ranges property");
    }
}

fn bus_of_parent(c: &Ctx, id: NodeId) -> Option<(NodeId, Bus)> {
    let parent = c.tree.node(id).parent?;
    Some((parent, c.bus[parent.0]?))
}

fn pci_bridge(c: &mut Ctx, id: NodeId) {
    let is_pci = |v: &Value| v.data == b"pci\0";
    if !c.tree.node(id).value("device_type").is_some_and(is_pci) {
        return;
    }
    c.bus[id.0] = Some(Bus::Pci);
    let base = c.tree.node(id).base_name();
    if base != "pci" && base != "pcie" {
        c.fail(id, "node name is not \"pci\" or \"pcie\"");
    }
    if !has(c, id, "ranges") {
        c.fail(id, "missing ranges for PCI bridge (or not a bridge)");
    }
    if c.addr_cells(id) != 3 {
        c.fail(id, "incorrect #address-cells for PCI bridge");
    }
    if c.size_cells(id) != 2 {
        c.fail(id, "incorrect #size-cells for PCI bridge");
    }
    let Some(v) = value(c, id, "bus-range") else {
        return;
    };
    if v.data.len() != 8 {
        c.fail_prop(id, "bus-range", "value must be 2 cells");
        return;
    }
    let (first, last) = (v.cell(0).unwrap_or(0), v.cell(1).unwrap_or(0));
    if first > last {
        let m = "1st cell must be less than or equal to 2nd cell";
        c.fail_prop(id, "bus-range", m);
    }
    if last > 0xff {
        c.fail_prop(id, "bus-range", "maximum bus number must be less than 256");
    }
}

fn pci_device_bus_num(c: &mut Ctx, id: NodeId) {
    let Some((parent, Bus::Pci)) = bus_of_parent(c, id) else {
        return;
    };
    let Some(reg) = value(c, id, "reg").and_then(|v| v.cell(0)) else {
        return;
    };
    let bus = (reg >> 16) & 0xff;
    let range = value(c, parent, "bus-range");
    let (min, max) = range.map_or((0, 0), |v| (v.cell(0).unwrap_or(0), v.cell(1).unwrap_or(0)));
    if bus < min || bus > max {
        let m = format!("PCI bus number {bus} out of range, expected ({min} - {max})");
        // The location is that of the range, if there is one.
        match c.tree.node(parent).property("bus-range") {
            Some(p) => {
                let spans = p.spans.clone();
                c.fail_spans(id, "bus-range", spans, m);
            }
            None => c.fail(id, m),
        }
    }
}

fn pci_device_reg(c: &mut Ctx, id: NodeId) {
    let Some((_, Bus::Pci)) = bus_of_parent(c, id) else {
        return;
    };
    // Some bridges have children that are not PCI devices.
    let Some(v) = value(c, id, "reg") else {
        return;
    };
    let reg = v.cell(0).unwrap_or(0);
    if v.cell(1).unwrap_or(0) != 0 || v.cell(2).unwrap_or(0) != 0 {
        let m = "PCI reg config space address cells 2 and 3 must be 0";
        c.fail_prop(id, "reg", m);
    }
    let dev = (reg >> 11) & 0x1f;
    let func = (reg >> 8) & 7;
    if reg & 0xff00_0000 != 0 {
        c.fail_prop(id, "reg", "PCI reg address is not configuration space");
    }
    if reg & 0xff != 0 {
        let m = "PCI reg config space address register number must be 0";
        c.fail_prop(id, "reg", m);
    }
    let unit = c.tree.node(id).unit_address().unwrap_or("");
    let full = format!("{dev:x},{func:x}");
    if unit == full || (func == 0 && unit == format!("{dev:x}")) {
        return;
    }
    let m = format!("PCI unit address format error, expected \"{full}\"");
    c.fail(id, m);
}

fn simple_bus_reg(c: &mut Ctx, id: NodeId) {
    let Some((parent, Bus::Simple)) = bus_of_parent(c, id) else {
        return;
    };
    let ranges = value(c, id, "ranges").filter(|v| !v.data.is_empty());
    let (v, skip) = match (value(c, id, "reg"), ranges) {
        (Some(v), _) => (v, 0),
        // The parent's address comes after the child's.
        (None, Some(v)) => (v, c.addr_cells(id) as usize),
        (None, None) => {
            // A nested bus may map its children one to one.
            let nested = c.bus[id.0] == Some(Bus::Simple);
            if !nested && parent != ROOT {
                c.fail(id, "missing or empty reg/ranges property");
            }
            return;
        }
    };
    let cells = c.addr_cells(parent) as usize;
    let last = v.data.len() / 4;
    let addr = (skip..(skip + cells).min(last))
        .filter_map(|i| v.cell(i))
        .fold(0u64, |a, b| a << 32 | u64::from(b));
    expect_unit(c, id, &format!("{addr:x}"), "simple-bus");
}

fn expect_unit(c: &mut Ctx, id: NodeId, want: &str, what: &str) {
    if c.tree.node(id).unit_address().unwrap_or("") != want {
        let m = format!("{what} unit address format error, expected \"{want}\"");
        c.fail(id, m);
    }
}

fn i2c_bus_bridge(c: &mut Ctx, id: NodeId) {
    let base = c.tree.node(id).base_name();
    if base == "i2c" {
        // The real bus may be a child, next to the controller's own nodes.
        let nested = |n: NodeId| c.tree.node(n).base_name() == "i2c-bus";
        if c.tree.children(id).any(nested) {
            return;
        }
    } else if base != "i2c-bus" && base != "i2c-arb" {
        return;
    }
    c.bus[id.0] = Some(Bus::I2c);
    if c.tree.node(id).children.is_empty() {
        return;
    }
    if c.addr_cells(id) != 1 {
        c.fail(id, "incorrect #address-cells for I2C bus");
    }
    if c.size_cells(id) != 0 {
        c.fail(id, "incorrect #size-cells for I2C bus");
    }
}

fn i2c_bus_reg(c: &mut Ctx, id: NodeId) {
    const TEN_BIT: u32 = 1 << 31;
    const OWN_SLAVE: u32 = 1 << 30;
    let Some((_, Bus::I2c)) = bus_of_parent(c, id) else {
        return;
    };
    let Some(v) = value(c, id, "reg").filter(|v| !v.data.is_empty()) else {
        c.fail(id, "missing or empty reg property");
        return;
    };
    let reg = v.cell(0).unwrap_or(0) & !OWN_SLAVE;
    expect_unit(c, id, &format!("{reg:x}"), "I2C bus");
    for i in 0..v.data.len() / 4 {
        let reg = v.cell(i).unwrap_or(0) & !OWN_SLAVE;
        if reg & TEN_BIT != 0 && reg & !TEN_BIT > 0x3ff {
            let m = format!("I2C address must be less than 10-bits, got \"0x{reg:x}\"");
            c.fail_prop(id, "reg", m);
        } else if reg & TEN_BIT == 0 && reg > 0x7f {
            let m = format!(
                "I2C address must be less than 7-bits, got \"0x{reg:x}\". Set I2C_TEN_BIT_ADDRESS for 10 bit addresses or fix the property"
            );
            c.fail_prop(id, "reg", m);
        }
    }
}

fn spi_bus_bridge(c: &mut Ctx, id: NodeId) {
    if c.tree.node(id).base_name() != "spi" {
        // Nodes whose children have SPI device properties look like SPI buses.
        let spi_child = |n: NodeId| {
            let mut props = c.tree.node(n).properties();
            props.any(|p| p.name.starts_with("spi-"))
        };
        if c.addr_cells(id) != 1 || c.size_cells(id) != 0 {
            return;
        }
        if !c.tree.children(id).any(spi_child) {
            return;
        }
        if has(c, id, "reg") {
            c.fail(id, "node name for SPI buses should be 'spi'");
        }
    }
    c.bus[id.0] = Some(Bus::Spi);
    if c.tree.node(id).children.is_empty() {
        return;
    }
    let want = if has(c, id, "spi-slave") { 0 } else { 1 };
    if c.addr_cells(id) != want {
        c.fail(id, "incorrect #address-cells for SPI bus");
    }
    if c.size_cells(id) != 0 {
        c.fail(id, "incorrect #size-cells for SPI bus");
    }
}

fn spi_bus_reg(c: &mut Ctx, id: NodeId) {
    let Some((parent, Bus::Spi)) = bus_of_parent(c, id) else {
        return;
    };
    if has(c, parent, "spi-slave") {
        return;
    }
    let Some(reg) = value(c, id, "reg").and_then(|v| v.cell(0)) else {
        c.fail(id, "missing or empty reg property");
        return;
    };
    expect_unit(c, id, &format!("{reg:x}"), "SPI bus");
}

fn unit_address_format(c: &mut Ctx, id: NodeId) {
    if bus_of_parent(c, id).is_some() {
        return;
    }
    let Some(unit) = c.tree.node(id).unit_address().map(str::to_owned) else {
        return;
    };
    let mut rest = unit.as_str();
    if let Some(r) = rest.strip_prefix("0x") {
        c.fail(id, "unit name should not have leading \"0x\"");
        rest = r;
    }
    let mut digits = rest.bytes();
    if digits.next() == Some(b'0') && digits.next().is_some_and(|b| b.is_ascii_hexdigit()) {
        c.fail(id, "unit name should not have leading 0s");
    }
}

fn avoid_default_addr_size(c: &mut Ctx, id: NodeId) {
    let Some(parent) = c.tree.node(id).parent else {
        return;
    };
    if !has(c, id, "reg") && !has(c, id, "ranges") {
        return;
    }
    if c.cells[parent.0].0.is_none() {
        c.fail(id, "Relying on default #address-cells value");
    }
    if c.cells[parent.0].1.is_none() {
        c.fail(id, "Relying on default #size-cells value");
    }
}

fn avoid_unnecessary_addr_size(c: &mut Ctx, id: NodeId) {
    let (Some(_), Some(_)) = c.cells[id.0] else {
        return;
    };
    let kids = children(c, id);
    if c.tree.node(id).parent.is_none()
        || has(c, id, "ranges")
        || has(c, id, "dma-ranges")
        || c.tree.node(id).children.is_empty()
    {
        return;
    }
    if !kids
        .iter()
        .any(|k| has(c, *k, "reg") || has(c, *k, "ranges"))
    {
        c.fail(id, "unnecessary #address-cells/#size-cells without \"ranges\", \"dma-ranges\" or child \"reg\" or \"ranges\" property");
    }
}

fn unique_unit_address(c: &mut Ctx, id: NodeId, only_enabled: bool) {
    let (Some(_), Some(_)) = c.cells[id.0] else {
        return;
    };
    let enabled = |c: &Ctx, n: NodeId| {
        let status = c.tree.node(n).value("status").and_then(Value::as_str);
        !only_enabled || status != Some("disabled")
    };
    let kids: Vec<_> = children(c, id)
        .into_iter()
        .filter(|n| enabled(c, *n))
        .filter(|n| {
            c.tree
                .node(*n)
                .unit_address()
                .is_some_and(|u| !u.is_empty())
        })
        .collect();
    let mut groups = std::collections::HashMap::<String, Vec<usize>>::new();
    for (i, n) in kids.iter().enumerate() {
        let unit = c.tree.node(*n).unit_address().unwrap_or("").to_owned();
        groups.entry(unit).or_default().push(i);
    }
    for (i, n) in kids.iter().enumerate() {
        let group = &groups[c.tree.node(*n).unit_address().unwrap_or("")];
        for j in group.iter().filter(|j| **j < i) {
            let other = c.tree.path(*n);
            let m = format!("duplicate unit-address (also used in node {other})");
            c.fail(kids[*j], m);
        }
    }
}

fn is_gpio(name: &str) -> bool {
    // Some old bindings use this name for a count.
    if name.ends_with(",nr-gpios") {
        return false;
    }
    ["gpio", "gpios"].iter().any(|s| {
        name.strip_suffix(s)
            .is_some_and(|r| r.is_empty() || r.ends_with('-'))
    })
}

fn phandle_args(c: &mut Ctx, id: NodeId, name: &str, cells_name: &str, optional: bool) {
    let Some(v) = value(c, id, name) else {
        return;
    };
    let len = v.data.len();
    if len % 4 != 0 {
        let m = format!("property size ({len}) is invalid, expected multiple of 4");
        c.fail_prop(id, name, m);
        return;
    }
    let mut cell = 0;
    while cell < len / 4 {
        let phandle = v.cell(cell).unwrap_or(0);
        // Some bindings use empty entries. In an overlay the argument count of
        // an open reference is unknown, so nothing after it can be checked.
        if phandle == 0 || phandle == u32::MAX {
            if c.tree.overlay {
                break;
            }
            cell += 1;
            continue;
        }
        if !v.marks.is_empty() && v.phandle_ref_at(cell * 4).is_none() {
            let m = format!("cell {cell} is not a phandle reference");
            c.fail_prop(id, name, m);
        }
        let Some(provider) = c.node_by_phandle(phandle) else {
            let m = format!("Could not get phandle node for (cell {cell})");
            c.fail_prop(id, name, m);
            break;
        };
        let size = match c.tree.node(provider).value(cells_name) {
            Some(v) => v.cell(0).unwrap_or(0),
            None if optional => 0,
            None => {
                let at = c.tree.path(provider);
                let m = format!(
                    "Missing property '{cells_name}' in node {at} or bad phandle (referred from {name}[{cell}])"
                );
                c.fail(id, m);
                break;
            }
        };
        let need = (cell as u64 + u64::from(size) + 1) * 4;
        if (len as u64) < need {
            let m = format!("property size ({len}) too small for cell size {size}");
            c.fail_prop(id, name, m);
            break;
        }
        cell += size as usize + 1;
    }
}

fn is_interrupt_provider(c: &Ctx, id: NodeId) -> bool {
    has(c, id, "interrupt-controller") || has(c, id, "interrupt-map")
}

fn interrupt_provider(c: &mut Ctx, id: NodeId) {
    match (is_interrupt_provider(c, id), has(c, id, "#interrupt-cells")) {
        (true, false) => c.fail(id, "Missing '#interrupt-cells' in interrupt provider"),
        (false, true) => {
            c.fail(
                id,
                "'#interrupt-cells' found, but node is not an interrupt provider",
            );
        }
        _ => {}
    }
}

fn interrupts_property(c: &mut Ctx, id: NodeId) {
    let Some(v) = value(c, id, "interrupts") else {
        return;
    };
    let len = v.data.len();
    if len % 4 != 0 {
        let m = format!("size ({len}) is invalid, expected multiple of 4");
        c.fail_prop(id, "interrupts", m);
    }
    let mut at = Some(id);
    let mut found = None;
    while let Some(n) = at {
        if n != id && is_interrupt_provider(c, n) {
            found = Some(n);
            break;
        }
        if let Some(p) = value(c, n, "interrupt-parent") {
            let phandle = p.cell(0).unwrap_or(0);
            if phandle == 0 || phandle == u32::MAX {
                if c.tree.overlay {
                    // Resolved when the overlay is applied.
                    return;
                }
                c.fail_prop(n, "interrupt-parent", "Invalid phandle");
                break;
            }
            let Some(to) = c.node_by_phandle(phandle) else {
                c.fail_prop(n, "interrupt-parent", "Bad phandle");
                return;
            };
            if !is_interrupt_provider(c, to) {
                c.fail(to, "Missing interrupt-controller or interrupt-map property");
            }
            found = Some(to);
            break;
        }
        at = c.tree.node(n).parent;
    }
    let Some(provider) = found else {
        c.fail(id, "Missing interrupt-parent");
        return;
    };
    let Some(cells) = value(c, provider, "#interrupt-cells") else {
        // Reported by interrupt_provider.
        return;
    };
    let size = u64::from(cells.cell(0).unwrap_or(0)) * 4;
    if size == 0 || len as u64 % size != 0 {
        let spans = c.tree.node(provider).property("#interrupt-cells");
        let spans = spans.map_or(Vec::new(), |p| p.spans.clone());
        let m = format!("size is ({len}), expected multiple of {size}");
        c.fail_spans(id, "#interrupt-cells", spans, m);
    }
}

fn interrupt_map(c: &mut Ctx, id: NodeId) {
    let Some(map) = value(c, id, "interrupt-map") else {
        return;
    };
    let get = |c: &Ctx, n: NodeId, p: &str| c.tree.node(n).value(p).and_then(|v| v.cell(0));
    let Some(cells) = get(c, id, "#interrupt-cells") else {
        return;
    };
    let addr = c.cells[id.0].0;
    let Some(addr) = addr else {
        c.fail(id, "Missing '#address-cells' in interrupt-map provider");
        return;
    };
    let own = u64::from(cells) + u64::from(addr);
    if let Some(mask) = c.tree.node(id).value("interrupt-map-mask") {
        let len = mask.data.len();
        if len as u64 != own * 4 {
            let m = format!("property size ({len}) is invalid, expected {}", own * 4);
            c.fail_prop(id, "interrupt-map-mask", m);
        }
    }
    let len = map.data.len();
    if len % 4 != 0 {
        let m = format!("property size ({len}) is invalid, expected multiple of 4");
        c.fail_prop(id, "interrupt-map", m);
        return;
    }
    let total = len as u64 / 4;
    let mut cell = 0u64;
    while cell < total {
        cell += own;
        let too_small = |c: &mut Ctx, size: u64| {
            let m = format!("property size ({len}) too small, expected > {size}");
            c.fail_prop(id, "interrupt-map", m);
        };
        if cell >= total {
            too_small(c, cell * 4);
            break;
        }
        let phandle = map.cell(cell as usize).unwrap_or(0);
        if phandle == 0 || phandle == u32::MAX {
            if !c.tree.overlay {
                let m = format!("Cell {cell} is not a phandle({})", phandle as i32);
                c.fail_prop(id, "interrupt-map", m);
            }
            break;
        }
        let Some(provider) = c.node_by_phandle(phandle) else {
            let m = format!("Could not get phandle({phandle}) node for (cell {cell})");
            c.fail_prop(id, "interrupt-map", m);
            break;
        };
        cell += 1;
        let path = c.tree.path(provider);
        let Some(parent_cells) = get(c, provider, "#interrupt-cells") else {
            let at = cell - 1;
            let m = format!(
                "Missing property '#interrupt-cells' in node {path} or bad phandle (referred from interrupt-map[{at}])"
            );
            c.fail(id, m);
            break;
        };
        cell += u64::from(parent_cells);
        match c.cells[provider.0].0 {
            Some(n) => cell += u64::from(n),
            None => {
                let m = format!(
                    "Missing property '#address-cells' in node {path}, using 0 as fallback"
                );
                c.fail_prop(id, "interrupt-map", m);
            }
        }
        if cell > total {
            let want = cell * 4;
            let m = format!("property size ({len}) mismatch, expected {want}");
            c.fail_prop(id, "interrupt-map", m);
        }
    }
}

fn alias_paths(c: &mut Ctx, id: NodeId) {
    // Overlay aliases may name nodes of the base tree.
    if c.tree.overlay || c.tree.node(id).name != "aliases" {
        return;
    }
    let props: Vec<_> = c.tree.node(id).properties().cloned().collect();
    for p in props {
        if p.name == "phandle" || p.name == "linux,phandle" {
            continue;
        }
        let text = p.value.data.split(|b| *b == 0).next().unwrap_or(&[]);
        let text = String::from_utf8_lossy(text).into_owned();
        // An empty string and a path without its first `/` are accepted, a bare
        // `/` is not.
        let found = c.tree.find(&format!("/{text}")).is_some() && text != "/";
        if p.value.data.is_empty() || !found {
            let m = format!("aliases property is not a valid node ({text})");
            c.fail_prop(id, &p.name, m);
        }
        let ok = |ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-';
        if !p.name.chars().all(ok) {
            let m = "aliases property name must include only lowercase and '-'";
            c.fail(id, m);
        }
    }
}

fn graph_nodes(c: &mut Ctx, id: NodeId) {
    for child in children(c, id) {
        let base = c.tree.node(child).base_name();
        if base != "endpoint" && !has(c, child, "remote-endpoint") {
            continue;
        }
        if id == ROOT {
            let name = c.tree.node(child).name.clone();
            let m = format!("root node contains endpoint node '{name}', potentially misplaced remote-endpoint property");
            c.fail(id, m);
        }
    }
}

/// A node with endpoint children is a graph port.
fn is_port(c: &Ctx, id: NodeId) -> bool {
    id != ROOT && c.tree.children(id).any(|n| is_endpoint(c, n))
}

fn is_endpoint(c: &Ctx, id: NodeId) -> bool {
    c.tree.node(id).base_name() == "endpoint" || has(c, id, "remote-endpoint")
}

fn graph_reg(c: &mut Ctx, id: NodeId) {
    let Some(parent) = c.tree.node(id).parent else {
        return;
    };
    let unit = c.tree.node(id).unit_address().unwrap_or("").to_owned();
    let Some(v) = value(c, id, "reg") else {
        // Reported by unit_address_vs_reg.
        return;
    };
    if v.data.len() != 4 {
        c.fail(id, "graph node malformed 'reg' property");
        return;
    }
    let want = format!("{:x}", v.cell(0).unwrap_or(0));
    if unit != want {
        c.fail(
            id,
            format!("graph node unit address error, expected \"{want}\""),
        );
    }
    let (ac, sc) = c.cells[parent.0];
    let show = |n: Option<u32>| n.map_or(-1, |n| n as i32);
    let (ac, sc) = (show(ac), show(sc));
    let mut fail = |name: &str, m: String| match has(c, id, name) {
        true => c.fail_prop(id, name, m),
        false => c.fail(id, m),
    };
    if ac != 1 {
        let m = format!("graph node '#address-cells' is {ac}, must be 1");
        fail("#address-cells", m);
    }
    if sc != 0 {
        let m = format!("graph node '#size-cells' is {sc}, must be 0");
        fail("#size-cells", m);
    }
}

fn graph_port(c: &mut Ctx, id: NodeId) {
    // The nodes of an overlay may belong to graphs in the base tree.
    if c.tree.overlay || !is_port(c, id) {
        return;
    }
    graph_reg(c, id);
    if c.tree.node(id).base_name() != "port" {
        c.fail(id, "graph port node name should be 'port'");
    }
}

/// Follows `remote-endpoint` to the node it names.
fn remote_endpoint(c: &mut Ctx, id: NodeId) -> Option<NodeId> {
    let v = value(c, id, "remote-endpoint")?;
    let phandle = v.cell(0).unwrap_or(0);
    // Resolved when the overlay is applied.
    if phandle == 0 || phandle == u32::MAX {
        return None;
    }
    let to = c.node_by_phandle(phandle);
    if to.is_none() {
        c.fail_prop(id, "remote-endpoint", "graph phandle is not valid");
    }
    to
}

fn graph_endpoint(c: &mut Ctx, id: NodeId) {
    // Every child of a port is taken to be an endpoint.
    let in_port = c.tree.node(id).parent.is_some_and(|p| is_port(c, p));
    if c.tree.overlay || !in_port {
        return;
    }
    graph_reg(c, id);
    if c.tree.node(id).base_name() != "endpoint" {
        c.fail(id, "graph endpoint node name should be 'endpoint'");
    }
    let Some(remote) = remote_endpoint(c, id) else {
        return;
    };
    if remote_endpoint(c, remote) != Some(id) {
        let at = c.tree.path(remote);
        let m = format!("graph connection to node '{at}' is not bidirectional");
        c.fail(id, m);
    }
}
