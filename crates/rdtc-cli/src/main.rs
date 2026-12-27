//! `rdtc`: a drop-in for the `dtc` command line.

use rdtc::{CheckOptions, Diagnostic, DtbOptions, Error, Kind, PhandleFormat, Tree};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "\
Usage: rdtc [options] <input file>

  -q, --quiet                 -q hides warnings, -qq also errors
  -I, --in-format <arg>       Input format: dts or dtb
  -o, --out <arg>             Output file
  -O, --out-format <arg>      Output format: dts or dtb
  -V, --out-version <arg>     Blob version to produce, default 17
  -d, --out-dependency <arg>  Write a dependency file for make
  -R, --reserve <arg>         Make space for <arg> reserve map entries
  -S, --space <arg>           Make the blob at least <arg> bytes long
  -p, --pad <arg>             Add <arg> bytes of padding to the blob
  -a, --align <arg>           Pad the blob to a multiple of <arg> bytes
  -b, --boot-cpu <arg>        Set the physical boot cpu
  -f, --force                 Produce output even if the tree has errors
  -i, --include <arg>         Add a directory to search for include files
  -s, --sort                  Sort nodes and properties
  -H, --phandle <arg>         Phandle properties: legacy, epapr or both
  -W, --warning <arg>         Enable a warning, or disable it with no-<arg>
  -E, --error <arg>           Enable an error, or disable it with no-<arg>
  -@, --symbols               Generate __symbols__
  -L, --local-fixups          Generate fixup nodes for non-overlays too
  -A, --auto-alias            Add labels to /aliases
  -h, --help                  Print this help
  -v, --version               Print the version
";

/// Short name, long name, and whether the option takes a value.
const OPTIONS: &[(char, &str, bool)] = &[
    ('q', "quiet", false),
    ('I', "in-format", true),
    ('o', "out", true),
    ('O', "out-format", true),
    ('V', "out-version", true),
    ('d', "out-dependency", true),
    ('R', "reserve", true),
    ('S', "space", true),
    ('p', "pad", true),
    ('a', "align", true),
    ('b', "boot-cpu", true),
    ('f', "force", false),
    ('i', "include", true),
    ('s', "sort", false),
    ('H', "phandle", true),
    ('W', "warning", true),
    ('E', "error", true),
    ('@', "symbols", false),
    ('L', "local-fixups", false),
    ('A', "auto-alias", false),
    ('h', "help", false),
    ('v', "version", false),
];

/// Splits the command line into options and file names, like `getopt_long`.
#[allow(clippy::type_complexity)]
fn split_args(args: &[String]) -> Result<(Vec<(char, String)>, Vec<String>), String> {
    let mut opts = Vec::new();
    let mut files = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--" {
            files.extend(it.cloned());
            break;
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_owned())),
                None => (long, None),
            };
            let exact = OPTIONS.iter().filter(|o| o.1 == name);
            let mut hits: Vec<_> = exact.collect();
            if hits.is_empty() {
                hits = OPTIONS.iter().filter(|o| o.1.starts_with(name)).collect();
            }
            let [(short, _, takes)] = hits[..] else {
                return Err(format!("unrecognized option '--{name}'"));
            };
            let value = match (takes, value) {
                (false, None) => String::new(),
                (false, Some(_)) => return Err(format!("option '--{name}' takes no value")),
                (true, Some(v)) => v,
                (true, None) => match it.next() {
                    Some(v) => v.clone(),
                    None => return Err(format!("option '--{name}' requires a value")),
                },
            };
            opts.push((*short, value));
        } else if arg.len() > 1 && arg.starts_with('-') {
            let mut chars = arg[1..].chars();
            while let Some(c) = chars.next() {
                let Some((_, _, takes)) = OPTIONS.iter().find(|o| o.0 == c) else {
                    return Err(format!("unsupported option '-{c}'"));
                };
                if !takes {
                    opts.push((c, String::new()));
                    continue;
                }
                let rest = chars.as_str().to_owned();
                let value = if rest.is_empty() {
                    let next = it.next().cloned();
                    next.ok_or_else(|| format!("option '-{c}' requires a value"))?
                } else {
                    rest
                };
                opts.push((c, value));
                break;
            }
        } else {
            files.push(arg.clone());
        }
    }
    Ok((opts, files))
}

/// Parses a decimal, octal or hexadecimal number.
fn number(opt: char, s: &str) -> Result<u32, String> {
    let bad = || format!("Invalid argument \"{s}\" to -{opt} option");
    let (radix, digits) = match s.as_bytes() {
        [b'0', b'x' | b'X', ..] => (16, &s[2..]),
        [b'0', _, ..] => (8, &s[1..]),
        _ => (10, s),
    };
    if digits.starts_with('+') {
        return Err(bad());
    }
    u32::from_str_radix(digits, radix).map_err(|_| bad())
}

/// The format a file name or its contents suggest.
fn guess_format(name: &str, data: Option<&[u8]>) -> Option<&'static str> {
    let ext = Path::new(name).extension().and_then(|e| e.to_str());
    if let Some(d) = data {
        if d.starts_with(&[0xd0, 0x0d, 0xfe, 0xed]) {
            return Some("dtb");
        }
    }
    match ext?.to_ascii_lowercase().as_str() {
        "dts" => Some("dts"),
        "dtb" => Some("dtb"),
        _ => None,
    }
}

fn make_escape(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        match c {
            ' ' | '#' | '\\' => out.extend(['\\', c]),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out
}

struct Failure {
    message: String,
    code: u8,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure {
            message: format!("FATAL ERROR: {message}"),
            code: 1,
        }
    }
}

/// Prints diagnostics as far as `-q` allows.
struct Reporter {
    quiet: usize,
    output: String,
}

impl Reporter {
    fn show(&self, diags: &[Diagnostic]) {
        for d in diags {
            let limit = match d.kind {
                Kind::CheckWarning(_) | Kind::Warning => 1,
                Kind::CheckError(_) => 2,
                _ => usize::MAX,
            };
            if self.quiet < limit {
                eprintln!("{}", d.render(&self.output));
            }
        }
    }

    fn fail(&self, e: &Error) -> Failure {
        self.show(&e.diagnostics);
        if e.checks_failed {
            Failure {
                message: format!("ERROR: {}", e.message),
                code: 2,
            }
        } else {
            e.message.clone().into()
        }
    }
}

fn run(args: &[String]) -> Result<(), Failure> {
    let usage = |m: String| Failure {
        message: format!("{m}\n\n{HELP}"),
        code: 1,
    };
    let (opts, files) = split_args(args).map_err(usage)?;

    let mut quiet = 0;
    let (mut in_format, mut out_format) = (None, None);
    let mut out_name = "-".to_owned();
    let mut dep_name = None;
    let mut boot_cpu = None;
    let mut sort = false;
    let mut include = Vec::new();
    let mut checks = CheckOptions::default();
    let mut dtb = DtbOptions::default();
    for (opt, value) in opts {
        match opt {
            'q' => quiet += 1,
            'I' => in_format = Some(value),
            'O' => out_format = Some(value),
            'o' => out_name = value,
            'V' => dtb.version = number(opt, &value)?,
            'd' => dep_name = Some(value),
            'R' => dtb.reserve = number(opt, &value)? as usize,
            'S' => dtb.min_size = number(opt, &value)? as usize,
            'p' => dtb.pad = number(opt, &value)? as usize,
            'a' => {
                dtb.align = number(opt, &value)? as usize;
                if !dtb.align.is_power_of_two() {
                    return Err(format!("Invalid argument \"{value}\" to -a option").into());
                }
            }
            'b' => boot_cpu = Some(number(opt, &value)?),
            'f' => checks.force = true,
            'i' => include.push(PathBuf::from(value)),
            's' => sort = true,
            'H' => {
                checks.phandle_format = match value.as_str() {
                    "legacy" => PhandleFormat::Legacy,
                    "epapr" => PhandleFormat::Epapr,
                    "both" => PhandleFormat::Both,
                    _ => return Err(format!("Invalid argument \"{value}\" to -H option").into()),
                }
            }
            'W' | 'E' => {
                let off = value.strip_prefix("no-").or(value.strip_prefix("no_"));
                let (name, on) = off.map_or((value.as_str(), true), |n| (n, false));
                let done = if opt == 'W' {
                    checks.set_warning(name, on)
                } else {
                    checks.set_error(name, on)
                };
                done.map_err(|e| e.message)?;
            }
            '@' => checks.symbols = true,
            'L' => checks.local_fixups = true,
            'A' => checks.auto_alias = true,
            'h' => {
                print!("{HELP}");
                return Ok(());
            }
            _ => {
                println!("Version: rdtc {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
        }
    }
    if files.len() > 1 {
        return Err(usage("extra arguments".into()));
    }
    if dtb.pad > 0 && dtb.min_size > 0 {
        return Err("Can't set both -p and -S".to_owned().into());
    }
    let input = files.first().map_or("-", String::as_str);

    let read_error = |e: std::io::Error| {
        let text = e.to_string();
        let reason = text.split(" (os error").next().unwrap_or("").to_owned();
        Failure::from(format!("Couldn't open \"{input}\": {reason}"))
    };
    let mut data = Vec::new();
    if input == "-" {
        let mut stdin = std::io::stdin().lock();
        stdin.read_to_end(&mut data).map_err(read_error)?;
    } else {
        data = std::fs::read(input).map_err(read_error)?;
    }

    let in_format = in_format.unwrap_or_else(|| {
        // Standard input is source unless told otherwise.
        let data = (input != "-").then_some(data.as_slice());
        guess_format(input, data).unwrap_or("dts").to_owned()
    });
    let out_format = out_format.unwrap_or_else(|| {
        let default = if in_format == "dts" { "dtb" } else { "dts" };
        guess_format(&out_name, None).unwrap_or(default).to_owned()
    });
    for (format, what, others) in [
        (&in_format, "input", &["fs"][..]),
        (&out_format, "output", &["yaml", "asm"]),
    ] {
        if others.contains(&format.as_str()) {
            return Err(format!("{what} format \"{format}\" is not supported by rdtc").into());
        }
        if format != "dts" && format != "dtb" {
            return Err(format!("Unknown {what} format \"{format}\"").into());
        }
    }

    let reporter = Reporter {
        quiet,
        output: match out_name.as_str() {
            "-" => "<stdout>".into(),
            n => n.to_owned(),
        },
    };
    let mut sources = vec![PathBuf::from(input)];
    let mut tree = if in_format == "dts" {
        let parsed = if input == "-" {
            rdtc::parse_dts_bytes("<stdin>", &data, &include)
        } else {
            rdtc::parse_dts_file(input, &include)
        };
        let parsed = parsed.map_err(|e| reporter.fail(&e))?;
        reporter.show(&parsed.diagnostics);
        if input != "-" {
            sources = parsed.files;
        }
        parsed.tree
    } else {
        let (tree, diags) = Tree::from_dtb(&data).map_err(|e| reporter.fail(&e))?;
        reporter.show(&diags);
        tree
    };

    if let Some(name) = dep_name {
        let mut line = format!("{}:", make_escape(&out_name));
        for f in sources {
            line.push(' ');
            line.push_str(&make_escape(&f.to_string_lossy()));
        }
        line.push('\n');
        write_file(&name, line.as_bytes())?;
    }

    if let Some(b) = boot_cpu {
        tree.boot_cpuid = b;
    }
    let diags = rdtc::check(&mut tree, &checks).map_err(|e| reporter.fail(&e))?;
    reporter.show(&diags);
    if sort {
        tree.sort();
    }
    let out = if out_format == "dts" {
        tree.to_dts().into_bytes()
    } else {
        let (blob, diags) = tree.to_dtb(&dtb).map_err(|e| reporter.fail(&e))?;
        reporter.show(&diags);
        blob
    };
    write_file(&out_name, &out)
}

fn write_file(name: &str, data: &[u8]) -> Result<(), Failure> {
    let done = if name == "-" {
        let mut out = std::io::stdout().lock();
        out.write_all(data).and_then(|()| out.flush())
    } else {
        std::fs::write(name, data)
    };
    done.map_err(|e| {
        let text = e.to_string();
        let reason = text.split(" (os error").next().unwrap_or("").to_owned();
        format!("Couldn't open output file {name}: {reason}").into()
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(f) => {
            eprintln!("{}", f.message.trim_end());
            ExitCode::from(f.code)
        }
    }
}
