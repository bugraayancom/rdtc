//! Command line behaviour that needs no reference binary.

use std::io::Write;
use std::process::{Command, Output, Stdio};

const SOURCE: &str = "/dts-v1/;
/memreserve/ 0x10 0x20;
/ {
\tb = <1>;
\ta = \"x\";
\tone: z { ref = <&two>; };
\ttwo: y { };
\tcpus { #address-cells = <1>; #size-cells = <0>; cpu@7 { reg = <7>; }; };
};
";

fn run(args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rdtc"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The tool may exit without reading its input.
    let _ = child.stdin.take().unwrap().write_all(input);
    child.wait_with_output().unwrap()
}

fn blob(args: &[&str]) -> Vec<u8> {
    let out = run(args, SOURCE.as_bytes());
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(&out.stdout[..4], [0xd0, 0x0d, 0xfe, 0xed]);
    assert_eq!(
        field(&out.stdout, 1),
        out.stdout.len(),
        "totalsize for {args:?}"
    );
    out.stdout
}

fn field(blob: &[u8], i: usize) -> usize {
    u32::from_be_bytes(blob[i * 4..i * 4 + 4].try_into().unwrap()) as usize
}

#[test]
fn sizes() {
    let plain = blob(&["-O", "dtb"]);
    assert_eq!((field(&plain, 5), field(&plain, 6)), (17, 16));
    assert_eq!(blob(&["-S", "0x1000"]).len(), 0x1000);
    assert_eq!(blob(&["-p", "100"]).len(), plain.len() + 100);
    assert_eq!(blob(&["-a", "4096"]).len(), 4096);
    // Each reservation takes 16 bytes.
    assert_eq!(blob(&["-R", "3"]).len(), plain.len() + 48);
    // A minimum below the real size leaves the blob as it is.
    let small = run(&["-S", "8"], SOURCE.as_bytes());
    assert_eq!(small.stdout, plain);
    assert!(!small.stderr.is_empty());
}

#[test]
fn boot_cpu_and_version() {
    assert_eq!(field(&blob(&[]), 7), 7, "taken from the first cpu node");
    assert_eq!(field(&blob(&["-b", "5"]), 7), 5);
    for version in ["1", "2", "3", "16", "17"] {
        assert_eq!(field(&blob(&["-V", version]), 5).to_string(), version);
    }
    assert_eq!(run(&["-V", "4"], SOURCE.as_bytes()).status.code(), Some(1));
}

#[test]
fn sorted_and_symbols() {
    let out = run(&["-O", "dts", "-s"], SOURCE.as_bytes());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.find("a = ").unwrap() < text.find("b = ").unwrap());
    let text = String::from_utf8(run(&["-O", "dts", "-@"], SOURCE.as_bytes()).stdout).unwrap();
    assert!(
        text.contains("one = \"/z\";") && text.contains("two = \"/y\";"),
        "{text}"
    );
}

#[test]
fn check_levels() {
    let source = b"/dts-v1/; / { a@1 { }; };";
    let check = |args: &[&str]| {
        let out = run(args, source);
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let (code, text) = check(&["-O", "dtb"]);
    assert!(
        code == 0 && text.contains("Warning (unit_address_vs_reg)"),
        "{text}"
    );
    assert_eq!(
        check(&["-O", "dtb", "-W", "no-unit_address_vs_reg"]),
        (0, String::new())
    );
    assert_eq!(check(&["-O", "dtb", "-q"]), (0, String::new()));
    let (code, text) = check(&["-O", "dtb", "-E", "unit_address_vs_reg"]);
    assert!(
        code == 2 && text.contains("ERROR (unit_address_vs_reg)"),
        "{text}"
    );
    assert_eq!(
        check(&["-E", "unit_address_vs_reg", "-f", "-O", "dtb"]).0,
        0
    );
    let (code, text) = check(&["-W", "nonsense"]);
    assert!(code == 1 && text.contains("nonsense"), "{text}");
}

#[test]
fn files_and_dependencies() {
    let dir = std::env::temp_dir().join(format!("rdtc-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |n: &str| dir.join(n).to_str().unwrap().to_owned();
    std::fs::write(path("a b.dts"), "/dts-v1/; /include/ \"c.dtsi\"").unwrap();
    std::fs::write(path("c.dtsi"), "/ { };").unwrap();
    let out = run(
        &["-o", &path("o.dtb"), "-d", &path("o.d"), &path("a b.dts")],
        b"",
    );
    assert!(out.status.success() && out.stdout.is_empty());
    assert!(std::fs::read(path("o.dtb")).unwrap().len() > 40);
    let deps = std::fs::read_to_string(path("o.d")).unwrap();
    assert!(
        deps.contains("a\\ b.dts") && deps.contains("c.dtsi"),
        "{deps}"
    );
    // The output format follows from the name, and nothing is left on errors.
    std::fs::write(path("bad.dts"), "/dts-v1/; / { x }").unwrap();
    let out = run(&["-o", &path("bad.dtb"), &path("bad.dts")], b"");
    assert_eq!(out.status.code(), Some(1));
    assert!(!dir.join("bad.dtb").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}
