//! The only executable paths are leaves of the Builder's clap tree.

use clap::{Command, FromArgMatches, Subcommand};
use serde::{Deserialize, Serialize};

use super::super::ToolCommand;
use super::process::{Mode, Work};
use super::wire::{Call, Fault, Output};

pub(super) struct Commands {
    parser: Command,
    tools: Vec<Tool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tool {
    #[serde(skip)]
    path: Vec<String>,
    name: String,
    description: String,
    input_schema: Schema,
}

#[derive(Serialize, Deserialize)]
struct Schema {
    #[serde(rename = "type")]
    shape: Shape,
    #[serde(rename = "additionalProperties")]
    additional_properties: bool,
    properties: Properties,
}

#[derive(Serialize, Deserialize)]
struct Properties {
    args: Array,
}

#[derive(Serialize, Deserialize)]
struct Array {
    #[serde(rename = "type")]
    shape: Shape,
    items: Items,
}

#[derive(Serialize, Deserialize)]
struct Items {
    #[serde(rename = "type")]
    shape: Shape,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Shape {
    Object,
    Array,
    String,
}

impl Commands {
    pub(super) fn new() -> Self {
        let mut parser =
            ToolCommand::augment_subcommands(Command::new("vibe").disable_help_subcommand(true));
        parser.build();
        let mut tools = Vec::new();
        for command in parser.get_subcommands_mut() {
            if command.get_name() != "admin" {
                collect(command, &mut Vec::new(), &mut tools);
            }
        }
        Self { parser, tools }
    }

    pub(super) fn list(&self) -> &[Tool] {
        &self.tools
    }

    pub(super) async fn call(&self, call: Call, work: &mut Work) -> Result<Output, Fault> {
        let tool = self
            .tools
            .iter()
            .find(|tool| tool.name == call.name)
            .ok_or(Fault::Params)?;
        let args = call.arguments.0.args;
        if args.len() > 4096 {
            return Ok(Output::usage("Give at most 4096 arguments."));
        }
        // Insert the flag before any positional delimiter. Parse exactly
        // the argv that will be passed to the executable, without a shell.
        let argv = tool
            .path
            .iter()
            .map(String::as_str)
            .chain(["--json"])
            .chain(args.iter().map(String::as_str));
        let command = self
            .parser
            .clone()
            .try_get_matches_from(["vibe"].into_iter().chain(argv.clone()))
            .and_then(|mut matches| ToolCommand::from_arg_matches_mut(&mut matches));
        let mode = match command {
            Err(_) | Ok(ToolCommand::Admin(_)) => {
                return Ok(Output::usage(
                    "Check args against the listed command. Omit the command path and --json.",
                ));
            }
            Ok(ToolCommand::Logs(options)) if options.follow => {
                return Ok(Output::usage("Ask for a snapshot without --follow."));
            }
            Ok(ToolCommand::Request(options)) if options.data_file.is_some() => {
                return Ok(Output::usage("Use inline --data instead of --data-file."));
            }
            Ok(ToolCommand::SignIn(options)) if options.no_browser => {
                return Ok(Output::usage(
                    "Run vibe sign-in --no-browser in a terminal to see the address and check code.",
                ));
            }
            Ok(ToolCommand::Dev(_)) => Mode::Dev,
            Ok(ToolCommand::Request(_) | ToolCommand::Local(_)) => Mode::Local,
            Ok(ToolCommand::SignIn(_)) => Mode::SignIn,
            Ok(_) => Mode::Once,
        };
        Ok(work.run(argv, mode).await)
    }
}

words! {
    /// Only the tools that need extra guidance beyond their command help.
    Guidance {
        Logs => "vibe_logs",
        Request => "vibe_request",
        Dev => "vibe_dev",
        Generate => "vibe_generate",
        Deploy => "vibe_deploy",
        Push => "vibe_push",
        SignIn => "vibe_sign_in",
    }
}

const SOURCE_APPROVAL: &str = "Use vibe_source_target to show the installation, User, Application, commit and hosted Git repository. Ask the Builder before each upload of the whole reachable history, including deleted files and other projects. Contributors can read hosted source; built-in Git is the only destination, and employees' own Git remotes are outside the platform. Only after approval pass both --allow-source-upload and --confirm-source with the returned confirmation. A create- confirmation is for creation only.";

fn collect(command: &mut Command, path: &mut Vec<String>, tools: &mut Vec<Tool>) {
    if command.is_hide_set() || command.get_name() == "help" {
        return;
    }
    path.push(command.get_name().to_owned());
    if command.has_subcommands() {
        for child in command.get_subcommands_mut() {
            collect(child, path, tools);
        }
    } else {
        let name = format!("vibe_{}", path.join("_").replace('-', "_"));
        let operation = Guidance::of(&name);
        let upload = match operation {
            Some(Guidance::Deploy | Guidance::Push) => SOURCE_APPROVAL,
            _ => "",
        };
        let guidance = match operation {
            Some(Guidance::Logs) => "Snapshot only. Omit --follow.",
            Some(Guidance::Request) => "Use inline --data. Files are unavailable.",
            Some(Guidance::Dev) => {
                "Start one local run until disconnect. Returns the listening event."
            }
            Some(Guidance::Deploy) => {
                "Show the Builder exactly what would be lost and get separate explicit consent for this operation before passing --allow-data-loss."
            }
            Some(Guidance::Push) => {
                "Use --application with vibe_source_target to preview a plain Git repository."
            }
            Some(Guidance::Generate) => {
                "Show the Builder exactly what would be lost and get explicit consent for this operation before passing --allow-data-loss."
            }
            Some(Guidance::SignIn) => {
                "Use a browser on this machine. For manual sign-in run the command in a terminal first."
            }
            None => "",
        };
        let help = command.render_long_help();
        tools.push(Tool {
            path: path.clone(),
            name,
            description: format!("{help}\nPass only the arguments after `vibe {}` in args, one string per argument. Omit --json. {guidance} {upload}", path.join(" ")),
            input_schema: Schema {
                shape: Shape::Object,
                additional_properties: false,
                properties: Properties {
                    args: Array { shape: Shape::Array, items: Items { shape: Shape::String } },
                },
            },
        });
    }
    path.pop();
}
