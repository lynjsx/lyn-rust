//! What is wrong in a file, and where.

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceLoc {
    pub offset: usize,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
}

impl DiagnosticSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            DiagnosticSeverity::Error => "error",
            DiagnosticSeverity::Warning => "warning",
            DiagnosticSeverity::Info => "info",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub severity: DiagnosticSeverity,
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

pub fn loc_at(source: &str, offset: usize) -> SourceLoc {
    let limit = offset.min(source.len());
    let mut line = 1usize;
    let mut col = 1usize;
    for b in &source.as_bytes()[..limit] {
        if *b == b'\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    SourceLoc {
        offset: limit,
        line,
        col,
    }
}
