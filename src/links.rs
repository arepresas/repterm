//! Clickable links in terminal scrollback.
//!
//! Scanning is deliberately conservative. Only HTTP(S), GitHub, `file://` and
//! `path:line[:col]` targets are recognized, and the link is opened only after
//! an explicit Ctrl+Click. `file://` targets are handed to the editor, not
//! to a URL handler, so repterm never launches an arbitrary non-HTTP scheme.

use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Editors invoked without `{file}` placeholders get `+line file`; these use
/// `--goto file:line:col` instead.
const GOTO_EDITORS: &[&str] = &["code", "code-insiders", "codium", "cursor", "windsurf"];

/// Extensions accepted for a bare filename (`app.rs:12`) without a slash.
const CODE_EXTENSIONS: &[&str] = &[
    "rs", "py", "pyi", "js", "mjs", "cjs", "jsx", "ts", "tsx", "go", "c", "h", "cc", "cpp", "cxx",
    "hpp", "hh", "java", "kt", "kts", "rb", "php", "swift", "m", "mm", "cs", "lua", "sh", "bash",
    "zsh", "fish", "ps1", "toml", "yaml", "yml", "json", "jsonc", "md", "markdown", "txt", "html",
    "htm", "css", "scss", "sass", "less", "sql", "xml", "ini", "cfg", "conf", "lock", "gradle",
    "cmake", "mk", "proto", "vue", "svelte", "dart", "ex", "exs", "erl", "hrl", "clj", "cljs",
    "scala", "sc", "r", "jl", "tex", "bib", "pl", "pm", "asm", "s", "v", "sv", "vhd", "tf", "hcl",
    "nix",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Url(String),
    File {
        path: PathBuf,
        line: Option<u32>,
        column: Option<u32>,
    },
    Issue(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// First character (not byte) of the link in the source line.
    pub start: usize,
    /// One past the last character of the link in the source line.
    pub end: usize,
    pub target: Target,
}

impl Link {
    pub fn tooltip(&self) -> String {
        match &self.target {
            Target::Url(url) => format!("Open {url}\nCtrl+Click"),
            Target::File { path, line, column } => {
                let mut location = path.display().to_string();
                if let Some(line) = line {
                    location.push_str(&format!(":{line}"));
                    if let Some(column) = column {
                        location.push_str(&format!(":{column}"));
                    }
                }
                format!("Open {location}\nCtrl+Click")
            }
            Target::Issue(number) => format!("Open #{number} with gh\nCtrl+Click"),
        }
    }
}

/// Finds links in a single rendered terminal line. `in_git_repo` enables
/// `#123` issue/PR references.
pub fn find_links(line: &str, in_git_repo: bool) -> Vec<Link> {
    let mut links = Vec::new();

    for found in url_regex().find_iter(line) {
        let end = trim_url_end(line, found.start(), found.end());
        if end <= found.start() {
            continue;
        }
        if let Some(target) = url_target(&line[found.start()..end]) {
            push_unique(
                &mut links,
                Link {
                    start: char_index(line, found.start()),
                    end: char_index(line, end),
                    target,
                },
            );
        }
    }

    // Python tracebacks put the location outside `path:line` form:
    // File "src/app.py", line 123, in <module>
    for captures in python_regex().captures_iter(line) {
        let Some(path) = captures.name("path") else {
            continue;
        };
        let path_text = path.as_str();
        if path_text.starts_with('<') && path_text.ends_with('>') {
            // Python pseudo-files such as <stdin> and <frozen runpy> are not
            // real paths.
            continue;
        }
        let number = captures
            .name("line")
            .and_then(|value| value.as_str().parse::<u32>().ok());
        let target = if path_text.to_ascii_lowercase().starts_with("file://") {
            parse_file_url(path.as_str()).map(|path| Target::File {
                path,
                line: number,
                column: None,
            })
        } else {
            Some(Target::File {
                path: PathBuf::from(path.as_str()),
                line: number,
                column: None,
            })
        };
        if let Some(target) = target {
            push_unique(
                &mut links,
                Link {
                    start: char_index(line, path.start()),
                    end: char_index(line, path.end()),
                    target,
                },
            );
        }
    }

    // Skip entire drive-prefixed locations before looking for local paths.
    // Otherwise a filename after a space in that location can match on its own.
    let mut local_start = 0;
    for drive_location in drive_location_regex().find_iter(line) {
        push_local_file_links(&mut links, line, local_start..drive_location.start());
        local_start = drive_location.end();
    }
    push_local_file_links(&mut links, line, local_start..line.len());

    if in_git_repo {
        for found in issue_regex().find_iter(line) {
            let start = found.start();
            if start > 0 {
                let previous = line[..start].chars().next_back().unwrap_or(' ');
                if previous.is_alphanumeric() || matches!(previous, '_' | '#' | '&' | '/') {
                    continue;
                }
            }
            let Some(number) = found.as_str()[1..].parse::<u64>().ok().filter(|n| *n > 0) else {
                continue;
            };
            push_unique(
                &mut links,
                Link {
                    start: char_index(line, start),
                    end: char_index(line, found.end()),
                    target: Target::Issue(number),
                },
            );
        }
    }

    links.sort_by_key(|link| (link.start, link.end));
    links
}

/// Opens a link using the user's editor/browser/gh. The cwd is used for
/// relative paths and for `gh browse`.
pub fn open(link: &Link, cwd: Option<&Path>, editor_command: &str) -> bool {
    match &link.target {
        Target::Url(url) => crate::gitinfo::open_url(url),
        Target::Issue(number) => open_issue(*number, cwd),
        Target::File { path, line, column } => {
            let path = resolve_path(path, cwd);
            open_file(&path, *line, *column, editor_command)
        }
    }
}

fn push_unique(links: &mut Vec<Link>, link: Link) {
    if link.end <= link.start {
        return;
    }
    let overlaps = links
        .iter()
        .any(|other| link.start < other.end && other.start < link.end);
    if !overlaps {
        links.push(link);
    }
}

fn char_index(line: &str, byte_index: usize) -> usize {
    line[..byte_index].chars().count()
}

fn trim_url_end(line: &str, start: usize, mut end: usize) -> usize {
    while end > start {
        let ch = line[..end].chars().next_back().unwrap_or(' ');
        let url = &line[start..end];
        let trim = match ch {
            ')' => url.matches('(').count() < url.matches(')').count(),
            ']' => url.matches('[').count() < url.matches(']').count(),
            '}' => url.matches('{').count() < url.matches('}').count(),
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            _ => false,
        };
        if trim {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn url_target(text: &str) -> Option<Target> {
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(Target::Url(text.to_owned()))
    } else if lower.starts_with("github.com/") {
        Some(Target::Url(format!("https://{text}")))
    } else if lower.starts_with("file://") {
        let (location, line, column) = file_url_location(text);
        parse_file_url(location).map(|path| Target::File { path, line, column })
    } else {
        None
    }
}

/// Splits a trailing `:line[:col]` from a `file://` URL. Numeric suffixes are
/// locations, not part of the path.
fn file_url_location(text: &str) -> (&str, Option<u32>, Option<u32>) {
    let Some((before, last)) = text.rsplit_once(':') else {
        return (text, None, None);
    };
    let Some(last) = location_number(last) else {
        return (text, None, None);
    };
    if let Some((before_column, middle)) = before.rsplit_once(':') {
        if let Some(middle) = location_number(middle) {
            return (before_column, Some(middle), Some(last));
        }
    }
    (before, Some(last), None)
}

fn location_number(value: &str) -> Option<u32> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

fn parse_file_url(url: &str) -> Option<PathBuf> {
    // `file://` is exactly seven bytes; callers already checked the scheme.
    let rest = percent_decode(url.get(7..)?);
    let path = if rest.starts_with('/') {
        rest
    } else if let Some(position) = rest.find('/') {
        // Drop the optional `file://localhost` host and keep an absolute path.
        rest[position..].to_owned()
    } else {
        rest
    };
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn valid_file_path(path: &str, start: usize, line: &str) -> bool {
    if start > 0 {
        let previous = line[..start].chars().next_back().unwrap_or(' ');
        if previous.is_alphanumeric() || matches!(previous, '_' | '.' | '-' | '/' | '\\') {
            return false;
        }
    }
    if path.contains('/') {
        return true;
    }
    let extension = path.rsplit_once('.').map(|(_, extension)| extension);
    extension.is_some_and(|extension| {
        CODE_EXTENSIONS
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

fn resolve_path(path: &Path, cwd: Option<&Path>) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" || text.starts_with("~/") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            return if text == "~" {
                home
            } else {
                home.join(&text[2..])
            };
        }
    }
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.map(|cwd| cwd.join(path))
            .unwrap_or_else(|| path.to_path_buf())
    }
}

fn open_file(path: &Path, line: Option<u32>, column: Option<u32>, editor_command: &str) -> bool {
    let custom = editor_command.trim();
    if !custom.is_empty() && run_editor(custom, path, line, column) {
        return true;
    }

    if let Some(editor) = std::env::var("VISUAL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
    {
        if run_editor(&editor, path, line, column) {
            return true;
        }
    }

    // Prefer an editor that can jump to a line, then fall back to the desktop
    // opener. Every path is a separate argv entry, so spaces need no shell
    // quoting and are never reinterpreted.
    let mut code = Command::new("code");
    code.args(["--goto", &goto_spec(path, line, column)]);
    if spawn_detached(&mut code) {
        return true;
    }

    let mut opener = Command::new("xdg-open");
    opener.arg(path);
    spawn_detached(&mut opener)
}

fn run_editor(command: &str, path: &Path, line: Option<u32>, column: Option<u32>) -> bool {
    let arguments = editor_arguments(command, path, line, column);
    let Some((program, arguments)) = arguments.split_first() else {
        return false;
    };
    if is_terminal_editor(program, arguments) {
        // A detached spawn with null stdio makes vim/nano exit immediately and
        // still looks successful. Open those in a terminal, or report failure
        // so the GUI editor and desktop opener can run.
        return spawn_terminal_editor(program, arguments);
    }
    let mut command = Command::new(program);
    command.args(arguments);
    spawn_detached(&mut command)
}

fn is_terminal_editor(program: &str, arguments: &[String]) -> bool {
    let name = program
        .rsplit('/')
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    if name == "emacs" || name == "emacsclient" {
        return arguments
            .iter()
            .any(|argument| argument == "-nw" || argument == "--no-window");
    }
    matches!(
        name.as_str(),
        "vi" | "vim"
            | "nvim"
            | "vimdiff"
            | "nano"
            | "pico"
            | "hx"
            | "helix"
            | "micro"
            | "kak"
            | "kakoune"
            | "joe"
            | "mg"
            | "ne"
    )
}

fn spawn_terminal_editor(program: &str, arguments: &[String]) -> bool {
    let mut launched = false;
    for (terminal, prefix) in terminal_editors() {
        let mut command = Command::new(terminal);
        command.args(*prefix).arg(program).args(arguments);
        if spawn_detached(&mut command) {
            launched = true;
            break;
        }
    }
    launched
}

fn terminal_editors() -> &'static [(&'static str, &'static [&'static str])] {
    &[
        ("alacritty", &["-e"]),
        ("kitty", &["-e"]),
        ("wezterm", &["start", "--"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["-e"]),
        ("xterm", &["-e"]),
    ]
}

fn editor_arguments(
    command: &str,
    path: &Path,
    line: Option<u32>,
    column: Option<u32>,
) -> Vec<String> {
    let mut arguments = split_command(command);
    if arguments.is_empty() {
        return arguments;
    }

    let has_file = arguments.iter().any(|argument| argument.contains("{file}"));
    let has_line = arguments.iter().any(|argument| argument.contains("{line}"));
    let path_text = path.to_string_lossy().into_owned();
    let line_text = line.unwrap_or(1).to_string();
    let column_text = column.unwrap_or(1).to_string();

    for argument in &mut arguments {
        *argument = argument
            .replace("{file}", &path_text)
            .replace("{line}", &line_text)
            .replace("{col}", &column_text);
    }

    if !has_file {
        let program = arguments[0]
            .rsplit('/')
            .next()
            .unwrap_or(&arguments[0])
            .to_ascii_lowercase();
        if GOTO_EDITORS.contains(&program.as_str()) {
            if !arguments.iter().any(|argument| argument == "--goto") {
                arguments.push("--goto".to_owned());
            }
            arguments.push(goto_spec(path, line, column));
        } else {
            if !has_line {
                if let Some(line) = line {
                    arguments.push(format!("+{line}"));
                }
            }
            arguments.push(path_text);
        }
    }

    arguments
}

fn split_command(command: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in command.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match quote {
            Some(active) if ch == active => quote = None,
            Some(_) => current.push(ch),
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if ch == '\\' => escaped = true,
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    arguments.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if escaped {
        current.push('\\');
    }
    if !current.is_empty() {
        arguments.push(current);
    }
    arguments
}

fn goto_spec(path: &Path, line: Option<u32>, column: Option<u32>) -> String {
    let mut spec = path.to_string_lossy().into_owned();
    if let Some(line) = line {
        spec.push_str(&format!(":{line}"));
        if let Some(column) = column {
            spec.push_str(&format!(":{column}"));
        }
    }
    spec
}

fn open_issue(number: u64, cwd: Option<&Path>) -> bool {
    let number = number.to_string();
    let mut command = Command::new("gh");
    command.args(["browse", number.as_str()]);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    spawn_detached(&mut command)
}

fn spawn_detached(command: &mut Command) -> bool {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn url_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"(?i)\b(?:https?://|file://|github\.com/)[^\s<>"'`]+"#)
            .expect("valid URL link regex")
    })
}

fn python_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"(?i)\bFile\s+"(?P<path>[^"]+)",\s*line\s+(?P<line>\d+)"#)
            .expect("valid Python traceback regex")
    })
}

fn file_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r#"(?P<path>(?:\.{1,2}/|/)?(?:[A-Za-z0-9_.@+\\\-]+/)*[A-Za-z0-9_.@+\\\-]+\.[A-Za-z0-9_+\-]+):(?P<line>\d+)(?::(?P<col>\d+))?"#,
        )
        .expect("valid file location regex")
    })
}

/// Absolute or explicit relative paths that may contain spaces. The short
/// `file_regex` stays conservative so ordinary words are not swallowed into a
/// path.
fn spaced_file_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r#"(?P<path>(?:\.{1,2}/|/)(?:[^:\r\n"']*?/)[^:\r\n"'/]+\.[A-Za-z0-9_+\-]+):(?P<line>\d+)(?::(?P<col>\d+))?"#,
        )
        .expect("valid spaced file location regex")
    })
}

fn drive_location_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"\b[A-Za-z]:[/\\][^:\r\n"']*?\.[A-Za-z0-9_+\-]+:\d+(?::\d+)?"#)
            .expect("valid drive location regex")
    })
}

fn push_local_file_links(links: &mut Vec<Link>, line: &str, range: std::ops::Range<usize>) {
    for regex in [spaced_file_regex(), file_regex()] {
        for captures in regex.captures_iter(&line[range.clone()]) {
            push_file_capture(links, line, range.start, &captures);
        }
    }
}

fn push_file_capture(
    links: &mut Vec<Link>,
    line: &str,
    offset: usize,
    captures: &regex::Captures<'_>,
) {
    let Some(path) = captures.name("path") else {
        return;
    };
    let start = offset + path.start();
    if !valid_file_path(path.as_str(), start, line) {
        return;
    }
    let number = captures
        .name("line")
        .and_then(|value| value.as_str().parse::<u32>().ok());
    let column = captures
        .name("col")
        .and_then(|value| value.as_str().parse::<u32>().ok());
    push_unique(
        links,
        Link {
            start: char_index(line, start),
            end: char_index(
                line,
                offset + captures.get(0).map_or(path.end(), |m| m.end()),
            ),
            target: Target::File {
                path: PathBuf::from(path.as_str()),
                line: number,
                column,
            },
        },
    );
}

fn issue_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r#"#(?P<number>\d+)\b"#).expect("valid issue regex"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_link(path: &str, line: Option<u32>, column: Option<u32>) -> Target {
        Target::File {
            path: PathBuf::from(path),
            line,
            column,
        }
    }

    #[test]
    fn finds_rust_traceback_location() {
        let links = find_links("thread 'main' panicked at src/app.rs:123:45:", false);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target,
            file_link("src/app.rs", Some(123), Some(45))
        );
        assert_eq!(
            &"thread 'main' panicked at src/app.rs:123:45:"[links[0].start..links[0].end],
            "src/app.rs:123:45"
        );
    }

    #[test]
    fn finds_paths_with_spaces() {
        let line = "panicked at /tmp/My Project/src/main.rs:12:3";
        let links = find_links(line, false);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target,
            file_link("/tmp/My Project/src/main.rs", Some(12), Some(3))
        );
        assert_eq!(
            &line[links[0].start..links[0].end],
            "/tmp/My Project/src/main.rs:12:3"
        );
    }

    #[test]
    fn preserves_literal_backslashes_in_linux_paths() {
        for path in [r"src/my\main.rs", r"/tmp/My Project/my\main.rs"] {
            let location = format!("{path}:12");
            let line = format!("error at {location}");
            let links = find_links(&line, false);
            assert_eq!(links.len(), 1, "{line}");
            assert_eq!(&line[links[0].start..links[0].end], location);
            assert_eq!(links[0].target, file_link(path, Some(12), None));
        }
    }

    #[test]
    fn does_not_link_drive_paths_or_their_suffixes() {
        for path in [
            r"C:\src\main.rs",
            r"C:\My Project\main.rs",
            "C:/My Project/main.rs",
            "C:/main.rs",
        ] {
            let line = format!("error at {path}:12");
            assert!(find_links(&line, false).is_empty(), "{line}");
        }
    }

    #[test]
    fn still_links_linux_paths_around_a_drive_location() {
        let line = r"src/first.rs:1 C:\My Project\main.rs:12 src/last.rs:2";
        let links = find_links(line, false);
        assert_eq!(links.len(), 2);
        assert_eq!(&line[links[0].start..links[0].end], "src/first.rs:1");
        assert_eq!(&line[links[1].start..links[1].end], "src/last.rs:2");
    }

    #[test]
    fn terminal_editors_are_not_treated_as_gui_editors() {
        assert!(is_terminal_editor("vim", &[]));
        assert!(is_terminal_editor("/usr/bin/nano", &[]));
        assert!(is_terminal_editor(
            "emacs",
            &["-nw".to_owned(), "file.rs".to_owned()]
        ));
        assert!(!is_terminal_editor("emacs", &[]));
        assert!(!is_terminal_editor("code", &[]));
    }

    #[test]
    fn finds_relative_and_absolute_file_locations() {
        let links = find_links("./tests/x.rs:10:5 and /tmp/main.py:7", false);
        assert_eq!(links.len(), 2);
        assert_eq!(
            links[0].target,
            file_link("./tests/x.rs", Some(10), Some(5))
        );
        assert_eq!(links[1].target, file_link("/tmp/main.py", Some(7), None));
    }

    #[test]
    fn finds_python_traceback_file_and_line() {
        let links = find_links(r#"  File "/app/main.py", line 42, in <module>"#, false);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, file_link("/app/main.py", Some(42), None));
    }

    #[test]
    fn finds_bare_filename_in_code_extensions() {
        let links = find_links("app.rs:12:3", false);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, file_link("app.rs", Some(12), Some(3)));
    }

    #[test]
    fn ignores_domain_and_version_like_tokens() {
        assert!(find_links("example.com:443 and 1.2.3:4", false).is_empty());
    }

    #[test]
    fn finds_http_github_and_file_urls() {
        let links = find_links(
            "see https://example.com/x), github.com/acme/repterm/pull/12 and file:///tmp/a%20b.rs",
            false,
        );
        assert_eq!(links.len(), 3);
        assert_eq!(
            links[0].target,
            Target::Url("https://example.com/x".to_owned())
        );
        assert_eq!(
            links[1].target,
            Target::Url("https://github.com/acme/repterm/pull/12".to_owned())
        );
        assert_eq!(links[2].target, file_link("/tmp/a b.rs", None, None));
    }

    #[test]
    fn keeps_balanced_url_brackets() {
        let links = find_links(
            "see https://en.wikipedia.org/wiki/Rust_(programming_language) for more",
            false,
        );
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target,
            Target::Url("https://en.wikipedia.org/wiki/Rust_(programming_language)".to_owned())
        );

        let links = find_links("see https://example.com/x) for more", false);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target,
            Target::Url("https://example.com/x".to_owned())
        );

        let links = find_links("see (https://example.com/x) for more", false);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target,
            Target::Url("https://example.com/x".to_owned())
        );
    }

    #[test]
    fn finds_file_url_with_line_and_column() {
        let links = find_links("at file:///tmp/a.rs:12:3", false);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, file_link("/tmp/a.rs", Some(12), Some(3)));

        let links = find_links("at file:///tmp/a.rs:12", false);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, file_link("/tmp/a.rs", Some(12), None));
    }

    #[test]
    fn ignores_python_pseudo_files() {
        assert!(find_links(r#"  File "<stdin>", line 1, in <module>"#, false).is_empty());
        assert!(find_links(
            r#"  File "<frozen runpy>", line 198, in _run_module_as_main"#,
            false
        )
        .is_empty());
    }

    #[test]
    fn does_not_treat_url_port_as_a_file_location() {
        let links = find_links("http://localhost:3000/index.js:12", false);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target,
            Target::Url("http://localhost:3000/index.js:12".to_owned())
        );
    }

    #[test]
    fn issue_references_need_a_git_repo() {
        assert!(find_links("fixes #72", false).is_empty());
        let links = find_links("fixes #72", true);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, Target::Issue(72));
        assert_eq!(&"fixes #72"[links[0].start..links[0].end], "#72");
    }

    #[test]
    fn issue_references_ignore_hex_colors_and_hashtags() {
        assert!(find_links("abc#72 #fff # 72", true).is_empty());
    }

    #[test]
    fn editor_placeholders_keep_paths_as_one_argument() {
        let path = Path::new("/tmp/a b.rs");
        let arguments =
            editor_arguments("code --goto {file}:{line}:{col}", path, Some(12), Some(3));
        assert_eq!(arguments, vec!["code", "--goto", "/tmp/a b.rs:12:3"]);
    }

    #[test]
    fn editor_without_placeholders_gets_line_and_path() {
        let arguments = editor_arguments("vim -f", Path::new("/tmp/a b.rs"), Some(12), None);
        assert_eq!(arguments, vec!["vim", "-f", "+12", "/tmp/a b.rs"]);
    }

    #[test]
    fn goto_editor_without_placeholders_uses_goto() {
        let arguments = editor_arguments("code --wait", Path::new("/tmp/a.rs"), Some(12), Some(3));
        assert_eq!(
            arguments,
            vec!["code", "--wait", "--goto", "/tmp/a.rs:12:3"]
        );
    }

    #[test]
    fn editor_with_only_line_placeholder_still_gets_file() {
        let arguments = editor_arguments("vim +{line}", Path::new("/tmp/a.rs"), Some(12), None);
        assert_eq!(arguments, vec!["vim", "+12", "/tmp/a.rs"]);
    }

    #[test]
    fn editor_with_file_only_placeholder_is_left_alone() {
        let arguments = editor_arguments("vim {file}", Path::new("/tmp/a.rs"), Some(12), None);
        assert_eq!(arguments, vec!["vim", "/tmp/a.rs"]);
    }

    #[test]
    fn quoted_custom_command_is_split_safely() {
        let arguments = editor_arguments(
            "'/opt/My Editor/editor' --line {line} {file}",
            Path::new("/tmp/a b.rs"),
            Some(12),
            None,
        );
        assert_eq!(
            arguments,
            vec!["/opt/My Editor/editor", "--line", "12", "/tmp/a b.rs"]
        );
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn arbitrary_text() -> impl Strategy<Value = String> {
        prop_oneof![
            4 => any::<String>(),
            1 => prop::collection::vec(any::<char>(), 512..=2048)
                .prop_map(|chars| chars.into_iter().collect::<String>()),
        ]
    }

    proptest! {
        #[test]
        fn find_links_returns_sorted_bounded_non_overlapping_char_spans(
            line in arbitrary_text(),
            in_git_repo in any::<bool>(),
        ) {
            let links = find_links(&line, in_git_repo);
            let char_count = line.chars().count();
            let mut previous_end = 0;
            for link in &links {
                prop_assert!(link.start < link.end);
                prop_assert!(link.end <= char_count);
                prop_assert!(link.start >= previous_end);
                previous_end = link.end;
                if !in_git_repo {
                    prop_assert!(!matches!(link.target, Target::Issue(_)));
                }
                match &link.target {
                    Target::Url(url) => {
                        let lower = url.to_ascii_lowercase();
                        prop_assert!(
                            lower.starts_with("http://") || lower.starts_with("https://")
                        );
                    }
                    Target::Issue(number) => prop_assert!(*number > 0),
                    Target::File { .. } => {}
                }
            }
            prop_assert_eq!(find_links(&line, in_git_repo), links);
        }

        #[test]
        fn find_links_recognizes_wrapped_urls_and_issues(
            token in "[A-Za-z0-9]{1,40}",
            number in 1u64..=1_000_000,
        ) {
            let url = format!("https://example.test/{token}");
            let line = format!("see {url} now");
            let links = find_links(&line, false);
            prop_assert_eq!(links.len(), 1);
            prop_assert_eq!(&links[0].target, &Target::Url(url));

            let issue_line = format!("fixes #{number}");
            let links = find_links(&issue_line, true);
            prop_assert_eq!(links.len(), 1);
            prop_assert_eq!(&links[0].target, &Target::Issue(number));
            prop_assert_eq!(&issue_line[links[0].start..links[0].end], format!("#{number}"));
        }

        #[test]
        fn find_links_recognizes_relative_file_locations(
            directory in "[A-Za-z0-9_]{1,16}",
            filename in "[A-Za-z0-9_]{1,16}",
            line_number in 1u32..=100_000,
            column in 1u32..=1_000,
        ) {
            let path = format!("src/{directory}/{filename}.rs");
            let target = format!("{path}:{line_number}:{column}");
            let links = find_links(&format!("at {target}"), false);
            prop_assert_eq!(links.len(), 1);
            prop_assert_eq!(
                &links[0].target,
                &Target::File {
                    path: PathBuf::from(&path),
                    line: Some(line_number),
                    column: Some(column),
                }
            );
        }

        #[test]
        fn find_links_handles_empty_and_whitespace_only_lines(
            whitespace in prop::collection::vec(
                prop::sample::select(vec![' ', '\t', '\r', '\n']),
                0..=64,
            ),
            in_git_repo in any::<bool>(),
        ) {
            let line: String = whitespace.into_iter().collect();
            prop_assert!(find_links(&line, in_git_repo).is_empty());
        }
    }
}
