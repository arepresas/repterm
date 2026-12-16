//! Reusable YAML/JSON command workflows.
//!
//! Workflows live in `$XDG_CONFIG_HOME/repterm/workflows` (or
//! `~/.config/repterm/workflows`). The on-disk format is intentionally small:
//! a name, an optional description, optional parameters and a list of steps.
//! YAML is parsed by a small indentation parser so repterm does not need another
//! dependency; JSON files are parsed with `serde_json`. The supported YAML
//! subset and limits are documented in `docs/WORKFLOWS.md`; the decision to
//! retain the parser lives in `docs/decisions/0001-workflow-yaml-parser.md`.
//!
//! Safety: workflows never run when they are opened. Every command needs an
//! explicit Run action, and "Run all" is only offered when every step opts out
//! of confirmation with `confirm: false`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_NAME_CHARS: usize = 64;
/// Workflow files are local configuration; these bounds keep malformed or
/// hostile input from consuming unbounded CPU, memory, or stack.
const MAX_WORKFLOW_BYTES: usize = 256 * 1024;
const MAX_WORKFLOW_LINES: usize = 4096;
const MAX_YAML_DEPTH: usize = 32;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowParam {
    pub name: String,
    pub description: String,
    pub default: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowStep {
    pub cmd: String,
    pub cwd: String,
    /// A step must opt out explicitly before it can take part in "Run all".
    pub confirm: bool,
}

impl Default for WorkflowStep {
    fn default() -> Self {
        Self {
            cmd: String::new(),
            cwd: ".".to_owned(),
            confirm: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workflow {
    pub name: String,
    pub description: String,
    pub params: Vec<WorkflowParam>,
    pub steps: Vec<WorkflowStep>,
}

impl Workflow {
    pub fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        if self.description.contains(['\n', '\r']) {
            return Err("workflow description must be a single line".to_owned());
        }
        if self.steps.is_empty() {
            return Err("workflow must have at least one step".to_owned());
        }
        let mut params = BTreeSet::new();
        for param in &self.params {
            validate_param_name(&param.name)?;
            if !params.insert(param.name.clone()) {
                return Err(format!("duplicate parameter: {}", param.name));
            }
        }
        for (index, step) in self.steps.iter().enumerate() {
            if step.cmd.trim().is_empty() {
                return Err(format!("step {} has an empty cmd", index + 1));
            }
            if step.cmd.contains(['\n', '\r']) {
                return Err(format!(
                    "step {} cmd must be a single line; use multiple steps instead",
                    index + 1
                ));
            }
            if step.cwd.contains(['\n', '\r']) {
                return Err(format!("step {} cwd must be a single line", index + 1));
            }
        }
        Ok(())
    }

    /// Every `{{name}}` placeholder used by a step, in first-seen order.
    pub fn placeholders(&self) -> Vec<String> {
        let mut names = Vec::new();
        for step in &self.steps {
            for text in [&step.cmd, &step.cwd] {
                for name in placeholders_in(text) {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
        names
    }

    /// Parameter names that need a value. Values come from the workflow
    /// defaults first, then any user or assistant-provided overrides.
    pub fn initial_values(
        &self,
        provided: Option<&BTreeMap<String, String>>,
    ) -> BTreeMap<String, String> {
        let mut values = BTreeMap::new();
        for param in &self.params {
            values.insert(param.name.clone(), param.default.clone());
        }
        for name in self.placeholders() {
            values.entry(name).or_default();
        }
        if let Some(provided) = provided {
            for (name, value) in provided {
                if values.contains_key(name) {
                    values.insert(name.clone(), value.clone());
                }
            }
        }
        values
    }

    pub fn missing_params(&self, values: &BTreeMap<String, String>) -> Vec<String> {
        self.placeholders()
            .into_iter()
            .filter(|name| {
                values
                    .get(name)
                    .map(|value| value.trim().is_empty())
                    .unwrap_or(true)
            })
            .collect()
    }

    pub fn all_steps_unconfirmed(&self) -> bool {
        !self.steps.is_empty() && self.steps.iter().all(|step| !step.confirm)
    }

    pub fn to_yaml(&self) -> String {
        let mut out = String::new();
        yaml_workflow(&mut out, self, 0, false);
        out
    }

    /// Prompt for `!workflow <name>`: ask the assistant to fill parameters from
    /// the repository context (git status, branch and changes) instead of
    /// guessing interactively.
    pub fn fill_prompt(&self) -> String {
        let params = self
            .params
            .iter()
            .map(|param| {
                if param.description.is_empty() {
                    format!("- {}", param.name)
                } else {
                    format!("- {}: {}", param.name, param.description)
                }
            })
            .collect::<Vec<_>>();
        let placeholders = self.placeholders();
        format!(
            "Fill the parameters for the repterm workflow \"{name}\" from the current repository state \
             (branch, git status and changed files). Use the workflow description and steps for context. \
             Return only a JSON object mapping each parameter name to a string value, with no code fences \
             and no extra text.\n\nWorkflow parameters:\n{params}\n\nPlaceholders used by steps: {placeholders}\n\nWorkflow YAML:\n{yaml}",
            name = self.name,
            params = if params.is_empty() {
                "- (none)".to_owned()
            } else {
                params.join("\n")
            },
            placeholders = if placeholders.is_empty() {
                "(none)".to_owned()
            } else {
                placeholders.join(", ")
            },
            yaml = self.to_yaml(),
        )
    }
}

fn validate_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("workflow name is required".to_owned());
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!(
            "workflow name must be at most {MAX_NAME_CHARS} characters"
        ));
    }
    if name == "." || name == ".." {
        return Err("workflow name must not be . or ..".to_owned());
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err("workflow name may only contain letters, digits, '-', '_' and '.'".to_owned());
    }
    if crate::persistence::contains_secret(name) {
        return Err("workflow name looks like a credential".to_owned());
    }
    Ok(())
}

fn validate_param_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("parameter name is required".to_owned());
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!(
            "parameter name must be at most {MAX_NAME_CHARS} characters"
        ));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(format!(
            "parameter {name:?} may only contain letters, digits, '-', '_' and '.'"
        ));
    }
    Ok(())
}

/// `$XDG_CONFIG_HOME/repterm/workflows`, falling back to
/// `~/.config/repterm/workflows`.
pub fn workflows_dir() -> PathBuf {
    crate::settings::config_dir().join("workflows")
}

/// Loads every valid workflow from the user's workflow directory. Invalid files
/// are logged and skipped so one typo cannot hide the rest of the library.
pub fn load_all() -> Vec<Workflow> {
    load_all_in(&workflows_dir()).unwrap_or_else(|err| {
        log::warn!("failed to load workflows: {err}");
        Vec::new()
    })
}

pub fn load_all_in(dir: &Path) -> Result<Vec<Workflow>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("{}: {err}", dir.display())),
    };
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if is_workflow_file(&path) {
            paths.push(path);
        }
    }
    paths.sort();

    let mut workflows = Vec::new();
    for path in paths {
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) => {
                log::warn!("failed to read workflow {}: {err}", path.display());
                continue;
            }
        };
        let fallback = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("workflow");
        match parse_workflows(&content, fallback) {
            Ok(mut parsed) => workflows.append(&mut parsed),
            Err(err) => log::warn!("failed to parse workflow {}: {err}", path.display()),
        }
    }
    Ok(workflows)
}

fn is_workflow_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "yaml" | "yml" | "json"
            )
        })
        .unwrap_or(false)
}

/// Imports one workflow or a pack into the user's workflow directory.
pub fn import_file(path: &Path) -> Result<Vec<String>, String> {
    import_file_in(&workflows_dir(), path)
}

pub fn import_file_in(dir: &Path, path: &Path) -> Result<Vec<String>, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let fallback = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("workflow");
    let workflows = parse_workflows(&content, fallback)?;
    if workflows.is_empty() {
        return Err("the import file contains no workflows".to_owned());
    }
    let mut names = Vec::new();
    for workflow in workflows {
        write_workflow(dir, &workflow)?;
        names.push(workflow.name);
    }
    Ok(names)
}

/// Exports all workflows, or one named workflow, as YAML (or JSON when the
/// destination ends in `.json`).
pub fn export_file(path: &Path, name: Option<&str>) -> Result<usize, String> {
    export_file_in(&workflows_dir(), path, name)
}

pub fn export_file_in(dir: &Path, path: &Path, name: Option<&str>) -> Result<usize, String> {
    let workflows = load_all_in(dir)?;
    let selected: Vec<Workflow> = match name {
        Some(name) => {
            let workflow = workflows
                .into_iter()
                .find(|workflow| workflow.name == name)
                .ok_or_else(|| format!("workflow not found: {name}"))?;
            vec![workflow]
        }
        None => workflows,
    };
    if selected.is_empty() {
        return Err("no workflows to export".to_owned());
    }
    let json = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
    let text = if json {
        if name.is_some() && selected.len() == 1 {
            serde_json::to_string_pretty(&selected[0])
        } else {
            serde_json::to_string_pretty(&serde_json::json!({ "workflows": selected }))
        }
        .map_err(|err| format!("failed to encode workflows: {err}"))?
    } else {
        workflows_to_yaml(&selected, name.is_none() || selected.len() > 1)
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
    }
    std::fs::write(path, text)
        .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
    Ok(selected.len())
}

fn write_workflow(dir: &Path, workflow: &Workflow) -> Result<(), String> {
    workflow.validate()?;
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("failed to create {}: {err}", dir.display()))?;
    let path = dir.join(format!("{}.yaml", workflow.name));
    let tmp = path.with_extension(format!("yaml.tmp.{}", std::process::id()));
    let mut file = std::fs::File::create(&tmp)
        .map_err(|err| format!("failed to write {}: {err}", tmp.display()))?;
    file.write_all(workflow.to_yaml().as_bytes())
        .map_err(|err| format!("failed to write {}: {err}", tmp.display()))?;
    file.sync_all()
        .map_err(|err| format!("failed to write {}: {err}", tmp.display()))?;
    std::fs::rename(&tmp, &path)
        .map_err(|err| format!("failed to rename {}: {err}", path.display()))?;
    Ok(())
}

/// Parses a single workflow or a pack (`workflows: [...]` / a top-level list).
pub fn parse_workflows(content: &str, fallback_name: &str) -> Result<Vec<Workflow>, String> {
    let value = parse_document(content)?;
    let values = match value {
        Value::Null => Vec::new(),
        Value::Array(values) => values,
        Value::Object(mut map) => match map.remove("workflows") {
            Some(Value::Array(values)) => values,
            Some(Value::Object(value)) => vec![Value::Object(value)],
            Some(_) => return Err("workflows must be a list".to_owned()),
            None => vec![Value::Object(map)],
        },
        _ => return Err("workflow file must contain an object or a list".to_owned()),
    };
    let mut workflows = Vec::new();
    for value in values {
        workflows.push(Workflow::from_value(value, fallback_name)?);
    }
    Ok(workflows)
}

impl Workflow {
    fn from_value(value: Value, fallback_name: &str) -> Result<Self, String> {
        let Value::Object(map) = value else {
            return Err("each workflow must be an object".to_owned());
        };
        let name = match map.get("name").and_then(value_string) {
            Some(name) if !name.trim().is_empty() => name.trim().to_owned(),
            _ => fallback_name.trim().to_owned(),
        };
        let description = map
            .get("description")
            .and_then(value_string)
            .unwrap_or_default();
        let params = parse_params(map.get("params"))?;
        let steps = parse_steps(map.get("steps"))?;
        let workflow = Workflow {
            name,
            description,
            params,
            steps,
        };
        workflow.validate()?;
        Ok(workflow)
    }
}

fn parse_params(value: Option<&Value>) -> Result<Vec<WorkflowParam>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => {
            let mut params = Vec::new();
            for item in items {
                match item {
                    Value::String(name) => params.push(WorkflowParam {
                        name: name.trim().to_owned(),
                        ..WorkflowParam::default()
                    }),
                    Value::Object(map) => {
                        let name = map
                            .get("name")
                            .and_then(value_string)
                            .map(|name| name.trim().to_owned())
                            .filter(|name| !name.is_empty())
                            .ok_or_else(|| "workflow parameter is missing name".to_owned())?;
                        params.push(WorkflowParam {
                            description: map
                                .get("description")
                                .and_then(value_string)
                                .unwrap_or_default(),
                            default: map
                                .get("default")
                                .and_then(value_string)
                                .unwrap_or_default(),
                            name,
                        });
                    }
                    _ => return Err("parameters must be strings or objects with a name".to_owned()),
                }
            }
            Ok(params)
        }
        Value::Object(map) => {
            let mut params = Vec::new();
            for (name, value) in map {
                let param = match value {
                    Value::Object(fields) => WorkflowParam {
                        name: name.trim().to_owned(),
                        description: fields
                            .get("description")
                            .and_then(value_string)
                            .unwrap_or_default(),
                        default: fields
                            .get("default")
                            .and_then(value_string)
                            .unwrap_or_default(),
                    },
                    _ => WorkflowParam {
                        name: name.trim().to_owned(),
                        default: value_string(value).unwrap_or_default(),
                        ..WorkflowParam::default()
                    },
                };
                params.push(param);
            }
            Ok(params)
        }
        _ => Err("parameters must be a list or an object".to_owned()),
    }
}

fn parse_steps(value: Option<&Value>) -> Result<Vec<WorkflowStep>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err("steps must be a list".to_owned());
    };
    let mut steps = Vec::new();
    for item in items {
        match item {
            Value::String(cmd) => steps.push(WorkflowStep {
                cmd: cmd.clone(),
                ..WorkflowStep::default()
            }),
            Value::Object(map) => {
                let cmd = map
                    .get("cmd")
                    .and_then(value_string)
                    .ok_or_else(|| "step is missing cmd".to_owned())?;
                let cwd = map
                    .get("cwd")
                    .and_then(value_string)
                    .map(|cwd| cwd.trim().to_owned())
                    .filter(|cwd| !cwd.is_empty())
                    .unwrap_or_else(|| ".".to_owned());
                let confirm = map.get("confirm").and_then(value_bool).unwrap_or(true);
                steps.push(WorkflowStep { cmd, cwd, confirm });
            }
            _ => return Err("steps must be strings or objects with cmd".to_owned()),
        }
    }
    Ok(steps)
}

fn value_string(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

fn value_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::String(value) => match value.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" => Some(true),
            "false" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Render `{{name}}` placeholders. Unknown placeholders are left intact so the
/// preview can show what is still missing instead of silently deleting text.
pub fn render(text: &str, values: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = after[..end].trim();
        match values.get(name) {
            Some(value) => out.push_str(value),
            None => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn placeholders_in(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let name = after[..end].trim();
        if !name.is_empty() && !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
        rest = &after[end + 2..];
    }
    names
}

/// Parses a JSON object returned by the assistant as parameter values.
pub fn parse_param_values(
    text: &str,
    workflow: &Workflow,
) -> Result<BTreeMap<String, String>, String> {
    let text = strip_code_fence(text);
    let start = text
        .find('{')
        .ok_or_else(|| "assistant did not return a JSON object".to_owned())?;
    let end = text
        .rfind('}')
        .ok_or_else(|| "assistant did not return a JSON object".to_owned())?;
    if end < start {
        return Err("assistant did not return a JSON object".to_owned());
    }
    let value: Value = serde_json::from_str(&text[start..=end])
        .map_err(|err| format!("invalid parameter JSON: {err}"))?;
    let Value::Object(map) = value else {
        return Err("assistant did not return a JSON object".to_owned());
    };
    let mut values = BTreeMap::new();
    for (name, value) in map {
        if let Some(value) = value_string(&value) {
            values.insert(name, value);
        }
    }
    for name in workflow.placeholders() {
        let has_default = workflow
            .params
            .iter()
            .any(|param| param.name == name && !param.default.is_empty());
        if !values.contains_key(&name) && !has_default {
            return Err(format!("assistant did not fill parameter {name}"));
        }
    }
    Ok(values)
}

fn strip_code_fence(text: &str) -> &str {
    let text = text.trim();
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    let rest = rest.split_once('\n').map(|(_, rest)| rest).unwrap_or(rest);
    rest.strip_suffix("```").unwrap_or(rest).trim()
}

fn workflows_to_yaml(workflows: &[Workflow], pack: bool) -> String {
    let mut out = String::new();
    if pack {
        out.push_str("workflows:\n");
        for workflow in workflows {
            yaml_workflow(&mut out, workflow, 2, true);
        }
    } else if let Some(workflow) = workflows.first() {
        yaml_workflow(&mut out, workflow, 0, false);
    }
    out
}

fn yaml_workflow(out: &mut String, workflow: &Workflow, indent: usize, item: bool) {
    let item_pad = " ".repeat(indent);
    let pad = if item {
        " ".repeat(indent + 2)
    } else {
        item_pad.clone()
    };
    let first = if item { "- " } else { "" };
    out.push_str(&format!(
        "{item_pad}{first}name: {}\n",
        yaml_string(&workflow.name)
    ));
    out.push_str(&format!(
        "{pad}description: {}\n",
        yaml_string(&workflow.description)
    ));
    if workflow.params.is_empty() {
        out.push_str(&format!("{pad}params: []\n"));
    } else {
        out.push_str(&format!("{pad}params:\n"));
        for param in &workflow.params {
            out.push_str(&format!("{pad}  - name: {}\n", yaml_string(&param.name)));
            if !param.description.is_empty() {
                out.push_str(&format!(
                    "{pad}    description: {}\n",
                    yaml_string(&param.description)
                ));
            }
            if !param.default.is_empty() {
                out.push_str(&format!(
                    "{pad}    default: {}\n",
                    yaml_string(&param.default)
                ));
            }
        }
    }
    out.push_str(&format!("{pad}steps:\n"));
    for step in &workflow.steps {
        out.push_str(&format!("{pad}  - cmd: {}\n", yaml_string(&step.cmd)));
        out.push_str(&format!("{pad}    cwd: {}\n", yaml_string(&step.cwd)));
        out.push_str(&format!("{pad}    confirm: {}\n", step.confirm));
    }
}

fn yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

fn parse_document(content: &str) -> Result<Value, String> {
    if content.len() > MAX_WORKFLOW_BYTES {
        return Err(format!(
            "workflow file is too large ({} bytes; limit {MAX_WORKFLOW_BYTES} bytes)",
            content.len()
        ));
    }
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let trimmed = content.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return serde_json::from_str(trimmed).map_err(|err| format!("invalid JSON: {err}"));
    }
    parse_yaml(content)
}

#[derive(Clone, Debug)]
struct YamlLine {
    indent: usize,
    text: String,
}

fn parse_yaml(content: &str) -> Result<Value, String> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines: Vec<YamlLine> = Vec::new();
    for (line_number, raw) in content.lines().enumerate() {
        if line_number >= MAX_WORKFLOW_LINES {
            return Err(format!(
                "workflow YAML exceeds maximum of {MAX_WORKFLOW_LINES} lines"
            ));
        }
        let raw = raw.trim_end();
        let trimmed = raw.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == "---" || trimmed == "..." {
            continue;
        }
        let indent = raw.len() - trimmed.len();
        if raw[..indent].contains('\t') {
            return Err("tabs are not allowed for YAML indentation".to_owned());
        }
        let text = strip_comment(trimmed).trim_end().to_owned();
        if text.is_empty() {
            continue;
        }
        lines.push(YamlLine { indent, text });
    }
    if lines.is_empty() {
        return Ok(Value::Null);
    }
    let indent = lines[0].indent;
    let (value, index) = parse_block(&lines, 0, indent, 0)?;
    if index != lines.len() {
        return Err(format!(
            "unexpected indentation near {:?}",
            lines[index].text
        ));
    }
    Ok(value)
}

fn parse_block(
    lines: &[YamlLine],
    start: usize,
    indent: usize,
    depth: usize,
) -> Result<(Value, usize), String> {
    if depth > MAX_YAML_DEPTH {
        return Err(format!(
            "YAML nesting exceeds maximum depth of {MAX_YAML_DEPTH}"
        ));
    }
    if start >= lines.len() || lines[start].indent < indent {
        return Ok((Value::Null, start));
    }
    if lines[start].indent > indent {
        return Err(format!(
            "unexpected indentation near {:?}",
            lines[start].text
        ));
    }
    if is_sequence_line(&lines[start].text) {
        parse_sequence(lines, start, indent, depth)
    } else {
        parse_mapping(lines, start, indent, depth)
    }
}

fn parse_mapping(
    lines: &[YamlLine],
    mut index: usize,
    indent: usize,
    depth: usize,
) -> Result<(Value, usize), String> {
    let mut map = Map::new();
    while index < lines.len() && lines[index].indent == indent {
        let line = &lines[index];
        if is_sequence_line(&line.text) {
            break;
        }
        let (key, rest) = split_key(&line.text)?;
        index += 1;
        if rest.is_empty() {
            if index < lines.len()
                && (lines[index].indent > indent || is_sequence_line(&lines[index].text))
            {
                let child_indent = lines[index].indent;
                let (value, next) = parse_block(lines, index, child_indent, depth + 1)?;
                index = next;
                map.insert(key, value);
            } else {
                map.insert(key, Value::Null);
            }
        } else {
            if index < lines.len() && lines[index].indent > indent {
                return Err(format!(
                    "unexpected indentation after {key:?}: {:?}",
                    lines[index].text
                ));
            }
            map.insert(key, parse_scalar(rest)?);
        }
    }
    Ok((Value::Object(map), index))
}

fn parse_sequence(
    lines: &[YamlLine],
    mut index: usize,
    indent: usize,
    depth: usize,
) -> Result<(Value, usize), String> {
    let mut values = Vec::new();
    while index < lines.len()
        && lines[index].indent == indent
        && is_sequence_line(&lines[index].text)
    {
        let rest = lines[index].text[1..].trim_start().to_owned();
        if rest.is_empty() {
            index += 1;
            if index < lines.len() && lines[index].indent > indent {
                let child_indent = lines[index].indent;
                let (value, next) = parse_block(lines, index, child_indent, depth + 1)?;
                index = next;
                values.push(value);
            } else {
                values.push(Value::Null);
            }
        } else if split_key(&rest).is_ok() {
            // A compact mapping item (`- cmd: ...`) plus any continuation lines
            // at a deeper indent belongs to the same object. Parse a temporary
            // block whose first line is the text after the dash.
            let item_indent = indent + 2;
            let mut item_lines = vec![YamlLine {
                indent: item_indent,
                text: rest,
            }];
            index += 1;
            while index < lines.len() && lines[index].indent > indent {
                item_lines.push(lines[index].clone());
                index += 1;
            }
            let (value, consumed) = parse_block(&item_lines, 0, item_indent, depth + 1)?;
            if consumed != item_lines.len() {
                return Err(format!(
                    "unexpected indentation near {:?}",
                    item_lines[consumed].text
                ));
            }
            values.push(value);
        } else {
            values.push(parse_scalar(&rest)?);
            index += 1;
        }
    }
    Ok((Value::Array(values), index))
}

fn is_sequence_line(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

fn quote_can_open(text: &str, index: usize) -> bool {
    match text[..index].chars().next_back() {
        None => true,
        Some(ch) => ch.is_whitespace() || matches!(ch, '[' | '{' | ',' | ':'),
    }
}

fn split_key(text: &str) -> Result<(String, &str), String> {
    let mut quote = None;
    let mut escaped = false;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some('"') => match ch {
                '\\' => escaped = true,
                '"' => quote = None,
                _ => {}
            },
            Some('\'') => {
                if ch == '\'' {
                    if chars.peek().is_some_and(|(_, next)| *next == '\'') {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
            }
            _ => match ch {
                '"' | '\'' if quote_can_open(text, index) => quote = Some(ch),
                ':' => {
                    let after = &text[index + 1..];
                    if after.is_empty() || after.chars().next().is_some_and(char::is_whitespace) {
                        let raw_key = text[..index].trim();
                        let key = parse_key(raw_key)?;
                        if key.is_empty() {
                            return Err("empty YAML key".to_owned());
                        }
                        return Ok((key, after.trim_start()));
                    }
                }
                '#' if index == 0 => break,
                _ => {}
            },
        }
    }
    Err(format!("expected key: value near {text:?}"))
}

fn parse_key(raw_key: &str) -> Result<String, String> {
    if raw_key.starts_with('"') {
        serde_json::from_str::<String>(raw_key)
            .map_err(|err| format!("invalid double-quoted YAML key {raw_key:?}: {err}"))
    } else if raw_key.starts_with('\'') {
        parse_single_quoted(raw_key)
    } else {
        Ok(raw_key.to_owned())
    }
}

fn parse_scalar(text: &str) -> Result<Value, String> {
    parse_scalar_at_depth(text, 0)
}

fn parse_scalar_at_depth(text: &str, depth: usize) -> Result<Value, String> {
    if depth > MAX_YAML_DEPTH {
        return Err(format!(
            "YAML nesting exceeds maximum depth of {MAX_YAML_DEPTH}"
        ));
    }
    let text = text.trim();
    if text.is_empty() {
        return Ok(Value::Null);
    }
    if text.starts_with('"') {
        if text.len() < 2 || !text.ends_with('"') {
            return Err(format!(
                "unterminated double-quoted YAML string near {text:?}"
            ));
        }
        let value = serde_json::from_str::<String>(text)
            .map_err(|err| format!("invalid double-quoted YAML string near {text:?}: {err}"))?;
        return Ok(Value::String(value));
    }
    if text.starts_with('\'') {
        return Ok(Value::String(parse_single_quoted(text)?));
    }
    if text.starts_with('[') {
        if !text.ends_with(']') {
            return Err(format!("unterminated flow sequence near {text:?}"));
        }
        let inner = &text[1..text.len() - 1];
        if inner.trim().is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        let mut values = Vec::new();
        for item in split_flow(inner)? {
            values.push(parse_scalar_at_depth(&item, depth + 1)?);
        }
        return Ok(Value::Array(values));
    }
    if text.starts_with('{') {
        if !text.ends_with('}') {
            return Err(format!("unterminated flow mapping near {text:?}"));
        }
        let inner = &text[1..text.len() - 1];
        let mut map = Map::new();
        if !inner.trim().is_empty() {
            for item in split_flow(inner)? {
                let (key, value) = split_key(&item)?;
                map.insert(key, parse_scalar_at_depth(value, depth + 1)?);
            }
        }
        return Ok(Value::Object(map));
    }
    match text.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => return Ok(Value::Bool(true)),
        "false" | "no" | "off" => return Ok(Value::Bool(false)),
        "null" | "~" => return Ok(Value::Null),
        _ => {}
    }
    if let Ok(value) = text.parse::<i64>() {
        return Ok(Value::Number(value.into()));
    }
    if let Ok(value) = text.parse::<f64>() {
        if let Some(number) = serde_json::Number::from_f64(value) {
            return Ok(Value::Number(number));
        }
    }
    Ok(Value::String(text.to_owned()))
}

fn parse_single_quoted(text: &str) -> Result<String, String> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'\'') {
        return Err(format!("expected single-quoted YAML string near {text:?}"));
    }
    let mut out = String::new();
    let mut index = 1;
    while index < bytes.len() {
        if bytes[index] == b'\'' {
            if bytes.get(index + 1) == Some(&b'\'') {
                out.push('\'');
                index += 2;
            } else if index + 1 == bytes.len() {
                return Ok(out);
            } else {
                return Err(format!(
                    "unexpected text after single-quoted YAML string near {text:?}"
                ));
            }
        } else {
            let ch = text[index..]
                .chars()
                .next()
                .ok_or_else(|| format!("invalid single-quoted YAML string near {text:?}"))?;
            out.push(ch);
            index += ch.len_utf8();
        }
    }
    Err(format!(
        "unterminated single-quoted YAML string near {text:?}"
    ))
}

fn split_flow(text: &str) -> Result<Vec<String>, String> {
    let mut items = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    let mut stack: Vec<char> = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some('"') => match ch {
                '\\' => escaped = true,
                '"' => quote = None,
                _ => {}
            },
            Some('\'') => {
                if ch == '\'' {
                    if chars.peek().is_some_and(|(_, next)| *next == '\'') {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
            }
            _ => match ch {
                '"' | '\'' if quote_can_open(text, index) => quote = Some(ch),
                '[' | '{' => stack.push(if ch == '[' { ']' } else { '}' }),
                ']' | '}' => {
                    if stack.pop() != Some(ch) {
                        return Err(format!(
                            "mismatched closing bracket {ch:?} in flow collection near {text:?}"
                        ));
                    }
                }
                ',' if stack.is_empty() => {
                    let item = text[start..index].trim();
                    if item.is_empty() {
                        return Err(format!("empty item in flow collection near {text:?}"));
                    }
                    items.push(item.to_owned());
                    start = index + ch.len_utf8();
                }
                _ => {}
            },
        }
    }
    if quote.is_some() {
        return Err(format!(
            "unterminated quoted string in flow collection near {text:?}"
        ));
    }
    if !stack.is_empty() {
        return Err(format!("unterminated nested flow collection near {text:?}"));
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        items.push(tail.to_owned());
    }
    Ok(items)
}

#[cfg(test)]
fn unquote(text: &str) -> String {
    let text = text.trim();
    if text.len() >= 2 && text.starts_with('\'') && text.ends_with('\'') {
        parse_single_quoted(text).unwrap_or_else(|_| text[1..text.len() - 1].replace("''", "'"))
    } else if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
        serde_json::from_str(text).unwrap_or_else(|_| text[1..text.len() - 1].to_owned())
    } else {
        text.to_owned()
    }
}

fn strip_comment(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut quote = None;
    let mut escaped = false;
    let mut index = 0;
    while index < bytes.len() {
        let ch = bytes[index];
        if escaped {
            escaped = false;
            index += 1;
            continue;
        }
        match quote {
            Some(b'"') => match ch {
                b'\\' => escaped = true,
                b'"' => quote = None,
                _ => {}
            },
            Some(b'\'') => {
                if ch == b'\'' {
                    if bytes.get(index + 1) == Some(&b'\'') {
                        index += 2;
                        continue;
                    }
                    quote = None;
                }
            }
            _ => match ch {
                b'"' | b'\'' if quote_can_open(text, index) => quote = Some(ch),
                b'#' if index == 0
                    || text[..index]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace) =>
                {
                    return &text[..index];
                }
                _ => {}
            },
        }
        index += 1;
    }
    text
}

/// Runs a workflow command parsed by [`crate::cli::parse`].
pub fn run(command: crate::cli::WorkflowCommand) -> i32 {
    match command {
        crate::cli::WorkflowCommand::Help => {
            print_usage();
            0
        }
        crate::cli::WorkflowCommand::Import { path } => match import_file(Path::new(&path)) {
            Ok(names) => {
                println!(
                    "Imported {} workflow(s) into {}: {}",
                    names.len(),
                    workflows_dir().display(),
                    names.join(", ")
                );
                0
            }
            Err(err) => {
                eprintln!("Import failed: {err}");
                1
            }
        },
        crate::cli::WorkflowCommand::Export { path, name } => {
            let path = PathBuf::from(path);
            match export_file(&path, name.as_deref()) {
                Ok(count) => {
                    println!("Exported {count} workflow(s) to {}", path.display());
                    0
                }
                Err(err) => {
                    eprintln!("Export failed: {err}");
                    1
                }
            }
        }
    }
}

pub fn print_usage() {
    println!(
        "Usage: repterm workflow <import|export> <file> [name]\n\n\
         import <file>          Import a workflow or pack into the workflow directory\n\
         export <file> [name]   Export all workflows, or one by name, to a file\n\
         export <file> --name NAME\n\n\
         Workflows are read from $XDG_CONFIG_HOME/repterm/workflows (or\n\
         ~/.config/repterm/workflows). YAML is used unless the export file ends in .json."
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workflow() -> Workflow {
        Workflow {
            name: "fix-ci".to_owned(),
            description: "Format, lint and test".to_owned(),
            params: vec![WorkflowParam {
                name: "branch".to_owned(),
                description: "Branch to use".to_owned(),
                default: "main".to_owned(),
            }],
            steps: vec![
                WorkflowStep {
                    cmd: "cargo fmt".to_owned(),
                    cwd: ".".to_owned(),
                    confirm: false,
                },
                WorkflowStep {
                    cmd: "git push origin {{branch}}".to_owned(),
                    cwd: ".".to_owned(),
                    confirm: true,
                },
            ],
        }
    }

    #[test]
    fn yaml_roundtrip_preserves_every_field() {
        let workflow = workflow();
        let yaml = workflow.to_yaml();
        let parsed = parse_workflows(&yaml, "fallback").unwrap();
        assert_eq!(parsed, vec![workflow]);
    }

    #[test]
    fn pack_roundtrip_preserves_every_field() {
        let first = workflow();
        let mut second = workflow();
        second.name = "new-pr".to_owned();
        second.description = "Push and open a PR".to_owned();
        second.params.clear();
        second.steps[0].cmd = "gh pr create --fill".to_owned();
        let workflows = vec![first, second];
        let text = workflows_to_yaml(&workflows, true);
        let parsed = parse_workflows(&text, "fallback").unwrap();
        assert_eq!(parsed, workflows);
    }

    #[test]
    fn yaml_accepts_string_params_and_defaults_confirm_true() {
        let yaml = "\
name: new-pr
description: Push and open a PR
params:
  - branch
steps:
  - cmd: git push origin {{branch}}
  - cmd: gh pr create --fill
    cwd: .
";
        let workflow = parse_workflows(yaml, "fallback").unwrap().remove(0);
        assert_eq!(workflow.params[0].name, "branch");
        assert!(workflow.steps[0].confirm);
        assert!(workflow.steps[1].confirm);
        assert_eq!(workflow.placeholders(), vec!["branch"]);
    }

    #[test]
    fn yaml_accepts_a_sequence_at_the_same_indent_as_its_key() {
        let yaml = "\
name: fix-ci
steps:
- cmd: cargo test
- cargo fmt
";
        let workflow = parse_workflows(yaml, "fallback").unwrap().remove(0);
        assert_eq!(workflow.steps.len(), 2);
        assert_eq!(workflow.steps[0].cmd, "cargo test");
        assert_eq!(workflow.steps[1].cmd, "cargo fmt");
    }

    #[test]
    fn comments_and_quoted_hashes_survive_parsing() {
        let yaml = "\
# top comment
name: \"fix-ci\" # trailing
description: 'quoted # hash'
steps:
  - cmd: \"echo '#123'\"
";
        let workflow = parse_workflows(yaml, "fallback").unwrap().remove(0);
        assert_eq!(workflow.name, "fix-ci");
        assert_eq!(workflow.description, "quoted # hash");
        assert_eq!(workflow.steps[0].cmd, "echo '#123'");
    }

    #[test]
    fn render_replaces_known_placeholders_and_keeps_unknown_ones() {
        let mut values = BTreeMap::new();
        values.insert("branch".to_owned(), "feature/x".to_owned());
        assert_eq!(render("git push {{branch}}", &values), "git push feature/x");
        assert_eq!(render("echo {{issue}}", &values), "echo {{issue}}");
        assert_eq!(render("{{ branch }}", &values), "feature/x");
    }

    #[test]
    fn answer_json_can_be_wrapped_in_a_code_fence() {
        let workflow = workflow();
        let values =
            parse_param_values("```json\n{\"branch\": \"feature/login\"}\n```", &workflow).unwrap();
        assert_eq!(values["branch"], "feature/login");
    }

    #[test]
    fn omitted_defaulted_parameters_are_accepted() {
        let workflow = workflow();
        let values = parse_param_values("{}", &workflow).unwrap();
        assert!(values.is_empty());

        let mut required = workflow;
        required.params[0].default.clear();
        assert!(parse_param_values("{}", &required).is_err());
    }

    #[test]
    fn import_export_roundtrip_uses_the_workflow_directory() {
        let dir = std::env::temp_dir().join(format!(
            "repterm-workflow-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.yaml");
        std::fs::write(&source, workflow().to_yaml()).unwrap();

        let store = dir.join("store");
        let imported = import_file_in(&store, &source).unwrap();
        assert_eq!(imported, vec!["fix-ci".to_owned()]);

        let exported = dir.join("export.yaml");
        assert_eq!(export_file_in(&store, &exported, None).unwrap(), 1);
        let text = std::fs::read_to_string(&exported).unwrap();
        let parsed = parse_workflows(&text, "fallback").unwrap();
        assert_eq!(parsed, vec![workflow()]);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn exported_json_pack_imports_without_loss() {
        let dir = std::env::temp_dir().join(format!(
            "repterm-workflow-json-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("store");
        write_workflow(&store, &workflow()).unwrap();
        let exported = dir.join("pack.json");
        export_file_in(&store, &exported, None).unwrap();
        let text = std::fs::read_to_string(&exported).unwrap();
        let parsed = parse_workflows(&text, "fallback").unwrap();
        assert_eq!(parsed, vec![workflow()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn example_pack_ships_and_parses() {
        let text = include_str!("../workflows/rust.json");
        let workflows = parse_workflows(text, "rust").unwrap();
        let names: Vec<&str> = workflows
            .iter()
            .map(|workflow| workflow.name.as_str())
            .collect();
        assert!(names.contains(&"fix-ci"));
        assert!(names.contains(&"new-pr"));
    }

    #[test]
    fn invalid_names_and_multiline_commands_are_rejected() {
        let mut workflow = workflow();
        workflow.name = "../escape".to_owned();
        assert!(workflow.validate().is_err());
        workflow.name = "fix-ci".to_owned();
        workflow.steps[0].cmd = "cargo fmt\ncargo test".to_owned();
        assert!(workflow.validate().is_err());
    }

    #[test]
    fn run_all_requires_every_step_to_opt_out() {
        let mut workflow = workflow();
        assert!(!workflow.all_steps_unconfirmed());
        for step in &mut workflow.steps {
            step.confirm = false;
        }
        assert!(workflow.all_steps_unconfirmed());
    }

    #[test]
    fn invalid_workflows_report_actionable_errors() {
        assert!(parse_workflows("", "fallback").unwrap().is_empty());
        assert!(parse_workflows("hello", "fallback")
            .unwrap_err()
            .contains("expected key: value"));
        assert!(parse_workflows("{\"bad\":", "fallback")
            .unwrap_err()
            .contains("invalid JSON"));
        for (content, needle) in [
            ("workflows: nope", "workflows must be a list"),
            (
                "workflows:\n  - just-a-string",
                "each workflow must be an object",
            ),
            ("steps: nope", "steps must be a list"),
            (
                "params: 1\nsteps:\n  - cmd: ls\n",
                "parameters must be a list or an object",
            ),
            (
                "name: x\nparams:\n  - 1\nsteps:\n  - cmd: ls\n",
                "parameters must be strings or objects",
            ),
            (
                "name: x\nparams:\n  - description: oops\nsteps:\n  - cmd: ls\n",
                "workflow parameter is missing name",
            ),
            ("name: x\nsteps:\n  - cwd: .\n", "step is missing cmd"),
            (
                "name: x\nsteps:\n  - 5\n",
                "steps must be strings or objects with cmd",
            ),
            (
                "name: x\nparams:\n  - name: a\n  - name: a\nsteps:\n  - cmd: ls\n",
                "duplicate parameter",
            ),
            ("name: x\nsteps:\n\t- cmd: ls\n", "tabs are not allowed"),
            (
                "name: x\n  bad: indentation\nsteps:\n  - cmd: ls\n",
                "unexpected indentation",
            ),
            (
                "name: x\nnot-a-key\nsteps:\n  - cmd: ls\n",
                "expected key: value",
            ),
        ] {
            let error = parse_workflows(content, "fallback").unwrap_err();
            assert!(error.contains(needle), "{content:?} -> {error}");
        }
    }

    #[test]
    fn parses_json_packs_flow_values_and_scalar_kinds() {
        let json = r#"[{
            "name": "list",
            "params": {"branch": "main", "count": 2},
            "steps": [
                {"cmd": "echo {{branch}}", "confirm": "off"},
                "pwd"
            ]
        }]"#;
        let workflows = parse_workflows(json, "fallback").unwrap();
        assert_eq!(workflows.len(), 1);
        assert_eq!(workflows[0].name, "list");
        let params: BTreeMap<_, _> = workflows[0]
            .params
            .iter()
            .map(|param| (param.name.as_str(), param.default.as_str()))
            .collect();
        assert_eq!(params["branch"], "main");
        assert_eq!(params["count"], "2");
        assert!(!workflows[0].steps[0].confirm);
        assert_eq!(workflows[0].steps[1].cmd, "pwd");
        assert_eq!(workflows[0].steps[1].cwd, ".");

        let wrapped = parse_workflows(
            "workflows:\n  name: wrapped\n  steps:\n    - cmd: ls\n",
            "fallback",
        )
        .unwrap();
        assert_eq!(wrapped[0].name, "wrapped");

        assert_eq!(parse_scalar("true").unwrap(), Value::Bool(true));
        assert_eq!(parse_scalar("off").unwrap(), Value::Bool(false));
        assert_eq!(parse_scalar("null").unwrap(), Value::Null);
        assert_eq!(parse_scalar("~").unwrap(), Value::Null);
        assert_eq!(parse_scalar("42").unwrap(), serde_json::json!(42));
        assert_eq!(parse_scalar("1.5").unwrap(), serde_json::json!(1.5));
        assert_eq!(
            parse_scalar("\"quoted\"").unwrap(),
            Value::String("quoted".into())
        );
        assert_eq!(
            parse_scalar("'it''s'").unwrap(),
            Value::String("it's".into())
        );
        assert_eq!(parse_scalar("[]").unwrap(), serde_json::json!([]));
        assert_eq!(
            parse_scalar("[a, {b: 2}]").unwrap(),
            serde_json::json!(["a", {"b": 2}])
        );
        assert_eq!(
            parse_scalar("{name: value}").unwrap(),
            serde_json::json!({"name": "value"})
        );
        assert_eq!(
            parse_document("\u{feff} {\"name\":\"json\"}").unwrap(),
            serde_json::json!({"name": "json"})
        );
        assert_eq!(strip_comment("key: value # comment"), "key: value ");
        assert_eq!(strip_comment("key: 'a # b'"), "key: 'a # b'");
        assert_eq!(unquote("'a''b'"), "a'b");
        assert_eq!(unquote("\"quoted\""), "quoted");
        assert_eq!(split_key("k: v").unwrap(), ("k".into(), "v"));
        assert_eq!(
            split_key("\"a:b\": value").unwrap(),
            ("a:b".into(), "value")
        );
        assert!(split_key("missing-colon").is_err());
        assert!(split_key(": empty-key").is_err());
    }

    #[test]
    fn load_import_and_export_cover_missing_invalid_and_named_paths() {
        let dir = std::env::temp_dir().join(format!(
            "repterm-workflow-edge-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing");
        assert!(load_all_in(&missing).unwrap().is_empty());

        let store = dir.join("store");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("good.yaml"), workflow().to_yaml()).unwrap();
        std::fs::write(store.join("broken.yaml"), "name: [").unwrap();
        std::fs::write(store.join("ignored.txt"), "not a workflow").unwrap();
        let loaded = load_all_in(&store).unwrap();
        assert_eq!(loaded, vec![workflow()]);

        let error = export_file_in(&store, &dir.join("out.yaml"), Some("missing")).unwrap_err();
        assert!(error.contains("workflow not found"), "{error}");
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let error = export_file_in(&empty, &dir.join("none.yaml"), None).unwrap_err();
        assert!(error.contains("no workflows to export"), "{error}");

        let exported_json = dir.join("one.json");
        assert_eq!(
            export_file_in(&store, &exported_json, Some("fix-ci")).unwrap(),
            1
        );
        let parsed = parse_workflows(
            &std::fs::read_to_string(&exported_json).unwrap(),
            "fallback",
        )
        .unwrap();
        assert_eq!(parsed, vec![workflow()]);

        let error = import_file_in(&store, &dir.join("absent.yaml")).unwrap_err();
        assert!(error.contains("failed to read"), "{error}");
        let empty_source = dir.join("empty.yaml");
        std::fs::write(&empty_source, "").unwrap();
        let error = import_file_in(&store, &empty_source).unwrap_err();
        assert!(error.contains("contains no workflows"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn validation_rejects_bad_names_params_and_steps() {
        let mut bad = workflow();
        bad.description = "line one\nline two".to_owned();
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.steps.clear();
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.name = "bad/name".to_owned();
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.name = "API_KEY".to_owned();
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.name = "x".repeat(MAX_NAME_CHARS + 1);
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.params.push(bad.params[0].clone());
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.params[0].name.clear();
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.params[0].name = "bad name".to_owned();
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.params[0].name = "x".repeat(MAX_NAME_CHARS + 1);
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.steps[0].cmd = "  ".to_owned();
        assert!(bad.validate().is_err());

        let mut bad = workflow();
        bad.steps[0].cwd = "line one\nline two".to_owned();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn render_and_parameter_helpers_cover_edges_and_values() {
        let mut values = BTreeMap::new();
        values.insert("branch".to_owned(), "main".to_owned());
        assert_eq!(render("open {{branch", &values), "open {{branch");
        assert_eq!(render("{{}} {{ branch }}", &values), "{{}} main");

        let workflow = workflow();
        let prompt = workflow.fill_prompt();
        assert!(prompt.contains("- branch: Branch to use"));
        assert!(prompt.contains("Placeholders used by steps: branch"));

        let initial = workflow.initial_values(None);
        assert_eq!(initial["branch"], "main");
        let mut provided = BTreeMap::new();
        provided.insert("branch".to_owned(), "feature".to_owned());
        provided.insert("unknown".to_owned(), "ignored".to_owned());
        let overridden = workflow.initial_values(Some(&provided));
        assert_eq!(overridden["branch"], "feature");
        assert!(!overridden.contains_key("unknown"));
        assert!(workflow.missing_params(&overridden).is_empty());
        let mut empty_values = initial.clone();
        empty_values.insert("branch".to_owned(), "  ".to_owned());
        assert_eq!(workflow.missing_params(&empty_values), vec!["branch"]);

        assert!(parse_param_values("no json here", &workflow).is_err());
        assert!(parse_param_values("}{", &workflow).is_err());
        assert!(parse_param_values("[1]", &workflow).is_err());
        assert!(parse_param_values("{bad}", &workflow)
            .unwrap_err()
            .contains("invalid parameter JSON"));

        let fenced =
            parse_param_values("```\n{\"branch\": \"feature/login\"}\n```", &workflow).unwrap();
        assert_eq!(fenced["branch"], "feature/login");
        let numeric = parse_param_values("{\"branch\": 42}", &workflow).unwrap();
        assert_eq!(numeric["branch"], "42");
    }

    struct TestRng(u64);

    impl TestRng {
        fn new(seed: u64) -> Self {
            Self(seed | 1)
        }

        fn next_u64(&mut self) -> u64 {
            let mut value = self.0;
            value ^= value >> 12;
            value ^= value << 25;
            value ^= value >> 27;
            self.0 = value;
            value.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, max: usize) -> usize {
            if max == 0 {
                0
            } else {
                (self.next_u64() % max as u64) as usize
            }
        }

        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[self.below(items.len())]
        }

        fn string(&mut self, alphabet: &[char], max_len: usize) -> String {
            let len = self.below(max_len + 1);
            (0..len).map(|_| *self.pick(alphabet)).collect()
        }
    }

    fn random_workflow(rng: &mut TestRng, index: usize) -> Workflow {
        let name_chars: Vec<char> =
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_."
                .chars()
                .collect();
        let line_chars: Vec<char> = "abXY09 '\"\\#:-,[]{}!@$%^&*()_+=/?\té中✓".chars().collect();
        let text_chars: Vec<char> = "abXY09 '\"\\#:-,[]{}!@$%^&*()_+=/?\n\té中✓"
            .chars()
            .collect();
        let cwd_chars: Vec<char> = "abXY09._-/\\'\"#:{}[]".chars().collect();

        let name = format!("w{index}{}", rng.string(&name_chars, 8));
        let description = rng.string(&line_chars, 12);
        let params = (0..rng.below(4))
            .map(|param_index| WorkflowParam {
                name: format!("p{index}_{param_index}"),
                description: rng.string(&text_chars, 12),
                default: rng.string(&text_chars, 10),
            })
            .collect();
        let steps = (0..1 + rng.below(4))
            .map(|_| WorkflowStep {
                cmd: format!("echo {}", rng.string(&line_chars, 12)),
                cwd: format!("d{}", rng.string(&cwd_chars, 8)),
                confirm: rng.below(2) == 0,
            })
            .collect();
        let workflow = Workflow {
            name,
            description,
            params,
            steps,
        };
        workflow.validate().unwrap();
        workflow
    }

    #[test]
    fn random_workflows_roundtrip_through_yaml_json_and_packs() {
        let mut rng = TestRng::new(0x158_5EED);
        for iteration in 0..96 {
            let count = 1 + rng.below(3);
            let workflows: Vec<Workflow> = (0..count)
                .map(|index| random_workflow(&mut rng, iteration * 4 + index))
                .collect();

            let single = workflows[0].to_yaml();
            assert_eq!(
                parse_workflows(&single, "fallback").unwrap(),
                vec![workflows[0].clone()]
            );

            let pack = workflows_to_yaml(&workflows, true);
            assert_eq!(parse_workflows(&pack, "fallback").unwrap(), workflows);

            let json = serde_json::to_string_pretty(&serde_json::json!({
                "workflows": workflows
            }))
            .unwrap();
            assert_eq!(parse_workflows(&json, "fallback").unwrap(), workflows);
        }
    }

    #[test]
    fn parser_never_panics_on_arbitrary_or_mutated_input() {
        let seed = workflow().to_yaml();
        let alphabet: Vec<char> = "abcXYZ09 '\"\\#:-,[]{}!@$%^&*()_+=/?\n\r\té中✓\0"
            .chars()
            .collect();
        let mut rng = TestRng::new(0x158_F022);
        for iteration in 0..800 {
            let input = if iteration % 3 == 0 {
                rng.string(&alphabet, 120)
            } else {
                let mut chars: Vec<char> = seed.chars().collect();
                for _ in 0..1 + rng.below(8) {
                    match rng.below(4) {
                        0 if !chars.is_empty() => {
                            chars.remove(rng.below(chars.len()));
                        }
                        1 => {
                            let index = rng.below(chars.len() + 1);
                            let ch = *rng.pick(&alphabet);
                            chars.insert(index, ch);
                        }
                        2 if !chars.is_empty() => {
                            let index = rng.below(chars.len());
                            chars[index] = *rng.pick(&alphabet);
                        }
                        _ => chars.push(*rng.pick(&alphabet)),
                    }
                }
                chars.into_iter().collect()
            };

            let parsed = std::panic::catch_unwind(|| parse_workflows(&input, "fallback"));
            assert!(parsed.is_ok(), "parser panicked for {input:?}");
            let helpers = std::panic::catch_unwind(|| {
                let _ = strip_comment(&input);
                let _ = split_key(&input);
                let _ = parse_scalar(&input);
            });
            assert!(helpers.is_ok(), "helper panicked for {input:?}");
        }
    }

    #[test]
    fn malformed_yaml_quotes_flow_and_limits_are_rejected() {
        for (content, needle) in [
            (
                "name: \"unterminated\nsteps:\n  - cmd: ls\n",
                "unterminated double-quoted",
            ),
            (
                "name: 'unterminated\nsteps:\n  - cmd: ls\n",
                "unterminated single-quoted",
            ),
            (
                "description: 'bad' trailing\n",
                "unexpected text after single-quoted",
            ),
            ("name: \"bad\\q\"\n", "invalid double-quoted"),
            ("name: x\nsteps: [\"a\",\n", "unterminated flow sequence"),
            ("name: x\nsteps: [a,,b]\n", "empty item in flow collection"),
            ("name: x\nsteps: [a}]\n", "mismatched closing bracket"),
            ("name: x\nsteps: {cmd: ls, bad}\n", "expected key: value"),
            (
                "name: x\nsteps: [\"unterminated]\n",
                "unterminated quoted string",
            ),
            (
                "name: x\nsteps: [a, [b]\n",
                "unterminated nested flow collection",
            ),
        ] {
            let error = parse_workflows(content, "fallback").unwrap_err();
            assert!(error.contains(needle), "{content:?} -> {error}");
        }

        let oversized = format!(
            "name: big\nsteps:\n  - cmd: {}\n",
            "x".repeat(MAX_WORKFLOW_BYTES)
        );
        let error = parse_workflows(&oversized, "fallback").unwrap_err();
        assert!(error.contains("too large"), "{error}");

        let too_many_lines = format!(
            "name: x\nsteps:\n  - cmd: ls\n{}",
            "#\n".repeat(MAX_WORKFLOW_LINES)
        );
        let error = parse_workflows(&too_many_lines, "fallback").unwrap_err();
        assert!(error.contains("lines"), "{error}");

        let mut deep_block = String::new();
        for depth in 0..=MAX_YAML_DEPTH + 1 {
            deep_block.push_str(&"  ".repeat(depth));
            deep_block.push_str(&format!("key{depth}:\n"));
        }
        let error = parse_workflows(&deep_block, "fallback").unwrap_err();
        assert!(error.contains("nesting"), "{error}");

        let deep_flow = format!(
            "{}{}",
            "[".repeat(MAX_YAML_DEPTH + 2),
            "]".repeat(MAX_YAML_DEPTH + 2)
        );
        let error = parse_scalar(&deep_flow).unwrap_err();
        assert!(error.contains("nesting"), "{error}");
    }

    #[test]
    fn yaml_bom_apostrophes_and_partial_documents_are_handled() {
        let yaml = "\
\u{feff}---
name: apostrophe
description: it's fine # trailing comment
steps:
  - cmd: echo it's fine # comment
...
";
        let workflow = parse_workflows(yaml, "fallback").unwrap().remove(0);
        assert_eq!(workflow.name, "apostrophe");
        assert_eq!(workflow.description, "it's fine");
        assert_eq!(workflow.steps[0].cmd, "echo it's fine");
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn arbitrary_text() -> impl Strategy<Value = String> {
        prop_oneof![
            4 => any::<String>(),
            1 => prop::collection::vec(any::<char>(), 1024..=2048)
                .prop_map(|chars| chars.into_iter().collect::<String>()),
        ]
    }

    fn line_text() -> impl Strategy<Value = String> {
        arbitrary_text().prop_map(|text| text.replace(['\n', '\r'], " "))
    }

    fn trimmed_line() -> impl Strategy<Value = String> {
        line_text().prop_filter("non-empty trimmed line", |text| {
            !text.trim().is_empty() && text.trim() == text
        })
    }

    fn valid_name() -> impl Strategy<Value = String> {
        "[a-z][a-z0-9]{0,15}".prop_filter("not a credential-like name", |name| {
            !crate::persistence::contains_secret(name)
        })
    }

    fn valid_workflow() -> impl Strategy<Value = Workflow> {
        (
            valid_name(),
            line_text(),
            prop::collection::vec((valid_name(), line_text(), line_text()), 0..=3).prop_map(
                |params| {
                    let mut seen = BTreeSet::new();
                    params
                        .into_iter()
                        .filter(|(name, _, _)| seen.insert(name.clone()))
                        .map(|(name, description, default)| WorkflowParam {
                            name,
                            description,
                            default,
                        })
                        .collect::<Vec<_>>()
                },
            ),
            prop::collection::vec(
                (
                    line_text().prop_filter("cmd must not be blank", |cmd| !cmd.trim().is_empty()),
                    trimmed_line(),
                    any::<bool>(),
                ),
                1..=4,
            ),
        )
            .prop_map(|(name, description, params, steps)| Workflow {
                name,
                description,
                params,
                steps: steps
                    .into_iter()
                    .map(|(cmd, cwd, confirm)| WorkflowStep { cmd, cwd, confirm })
                    .collect(),
            })
    }

    fn param_map() -> impl Strategy<Value = BTreeMap<String, String>> {
        prop::collection::vec(("[A-Za-z0-9_]{1,12}", arbitrary_text()), 0..=4)
            .prop_map(|pairs| pairs.into_iter().collect())
    }

    proptest! {
        #[test]
        fn yaml_roundtrip_is_lossless_for_valid_workflows(workflow in valid_workflow()) {
            prop_assert_eq!(workflow.validate(), Ok(()));
            let yaml = workflow.to_yaml();
            let parsed = parse_workflows(&yaml, "fallback")
                .map_err(TestCaseError::fail)?;
            prop_assert_eq!(parsed, vec![workflow]);
        }

        #[test]
        fn yaml_pack_roundtrip_is_lossless(
            workflows in prop::collection::vec(valid_workflow(), 1..=3)
        ) {
            let text = workflows_to_yaml(&workflows, true);
            let parsed = parse_workflows(&text, "fallback")
                .map_err(TestCaseError::fail)?;
            prop_assert_eq!(parsed, workflows);
        }

        #[test]
        fn parse_workflows_accepts_or_rejects_arbitrary_input(content in arbitrary_text()) {
            match parse_workflows(&content, "fallback") {
                Ok(workflows) => {
                    for workflow in &workflows {
                        prop_assert_eq!(workflow.validate(), Ok(()));
                    }
                }
                Err(error) => prop_assert!(!error.is_empty()),
            }
        }

        #[test]
        fn render_never_panics_and_stays_bounded(
            text in arbitrary_text(),
            values in param_map(),
        ) {
            let rendered = render(&text, &values);
            let occurrences = text.matches("{{").count();
            let max_value = values.values().map(String::len).max().unwrap_or(0);
            prop_assert!(rendered.len() <= text.len() + occurrences * max_value);
            prop_assert_eq!(render(&text, &BTreeMap::new()), text);
        }

        #[test]
        fn render_replaces_known_placeholders_without_reexpanding(
            name in "[A-Za-z0-9_]{1,16}",
            value in arbitrary_text(),
        ) {
            let mut values = BTreeMap::new();
            values.insert(name.clone(), value.clone());
            let placeholder = format!("{{{{{name}}}}}");
            let text = format!("before {placeholder} after");
            prop_assert_eq!(
                render(&text, &values),
                format!("before {value} after")
            );
            prop_assert_eq!(render(&placeholder, &BTreeMap::new()), placeholder);
        }

        #[test]
        fn parse_param_values_roundtrips_arbitrary_strings(value in arbitrary_text()) {
            let workflow = Workflow {
                name: "wf".to_owned(),
                description: String::new(),
                params: vec![WorkflowParam {
                    name: "value".to_owned(),
                    ..WorkflowParam::default()
                }],
                steps: vec![WorkflowStep {
                    cmd: "echo {{value}}".to_owned(),
                    ..WorkflowStep::default()
                }],
            };
            let json = serde_json::to_string(&serde_json::json!({ "value": value }))
                .map_err(|err| TestCaseError::fail(err.to_string()))?;
            let parsed = parse_param_values(&json, &workflow)
                .map_err(TestCaseError::fail)?;
            prop_assert_eq!(parsed.get("value"), Some(&value));
        }

        #[test]
        fn parse_param_values_never_panics_on_malformed_text(text in arbitrary_text()) {
            let workflow = Workflow {
                name: "wf".to_owned(),
                description: String::new(),
                params: Vec::new(),
                steps: vec![WorkflowStep {
                    cmd: "echo".to_owned(),
                    ..WorkflowStep::default()
                }],
            };
            match parse_param_values(&text, &workflow) {
                Ok(values) => {
                    prop_assert_eq!(&values, &parse_param_values(&text, &workflow)
                        .map_err(TestCaseError::fail)?);
                }
                Err(error) => prop_assert!(!error.is_empty()),
            }
        }
    }
}
