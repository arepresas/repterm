//! Consolidated command-line parsing for the binary.
//!
//! Behavior intentionally preserves the previous separate scanners while adding
//! `--` handling to workspace parsing:
//! - `--help`/`-h` and `--version`/`-V` are recognized before GUI setup, and
//!   help takes precedence when both appear.
//! - A token after `--workspace` is always consumed as the workspace value,
//!   even when it looks like a flag (so `--workspace --help` launches).
//! - The first `--workspace` occurrence wins; empty, flag-like or otherwise
//!   invalid workspace names are ignored.
//! - `--` ends option scanning for every option, including `--workspace`.
//! - Unknown top-level flags and positionals are ignored so platform launchers
//!   may add their own arguments.
//! - `workflow` is only recognized as the first argument and is parsed into a
//!   headless command before GUI initialization.
//! - Malformed workflow invocations report a message (and usage where noted)
//!   and exit with status 2.

use crate::persistence::valid_workspace_name;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    Help,
    Version,
    Launch { workspace: Option<String> },
    Workflow(WorkflowCommand),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowCommand {
    Help,
    Import { path: String },
    Export { path: String, name: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliError {
    /// `repterm workflow` with no subcommand; prints workflow usage.
    MissingWorkflowCommand,
    /// `repterm workflow <unknown>`; reports the command and prints usage.
    UnknownWorkflowCommand(String),
    MissingImportPath,
    MissingExportPath,
    MissingExportName,
    UnexpectedArgument(String),
}

impl CliError {
    /// Human-readable error line, or `None` when usage alone is enough.
    pub fn message(&self) -> Option<String> {
        match self {
            Self::MissingWorkflowCommand => None,
            Self::UnknownWorkflowCommand(command) => {
                Some(format!("unknown workflow command: {command}"))
            }
            Self::MissingImportPath => Some("repterm workflow import requires a file".to_owned()),
            Self::MissingExportPath => Some("repterm workflow export requires a file".to_owned()),
            Self::MissingExportName => Some("--name requires a workflow name".to_owned()),
            Self::UnexpectedArgument(argument) => Some(format!("unexpected argument: {argument}")),
        }
    }

    pub fn shows_workflow_usage(&self) -> bool {
        matches!(
            self,
            Self::MissingWorkflowCommand | Self::UnknownWorkflowCommand(_)
        )
    }
}

pub fn parse<I, S>(args: I) -> Result<CliCommand, CliError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_owned())
        .collect();
    if args.first().map(String::as_str) == Some("workflow") {
        return parse_workflow(&args[1..]).map(CliCommand::Workflow);
    }
    Ok(parse_main(&args))
}

fn parse_main(args: &[String]) -> CliCommand {
    let mut workspace = None;
    let mut workspace_seen = false;
    let mut help = false;
    let mut version = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let arg = arg.as_str();
        if arg == "--" {
            break;
        }
        if arg == "--workspace" {
            let value = args.next().map(String::as_str);
            if !workspace_seen {
                workspace_seen = true;
                workspace = value.and_then(valid_workspace_name);
            }
        } else if let Some(value) = arg.strip_prefix("--workspace=") {
            if !workspace_seen {
                workspace_seen = true;
                workspace = valid_workspace_name(value);
            }
        } else if arg == "--help" || arg == "-h" {
            help = true;
        } else if arg == "--version" || arg == "-V" {
            version = true;
        }
    }
    if help {
        CliCommand::Help
    } else if version {
        CliCommand::Version
    } else {
        CliCommand::Launch { workspace }
    }
}

fn parse_workflow(args: &[String]) -> Result<WorkflowCommand, CliError> {
    let Some(command) = args.first() else {
        return Err(CliError::MissingWorkflowCommand);
    };
    match command.as_str() {
        "help" | "--help" | "-h" => Ok(WorkflowCommand::Help),
        "import" => {
            let Some(path) = args.get(1) else {
                return Err(CliError::MissingImportPath);
            };
            Ok(WorkflowCommand::Import { path: path.clone() })
        }
        "export" => parse_export(&args[1..]),
        other => Err(CliError::UnknownWorkflowCommand(other.to_owned())),
    }
}

fn parse_export(args: &[String]) -> Result<WorkflowCommand, CliError> {
    let mut path = None;
    let mut name = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--name" {
            index += 1;
            let Some(value) = args.get(index) else {
                return Err(CliError::MissingExportName);
            };
            name = Some(value.clone());
        } else if let Some(value) = arg.strip_prefix("--name=") {
            name = Some(value.to_owned());
        } else if arg == "--help" || arg == "-h" {
            return Ok(WorkflowCommand::Help);
        } else if path.is_none() {
            path = Some(arg.clone());
        } else if name.is_none() {
            name = Some(arg.clone());
        } else {
            return Err(CliError::UnexpectedArgument(arg.clone()));
        }
        index += 1;
    }
    let Some(path) = path else {
        return Err(CliError::MissingExportPath);
    };
    Ok(WorkflowCommand::Export { path, name })
}

#[cfg(test)]
mod tests {
    use super::{parse, CliCommand, CliError, WorkflowCommand};

    fn launch(workspace: Option<&str>) -> CliCommand {
        CliCommand::Launch {
            workspace: workspace.map(str::to_owned),
        }
    }

    #[test]
    fn help_flags_and_precedence() {
        let cases = [
            (vec!["--help"], CliCommand::Help),
            (vec!["-h"], CliCommand::Help),
            (vec!["--workspace=name", "--help"], CliCommand::Help),
            (vec!["--workspace", "name", "--help"], CliCommand::Help),
            (vec!["--help", "--version"], CliCommand::Help),
            (vec!["--version", "--help"], CliCommand::Help),
            (vec!["unknown", "--help"], CliCommand::Help),
            (vec!["--", "--help"], launch(None)),
        ];
        for (args, expected) in cases {
            assert_eq!(parse(args.iter().copied()), Ok(expected), "args: {args:?}");
        }
        assert_eq!(parse(["--workspace", "--help"]), Ok(launch(None)));
    }

    #[test]
    fn version_flags_and_precedence() {
        let cases = [
            (vec!["--version"], CliCommand::Version),
            (vec!["-V"], CliCommand::Version),
            (vec!["--workspace=name", "--version"], CliCommand::Version),
            (
                vec!["--workspace", "name", "--version"],
                CliCommand::Version,
            ),
            (vec!["--", "--version"], launch(None)),
        ];
        for (args, expected) in cases {
            assert_eq!(parse(args.iter().copied()), Ok(expected), "args: {args:?}");
        }
        assert_eq!(parse(["--workspace", "--version"]), Ok(launch(None)));
        assert_eq!(parse(["--workspace=--version"]), Ok(launch(None)));
    }

    #[test]
    fn workspace_values_and_invalid_forms() {
        let cases = [
            (vec!["--workspace", "backend"], launch(Some("backend"))),
            (vec!["--workspace=frontend"], launch(Some("frontend"))),
            (
                vec!["ignored", "--workspace", " backend "],
                launch(Some("backend")),
            ),
            (
                vec!["--workspace", "one", "--workspace", "two"],
                launch(Some("one")),
            ),
            (
                vec!["--workspace=one", "--workspace=two"],
                launch(Some("one")),
            ),
            (vec!["--workspace=sk-test", "--workspace=ok"], launch(None)),
            (vec!["--workspace", "--help"], launch(None)),
            (vec!["--workspace="], launch(None)),
            (vec!["--workspace"], launch(None)),
            (vec![], launch(None)),
            (vec!["--", "--workspace", "backend"], launch(None)),
            (
                vec!["--workspace", "backend", "--", "--workspace", "other"],
                launch(Some("backend")),
            ),
        ];
        for (args, expected) in cases {
            assert_eq!(parse(args.iter().copied()), Ok(expected), "args: {args:?}");
        }
    }

    #[test]
    fn unknown_and_positional_arguments_are_ignored() {
        let cases = [
            (vec!["--unknown"], launch(None)),
            (vec!["positional"], launch(None)),
            (vec!["--unknown", "--workspace", "dev"], launch(Some("dev"))),
            (vec!["--workspace", "dev", "--unknown"], launch(Some("dev"))),
            (vec!["--workspace", "-x"], launch(None)),
            (
                vec!["--workspace", "dev", "workflow", "import", "x"],
                launch(Some("dev")),
            ),
        ];
        for (args, expected) in cases {
            assert_eq!(parse(args.iter().copied()), Ok(expected), "args: {args:?}");
        }
    }

    #[test]
    fn workflow_subcommands() {
        let cases: Vec<(Vec<&str>, Result<CliCommand, CliError>)> = vec![
            (vec!["workflow"], Err(CliError::MissingWorkflowCommand)),
            (
                vec!["workflow", "help"],
                Ok(CliCommand::Workflow(WorkflowCommand::Help)),
            ),
            (
                vec!["workflow", "--help"],
                Ok(CliCommand::Workflow(WorkflowCommand::Help)),
            ),
            (
                vec!["workflow", "-h"],
                Ok(CliCommand::Workflow(WorkflowCommand::Help)),
            ),
            (
                vec!["workflow", "import", "in.yaml"],
                Ok(CliCommand::Workflow(WorkflowCommand::Import {
                    path: "in.yaml".to_owned(),
                })),
            ),
            (
                vec!["workflow", "import", "in.yaml", "extra"],
                Ok(CliCommand::Workflow(WorkflowCommand::Import {
                    path: "in.yaml".to_owned(),
                })),
            ),
            (
                vec!["workflow", "import", "--help"],
                Ok(CliCommand::Workflow(WorkflowCommand::Import {
                    path: "--help".to_owned(),
                })),
            ),
            (vec!["workflow", "import"], Err(CliError::MissingImportPath)),
            (
                vec!["workflow", "export", "out.yaml"],
                Ok(CliCommand::Workflow(WorkflowCommand::Export {
                    path: "out.yaml".to_owned(),
                    name: None,
                })),
            ),
            (
                vec!["workflow", "export", "out.yaml", "fix-ci"],
                Ok(CliCommand::Workflow(WorkflowCommand::Export {
                    path: "out.yaml".to_owned(),
                    name: Some("fix-ci".to_owned()),
                })),
            ),
            (
                vec!["workflow", "export", "out.yaml", "--name", "fix-ci"],
                Ok(CliCommand::Workflow(WorkflowCommand::Export {
                    path: "out.yaml".to_owned(),
                    name: Some("fix-ci".to_owned()),
                })),
            ),
            (
                vec!["workflow", "export", "out.yaml", "--name=fix-ci"],
                Ok(CliCommand::Workflow(WorkflowCommand::Export {
                    path: "out.yaml".to_owned(),
                    name: Some("fix-ci".to_owned()),
                })),
            ),
            (
                vec!["workflow", "export", "--name", "fix-ci", "out.yaml"],
                Ok(CliCommand::Workflow(WorkflowCommand::Export {
                    path: "out.yaml".to_owned(),
                    name: Some("fix-ci".to_owned()),
                })),
            ),
            (
                vec!["workflow", "export", "--name"],
                Err(CliError::MissingExportName),
            ),
            (vec!["workflow", "export"], Err(CliError::MissingExportPath)),
            (
                vec!["workflow", "export", "out.yaml", "fix-ci", "extra"],
                Err(CliError::UnexpectedArgument("extra".to_owned())),
            ),
            (
                vec!["workflow", "export", "out.yaml", "--help"],
                Ok(CliCommand::Workflow(WorkflowCommand::Help)),
            ),
            (
                vec!["workflow", "bogus"],
                Err(CliError::UnknownWorkflowCommand("bogus".to_owned())),
            ),
        ];
        for (args, expected) in cases {
            let expected = expected.clone();
            assert_eq!(parse(&args), expected, "args: {args:?}");
        }
    }
}
