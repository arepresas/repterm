//! Local parsing of structured test results from terminal output.
//!
//! Parsing is output-based and best-effort for common Rust, Python and
//! JavaScript test runners. Unsupported or malformed output returns `None`, so
//! the command block keeps working exactly as before. Nothing is sent to a
//! network service and rerun commands are only generated, never executed here.

use regex::Regex;
use std::sync::OnceLock;

/// Maximum number of failed test entries kept for one command block.
pub const MAX_TEST_FAILURES: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestRunner {
    Cargo,
    Pytest,
    Jest,
    Vitest,
    NodeTest,
    Mocha,
}

impl TestRunner {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cargo => "cargo test",
            Self::Pytest => "pytest",
            Self::Jest => "jest",
            Self::Vitest => "vitest",
            Self::NodeTest => "node --test",
            Self::Mocha => "mocha",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RerunTarget {
    Test,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedTest {
    /// The runner's test identifier (cargo test path, pytest node id, JS test
    /// title, or node test name).
    pub name: String,
    /// Test file when the runner reports one. Used for file-targeted reruns
    /// and may also disambiguate repeated test names.
    pub file: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestSummary {
    pub runner: TestRunner,
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub failures: Vec<FailedTest>,
}

impl TestSummary {
    /// Compact label for the command-block toolbar and tooltip.
    pub fn label(&self) -> String {
        format!(
            "{} passed · {} failed · {} ignored",
            self.passed, self.failed, self.ignored
        )
    }

    /// Returns the shell command that reruns one failure as either a single
    /// test or its whole file. The generated command is shown in the UI before
    /// execution and every user-derived argument is single-quoted.
    pub fn rerun_command(&self, failure: &FailedTest, target: RerunTarget) -> Option<String> {
        match target {
            RerunTarget::File => self.rerun_file_command(failure),
            RerunTarget::Test => self.rerun_test_command(failure),
        }
    }

    pub fn rerun_test_command(&self, failure: &FailedTest) -> Option<String> {
        let name = failure.name.trim();
        if name.starts_with('-') {
            return None;
        }
        let file = failure
            .file
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty() && !f.starts_with('-'));
        match self.runner {
            TestRunner::Cargo => {
                if name.is_empty() {
                    return None;
                }
                let mut command = String::from("cargo test");
                if let Some(flag) = file.and_then(cargo_target_flag) {
                    command.push(' ');
                    command.push_str(&flag);
                }
                command.push(' ');
                command.push_str(&shell_quote(name));
                command.push_str(" -- --exact");
                Some(command)
            }
            TestRunner::Pytest => {
                if name.is_empty() {
                    return None;
                }
                let node = if name.contains("::") || name.ends_with(".py") {
                    name.to_owned()
                } else if let Some(file) = file {
                    format!("{file}::{name}")
                } else {
                    name.to_owned()
                };
                Some(format!("pytest {}", shell_quote(&node)))
            }
            TestRunner::Jest => {
                if name.is_empty() && file.is_none() {
                    return None;
                }
                let mut command = String::from("jest");
                if let Some(file) = file {
                    command.push_str(" --runTestsByPath ");
                    command.push_str(&shell_quote(file));
                }
                if !name.is_empty() {
                    command.push_str(" -t ");
                    command.push_str(&shell_quote(&regex::escape(name)));
                }
                Some(command)
            }
            TestRunner::Vitest => {
                if name.is_empty() && file.is_none() {
                    return None;
                }
                let mut command = String::from("vitest run");
                if let Some(file) = file {
                    command.push(' ');
                    command.push_str(&shell_quote(file));
                }
                if !name.is_empty() {
                    command.push_str(" -t ");
                    command.push_str(&shell_quote(&regex::escape(name)));
                }
                Some(command)
            }
            TestRunner::NodeTest => {
                if name.is_empty() && file.is_none() {
                    return None;
                }
                let mut command = String::from("node --test");
                if !name.is_empty() {
                    command.push_str(" --test-name-pattern ");
                    command.push_str(&shell_quote(&regex::escape(name)));
                }
                if let Some(file) = file {
                    command.push(' ');
                    command.push_str(&shell_quote(file));
                }
                Some(command)
            }
            TestRunner::Mocha => {
                if name.is_empty() && file.is_none() {
                    return None;
                }
                let mut command = String::from("mocha");
                if let Some(file) = file {
                    command.push(' ');
                    command.push_str(&shell_quote(file));
                }
                if !name.is_empty() {
                    command.push_str(" --grep ");
                    command.push_str(&shell_quote(&regex::escape(name)));
                }
                Some(command)
            }
        }
    }

    pub fn rerun_file_command(&self, failure: &FailedTest) -> Option<String> {
        let file = failure
            .file
            .as_deref()
            .map(str::trim)
            .filter(|file| !file.is_empty() && !file.starts_with('-'))?;
        match self.runner {
            TestRunner::Cargo => cargo_file_command(file),
            TestRunner::Pytest => Some(format!("pytest {}", shell_quote(file))),
            TestRunner::Jest => Some(format!("jest --runTestsByPath {}", shell_quote(file))),
            TestRunner::Vitest => Some(format!("vitest run {}", shell_quote(file))),
            TestRunner::NodeTest => Some(format!("node --test {}", shell_quote(file))),
            TestRunner::Mocha => Some(format!("mocha {}", shell_quote(file))),
        }
    }
}

/// POSIX single-quote escaping for a single shell argument. Always quoting
/// keeps test names and paths with spaces or shell metacharacters inert.
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn cargo_target_flag(file: &str) -> Option<String> {
    let normalized = file.replace('\\', "/");
    if let Some(rest) = normalized.strip_prefix("tests/") {
        let stem = rest.strip_suffix(".rs")?;
        if !stem.is_empty() && !stem.contains('/') && !stem.starts_with('-') {
            return Some(format!("--test {}", shell_quote(stem)));
        }
    }
    if normalized == "src/lib.rs" {
        return Some("--lib".to_owned());
    }
    None
}

fn cargo_file_command(file: &str) -> Option<String> {
    let flag = cargo_target_flag(file)?;
    Some(format!("cargo test {flag}"))
}

/// Whether a shell command line plausibly runs one of the supported test
/// runners. Used to gate live progress parsing so ordinary commands do not
/// sync and re-scan the terminal grid on every poll.
pub fn command_looks_like_test_run(command: &str) -> bool {
    command.split([';', '|', '&', '\n']).any(|segment| {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let Some(program_index) = tokens.iter().position(|token| {
            let assignment = token.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            });
            !assignment && !matches!(*token, "env" | "time" | "command" | "exec")
        }) else {
            return false;
        };
        let program = tokens[program_index]
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(tokens[program_index]);
        let args = &tokens[program_index + 1..];
        match program {
            "cargo" => {
                args.first() == Some(&"test")
                    || (args.first() == Some(&"nextest") && args.get(1) == Some(&"run"))
            }
            "pytest" | "py.test" | "jest" | "vitest" | "mocha" => true,
            "node" => args
                .iter()
                .any(|arg| *arg == "--test" || arg.starts_with("--test-")),
            "python" | "python3" | "py" => args
                .windows(2)
                .any(|pair| pair[0] == "-m" && matches!(pair[1], "pytest" | "unittest")),
            "npm" => {
                args.first().is_some_and(|arg| matches!(*arg, "test" | "t"))
                    || (matches!(args.first(), Some(&"run") | Some(&"run-script"))
                        && args.get(1).is_some_and(|script| script.starts_with("test")))
            }
            "yarn" | "pnpm" | "bun" => {
                args.first().is_some_and(|arg| *arg == "test")
                    || (matches!(args.first(), Some(&"run") | Some(&"run-script"))
                        && args.get(1).is_some_and(|script| script.starts_with("test")))
                    || args
                        .first()
                        .is_some_and(|arg| matches!(*arg, "jest" | "vitest" | "mocha"))
            }
            "npx" | "bunx" => args
                .iter()
                .find(|arg| !arg.starts_with('-'))
                .is_some_and(|arg| matches!(*arg, "jest" | "vitest" | "mocha")),
            _ => false,
        }
    })
}

/// Parses test results from captured command output. Returns `None` when the
/// output does not belong to a supported runner or contains no usable result.
pub fn parse(output: &str) -> Option<TestSummary> {
    let lines: Vec<&str> = output
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    if lines.iter().all(|line| line.trim().is_empty()) {
        return None;
    }
    match detect_runner(&lines)? {
        TestRunner::Cargo => parse_cargo(&lines),
        TestRunner::Pytest => parse_pytest(&lines),
        TestRunner::Jest => parse_jest(&lines),
        TestRunner::Vitest => parse_vitest(&lines),
        TestRunner::NodeTest => parse_node_test(&lines),
        TestRunner::Mocha => parse_mocha(&lines),
    }
}

fn detect_runner(lines: &[&str]) -> Option<TestRunner> {
    let mut cargo = false;
    let mut pytest = false;
    let mut vitest = false;
    let mut jest = false;
    let mut jest_marks = false;
    let mut node = false;
    let mut node_marks = false;
    let mut mocha = false;
    for &line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with("test result:")
            || cargo_test_regex().is_match(line)
            || cargo_running_regex().is_match(line)
            || trimmed.starts_with("running ") && trimmed.ends_with(" tests")
        {
            cargo = true;
        }
        if trimmed.starts_with("=== test session starts")
            || pytest_summary_counts(line).is_some()
            || pytest_verbose_regex().is_match(line)
            || is_pytest_failure_line(trimmed)
        {
            pytest = true;
        }
        if trimmed.starts_with("Test Files")
            || is_vitest_summary(line)
            || is_vitest_mark_line(line)
            || (trimmed.starts_with("FAIL ") && trimmed.contains(" > "))
        {
            vitest = true;
        }
        if trimmed.starts_with("Test Suites:")
            || trimmed.starts_with("Tests:")
            || jest_header_file(line).is_some()
        {
            jest = true;
        }
        if is_jest_mark_line(line) {
            jest_marks = true;
        }
        if node_summary_regex().is_match(trimmed) || node_tap_regex().is_match(line) {
            node = true;
        }
        if node_spec_mark(line).is_some() {
            node_marks = true;
        }
        if mocha_summary_regex().is_match(trimmed) {
            mocha = true;
        }
    }
    // Vitest uses Jest-like marks and a summary; check it before Jest. Node's
    // summary is unique, and Cargo/pytest signatures do not overlap JS marks.
    if cargo {
        Some(TestRunner::Cargo)
    } else if pytest {
        Some(TestRunner::Pytest)
    } else if vitest {
        Some(TestRunner::Vitest)
    } else if node || (node_marks && !jest) {
        Some(TestRunner::NodeTest)
    } else if mocha && !jest {
        Some(TestRunner::Mocha)
    } else if jest || jest_marks {
        Some(TestRunner::Jest)
    } else {
        None
    }
}

fn parse_cargo(lines: &[&str]) -> Option<TestSummary> {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let mut summary = (0usize, 0usize, 0usize);
    let mut saw_summary = false;
    let mut failures: Vec<FailedTest> = Vec::new();
    let mut current_file: Option<String> = None;
    let mut in_failures = false;
    let mut saw_result = false;
    for &raw in lines {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if let Some(captures) = cargo_running_regex().captures(line) {
            current_file = captures
                .name("path")
                .map(|value| value.as_str().trim().to_owned());
            in_failures = false;
            continue;
        }
        if trimmed.starts_with("Doc-tests ") {
            current_file = None;
            in_failures = false;
            continue;
        }
        if trimmed == "failures:" {
            in_failures = true;
            continue;
        }
        if trimmed.starts_with("---- ") || trimmed.starts_with("test result:") {
            in_failures = false;
        }
        if in_failures {
            if trimmed.is_empty() {
                in_failures = false;
            } else if !trimmed.starts_with("failures:") {
                push_failure(&mut failures, trimmed, current_file.as_deref());
            }
            continue;
        }
        if let Some(captures) = cargo_summary_regex().captures(line) {
            saw_summary = true;
            saw_result = true;
            summary.0 += capture_usize(&captures, "passed");
            summary.1 += capture_usize(&captures, "failed");
            summary.2 += capture_usize(&captures, "ignored");
            continue;
        }
        if let Some(captures) = cargo_test_regex().captures(line) {
            let (Some(name), Some(status)) = (
                captures.name("name").map(|value| value.as_str().trim()),
                captures.name("status").map(|value| value.as_str()),
            ) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            match status {
                "ok" => {
                    passed += 1;
                    saw_result = true;
                }
                "FAILED" => {
                    failed += 1;
                    saw_result = true;
                    push_failure(&mut failures, name, current_file.as_deref());
                }
                "ignored" => {
                    ignored += 1;
                    saw_result = true;
                }
                _ => {}
            }
        }
    }
    if !saw_result {
        return None;
    }
    let event_total = passed + failed + ignored;
    let summary_total = summary.0 + summary.1 + summary.2;
    let (passed, mut failed, ignored) = if saw_summary && summary_total >= event_total {
        summary
    } else {
        (passed, failed, ignored)
    };
    if !saw_summary && failed == 0 && !failures.is_empty() {
        failed = failures.len();
    }
    Some(TestSummary {
        runner: TestRunner::Cargo,
        passed,
        failed,
        ignored,
        failures,
    })
}

fn parse_pytest(lines: &[&str]) -> Option<TestSummary> {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let mut summary: Option<(usize, usize, usize)> = None;
    let mut failures: Vec<FailedTest> = Vec::new();
    let mut saw_result = false;
    for &raw in lines {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if let Some(counts) = pytest_summary_counts(line) {
            summary = Some(counts);
            saw_result = true;
            continue;
        }
        if is_pytest_failure_line(trimmed) {
            let (prefix, rest) = trimmed
                .split_once(char::is_whitespace)
                .map(|(prefix, rest)| (prefix, rest.trim()))
                .unwrap_or((trimmed, ""));
            let status = prefix;
            let node = rest.split(" - ").next().unwrap_or(rest).trim();
            if !node.is_empty() && node.contains(".py") {
                saw_result = true;
                if status == "FAILED" || status == "ERROR" {
                    push_failure(&mut failures, node, pytest_file(node).as_deref());
                }
            }
            continue;
        }
        if let Some(captures) = pytest_verbose_regex().captures(line) {
            let Some(node) = captures.name("node").map(|value| value.as_str().trim()) else {
                continue;
            };
            let Some(status) = captures.name("status").map(|value| value.as_str()) else {
                continue;
            };
            saw_result = true;
            match status {
                "PASSED" | "XPASS" => passed += 1,
                "FAILED" | "ERROR" => {
                    failed += 1;
                    push_failure(&mut failures, node, pytest_file(node).as_deref());
                }
                "SKIPPED" | "XFAIL" => ignored += 1,
                _ => {}
            }
        }
    }
    if !saw_result {
        return None;
    }
    let event_total = passed + failed + ignored;
    let (passed, mut failed, ignored) = match summary {
        Some(counts) if counts.0 + counts.1 + counts.2 >= event_total => counts,
        _ => (passed, failed, ignored),
    };
    if summary.is_none() && failed == 0 && !failures.is_empty() {
        failed = failures.len();
    }
    Some(TestSummary {
        runner: TestRunner::Pytest,
        passed,
        failed,
        ignored,
        failures,
    })
}

fn parse_jest(lines: &[&str]) -> Option<TestSummary> {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let mut summary: Option<(usize, usize, usize)> = None;
    let mut failures: Vec<FailedTest> = Vec::new();
    let mut header_failures: Vec<FailedTest> = Vec::new();
    let mut current_file: Option<String> = None;
    let mut saw_result = false;
    for &raw in lines {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if let Some(file) = jest_header_file(line) {
            current_file = Some(file);
            continue;
        }
        if let Some(counts) = jest_summary_counts(line) {
            summary = Some(counts);
            saw_result = true;
            continue;
        }
        if let Some(name) = trimmed.strip_prefix('●') {
            let name = name.trim();
            if !name.is_empty() {
                saw_result = true;
                header_failures.push(FailedTest {
                    name: clip_name(failure_tail(name)),
                    file: current_file.clone(),
                });
            }
            continue;
        }
        if let Some((mark, name)) = jest_mark_line(line) {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            saw_result = true;
            match mark {
                TestMark::Passed => passed += 1,
                TestMark::Failed => {
                    failed += 1;
                    push_failure(&mut failures, name, current_file.as_deref());
                }
                TestMark::Ignored => ignored += 1,
            }
        }
    }
    for failure in header_failures {
        let last = failure_tail(&failure.name);
        let duplicate = failures
            .iter()
            .any(|existing| failure_tail(&existing.name) == last && existing.file == failure.file);
        if !duplicate {
            push_failure(&mut failures, &failure.name, failure.file.as_deref());
        }
    }
    if !saw_result {
        return None;
    }
    let event_total = passed + failed + ignored;
    let (passed, mut failed, ignored) = match summary {
        Some(counts) if counts.0 + counts.1 + counts.2 >= event_total => counts,
        _ => (passed, failed, ignored),
    };
    if summary.is_none() && failed == 0 && !failures.is_empty() {
        failed = failures.len();
    }
    Some(TestSummary {
        runner: TestRunner::Jest,
        passed,
        failed,
        ignored,
        failures,
    })
}

fn parse_vitest(lines: &[&str]) -> Option<TestSummary> {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let mut summary: Option<(usize, usize, usize)> = None;
    let mut failures: Vec<FailedTest> = Vec::new();
    let mut saw_result = false;
    for &raw in lines {
        let line = raw.trim_end_matches('\r');
        if let Some(counts) = vitest_summary_counts(line) {
            summary = Some(counts);
            saw_result = true;
            continue;
        }
        if let Some((file, name)) = vitest_failure_header(line) {
            if !name.is_empty() {
                saw_result = true;
                push_failure(&mut failures, &name, Some(&file));
            }
            continue;
        }
        if let Some((mark, file, name)) = vitest_mark_line(line) {
            saw_result = true;
            match mark {
                TestMark::Passed => passed += 1,
                TestMark::Failed => {
                    failed += 1;
                    push_failure(&mut failures, &name, Some(&file));
                }
                TestMark::Ignored => ignored += 1,
            }
        }
    }
    if !saw_result {
        return None;
    }
    let event_total = passed + failed + ignored;
    let (passed, mut failed, ignored) = match summary {
        Some(counts) if counts.0 + counts.1 + counts.2 >= event_total => counts,
        _ => (passed, failed, ignored),
    };
    if summary.is_none() && failed == 0 && !failures.is_empty() {
        failed = failures.len();
    }
    Some(TestSummary {
        runner: TestRunner::Vitest,
        passed,
        failed,
        ignored,
        failures,
    })
}

fn parse_node_test(lines: &[&str]) -> Option<TestSummary> {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let mut summary_pass = None;
    let mut summary_fail = None;
    let mut summary_skipped = None;
    let mut summary_todo = None;
    let mut summary_cancelled = None;
    let mut summary_tests = false;
    let mut failures: Vec<FailedTest> = Vec::new();
    let mut current_file: Option<String> = None;
    let mut suite_rows: Vec<String> = Vec::new();
    let mut saw_result = false;
    for &raw in lines {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if let Some(captures) = node_summary_regex().captures(trimmed) {
            let kind = captures.name("kind").map(|m| m.as_str()).unwrap_or("");
            let count = captures
                .name("count")
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(0);
            match kind {
                "tests" => {
                    summary_tests = true;
                    saw_result = true;
                }
                "pass" => {
                    summary_pass = Some(count);
                    saw_result = true;
                }
                "fail" => {
                    summary_fail = Some(count);
                    saw_result = true;
                }
                "skipped" => summary_skipped = Some(count),
                "todo" => summary_todo = Some(count),
                "cancelled" => summary_cancelled = Some(count),
                _ => {}
            }
            continue;
        }
        if let Some(name) = trimmed.strip_prefix("▶ ") {
            let name = name.trim();
            suite_rows.push(name.to_owned());
            if looks_like_test_file(name) {
                current_file = Some(name.to_owned());
            }
            continue;
        }
        if let Some(captures) = node_tap_regex().captures(line) {
            let status = captures.name("status").map(|m| m.as_str()).unwrap_or("");
            let name = captures
                .name("name")
                .map(|m| m.as_str().trim())
                .unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let directive = captures
                .name("directive")
                .map(|m| m.as_str().trim().to_ascii_uppercase());
            saw_result = true;
            if directive.as_deref().is_some_and(|directive| {
                directive.starts_with("SKIP") || directive.starts_with("TODO")
            }) {
                ignored += 1;
            } else if status == "ok" {
                passed += 1;
            } else {
                failed += 1;
                push_failure(&mut failures, name, current_file.as_deref());
            }
            continue;
        }
        if let Some((mark, name)) = node_spec_mark(line) {
            let name = name.trim();
            if suite_rows.iter().any(|suite| suite == name) {
                continue;
            }
            if name.is_empty() {
                continue;
            }
            saw_result = true;
            match mark {
                TestMark::Passed => passed += 1,
                TestMark::Failed => {
                    failed += 1;
                    push_failure(&mut failures, name, current_file.as_deref());
                }
                TestMark::Ignored => ignored += 1,
            }
        }
    }
    if !saw_result && summary_pass.is_none() && summary_fail.is_none() {
        return None;
    }
    let has_summary = summary_tests || summary_pass.is_some() || summary_fail.is_some();
    let (passed, failed, ignored) = if has_summary {
        let skipped = summary_skipped.unwrap_or(0) + summary_todo.unwrap_or(0);
        let cancelled = summary_cancelled.unwrap_or(0);
        (
            summary_pass.unwrap_or(passed),
            summary_fail.unwrap_or(failed) + cancelled,
            skipped,
        )
    } else {
        (passed, failed, ignored)
    };
    Some(TestSummary {
        runner: TestRunner::NodeTest,
        passed,
        failed,
        ignored,
        failures,
    })
}

fn parse_mocha(lines: &[&str]) -> Option<TestSummary> {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let mut summary: Option<(usize, usize, usize)> = None;
    let mut failures: Vec<FailedTest> = Vec::new();
    let mut saw_result = false;
    for &raw in lines {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if let Some(captures) = mocha_summary_regex().captures(trimmed) {
            let count = captures
                .name("count")
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(0);
            let kind = captures.name("kind").map(|m| m.as_str()).unwrap_or("");
            saw_result = true;
            match kind {
                "passing" => {
                    summary.get_or_insert((0, 0, 0)).0 = count;
                }
                "failing" => {
                    summary.get_or_insert((0, 0, 0)).1 = count;
                }
                "pending" => {
                    summary.get_or_insert((0, 0, 0)).2 = count;
                }
                _ => {}
            }
            continue;
        }
        if let Some((mark, name)) = jest_mark_line(line) {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            saw_result = true;
            match mark {
                TestMark::Passed => passed += 1,
                TestMark::Failed => {
                    failed += 1;
                    push_failure(&mut failures, name, None);
                }
                TestMark::Ignored => ignored += 1,
            }
            continue;
        }
        if summary.is_none() {
            if let Some(captures) = mocha_failure_regex().captures(line) {
                let name = captures
                    .name("name")
                    .map(|m| m.as_str().trim())
                    .unwrap_or("");
                if !name.is_empty() {
                    push_failure(&mut failures, name, None);
                }
            }
        }
    }
    if !saw_result {
        return None;
    }
    let event_total = passed + failed + ignored;
    let (passed, mut failed, ignored) = match summary {
        Some(counts) if counts.0 + counts.1 + counts.2 >= event_total => counts,
        _ => (passed, failed, ignored),
    };
    if summary.is_none() && failed == 0 && !failures.is_empty() {
        failed = failures.len();
    }
    Some(TestSummary {
        runner: TestRunner::Mocha,
        passed,
        failed,
        ignored,
        failures,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TestMark {
    Passed,
    Failed,
    Ignored,
}

fn jest_header_file(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("PASS ")
        .or_else(|| trimmed.strip_prefix("FAIL "))?
        .trim();
    if rest.is_empty() || rest.contains(" > ") {
        return None;
    }
    let rest = jest_duration_suffix_regex()
        .replace(rest, "")
        .trim()
        .to_owned();
    looks_like_test_file(&rest).then_some(rest)
}

fn jest_summary_counts(line: &str) -> Option<(usize, usize, usize)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("Tests:")?;
    parse_count_tokens(rest)
}

fn is_vitest_summary(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.starts_with("Test Files") {
        return true;
    }
    if !trimmed.starts_with("Tests") || trimmed.starts_with("Tests:") {
        return false;
    }
    let rest = trimmed["Tests".len()..].trim_start();
    // Vitest ends its summary with "(N)" and may separate counts with "|".
    vitest_summary_regex().is_match(rest)
}

fn vitest_summary_counts(line: &str) -> Option<(usize, usize, usize)> {
    let trimmed = line.trim();
    if !trimmed.starts_with("Tests") || trimmed.starts_with("Tests:") {
        return None;
    }
    let rest = trimmed["Tests".len()..].trim();
    let captures = vitest_summary_regex().captures(rest)?;
    let body = captures.name("counts")?.as_str();
    let (passed, failed, ignored) = parse_count_tokens(body)?;
    Some((passed, failed, ignored))
}

fn parse_count_tokens(body: &str) -> Option<(usize, usize, usize)> {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let mut any = false;
    for captures in count_token_regex().captures_iter(body) {
        let count = captures
            .name("count")
            .and_then(|m| m.as_str().parse::<usize>().ok())
            .unwrap_or(0);
        let kind = captures.name("kind").map(|m| m.as_str()).unwrap_or("");
        match kind {
            "passed" | "xpassed" => {
                passed += count;
                any = true;
            }
            "failed" | "error" | "errors" => {
                failed += count;
                any = true;
            }
            "skipped" | "todo" | "pending" | "xfailed" => {
                ignored += count;
                any = true;
            }
            _ => {}
        }
    }
    any.then_some((passed, failed, ignored))
}

fn jest_mark_line(line: &str) -> Option<(TestMark, String)> {
    let trimmed = line.trim_start();
    let mark = trimmed.chars().next()?;
    let kind = match mark {
        '✓' | '✔' | '√' => TestMark::Passed,
        '✕' | '×' | '✗' | '✘' => TestMark::Failed,
        '○' | '◯' | '✎' | '↓' | '﹣' => TestMark::Ignored,
        _ => return None,
    };
    let rest = trimmed.strip_prefix(mark)?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = jest_duration_suffix_regex()
        .replace(rest.trim(), "")
        .trim()
        .to_owned();
    // Mocha failure numbers are not test rows.
    if rest.is_empty() || rest.starts_with("Tests:") || rest.starts_with("Test ") {
        return None;
    }
    Some((kind, rest))
}

fn is_jest_mark_line(line: &str) -> bool {
    jest_mark_line(line).is_some()
}

fn vitest_mark_line(line: &str) -> Option<(TestMark, String, String)> {
    let trimmed = line.trim_start();
    let mut chars = trimmed.chars();
    let mark = chars.next()?;
    let kind = match mark {
        '✓' | '✔' | '√' => TestMark::Passed,
        '×' | '✕' | '✗' | '✘' => TestMark::Failed,
        '↓' | '○' | '◯' | '﹣' => TestMark::Ignored,
        _ => return None,
    };
    let rest = chars.as_str();
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = vitest_duration_suffix_regex()
        .replace(rest.trim(), "")
        .trim()
        .to_owned();
    let (file, name) = rest.split_once(" > ")?;
    let file = file.trim();
    let name = name.trim();
    if file.is_empty() || name.is_empty() || !looks_like_test_file(file) {
        return None;
    }
    Some((kind, file.to_owned(), clip_name(name)))
}

fn is_vitest_mark_line(line: &str) -> bool {
    vitest_mark_line(line).is_some()
}

fn vitest_failure_header(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("FAIL ")?.trim();
    let (file, name) = rest.split_once(" > ")?;
    let file = file.trim();
    if file.is_empty() || !looks_like_test_file(file) {
        return None;
    }
    Some((file.to_owned(), clip_name(name.trim())))
}

fn node_spec_mark(line: &str) -> Option<(TestMark, String)> {
    let trimmed = line.trim_start();
    let mark = trimmed.chars().next()?;
    let kind = match mark {
        '✔' => TestMark::Passed,
        '✖' => TestMark::Failed,
        '﹣' | '↓' | '○' => TestMark::Ignored,
        _ => return None,
    };
    let rest = trimmed.strip_prefix(mark)?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = node_duration_suffix_regex()
        .replace(rest.trim(), "")
        .trim()
        .to_owned();
    if rest.is_empty() || rest.starts_with('ℹ') || rest == "failing tests:" {
        return None;
    }
    Some((kind, rest))
}

fn pytest_summary_counts(line: &str) -> Option<(usize, usize, usize)> {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("FAILED ")
        || trimmed.starts_with("ERROR ")
        || !(trimmed.starts_with('=') || trimmed.contains(" in "))
    {
        return None;
    }
    // Require a duration suffix or pytest's "=" banner so ordinary prose such
    // as "1 passed" is not mistaken for a test summary.
    let summary_shaped = (trimmed.starts_with('=') && trimmed.ends_with('='))
        || pytest_duration_regex().is_match(trimmed);
    if !summary_shaped {
        return None;
    }
    parse_count_tokens(trimmed)
}

fn is_pytest_failure_line(trimmed: &str) -> bool {
    if let Some(rest) = trimmed
        .strip_prefix("FAILED ")
        .or_else(|| trimmed.strip_prefix("ERROR "))
    {
        let node = rest.split(" - ").next().unwrap_or(rest).trim();
        return node.contains(".py");
    }
    false
}

fn pytest_file(node: &str) -> Option<String> {
    let file = node.split("::").next().unwrap_or(node).trim();
    (!file.is_empty()).then(|| file.to_owned())
}

fn push_failure(failures: &mut Vec<FailedTest>, name: &str, file: Option<&str>) {
    if failures.len() >= MAX_TEST_FAILURES {
        return;
    }
    let name = clip_name(name.trim());
    if name.is_empty() {
        return;
    }
    let file = file
        .map(str::trim)
        .filter(|file| !file.is_empty())
        .map(clip_name);
    if failures
        .iter()
        .any(|failure| failure.name == name && failure.file == file)
    {
        return;
    }
    failures.push(FailedTest { name, file });
}

fn clip_name(text: &str) -> String {
    text.trim().to_owned()
}

fn failure_tail(name: &str) -> &str {
    name.rsplit(['›', '>']).next().unwrap_or(name).trim()
}

fn capture_usize(captures: &regex::Captures<'_>, name: &str) -> usize {
    captures
        .name(name)
        .and_then(|value| value.as_str().parse::<usize>().ok())
        .unwrap_or(0)
}

fn looks_like_test_file(text: &str) -> bool {
    let name = text.trim();
    if name.is_empty() {
        return false;
    }
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && matches!(
            extension.to_ascii_lowercase().as_str(),
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" | "py" | "rs"
        )
}

fn cargo_test_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^\s*test (?P<name>.+?) \.\.\. (?P<status>ok|FAILED|ignored|bench)\b")
            .expect("valid cargo test line regex")
    })
}

fn cargo_running_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^\s*Running (?:unittests )?(?P<path>.+?\.rs)\s+\(")
            .expect("valid cargo running regex")
    })
}

fn cargo_summary_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*test result: (?:ok|FAILED)\.\s+(?P<passed>\d+) passed;\s+(?P<failed>\d+) failed;\s+(?P<ignored>\d+) ignored;",
        )
        .expect("valid cargo test summary regex")
    })
}

fn pytest_verbose_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*(?P<node>.+?\.py(?:::.+?)?)\s+(?P<status>PASSED|FAILED|SKIPPED|XFAIL|XPASS|ERROR)(?:\s|$)",
        )
        .expect("valid pytest verbose regex")
    })
}

fn pytest_duration_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"\bin\s+\d+(?:\.\d+)?s\b").expect("valid pytest duration regex")
    })
}

fn jest_duration_suffix_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"\s*\(\s*\d+(?:\.\d+)?\s*m?s\s*\)\s*$")
            .expect("valid jest duration suffix regex")
    })
}

fn vitest_duration_suffix_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"\s+\d+(?:\.\d+)?\s*m?s\s*$").expect("valid vitest duration suffix regex")
    })
}

fn node_duration_suffix_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"\s*\(\s*\d+(?:\.\d+)?\s*m?s\s*\)\s*$|\s+\d+(?:\.\d+)?m?s$")
            .expect("valid node duration suffix regex")
    })
}

fn count_token_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?P<count>\d+)\s+(?P<kind>passed|failed|skipped|xfailed|xpassed|errors?|todo|pending)\b")
            .expect("valid count token regex")
    })
}

fn vitest_summary_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^(?P<counts>.+?)\s*\(\d+\)\s*$").expect("valid vitest summary regex")
    })
}

fn node_summary_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^(?:ℹ|#)\s*(?P<kind>tests|pass|fail|skipped|todo|cancelled)\s+(?P<count>\d+)\s*$",
        )
        .expect("valid node summary regex")
    })
}

fn node_tap_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*(?P<status>not ok|ok)\s+\d+\s+-\s+(?P<name>.+?)(?:\s+#\s*(?P<directive>SKIP|TODO).*)?\s*$",
        )
        .expect("valid node tap regex")
    })
}

fn mocha_summary_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"^\s*(?P<count>\d+)\s+(?P<kind>passing|failing|pending)(?:\s*\(\d+(?:\.\d+)?\s*m?s\))?\s*$",
        )
        .expect("valid mocha summary regex")
    })
}

fn mocha_failure_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^\s*\d+\)\s+(?P<name>.+?)\s*:?\s*$").expect("valid mocha failure regex")
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cargo_test_counts_failures_and_files() {
        let output = "\
   Compiling demo v0.1.0 (/repo)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.05s
     Running unittests src/lib.rs (target/debug/deps/demo-abc)

running 4 tests
test tests::adds ... ok
test tests::fails ... FAILED
test tests::slow ... ignored, not today
test tests::other ... ok

failures:

---- tests::fails stdout ----
thread 'tests::fails' panicked at src/lib.rs:12:5:
assertion failed

failures:
    tests::fails

test result: FAILED. 2 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s
";
        let summary = parse(output).expect("cargo output should parse");
        assert_eq!(summary.runner, TestRunner::Cargo);
        assert_eq!(summary.passed, 2);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 1);
        assert_eq!(
            summary.failures,
            vec![FailedTest {
                name: "tests::fails".to_owned(),
                file: Some("src/lib.rs".to_owned()),
            }]
        );
        assert_eq!(summary.label(), "2 passed · 1 failed · 1 ignored");
        let failure = &summary.failures[0];
        assert_eq!(
            summary.rerun_command(failure, RerunTarget::Test).as_deref(),
            Some("cargo test --lib 'tests::fails' -- --exact")
        );
        assert_eq!(
            summary.rerun_file_command(failure).as_deref(),
            Some("cargo test --lib")
        );
    }

    #[test]
    fn parses_cargo_integration_targets_and_multiple_suites() {
        let output = "\
     Running tests/parser.rs (target/debug/deps/parser-1)

running 1 test
test rejects_bad ... FAILED

failures:
    rejects_bad

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running unittests src/lib.rs (target/debug/deps/demo-1)

running 2 tests
test adds ... ok
test skips ... ignored

test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s
";
        let summary = parse(output).expect("multiple cargo suites should parse");
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 1);
        assert_eq!(summary.failures[0].name, "rejects_bad");
        assert_eq!(summary.failures[0].file.as_deref(), Some("tests/parser.rs"));
        assert_eq!(
            summary.rerun_test_command(&summary.failures[0]).as_deref(),
            Some("cargo test --test 'parser' 'rejects_bad' -- --exact")
        );
        assert_eq!(
            summary.rerun_file_command(&summary.failures[0]).as_deref(),
            Some("cargo test --test 'parser'")
        );
    }

    #[test]
    fn parses_partially_streamed_cargo_output() {
        let partial = "\
running 2 tests
test tests::first ... ok
test tests::second ... FAILED
";
        let summary = parse(partial).expect("partial output should still summarize");
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 0);
        assert_eq!(summary.failures[0].name, "tests::second");

        let mid_line = "\
running 2 tests
test tests::first ... ok
test tests::second ... FA";
        let summary = parse(mid_line).expect("completed rows should parse");
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.ignored, 0);
    }

    #[test]
    fn parses_pytest_verbose_and_quiet_output() {
        let verbose = "\
============================= test session starts ==============================
collected 3 items
tests/test_app.py::test_ok PASSED [ 33%]
tests/test_app.py::test_bad FAILED [ 66%]
tests/test_app.py::test_skip SKIPPED (reason) [100%]
FAILED tests/test_app.py::test_bad - AssertionError: assert 1 == 2
========================= 1 failed, 1 passed, 1 skipped in 0.12s =========================
";
        let summary = parse(verbose).expect("pytest verbose output should parse");
        assert_eq!(summary.runner, TestRunner::Pytest);
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 1);
        assert_eq!(
            summary.failures,
            vec![FailedTest {
                name: "tests/test_app.py::test_bad".to_owned(),
                file: Some("tests/test_app.py".to_owned()),
            }]
        );
        assert_eq!(
            summary.rerun_test_command(&summary.failures[0]).as_deref(),
            Some("pytest 'tests/test_app.py::test_bad'")
        );
        assert_eq!(
            summary.rerun_file_command(&summary.failures[0]).as_deref(),
            Some("pytest 'tests/test_app.py'")
        );

        let quiet = "\
.F
FAILED tests/test_quiet.py::test_fail - boom
1 failed, 1 passed in 0.05s
";
        let summary = parse(quiet).expect("pytest quiet output should parse");
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 0);
        assert_eq!(summary.failures[0].name, "tests/test_quiet.py::test_fail");
    }

    #[test]
    fn parses_jest_output_and_deduplicates_failure_headers() {
        let output = "\
 PASS  src/App.test.tsx
  App
    ✓ renders title (12 ms)
    ✕ fails nicely (3 ms)
    ○ skipped test (1 ms)

  ● App › fails nicely

Test Suites: 1 failed, 1 passed, 2 total
Tests:       1 failed, 2 passed, 1 skipped, 4 total
Snapshots:   0 total
Time:        0.123 s
";
        let summary = parse(output).expect("jest output should parse");
        assert_eq!(summary.runner, TestRunner::Jest);
        assert_eq!(summary.passed, 2);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 1);
        assert_eq!(
            summary.failures,
            vec![FailedTest {
                name: "fails nicely".to_owned(),
                file: Some("src/App.test.tsx".to_owned()),
            }]
        );
        assert_eq!(
            summary.rerun_test_command(&summary.failures[0]).as_deref(),
            Some("jest --runTestsByPath 'src/App.test.tsx' -t 'fails nicely'")
        );
        assert_eq!(
            summary.rerun_file_command(&summary.failures[0]).as_deref(),
            Some("jest --runTestsByPath 'src/App.test.tsx'")
        );

        let non_verbose = "\
FAIL  src/math.test.js
  ● Math › adds negative numbers

Tests:       1 failed, 1 total
";
        let summary = parse(non_verbose).expect("jest failure header should parse");
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.failures[0].name, "adds negative numbers");
        assert_eq!(
            summary.failures[0].file.as_deref(),
            Some("src/math.test.js")
        );
    }

    #[test]
    fn parses_vitest_output() {
        let output = "\
 ✓ src/App.test.ts > App > renders title 5ms
 × src/App.test.ts > App > fails nicely 3ms
 ↓ src/App.test.ts > App > skipped test 1ms

 Test Files  1 failed | 1 passed (2)
      Tests  1 failed | 1 passed | 1 skipped (3)
";
        let summary = parse(output).expect("vitest output should parse");
        assert_eq!(summary.runner, TestRunner::Vitest);
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 1);
        assert_eq!(
            summary.failures,
            vec![FailedTest {
                name: "App > fails nicely".to_owned(),
                file: Some("src/App.test.ts".to_owned()),
            }]
        );
        assert_eq!(
            summary.rerun_test_command(&summary.failures[0]).as_deref(),
            Some("vitest run 'src/App.test.ts' -t 'App > fails nicely'")
        );
        assert_eq!(
            summary.rerun_file_command(&summary.failures[0]).as_deref(),
            Some("vitest run 'src/App.test.ts'")
        );
    }

    #[test]
    fn parses_node_test_runner_and_tap_output() {
        let output = "\
✔ adds numbers (0.5ms)
✖ fails numbers (1.2ms)
﹣ skips numbers (0.1ms)
ℹ tests 3
ℹ suites 0
ℹ pass 1
ℹ fail 1
ℹ cancelled 0
ℹ skipped 1
ℹ todo 0
";
        let summary = parse(output).expect("node spec output should parse");
        assert_eq!(summary.runner, TestRunner::NodeTest);
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 1);
        assert_eq!(summary.failures[0].name, "fails numbers");
        assert_eq!(
            summary.rerun_test_command(&summary.failures[0]).as_deref(),
            Some("node --test --test-name-pattern 'fails numbers'")
        );

        let tap = "\
TAP version 13
ok 1 - adds numbers
not ok 2 - fails numbers
1..2
# tests 2
# pass 1
# fail 1
";
        let summary = parse(tap).expect("node TAP output should parse");
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.failures[0].name, "fails numbers");
    }

    #[test]
    fn node_spec_trailer_and_suite_rows_are_not_tests() {
        let output = "\u{25b6} math suite\n\u{2714} adds numbers (0.5ms)\n\u{2716} math suite (1.0ms)\n\u{2716} failing tests:\n\u{2716} fails numbers (1.2ms)\n\u{2139} tests 2\n\u{2139} pass 1\n\u{2139} fail 1\n";
        let summary = parse(output).expect("node spec output should parse");
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.failures.len(), 1);
        assert_eq!(summary.failures[0].name, "fails numbers");
    }

    #[test]
    fn parses_mocha_output() {
        let output = "\
  Array
    ✓ returns index
    1) fails index

  1 passing (7ms)
  1 failing

  1) Array
       fails index:
     AssertionError: expected true to be false
";
        let summary = parse(output).expect("mocha output should parse");
        assert_eq!(summary.runner, TestRunner::Mocha);
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 0);
        assert_eq!(
            summary.failures,
            vec![FailedTest {
                name: "fails index".to_owned(),
                file: None,
            }]
        );
    }

    #[test]
    fn handles_malformed_and_unsupported_output() {
        assert!(parse("").is_none());
        assert!(parse("error: could not compile `demo`\nFinished dev target(s)\n").is_none());
        assert!(parse("test result: FAILED.\n").is_none());
        assert!(parse("test only a partial line ...\n").is_none());
        assert!(parse("Tests: lots of things\n").is_none());
        assert!(parse("=== we passed the review in 1s ===\n").is_none());
        assert!(parse("running 2 tests\n").is_none());
        assert!(parse("PASS all checks\n").is_none());
    }

    #[test]
    fn keeps_summary_when_earlier_output_was_truncated() {
        let output = "\
[output truncated]
test tests::new ... FAILED

failures:
    tests::new

test result: FAILED. 42 passed; 1 failed; 3 ignored; 0 measured; 0 filtered out; finished in 0.20s
";
        let summary = parse(output).expect("summary should survive truncated output");
        assert_eq!(summary.passed, 42);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.ignored, 3);
        assert_eq!(summary.failures[0].name, "tests::new");
    }

    #[test]
    fn limits_the_number_of_failed_entries() {
        let mut output = String::from("running 150 tests\n");
        for index in 0..150 {
            output.push_str(&format!("test case_{index} ... FAILED\n"));
        }
        output.push_str(
            "test result: FAILED. 0 passed; 150 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n",
        );
        let summary = parse(&output).expect("large failure list should parse");
        assert_eq!(summary.failed, 150);
        assert_eq!(summary.failures.len(), MAX_TEST_FAILURES);
    }

    #[test]
    fn parses_file_paths_with_spaces_and_quotes_for_reruns() {
        let jest = "\
FAIL  src/my app/a'b.test.js
  ● handles 'quotes' and $HOME

Tests:       1 failed, 1 total
";
        let summary = parse(jest).expect("jest path with spaces should parse");
        assert_eq!(
            summary.failures[0].file.as_deref(),
            Some("src/my app/a'b.test.js")
        );
        assert_eq!(
            summary.rerun_file_command(&summary.failures[0]).as_deref(),
            Some("jest --runTestsByPath 'src/my app/a'\\''b.test.js'")
        );
        assert_eq!(
            summary.rerun_test_command(&summary.failures[0]).as_deref(),
            Some(
                "jest --runTestsByPath 'src/my app/a'\\''b.test.js' -t 'handles '\\''quotes'\\'' and \\$HOME'"
            )
        );

        let pytest = "\
tests/my dir/test_app.py::test_it PASSED [ 50%]
tests/my dir/test_app.py::test_bad FAILED [100%]
============== 1 failed, 1 passed in 0.03s ==============
";
        let summary = parse(pytest).expect("pytest path with spaces should parse");
        assert_eq!(
            summary.failures[0].name,
            "tests/my dir/test_app.py::test_bad"
        );
        assert_eq!(
            summary.rerun_test_command(&summary.failures[0]).as_deref(),
            Some("pytest 'tests/my dir/test_app.py::test_bad'")
        );
    }

    #[test]
    fn escapes_regex_metacharacters_in_runner_filters() {
        let name = "adds (1 + 2) [fast].v1?";
        let escaped = regex::escape(name);
        let file = shell_quote("src/a+b.test.js");
        let filter = shell_quote(&escaped);
        for (runner, expected) in [
            (
                TestRunner::Jest,
                format!("jest --runTestsByPath {file} -t {filter}"),
            ),
            (TestRunner::Vitest, format!("vitest run {file} -t {filter}")),
            (
                TestRunner::NodeTest,
                format!("node --test --test-name-pattern {filter} {file}"),
            ),
            (TestRunner::Mocha, format!("mocha {file} --grep {filter}")),
        ] {
            let summary = TestSummary {
                runner,
                passed: 0,
                failed: 1,
                ignored: 0,
                failures: vec![FailedTest {
                    name: name.to_owned(),
                    file: Some("src/a+b.test.js".to_owned()),
                }],
            };
            assert_eq!(
                summary.rerun_test_command(&summary.failures[0]).as_deref(),
                Some(expected.as_str())
            );
        }
    }

    #[test]
    fn pytest_collection_errors_rerun_the_file() {
        let output = "\
ERROR tests/test_x.py - ImportError: cannot import name 'missing'
================= 1 error in 0.02s =================
";
        let summary = parse(output).expect("pytest collection error should parse");
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.failures.len(), 1);
        assert_eq!(summary.failures[0].name, "tests/test_x.py");
        assert_eq!(
            summary.rerun_test_command(&summary.failures[0]).as_deref(),
            Some("pytest 'tests/test_x.py'")
        );
    }

    #[test]
    fn detects_plausible_test_commands_for_live_progress() {
        for command in [
            "cargo test",
            "cargo test --lib tests::adds -- --exact",
            "cargo nextest run",
            "RUST_LOG=debug cargo test",
            "pytest tests/test_app.py",
            "python3 -m pytest -q",
            "jest src/App.test.tsx",
            "./node_modules/.bin/vitest run",
            "npx mocha test/array.js",
            "node --test spec/a.test.js",
            "npm test",
            "npm run test:unit",
            "yarn test",
            "pnpm run test",
            "bun test",
            "cd repo && cargo test",
        ] {
            assert!(
                command_looks_like_test_run(command),
                "should detect test command: {command}"
            );
        }
        for command in [
            "",
            "ls -la",
            "cargo build",
            "cargo testx",
            "git commit -m 'cargo test'",
            "echo pytest",
            "npm run build",
            "node script.js",
            "sleep 10",
        ] {
            assert!(
                !command_looks_like_test_run(command),
                "should ignore non-test command: {command}"
            );
        }
    }

    #[test]
    fn shell_quotes_and_rerun_commands_escape_untrusted_names() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");

        let file = "tests/my app/test's.py";
        let node = "tests/my app/test's.py::checks 'a' $(touch nope)";
        let pytest = TestSummary {
            runner: TestRunner::Pytest,
            passed: 0,
            failed: 1,
            ignored: 0,
            failures: vec![FailedTest {
                name: node.to_owned(),
                file: Some(file.to_owned()),
            }],
        };
        assert_eq!(
            pytest.rerun_test_command(&pytest.failures[0]).as_deref(),
            Some(format!("pytest {}", shell_quote(node)).as_str())
        );
        assert_eq!(
            pytest.rerun_file_command(&pytest.failures[0]).as_deref(),
            Some(format!("pytest {}", shell_quote(file)).as_str())
        );

        let cargo = TestSummary {
            runner: TestRunner::Cargo,
            passed: 0,
            failed: 1,
            ignored: 0,
            failures: vec![FailedTest {
                name: "tests::it's; $(nope)".to_owned(),
                file: Some("tests/integration.rs".to_owned()),
            }],
        };
        let command = cargo.rerun_test_command(&cargo.failures[0]).unwrap();
        assert_eq!(
            command,
            "cargo test --test 'integration' 'tests::it'\\''s; $(nope)' -- --exact"
        );

        for runner in [TestRunner::Jest, TestRunner::Vitest, TestRunner::NodeTest] {
            let summary = TestSummary {
                runner,
                passed: 0,
                failed: 1,
                ignored: 0,
                failures: vec![FailedTest {
                    name: "handles 'quotes' and $HOME".to_owned(),
                    file: Some("src/my app/a'b.test.js".to_owned()),
                }],
            };
            let test_command = summary.rerun_test_command(&summary.failures[0]).unwrap();
            let file_command = summary.rerun_file_command(&summary.failures[0]).unwrap();
            let escaped = regex::escape("handles 'quotes' and $HOME");
            assert!(test_command.contains(shell_quote(&escaped).as_str()));
            assert!(test_command.contains(shell_quote("src/my app/a'b.test.js").as_str()));
            assert!(file_command.contains(shell_quote("src/my app/a'b.test.js").as_str()));
        }
    }

    #[test]
    fn rerun_commands_reject_option_like_arguments_and_keep_long_names() {
        for runner in [
            TestRunner::Cargo,
            TestRunner::Pytest,
            TestRunner::Jest,
            TestRunner::Vitest,
            TestRunner::NodeTest,
            TestRunner::Mocha,
        ] {
            let summary = TestSummary {
                runner,
                passed: 0,
                failed: 1,
                ignored: 0,
                failures: vec![FailedTest {
                    name: "--config=evil.test.ts".to_owned(),
                    file: Some("--import=evil.test.js".to_owned()),
                }],
            };
            assert!(
                summary.rerun_test_command(&summary.failures[0]).is_none(),
                "{runner:?} should reject option-like names"
            );
            assert!(
                summary.rerun_file_command(&summary.failures[0]).is_none(),
                "{runner:?} should reject option-like files"
            );
        }
        let cargo = TestSummary {
            runner: TestRunner::Cargo,
            passed: 0,
            failed: 1,
            ignored: 0,
            failures: vec![FailedTest {
                name: "tests::ok".to_owned(),
                file: Some("tests/-evil.rs".to_owned()),
            }],
        };
        assert!(cargo.rerun_file_command(&cargo.failures[0]).is_none());

        let long_name = "t".repeat(320);
        let output = format!(
            "tests/test_long.py::{long_name} FAILED [100%]\n===== 1 failed in 0.01s =====\n"
        );
        let summary = parse(&output).expect("long pytest name should parse");
        let expected = format!("tests/test_long.py::{long_name}");
        assert_eq!(summary.failures[0].name, expected);
        assert_eq!(
            summary.rerun_test_command(&summary.failures[0]).as_deref(),
            Some(format!("pytest {}", shell_quote(&expected)).as_str())
        );
    }
}
