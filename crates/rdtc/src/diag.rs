//! Source locations and diagnostics.

use std::fmt;
use std::sync::Arc;

/// A range of source text. Lines and columns count from 1, columns count
/// bytes, and the end column is exclusive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// File name, after `# <line> "<file>"` markers have been applied.
    pub file: Arc<str>,
    /// First line.
    pub line: u32,
    /// First column.
    pub col: u32,
    /// Last line.
    pub end_line: u32,
    /// Column just past the end.
    pub end_col: u32,
}

impl Span {
    pub(crate) fn to(&self, end: &Span) -> Span {
        Span {
            end_line: end.end_line,
            end_col: end.end_col,
            ..self.clone()
        }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}.{}", self.file, self.line, self.col)?;
        if self.end_line != self.line {
            write!(f, "-{}.{}", self.end_line, self.end_col)
        } else if self.end_col != self.col {
            write!(f, "-{}", self.end_col)
        } else {
            Ok(())
        }
    }
}

/// What a [`Diagnostic`] is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    /// A character sequence that is not a valid token.
    Lexical,
    /// A grammar error or an invalid construct in the source.
    Syntax,
    /// A number that does not fit its cell.
    Truncation,
    /// A failed check that is only a warning. Holds the check name.
    CheckWarning(&'static str),
    /// A failed check that is an error. Holds the check name.
    CheckError(&'static str),
    /// A label that is not in a generated table because its name is taken.
    LabelTaken,
    /// Any other warning.
    Warning,
}

/// One message for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// The category.
    pub kind: Kind,
    /// Where it happened. The first entry is the main location, the others
    /// are further places where the same node or property is defined.
    pub spans: Vec<Span>,
    /// The message text. For checks it starts with the node path.
    pub message: String,
}

impl Diagnostic {
    /// Whether this stops the compilation.
    pub fn is_error(&self) -> bool {
        matches!(
            self.kind,
            Kind::Lexical | Kind::Syntax | Kind::CheckError(_)
        )
    }

    /// Formats the message the way dtc does. `output` is the output name, which
    /// dtc prints when a check has no source location.
    pub fn render(&self, output: &str) -> String {
        let at = self.spans.first().map(|s| s.to_string());
        let check = |level: &str, name: &str| {
            let at = at.as_deref().unwrap_or(output);
            let mut s = format!("{at}: {level} ({name}): {}", self.message);
            for span in self.spans.iter().skip(1) {
                s.push_str(&format!("\n  also defined at {span}"));
            }
            s
        };
        let place = at.as_deref().unwrap_or("");
        match self.kind {
            Kind::Lexical => format!("Lexical error: {place} {}", self.message),
            Kind::Syntax => format!("Error: {place} {}", self.message),
            Kind::Truncation => format!("WARNING: {place}: {}", self.message),
            Kind::LabelTaken => format!("WARNING: {}", self.message),
            Kind::CheckWarning(n) => check("Warning", n),
            Kind::CheckError(n) => check("ERROR", n),
            Kind::Warning => format!("Warning: {}", self.message),
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render("<tree>"))
    }
}

/// A failure that prevents a result from being produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// Summary of what went wrong.
    pub message: String,
    /// The individual problems that were found, if any.
    pub diagnostics: Vec<Diagnostic>,
    /// Whether the input was readable but a check rejected the tree. The dtc
    /// command line tells the two apart by exit status.
    pub checks_failed: bool,
}

impl Error {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Error {
            message: message.into(),
            diagnostics: Vec::new(),
            checks_failed: false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for d in &self.diagnostics {
            writeln!(f, "{d}")?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}
