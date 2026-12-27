//! A Device Tree Compiler in pure Rust.
//!
//! Compiles device tree source (`.dts`) to the flattened binary format (`.dtb`)
//! and back. For the same input and options the blobs are byte-identical to
//! those of the reference `dtc`.
//!
//! ```
//! let source = "/dts-v1/; / { model = \"demo\"; boot = <&cpu>; cpu: cpu {}; };";
//! let mut tree = rdtc::parse_dts_str("demo.dts", source)?.tree;
//! rdtc::check(&mut tree, &rdtc::CheckOptions::default())?;
//! tree.set_property(tree.root(), "serial-number", "0001");
//! let (blob, _warnings) = tree.to_dtb(&rdtc::DtbOptions::default())?;
//!
//! let (back, _warnings) = rdtc::Tree::from_dtb(&blob)?;
//! assert_eq!(back.node(back.root()).property("model").unwrap().value().as_str(), Some("demo"));
//! # Ok::<(), rdtc::Error>(())
//! ```
//!
//! In a `build.rs`, [`compile`] does the whole job for one file.

mod check;
mod diag;
mod dts;
mod fdt;
mod lexer;
mod overlay;
mod parser;
mod rules;
mod tree;

pub use check::{check, CheckOptions, PhandleFormat};
pub use diag::{Diagnostic, Error, Kind, Span};
pub use fdt::DtbOptions;
pub use tree::{Node, NodeId, Property, Reservation, Tree, Value, Width};

use std::path::{Path, PathBuf};

/// The result of parsing source.
#[derive(Clone, Debug)]
pub struct Parsed {
    /// The tree. Its references are not resolved until [`check`] has run.
    pub tree: Tree,
    /// Warnings.
    pub diagnostics: Vec<Diagnostic>,
    /// Every file that was read, for dependency tracking.
    pub files: Vec<PathBuf>,
}

/// Parses source text. `/include/` and `/incbin/` are resolved relative to the
/// current directory.
pub fn parse_dts_str(name: &str, source: &str) -> Result<Parsed, Error> {
    parse(name, PathBuf::new(), source.into(), &[])
}

/// Like [`parse_dts_str`], for source in any encoding and with directories to
/// search for included files.
pub fn parse_dts_bytes(name: &str, source: &[u8], include: &[PathBuf]) -> Result<Parsed, Error> {
    parse(name, PathBuf::new(), source.to_vec(), include)
}

/// Reads and parses a source file. Included files are looked up next to the
/// file that includes them, then in the `include` directories.
pub fn parse_dts_file(path: impl AsRef<Path>, include: &[PathBuf]) -> Result<Parsed, Error> {
    let path = path.as_ref();
    let name = path.to_string_lossy();
    let source = std::fs::read(path).map_err(|e| lexer::open_error(&name, &e))?;
    let dir = path.parent().unwrap_or(Path::new("")).to_owned();
    let mut parsed = parse(&name, dir, source, include)?;
    parsed.files.insert(0, path.to_owned());
    Ok(parsed)
}

fn parse(name: &str, dir: PathBuf, source: Vec<u8>, include: &[PathBuf]) -> Result<Parsed, Error> {
    let lexer = lexer::Lexer::new(name, dir, source, include.to_vec());
    let parsed = parser::Parser::new(lexer).run()?;
    let mut tree = parsed.tree;
    tree.boot_cpuid = tree.guess_boot_cpuid();
    Ok(Parsed {
        tree,
        diagnostics: parsed.diags,
        files: parsed.files,
    })
}

/// Compiles a source file to a blob with default options.
pub fn compile(path: impl AsRef<Path>) -> Result<Vec<u8>, Error> {
    let mut tree = parse_dts_file(path, &[])?.tree;
    check(&mut tree, &CheckOptions::default())?;
    Ok(tree.to_dtb(&DtbOptions::default())?.0)
}
