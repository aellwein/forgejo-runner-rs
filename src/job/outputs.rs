// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The outputs that a job passes on to the jobs that need it.

use std::collections::BTreeMap;

use crate::{expression::Scope, report::Reporter, workflow::Job};

/// Evaluates the outputs of the job, leaving out any that would show a secret.
pub(super) fn set(job: &Job, scope: &Scope<'_>, reporter: &mut Reporter<'_>) {
    let mut outputs = BTreeMap::new();
    for (name, template) in &job.outputs {
        match scope.interpolate(template) {
            Ok(value) if reporter.finds_secret_in(&value) => {
                reporter.log(format!(
                    "The output {name:?} holds a secret, so it is not sent."
                ));
            }
            Ok(value) => {
                outputs.insert(name.clone(), value);
            }
            Err(error) => reporter.log(format!("Cannot set the output {name:?}: {error}.")),
        }
    }
    reporter.set_outputs(outputs);
}
