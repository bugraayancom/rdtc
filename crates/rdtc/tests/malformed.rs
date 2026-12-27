//! Bad input must give a located message and never panic.

use rdtc::{CheckOptions, DtbOptions, Tree};
use std::path::{Path, PathBuf};

fn error(source: &str) -> String {
    let e = rdtc::parse_dts_str("t.dts", source).expect_err(source);
    let first = e
        .diagnostics
        .first()
        .unwrap_or_else(|| panic!("no location: {source}"));
    first.render("-")
}

#[test]
fn locations() {
    for (source, at) in [
        ("/dts-v1/;\n/ {\n\ta = <1 2;\n};\n", "t.dts:3.10-11"),
        ("/dts-v1/;\n/ {\n\ta = \"x;\n};\n", "t.dts:3.6-7"),
        ("/ { };", "t.dts:1.1-2"),
        ("/dts-v1/;\n/ { a { }; b; };", "t.dts:2.12-14"),
        ("/dts-v1/;\n/ { };\n&nope { };", "t.dts:3.1-6"),
        ("/dts-v1/;\n/ { a = <(1 / 0)>; };", "t.dts:2.11-16"),
        ("/dts-v1/;\n/ { a = [0]; };", "t.dts:2.10-11"),
        ("/dts-v1/;\n/ { a = <09>; };", "t.dts:2.10-12"),
        ("/dts-v1/;\n/ {", "t.dts:2.3-4"),
        // The preprocessor's markers give the original location.
        (
            "/dts-v1/;\n# 40 \"board.dtsi\" 1\n/ {\n  a = ;\n};",
            "board.dtsi:41.7-8",
        ),
        ("/dts-v1/;\n#line 7 \"x.h\"\n/ { ! };", "x.h:7.5-6"),
    ] {
        let message = error(source);
        assert!(message.contains(at), "{source:?}: {message}");
    }
}

#[test]
fn check_errors_have_locations() {
    let source = "/dts-v1/;\n/ {\n\ta = <&nope>;\n\tx { };\n\tx { };\n};\n";
    let mut tree = rdtc::parse_dts_str("t.dts", source).unwrap().tree;
    let e = rdtc::check(&mut tree, &CheckOptions::default()).unwrap_err();
    assert!(e.checks_failed);
    let text = e.diagnostics[0].render("-");
    assert!(
        text.contains("t.dts:5.4-8: ERROR (duplicate_node_names)"),
        "{text}"
    );
}

#[test]
fn deep_nesting_is_an_error() {
    let n = 200_000;
    for source in [
        format!("/dts-v1/; / {}", "{ a ".repeat(n)),
        format!("/dts-v1/; / {{ a = <{}", "(".repeat(n)),
        format!("/dts-v1/; / {{ a = <({}", "-".repeat(n)),
        format!("/dts-v1/; / {{ a = <({}", "1?".repeat(n)),
        format!(
            "/dts-v1/; / {{ a = <{}",
            "(1||1&&1|1^1&1==1<1<<1+1*".repeat(n)
        ),
    ] {
        assert!(rdtc::parse_dts_str("t.dts", &source).is_err());
    }
}

/// The deepest tree that is accepted goes through every stage, on the small
/// stack of a test thread.
#[test]
fn deep_trees_work() {
    let source = format!("/dts-v1/; / {}{{{}", "{ a ".repeat(511), "};".repeat(512));
    let mut tree = rdtc::parse_dts_str("t.dts", &source).unwrap().tree;
    rdtc::check(&mut tree, &CheckOptions::default()).unwrap();
    tree.sort();
    let (blob, _) = tree.to_dtb(&DtbOptions::default()).unwrap();
    assert_eq!(Tree::from_dtb(&blob).unwrap().0.to_dts(), tree.to_dts());
}

/// Runs everything that a file can go through.
fn exercise(source: &[u8]) {
    let Ok(parsed) = rdtc::parse_dts_bytes("t.dts", source, &[]) else {
        return;
    };
    let mut tree = parsed.tree;
    let mut options = CheckOptions::default();
    options.symbols = true;
    options.force = true;
    if rdtc::check(&mut tree, &options).is_ok() {
        let _ = tree.to_dts();
        if let Ok((blob, _)) = tree.to_dtb(&DtbOptions::default()) {
            let _ = Tree::from_dtb(&blob);
        }
    }
}

fn corpus() -> Vec<PathBuf> {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut files = Vec::new();
    for dir in ["dtc-corpus", "cases", "golden/symbols"] {
        // The corpus is not part of the published crate.
        let Ok(entries) = std::fs::read_dir(tests.join(dir)) else {
            continue;
        };
        files.extend(entries.map(|e| e.unwrap().path()));
    }
    files.sort();
    files
}

/// Cuts off every file at many places and damages single bytes.
#[test]
fn damaged_files_do_not_panic() {
    for (i, path) in corpus().iter().enumerate() {
        let is_blob = path.extension().is_some_and(|e| e == "dtb");
        if !is_blob && path.extension() != Some("dts".as_ref()) {
            continue;
        }
        let Ok(data) = std::fs::read(path) else {
            continue;
        };
        if data.len() > 20_000 {
            continue;
        }
        let run = |data: &[u8]| {
            if is_blob {
                if let Ok((mut tree, _)) = Tree::from_dtb(data) {
                    let _ = rdtc::check(&mut tree, &CheckOptions::default());
                    let _ = tree.to_dts();
                }
            } else {
                exercise(data);
            }
        };
        let step = data.len() / 24 + 1;
        for at in (i % step..data.len()).step_by(step) {
            run(&data[..at]);
            for byte in [0, 0xff, b'{', b'"', 4] {
                let mut damaged = data.clone();
                damaged[at] = byte;
                run(&damaged);
            }
        }
    }
}
