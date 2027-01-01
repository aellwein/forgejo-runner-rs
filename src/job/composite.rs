// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The steps of a composite action, run as a level of their own: with their own `steps` and
//! `inputs`, and status functions that ask about them alone.

use std::{mem, time::Duration};

use tokio::time::Instant;

use crate::{
    job::{
        state::{Action, Phase, State},
        steps::{Level, Node, Run, nodes},
    },
    report::{Outcome, Reporter},
    workflow::Env,
};

/// The steps of the composite `action` of `node`.
fn inner<'a>(node: &Node<'_>, action: &Action<'a>) -> Vec<Node<'a>> {
    let prefix = format!("{}-", node.id);
    nodes(&prefix, &action.composite.steps, &action.used.steps)
}

impl Run<'_> {
    /// Runs the steps of a composite action. Returns what it came to and its outputs.
    pub(super) async fn composite(
        &mut self,
        node: &Node<'_>,
        action: Action<'_>,
        (env, timeout): (Env, Option<Duration>),
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) -> (Outcome, Env) {
        let outer = mem::replace(&mut self.outcome, Outcome::Success);
        let limit = self.limit;
        if let Some(timeout) = timeout {
            let own = Instant::now() + timeout;
            self.limit = Some(limit.map_or(own, |limit| limit.min(own)));
        }

        let level = self.levels.remove(&node.id).unwrap_or_default();
        let mut within = state.enter(env, &action.inputs, action.used, level.steps);
        for step in inner(node, &action) {
            let Some(prepared) = self
                .prepare(&step, Phase::Main, &mut within)
                .await
                .transpose()
            else {
                self.skip(&step, &mut within);
                continue;
            };
            // A box, as composite actions use each other.
            let (outcome, outputs) =
                Box::pin(self.main(&step, prepared, &mut within, reporter)).await;
            self.finish(&step, outcome, &outputs, &mut within, reporter);
        }

        let mut outputs = Env::new();
        let scope = within.after_the_steps();
        for (name, value) in &action.composite.outputs {
            match scope.interpolate(value) {
                Ok(value) => {
                    outputs.insert(name.clone(), value);
                }
                Err(error) => {
                    reporter.log(format!("Cannot set the output {name:?}: {error}."));
                    self.outcome = Outcome::Failure;
                }
            }
        }

        let outcome = mem::replace(&mut self.outcome, outer);
        self.limit = limit;
        let steps = state.leave(within);
        let inputs = action.inputs;
        self.levels.insert(node.id.clone(), Level { inputs, steps });
        (outcome, outputs)
    }

    /// Runs what the actions of the steps of a composite action run before or after the steps of
    /// the job.
    pub(super) async fn composite_around(
        &mut self,
        node: &Node<'_>,
        phase: Phase,
        action: Action<'_>,
        env: Env,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) {
        // After the steps, the inputs are those that the steps saw.
        let level = self.levels.remove(&node.id).unwrap_or_else(|| Level {
            inputs: action.inputs.clone(),
            ..Level::default()
        });
        let mut within = state.enter(env, &level.inputs, action.used, level.steps);
        let before = self.outcome;
        let mut steps = inner(node, &action);
        if phase == Phase::Post {
            steps.reverse();
        }
        for step in steps {
            if phase == Phase::Pre {
                Box::pin(self.pre(&step, &mut within, reporter)).await;
            } else {
                Box::pin(self.post(&step, &mut within, reporter)).await;
            }
        }
        // `continue-on-error` of the step covers what its action runs.
        if self.outcome == Outcome::Failure
            && state.conclusion(node.step, self.outcome, reporter) == Outcome::Success
        {
            self.outcome = before;
        }
        let steps = state.leave(within);
        let inputs = level.inputs;
        self.levels.insert(node.id.clone(), Level { inputs, steps });
    }
}
