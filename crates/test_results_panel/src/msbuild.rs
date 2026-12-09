//! Parses MSBuild and compiler diagnostics, e.g.
//! `/src/Api/Program.cs(12,5): error CS0103: The name 'x' does not exist [/src/Api/Api.csproj]`,
//! out of build output. Works with both the classic console logger and the terminal logger.

use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

use collections::HashSet;
use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BuildDiagnostic {
    pub severity: Severity,
    /// The file the diagnostic is reported in, `None` for tool-level diagnostics like
    /// `MSBUILD : error MSB1009: ...`.
    pub path: Option<PathBuf>,
    /// One-based line number.
    pub line: Option<u32>,
    /// One-based column number.
    pub column: Option<u32>,
    pub code: String,
    pub message: String,
    pub project: Option<PathBuf>,
}

#[derive(Debug, Default)]
pub struct BuildSummary {
    pub errors: Vec<BuildDiagnostic>,
    pub warning_count: usize,
}

static DIAGNOSTIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:\d+>)?(?P<origin>.*?)",
        r"(?:\((?P<line>\d+)(?:,(?P<column>\d+))?(?:,\d+,\d+)?\))?",
        r"\s*:\s+(?:fatal\s+)?(?P<severity>error|warning)\s+(?P<code>[A-Za-z]+[0-9][A-Za-z0-9]*)\s*:\s*",
        r"(?P<message>.*?)",
        r"(?:\s+\[(?P<project>[^\[\]]+?\.[A-Za-z]*proj)(?:::[^\[\]]*)?\])?\s*$",
    ))
    .expect("valid diagnostic regex")
});

/// Extracts the errors and counts the warnings in `output`. MSBuild repeats every diagnostic in
/// its final summary, so duplicates are removed. Relative paths are resolved against `cwd`.
pub fn parse(output: &str, cwd: Option<&Path>) -> BuildSummary {
    let mut summary = BuildSummary::default();
    let mut seen = HashSet::default();
    for line in output.lines() {
        let Some(diagnostic) = parse_line(line.trim(), cwd) else {
            continue;
        };
        let key = (
            diagnostic.severity,
            diagnostic.path.clone(),
            diagnostic.line,
            diagnostic.column,
            diagnostic.code.clone(),
            diagnostic.message.clone(),
        );
        if !seen.insert(key) {
            continue;
        }
        match diagnostic.severity {
            Severity::Error => summary.errors.push(diagnostic),
            Severity::Warning => summary.warning_count += 1,
        }
    }
    summary
}

fn parse_line(line: &str, cwd: Option<&Path>) -> Option<BuildDiagnostic> {
    let captures = DIAGNOSTIC.captures(line)?;
    let origin = captures.name("origin").map_or("", |origin| origin.as_str().trim());
    let resolve = |path: &str| {
        let path = PathBuf::from(path);
        match cwd {
            Some(cwd) if path.is_relative() => cwd.join(path),
            _ => path,
        }
    };
    let is_file = !origin.is_empty() && (origin.contains(['/', '\\']) || origin.contains('.'));
    let number = |name: &str| {
        captures
            .name(name)
            .and_then(|value| value.as_str().parse().ok())
    };
    Some(BuildDiagnostic {
        severity: match &captures["severity"] {
            "error" => Severity::Error,
            _ => Severity::Warning,
        },
        path: is_file.then(|| resolve(origin)),
        line: number("line"),
        column: number("column"),
        code: captures["code"].to_string(),
        message: captures["message"].trim().to_string(),
        project: captures
            .name("project")
            .map(|project| resolve(project.as_str())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_console_logger_output() {
        let output = "\
  Determining projects to restore...
/src/Api/Program.cs(12,5): error CS0103: The name 'x' does not exist in the current context [/src/Api/Api.csproj]
/src/Api/Startup.cs(3,1): warning CS8019: Unnecessary using directive. [/src/Api/Api.csproj::TargetFramework=net10.0]

Build FAILED.

/src/Api/Startup.cs(3,1): warning CS8019: Unnecessary using directive. [/src/Api/Api.csproj::TargetFramework=net10.0]
/src/Api/Program.cs(12,5): error CS0103: The name 'x' does not exist in the current context [/src/Api/Api.csproj]
    1 Warning(s)
    1 Error(s)
";
        let summary = parse(output, None);
        assert_eq!(summary.warning_count, 1);
        assert_eq!(
            summary.errors,
            vec![BuildDiagnostic {
                severity: Severity::Error,
                path: Some(PathBuf::from("/src/Api/Program.cs")),
                line: Some(12),
                column: Some(5),
                code: "CS0103".into(),
                message: "The name 'x' does not exist in the current context".into(),
                project: Some(PathBuf::from("/src/Api/Api.csproj")),
            }]
        );
    }

    #[test]
    fn test_parse_terminal_logger_output() {
        let output = "\
Restore complete (0.4s)
  Api net10.0 failed with 2 error(s) (1.2s)
    /src/Api/Program.cs(1,13): error CS1002: ; expected
    Services/OrderService.cs(40,9): error CS0246: The type or namespace name 'Foo' could not be found (are you missing a using directive or an assembly reference?)

Build failed with 2 error(s) in 2.1s
";
        let summary = parse(output, Some(Path::new("/src/Api")));
        let locations: Vec<_> = summary
            .errors
            .iter()
            .map(|error| (error.path.clone().unwrap(), error.line, error.column))
            .collect();
        assert_eq!(
            locations,
            vec![
                (PathBuf::from("/src/Api/Program.cs"), Some(1), Some(13)),
                (
                    PathBuf::from("/src/Api/Services/OrderService.cs"),
                    Some(40),
                    Some(9)
                ),
            ]
        );
        assert_eq!(summary.errors[0].project, None);
        assert!(summary.errors[1].message.ends_with("assembly reference?)"));
    }

    #[test]
    fn test_parse_diagnostics_without_location() {
        let output = "\
MSBUILD : error MSB1009: Project file does not exist.
/src/Api/Api.csproj : error NU1101: Unable to find package Foo. [/src/Api/Api.csproj]
info: Microsoft.Hosting.Lifetime[0] Application started: error handling enabled
";
        let summary = parse(output, None);
        assert_eq!(summary.errors.len(), 2);
        assert_eq!(summary.errors[0].path, None);
        assert_eq!(summary.errors[0].code, "MSB1009");
        assert_eq!(
            summary.errors[1].path,
            Some(PathBuf::from("/src/Api/Api.csproj"))
        );
        assert_eq!(summary.errors[1].line, None);
    }
}
