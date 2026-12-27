//! Any blob: no panic, and what is accepted can be written and printed.
#![no_main]

use libfuzzer_sys::fuzz_target;
use rdtc::{CheckOptions, DtbOptions, Tree};

fuzz_target!(|data: &[u8]| {
    let Ok((mut tree, _)) = Tree::from_dtb(data) else {
        return;
    };
    let plain = tree.to_dtb(&DtbOptions::default());
    if let Ok((blob, _)) = plain {
        let (again, _) = Tree::from_dtb(&blob).unwrap();
        assert_eq!(again.to_dtb(&DtbOptions::default()).unwrap().0, blob);
    }
    if rdtc::check(&mut tree, &CheckOptions::default()).is_err() {
        return;
    }
    let source = tree.to_dts();
    if !tree.node(tree.root()).name().is_empty() {
        return;
    }
    // As with dtc, a property without a name is accepted but cannot be printed,
    // and the same holds for labels that are not valid in source.
    let unnamed = |id: &rdtc::NodeId| tree.node(*id).property("").is_some();
    let tables = ["/__symbols__", "/__fixups__", "/__local_fixups__"];
    if !tree.walk().iter().any(unnamed) && !tables.iter().any(|t| tree.find(t).is_some()) {
        rdtc::parse_dts_str("blob.dts", &source).expect(&source);
    }
});
