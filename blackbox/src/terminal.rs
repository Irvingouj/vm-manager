//! A program run with its standard input and standard error on a terminal
//! of the harness's own (a pseudo-terminal), for what the tool does only
//! when a person is at a terminal (CONTRACT.md, "A Grant is given to a
//! person, a Group or everyone: The tool": `vibe admin grant <resource>
//! --everyone --access write` asks for the Resource's name).
//!
//! The harness opens a pseudo-terminal, gives its terminal end to the
//! program as standard input and standard error (standard output stays a
//! pipe), writes what a person types into its own end before the program
//! reads it (a terminal keeps a line typed ahead), and reads everything the
//! program writes to the terminal (with the terminal's echo of what was
//! typed) until the program ends.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

use crate::program::{Finished, drain, wait_with_timeout};

/// What a person does at the terminal.
#[derive(Clone, Debug)]
pub enum Typed {
    /// Types this line and presses Enter.
    Line(String),
    /// Ends the input (Ctrl-D at the start of a line) without typing.
    End,
}

/// The terminal's end-of-file character (Ctrl-D), read at the start of a
/// line as the input's end.
const END_OF_INPUT: u8 = 0x04;

/// Runs `command` with its standard input and standard error on a new
/// terminal and its standard output a pipe, `typed` typed ahead, until it
/// exits, at most `timeout`. `stderr` of the answer is what the terminal
/// showed (the program's standard error and the echo of what was typed).
pub fn run_on_terminal(mut command: Command, typed: &Typed, timeout: Duration) -> Finished {
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)
        .unwrap_or_else(|e| panic!("the harness cannot open a terminal: {e}"));
    grantpt(&master).unwrap_or_else(|e| panic!("the harness cannot grant its terminal: {e}"));
    unlockpt(&master).unwrap_or_else(|e| panic!("the harness cannot unlock its terminal: {e}"));
    let name = ptsname(&master, Vec::new())
        .unwrap_or_else(|e| panic!("the harness cannot name its terminal: {e}"));
    let path = std::path::PathBuf::from(
        name.into_string()
            .unwrap_or_else(|e| panic!("the terminal's name is no text: {e}")),
    );
    let open_terminal = || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap_or_else(|e| panic!("the harness cannot open {}: {e}", path.display()))
    };
    let mut master = File::from(master);
    let input = open_terminal();
    let errors = open_terminal();
    match typed {
        Typed::Line(line) => {
            master
                .write_all(format!("{line}\n").as_bytes())
                .unwrap_or_else(|e| panic!("the harness cannot type on its terminal: {e}"));
        }
        Typed::End => {
            master
                .write_all(&[END_OF_INPUT])
                .unwrap_or_else(|e| panic!("the harness cannot end its terminal's input: {e}"));
        }
    }
    let mut child = command
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::from(errors))
        .spawn()
        .unwrap_or_else(|e| panic!("cannot start {command:?}: {e}"));
    // The command holds the copies of the terminal's end it was given and
    // dropped its own; the harness keeps none, so that reading its own end
    // ends when the program has ended.
    drop(command);
    let stdout = child.stdout.take().map(drain);
    let shown = drain(master);
    let watch = crate::memory_cap::Watch::start(child.id());
    let status = wait_with_timeout(&mut child, timeout);
    drop(watch);
    Finished {
        status,
        stdout: stdout
            .map(|r| r.join().unwrap_or_default())
            .unwrap_or_default(),
        stderr: shown.join().unwrap_or_default(),
    }
}
