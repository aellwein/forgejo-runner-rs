// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Puts lines together from output that arrives in pieces. A carriage return ends a line too, so
//! that progress which is drawn over itself shows as it comes, and not only once it is done.

use std::mem;

/// Longer lines are split.
const LONGEST_LINE: usize = 64 * 1024;

/// Collects bytes and gives out whole lines.
#[derive(Debug, Default)]
pub(crate) struct Lines {
    unfinished: Vec<u8>,
    /// Whether a carriage return ended the last line, so that a line feed right after it does not
    /// end another one.
    returned: bool,
}

impl Lines {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &byte in bytes {
            let returned = mem::take(&mut self.returned);
            match byte {
                b'\n' if returned => {}
                b'\n' => lines.push(self.take()),
                b'\r' if !self.unfinished.is_empty() => {
                    lines.push(self.take());
                    self.returned = true;
                }
                b'\r' => {}
                _ => {
                    self.unfinished.push(byte);
                    if self.unfinished.len() >= LONGEST_LINE {
                        lines.push(self.take());
                    }
                }
            }
        }
        lines
    }

    fn take(&mut self) -> String {
        let line = String::from_utf8_lossy(&self.unfinished).into_owned();
        self.unfinished.clear();
        line
    }

    /// What was written after the last end of a line.
    pub(crate) fn rest(&mut self) -> Option<String> {
        (!self.unfinished.is_empty()).then(|| self.take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(pieces: &[&str]) -> Vec<String> {
        let mut lines = Lines::default();
        let mut all: Vec<String> = pieces
            .iter()
            .flat_map(|piece| lines.push(piece.as_bytes()))
            .collect();
        all.extend(lines.rest());
        all
    }

    #[test]
    fn ends_a_line_at_a_carriage_return_without_waiting() {
        let mut progress = Lines::default();
        assert_eq!(progress.push(b"10%\r"), ["10%"]);
        assert_eq!(progress.push(b"\r20%\r"), ["20%"]);
    }

    #[test]
    fn counts_a_carriage_return_and_line_feed_as_one_end() {
        assert_eq!(lines(&["a\r", "\nb\r\n\r\n\nc"]), ["a", "b", "", "", "c"]);
    }

    #[test]
    fn splits_very_long_lines() {
        let long = "a".repeat(LONGEST_LINE + 1);
        let split = lines(&[&long]);
        assert_eq!(split.len(), 2);
        assert_eq!(split[1], "a");
    }
}
