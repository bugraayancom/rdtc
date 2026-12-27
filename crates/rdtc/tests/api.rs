//! The library as a build script would use it.

use rdtc::{CheckOptions, DtbOptions, Tree, Value};

fn compile(source: &str) -> Tree {
    let mut tree = rdtc::parse_dts_str("t.dts", source).unwrap().tree;
    rdtc::check(&mut tree, &CheckOptions::default()).unwrap();
    tree
}

#[test]
fn edit_and_serialize() {
    let mut tree = compile("/dts-v1/; / { old; soc { uart: serial@10 { reg = <0x10 1>; }; }; };");
    let root = tree.root();
    let uart = tree.find("/soc/serial@10").unwrap();
    assert_eq!(tree.find("uart"), Some(uart));
    assert_eq!(tree.path(uart), "/soc/serial@10");

    tree.remove_property(root, "old");
    let chosen = tree.add_node(root, "chosen");
    tree.set_property(chosen, "stdout-path", "/soc/serial@10");
    let mut value = Value::new();
    value.push_cells(&[1, 2]).push_str("three");
    tree.set_property(uart, "mixed", value);

    let (blob, _) = tree.to_dtb(&DtbOptions::default()).unwrap();
    let (back, _) = Tree::from_dtb(&blob).unwrap();
    assert!(back.node(back.root()).property("old").is_none());
    let chosen = back.find("/chosen").unwrap();
    let path = back.node(chosen).property("stdout-path").unwrap();
    assert_eq!(path.value().as_str(), Some("/soc/serial@10"));
    let uart = back.find("/soc/serial@10").unwrap();
    let mixed = back.node(uart).property("mixed").unwrap().value();
    assert_eq!(mixed.bytes(), b"\0\0\0\x01\0\0\0\x02three\0");
}

#[test]
fn removed_nodes_are_gone() {
    let mut tree = compile("/dts-v1/; / { a { b { }; }; c { }; };");
    let a = tree.find("/a").unwrap();
    tree.remove_node(a);
    assert!(tree.find("/a/b").is_none());
    let source = tree.to_dts();
    assert!(
        !source.contains("a {") && source.contains("c {"),
        "{source}"
    );
}

#[test]
fn references_added_by_hand_are_resolved() {
    let mut tree = rdtc::parse_dts_str("t.dts", "/dts-v1/; / { gic: g { }; };")
        .unwrap()
        .tree;
    let root = tree.root();
    let mut value = Value::new();
    value.push_phandle_ref("gic");
    tree.set_property(root, "interrupt-parent", value);
    rdtc::check(&mut tree, &CheckOptions::default()).unwrap();
    let phandle = |t: &Tree, path: &str, name: &str| {
        let id = t.find(path).unwrap();
        t.node(id).property(name).unwrap().value().as_u32()
    };
    assert_eq!(phandle(&tree, "/", "interrupt-parent"), Some(1));
    assert_eq!(phandle(&tree, "/g", "phandle"), Some(1));
}
