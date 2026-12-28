//! Runs one task.

use prost_types::value::Kind;

use crate::{
    proto::runner::Task,
    report::{Outcome, Reporter},
};

/// Runs `task` and writes its log to `reporter`. Running steps is not implemented yet, so every
/// task fails.
///
/// The task holds secrets, so it must not be logged as a whole.
pub fn run(task: &Task, reporter: &mut Reporter<'_>) -> Outcome {
    let context = |name: &str| match task.context.as_ref()?.fields.get(name)?.kind.as_ref()? {
        Kind::StringValue(value) => Some(value.as_str()),
        _ => None,
    };
    reporter.log(format!(
        "forgejo-runner-rs {} received job {:?} of {}",
        env!("CARGO_PKG_VERSION"),
        context("job").unwrap_or("unknown"),
        context("repository").unwrap_or("an unknown repository"),
    ));
    reporter.log("Running steps is not implemented yet, so this job fails.");
    Outcome::Failure
}
