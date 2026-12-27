//! Any source: no panic, and what compiles survives a round trip.
#![no_main]

use libfuzzer_sys::fuzz_target;
use rdtc::{CheckOptions, DtbOptions, Tree};

fuzz_target!(|data: &[u8]| {
    // Do not let the fuzzer read other files.
    if [&b"/inc"[..], b"\\"].iter().any(|w| data.windows(w.len()).any(|d| d == *w)) {
        return;
    }
    let Ok(parsed) = rdtc::parse_dts_bytes("fuzz.dts", data, &[]) else {
        return;
    };
    let mut tree = parsed.tree;
    // Hand-written tables may name labels that are not valid in source, or that
    // cannot be resolved. dtc has the same limitation.
    let tables = ["/__symbols__", "/__fixups__", "/__local_fixups__"];
    if tables.iter().any(|t| tree.find(t).is_some()) {
        return;
    }
    if rdtc::check(&mut tree, &CheckOptions::default()).is_err() {
        return;
    }
    // An empty reservation ends the list when it is read back.
    if tree.reservations.iter().any(|r| r.size == 0) {
        return;
    }
    let source = tree.to_dts();
    let Ok((blob, _)) = tree.to_dtb(&DtbOptions::default()) else {
        return;
    };
    // `/delete-node/ &{/}` gives a blob without a root node.
    let Ok((back, _)) = Tree::from_dtb(&blob) else {
        assert_eq!(blob.len(), 60);
        return;
    };
    assert_eq!(back.to_dtb(&DtbOptions::default()).unwrap().0, blob);

    // `&{x}` is printed as `&x`, even if that is not a label.
    if data.windows(2).any(|d| d == b"&{") {
        return;
    }
    // A node can be omitted although something below it is referenced. The
    // reference is still printed, as by dtc.
    if data.windows(5).any(|d| d == b"/omit") {
        return;
    }
    let mut again = rdtc::parse_dts_str("again.dts", &source).expect(&source).tree;
    rdtc::check(&mut again, &CheckOptions::default()).expect(&source);
    // The boot CPU is a guess for source, and part of the blob otherwise.
    again.boot_cpuid = tree.boot_cpuid;
    assert_eq!(again.to_dtb(&DtbOptions::default()).unwrap().0, blob, "{source}");
});
