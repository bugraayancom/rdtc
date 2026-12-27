//! Compares rdtc with the reference dtc on every file of the corpus.
//!
//! `golden` needs no dtc: it uses the results recorded in `tests/golden`.
//! `differential` runs both tools and is skipped when dtc is not on `PATH`.
//! Set `RDTC_BLESS=1` to record the golden files again, from dtc's output.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

const RDTC: &str = env!("CARGO_BIN_EXE_rdtc");

/// Name of a variant and its flags. Overlays and `/__symbols__` get their own.
const VARIANTS: [(&str, &[&str]); 2] = [("plain", &[]), ("symbols", &["-@"])];

/// Files whose blobs may differ from the reference, with the reason. Everything
/// that is not listed must be byte-identical.
const KNOWN_MISMATCHES: &[(&str, &str)] = &[];

/// Files with different diagnostics but the same exit code and blob.
const KNOWN_DIAGNOSTICS: &[(&str, &str)] = &[
    (
        "nul-in-line-info1.dts",
        "location after a rejected line marker",
    ),
    (
        "nul-in-line-info2.dts",
        "location after a rejected line marker",
    ),
    (
        "overlay_bad_fixup_path_empty_prop.dts",
        "dtc swaps the property and the node in the message",
    ),
    (
        "check-aliases.dts",
        "dtc prints \"(null)\" for an empty value",
    ),
];

/// Blobs that change in a round trip, with dtc too.
const KNOWN_ROUND_TRIPS: &[(&str, &str)] = &[
    (
        "overlay_bad_fixup_bad_index",
        "invalid `__fixups__` offsets are rewritten",
    ),
    (
        "overlay_bad_fixup_empty_index",
        "invalid `__fixups__` offsets are rewritten",
    ),
    (
        "overlay_bad_fixup_index_trailing",
        "invalid `__fixups__` offsets are rewritten",
    ),
];

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests")
}

fn corpus() -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    for dir in ["dtc-corpus", "cases"] {
        let dir = tests_dir().join(dir);
        for entry in std::fs::read_dir(&dir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if name.ends_with(".dts") {
                files.push((dir.clone(), name));
            }
        }
    }
    files.sort_by(|a, b| a.1.cmp(&b.1));
    assert!(files.len() > 180, "corpus is incomplete");
    files
}

fn run(tool: &str, dir: &Path, args: &[&str], last: &str) -> Output {
    let mut c = Command::new(tool);
    c.current_dir(dir).args(args).arg(last);
    c.output().unwrap()
}

fn has_dtc() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let found = Command::new("dtc").arg("--version").output().is_ok();
        if !found {
            eprintln!("skipped: dtc is not on PATH");
        }
        found
    })
}

fn known(list: &[(&str, &str)], name: &str) -> bool {
    list.iter().any(|(n, _)| *n == name)
}

/// Runs `f` for every corpus file on several threads and collects complaints.
fn each(f: impl Fn(&Path, &str, &mut Vec<String>) + Sync) -> Vec<String> {
    let files = corpus();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut problems: Vec<String> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|t| {
                let (files, f) = (&files, &f);
                s.spawn(move || {
                    let mut out = Vec::new();
                    for (dir, name) in files.iter().skip(t).step_by(threads) {
                        f(dir, name, &mut out);
                    }
                    out
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    });
    problems.sort();
    problems
}

fn check(problems: Vec<String>) {
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn golden() {
    if std::env::var_os("RDTC_BLESS").is_some() {
        bless();
    }
    let status = std::fs::read_to_string(tests_dir().join("golden/status.txt")).unwrap();
    let expected = |variant: &str, name: &str| -> Option<i32> {
        let line = status
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{variant} {name} ")))?;
        line.parse().ok()
    };
    check(each(|dir, name, problems| {
        for (variant, flags) in VARIANTS {
            let mut args = vec!["-q", "-O", "dtb"];
            args.extend(flags);
            let got = run(RDTC, dir, &args, name);
            let Some(code) = expected(variant, name) else {
                problems.push(format!(
                    "{variant} {name}: no golden result, run with RDTC_BLESS=1"
                ));
                continue;
            };
            if got.status.code() != Some(code) {
                problems.push(format!("{variant} {name}: {}, expected {code}", got.status));
                continue;
            }
            if code != 0 {
                continue;
            }
            let base = tests_dir().join("golden").join(variant).join(name);
            let blob = std::fs::read(base.with_extension("dtb")).unwrap();
            if got.stdout != blob && !known(KNOWN_MISMATCHES, name) {
                problems.push(format!("{variant} {name}: blob differs"));
            }
            // And back to source, as dtc prints it.
            let path = base.with_extension("dtb").canonicalize().unwrap();
            let got = run(
                RDTC,
                dir,
                &["-q", "-I", "dtb", "-O", "dts"],
                path.to_str().unwrap(),
            );
            if got.stdout != std::fs::read(base.with_extension("dtb.dts")).unwrap() {
                problems.push(format!("{variant} {name}: decompiled source differs"));
            }
        }
    }));
}

fn bless() {
    assert!(has_dtc(), "recording golden files needs dtc");
    let golden = tests_dir().join("golden");
    let mut status = String::new();
    for (variant, flags) in VARIANTS {
        let out = golden.join(variant);
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        for (dir, name) in corpus() {
            let mut args = vec!["-q", "-O", "dtb"];
            args.extend(flags);
            let r = run("dtc", &dir, &args, &name);
            let code = r.status.code().unwrap();
            status += &format!("{variant} {name} {code}\n");
            if code == 0 {
                let blob = out.join(&name).with_extension("dtb");
                std::fs::write(&blob, r.stdout).unwrap();
                let blob = blob.canonicalize().unwrap();
                let args = ["-q", "-I", "dtb", "-O", "dts"];
                let r = run("dtc", &dir, &args, blob.to_str().unwrap());
                assert!(r.status.success());
                std::fs::write(blob.with_extension("dtb.dts"), r.stdout).unwrap();
            }
        }
    }
    std::fs::write(golden.join("status.txt"), status).unwrap();
}

#[test]
fn differential() {
    if !has_dtc() {
        return;
    }
    check(each(|dir, name, problems| {
        let variants: [&[&str]; 8] = [
            &["-O", "dtb"],
            &["-O", "dtb", "-@"],
            &["-O", "dtb", "-@", "-A", "-L"],
            &["-O", "dtb", "-H", "both"],
            &["-O", "dtb", "-V", "16", "-s"],
            &["-O", "dtb", "-V", "3", "-p", "7", "-a", "16"],
            &["-O", "dts"],
            &["-O", "dtb", "-f"],
        ];
        for args in variants {
            let (want, got) = (run("dtc", dir, args, name), run(RDTC, dir, args, name));
            if want.status.code().is_none() {
                continue; // dtc crashed
            }
            let what = format!("{name} {}", args.join(" "));
            if want.status != got.status {
                problems.push(format!("{what}: {}, dtc has {}", got.status, want.status));
            } else if want.stdout != got.stdout && !known(KNOWN_MISMATCHES, name) {
                problems.push(format!("{what}: output differs"));
            }
        }
    }));
}

/// dtc leaves out some line breaks, which joins the message to the next one.
fn joined(text: &[u8]) -> String {
    String::from_utf8_lossy(text).split_whitespace().collect()
}

#[test]
fn diagnostics() {
    if !has_dtc() {
        return;
    }
    check(each(|dir, name, problems| {
        if known(KNOWN_DIAGNOSTICS, name) {
            return;
        }
        let default: &[&str] = &["-O", "dtb", "-o", "/dev/null"];
        // The checks that are off by default.
        let all = "-O dtb -o /dev/null -W node_name_chars_strict -W property_name_chars_strict \
             -W unique_unit_address_if_enabled -W no-unique_unit_address \
             -W deprecated_gpio_property";
        let all: Vec<_> = all.split_whitespace().collect();
        for args in [default, &all] {
            let (want, got) = (run("dtc", dir, args, name), run(RDTC, dir, args, name));
            if joined(&want.stderr) != joined(&got.stderr) {
                problems.push(format!(
                    "{name}:\n--- dtc\n{}\n--- rdtc\n{}",
                    String::from_utf8_lossy(&want.stderr),
                    String::from_utf8_lossy(&got.stderr)
                ));
            }
        }
    }));
}

/// The decompiled source of every golden blob compiles to the same blob.
#[test]
fn round_trip() {
    let mut problems = Vec::new();
    let mut count = 0;
    for (variant, _) in VARIANTS {
        for entry in std::fs::read_dir(tests_dir().join("golden").join(variant)).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().map_or(true, |e| e != "dtb") {
                continue;
            }
            count += 1;
            let blob = std::fs::read(&path).unwrap();
            let round = || -> Result<Vec<u8>, rdtc::Error> {
                let (mut tree, _) = rdtc::Tree::from_dtb(&blob)?;
                let options = rdtc::CheckOptions::default();
                rdtc::check(&mut tree, &options)?;
                let source = tree.to_dts();
                let mut tree = rdtc::parse_dts_str("round.dts", &source)?.tree;
                rdtc::check(&mut tree, &options)?;
                Ok(tree.to_dtb(&rdtc::DtbOptions::default())?.0)
            };
            match round() {
                Ok(again) if again == blob => {}
                Ok(_)
                    if known(
                        KNOWN_ROUND_TRIPS,
                        path.file_stem().unwrap().to_str().unwrap(),
                    ) => {}
                Ok(_) => problems.push(format!("{variant} {path:?}: blob differs")),
                Err(e) => problems.push(format!("{variant} {path:?}: {e}")),
            }
        }
    }
    assert!(count > 150, "only {count} golden blobs");
    check(problems);
}
