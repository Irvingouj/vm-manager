//! `vibe new <name> [--template vite] [--directory <directory>] [--json]` (blackbox/
//! CONTRACT.md, "Creating a project").
//!
//! The name is checked on the command line, as the API checks an
//! Application's. The directory (`--directory`, or `./<name>`) must be
//! missing (it is made, with its parents) or an empty folder; anything else
//! is refused before anything is written. Then each file of the template
//! ([`template`]) is made, in the order of their paths, with the folders it
//! needs; a file that is there already is not overwritten. It needs no
//! installation, no sign-in and no other program.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use super::argument::{NOT_AN_APPLICATION_NAME, Rejected};
use super::template;
use super::theirs::Theirs;
use super::{Done, Ending, Exit, Output, file_problem, file_problem_said};
use crate::registry::{ApplicationName, NameProblem};

/// `vibe new`.
#[derive(clap::Args)]
pub struct NewArgs {
    /// The Application's name: a lower-case DNS label (letters, digits and
    /// hyphens), which becomes its address.
    #[arg(value_parser = application_name)]
    pub name: String,
    /// Where to make the project: a missing or empty folder. Without it,
    /// ./<name>.
    #[arg(long)]
    pub directory: Option<PathBuf>,
    /// Build browser TypeScript with Vite instead of using the default page.
    #[arg(long, value_enum)]
    template: Option<template::Starter>,
    #[command(flatten)]
    pub output: Output,
}

/// What `vibe new --json` prints.
#[derive(serde::Serialize)]
struct NewOutput<'a> {
    files: &'a [&'a str],
    name: &'a str,
    next: &'a [&'a str],
    project: &'a str,
}

fn application_name(text: &str) -> Result<String, Rejected> {
    match ApplicationName::new(text) {
        Ok(name) => Ok(name.into_string()),
        Err(NameProblem::Invalid) => Err(Rejected::Fixed(NOT_AN_APPLICATION_NAME)),
        Err(NameProblem::Reserved) => Err(Rejected::ReservedApplicationName),
    }
}

pub(super) fn new(args: &NewArgs) -> Result<Done, Ending> {
    let dir: &Path = args
        .directory
        .as_deref()
        .unwrap_or_else(|| Path::new(&args.name));
    let shown = dir.display().to_string();
    prepare(dir, &shown)?;
    let files = template::files(&args.name, args.template);
    let next: &[&str] = match args.template {
        None => &["npm install", "vibe check"],
        Some(template::Starter::Vite) => &["npm ci", "npm test", "npm run build", "vibe check"],
    };
    for file in &files {
        write_new(&dir.join(&file.path), &file.bytes)
            .map_err(|problem| file_problem_said(&file.path, &problem, "vibe new"))?;
    }
    let project = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let project = project.to_string_lossy();
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();

    let mut text = format!(
        "Made the project {} in {}:\n",
        args.name,
        Theirs::from(project.as_ref())
    );
    for path in &paths {
        text.push_str(&format!("  {path}\n"));
    }
    text.push_str("AGENTS.md says how to work in it; manifest.ts names the Application.\nNext, in the project's folder, run:\n");
    for command in next {
        text.push_str(&format!("  {command}\n"));
    }
    Ok(Done::of(
        &NewOutput {
            files: &paths,
            name: &args.name,
            next,
            project: &project,
        },
        text,
    )?)
}

/// That `dir` is an empty folder, made (with its parents) if it is not
/// there.
fn prepare(dir: &Path, shown: &str) -> Result<(), Ending> {
    let shown = Theirs::from(shown);
    match fs::metadata(dir) {
        Ok(meta) if !meta.is_dir() => Err(Ending::new(
            Exit::Failed,
            "not-a-directory",
            format!(
                "{shown} is there and is not a folder: give another with --directory; nothing was written"
            ),
        )),
        Ok(_) => {
            let mut entries = fs::read_dir(dir).map_err(|error| {
                file_problem(&shown.to_string(), "cannot be read", &error, "vibe new")
            })?;
            if entries.next().is_some() {
                Err(Ending::new(
                    Exit::Failed,
                    "directory-not-empty",
                    format!(
                        "{shown} is not empty: give a missing or empty folder with --directory; nothing was written"
                    ),
                ))
            } else {
                Ok(())
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            fs::create_dir_all(dir).map_err(|error| {
                file_problem(&shown.to_string(), "cannot be made", &error, "vibe new")
            })
        }
        Err(error) => Err(file_problem(
            &shown.to_string(),
            "cannot be read",
            &error,
            "vibe new",
        )),
    }
}

/// Makes the file at `path` with `bytes`, and the folders it is in; never
/// over a file that is there.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), NotWritten> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).map_err(NotWritten::FolderNotMade)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(NotWritten::Failed)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(NotWritten::Failed)
}

/// Why a file of the new project was not written, with the system's reason.
#[derive(Debug, thiserror::Error)]
enum NotWritten {
    #[error("cannot be written (its folder cannot be made) ({0})")]
    FolderNotMade(std::io::Error),
    #[error("cannot be written ({0})")]
    Failed(std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::{NotWritten, application_name};

    #[test]
    fn a_file_not_written_says_what_the_ending_said() {
        let error = || std::io::Error::other("why");
        assert_eq!(
            NotWritten::FolderNotMade(error()).to_string(),
            "cannot be written (its folder cannot be made) (why)"
        );
        assert_eq!(
            NotWritten::Failed(error()).to_string(),
            "cannot be written (why)"
        );
    }

    #[test]
    fn a_name_is_refused_in_the_words_it_had() {
        assert_eq!(
            application_name("-x").map_err(|e| e.to_string()),
            Err("not an Application's name: 1 to 63 lower-case letters, digits and hyphens, not starting or ending with a hyphen, and not beginning with xn--".to_owned())
        );
        let reserved = application_name("api").map_err(|e| e.to_string());
        assert_eq!(
            reserved,
            Err(format!(
                "that name is one of the platform's own ({}): choose another",
                crate::origin::reserved_names_text()
            ))
        );
    }
}
