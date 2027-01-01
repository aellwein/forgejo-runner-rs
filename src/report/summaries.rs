// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The summaries of the steps, in Markdown, which the server shows beside the log.

use std::collections::BTreeMap;

use crate::proto::runner::StepSummary;

/// The most that the server takes of the summary of a step, which its phases share.
const LARGEST: usize = 1024 * 1024;

#[derive(Debug, Default)]
struct Summary {
    content: String,
    sent: bool,
}

#[derive(Debug, Default)]
pub(super) struct Summaries(BTreeMap<i64, Summary>);

impl Summaries {
    /// Adds to the summary of `step`. Returns whether all of it fitted.
    pub(super) fn add(&mut self, step: i64, text: &str) -> bool {
        let summary = self.0.entry(step).or_default();
        let mut end = text.len().min(LARGEST - summary.content.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        summary.content.push_str(&text[..end]);
        summary.sent &= end == 0;
        end == text.len()
    }

    /// Those that the server does not have as they are.
    pub(super) fn unsent(&self) -> Vec<StepSummary> {
        self.0
            .iter()
            .filter(|(_, summary)| !summary.sent)
            .map(|(&step_number, summary)| StepSummary {
                step_number,
                content: summary.content.clone(),
            })
            .collect()
    }

    /// The server has them.
    pub(super) fn sent(&mut self) {
        for summary in self.0.values_mut() {
            summary.sent = true;
        }
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_each_change_once_in_full() {
        let mut summaries = Summaries::default();
        assert!(summaries.add(1, "a"));
        assert_eq!(summaries.unsent().len(), 1);
        summaries.sent();
        assert_eq!(summaries.unsent(), []);
        assert!(summaries.add(1, "b"));
        assert_eq!(summaries.unsent()[0].content, "ab");
    }

    #[test]
    fn keeps_no_more_than_the_server_takes() {
        let mut summaries = Summaries::default();
        assert!(summaries.add(0, &"x".repeat(LARGEST - 1)));
        summaries.sent();
        assert!(!summaries.add(0, "é"), "half a character");
        assert_eq!(summaries.unsent(), []);
        assert!(!summaries.add(0, "yz"));
        assert_eq!(summaries.unsent()[0].content.len(), LARGEST);
    }
}
