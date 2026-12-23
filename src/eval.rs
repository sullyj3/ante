//! Finds and runs evals, written `> expr`, for `ante --eval`.
//!
//! Each `> expr` is desugared into a function printing `expr` (see `src/parser/get_item.rs`)
//! which is given an entry point when it is type checked, just as `main` is. So each can be compiled
//! to its own binary by selecting it in place of `main`. Running each in its own process means one
//! which panics or never finishes doesn't affect the others.
use std::{
    io::Read,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use crate::{
    diagnostics::Location,
    incremental::{Db, Parse},
    name_resolution::namespace::SourceFileId,
    parser::{
        cst::{Comptime, TopLevelItemKind},
        ids::TopLevelName,
    },
};

/// How long an eval may run for before it is stopped
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Any output of an eval past this many bytes is discarded
const MAX_OUTPUT: u64 = 1024 * 1024;

/// How often to check whether an eval finished
const POLL_INTERVAL: Duration = Duration::from_millis(2);

/// An eval in the source program
pub struct EvalItem {
    /// The name to select as the entry point of the program to run this
    pub name: TopLevelName,

    /// The location of the eval's `>`, excluding its expression
    pub location: Location,
}

/// What happened when running an eval
pub struct EvalOutput {
    /// Everything written to stdout and stderr
    pub output: String,

    /// The exit status, or None if this was stopped after [TIMEOUT]
    pub status: Option<ExitStatus>,
}

/// Each eval in the given file, in source order
pub fn evals_in_file(compiler: &Db, file: SourceFileId) -> Vec<EvalItem> {
    let parse = Parse(file).get(compiler);
    let evals = parse.cst.top_level_items.iter().filter_map(|item| match &item.kind {
        TopLevelItemKind::Comptime(Comptime::Eval(eval)) => {
            let location = parse.top_level_data[&item.id].name_locations[eval.name].clone();
            Some(EvalItem { name: TopLevelName::new(item.id, eval.name), location })
        },
        _ => None,
    });
    evals.collect()
}

/// Run the binary an eval was compiled to, stopping it if it takes longer than `timeout`
pub fn run_eval(binary: &Path, timeout: Duration) -> std::io::Result<EvalOutput> {
    let (reader, writer) = std::io::pipe()?;
    let mut command = Command::new(binary);
    command.stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer);
    let mut child = command.spawn()?;
    // The command holds our copies of the writer, and reading only ends once each is closed
    drop(command);

    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        // The reader is dropped after this, so a program still writing past the limit is stopped
        reader.take(MAX_OUTPUT).read_to_end(&mut output).map(|_| output)
    });

    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() >= timeout {
            child.kill()?;
            child.wait()?;
            break None;
        }
        std::thread::sleep(POLL_INTERVAL);
    };

    let output = reader.join().expect("reading an eval's output panicked")?;
    Ok(EvalOutput { output: String::from_utf8_lossy(&output).into_owned(), status })
}
