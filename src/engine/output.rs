// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Answers that stream: lines of text, or the frames in which the output of a command comes.

use http_body_util::BodyExt;
use hyper::{Response, body::Incoming};
use tokio::sync::mpsc;

use crate::lines::Lines;

use super::EngineError;

/// A frame starts with the stream, three zeros and its length.
const HEADER: usize = 8;

/// Takes the frames of stdout and stderr apart and puts their lines together.
#[derive(Default)]
struct Frames {
    unread: Vec<u8>,
    stdout: Lines,
    stderr: Lines,
}

impl Frames {
    fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.unread.extend_from_slice(bytes);
        let mut lines = Vec::new();
        let mut at = 0;
        while let Some(header) = self.unread.get(at..at + HEADER) {
            let length = header[4..]
                .iter()
                .fold(0, |length, &byte| length << 8 | usize::from(byte));
            let Some(payload) = self.unread.get(at + HEADER..at + HEADER + length) else {
                break;
            };
            let stream = if header[0] == 2 {
                &mut self.stderr
            } else {
                &mut self.stdout
            };
            lines.extend(stream.push(payload));
            at += HEADER + length;
        }
        self.unread.drain(..at);
        lines
    }

    fn rest(&mut self) -> impl Iterator<Item = String> {
        self.stdout.rest().into_iter().chain(self.stderr.rest())
    }
}

/// The lines of the output of a command, read in a task of their own.
pub(super) fn lines_of(answer: Response<Incoming>) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel(1024);
    tokio::spawn(async move {
        let mut body = answer.into_body();
        let mut frames = Frames::default();
        // Once nobody listens, the command can still write without blocking.
        let mut wanted = true;
        while let Some(frame) = body.frame().await {
            let frame = match frame {
                Ok(frame) => frame,
                Err(error) => {
                    let cut = format!("The output of the container engine was cut off: {error}");
                    wanted = wanted && sender.send(cut).await.is_ok();
                    break;
                }
            };
            let Ok(data) = frame.into_data() else {
                continue;
            };
            for line in frames.push(&data) {
                wanted = wanted && sender.send(line).await.is_ok();
            }
        }
        for line in frames.rest() {
            wanted = wanted && sender.send(line).await.is_ok();
        }
    });
    receiver
}

/// Reads the lines of the body of an answer, and passes on to `said` what `read` finds in them. It
/// waits for room there, as no line is to be lost.
pub(super) async fn each_line(
    answer: Response<Incoming>,
    said: Option<&mpsc::Sender<String>>,
    read: fn(&str) -> Result<Option<String>, EngineError>,
) -> Result<(), EngineError> {
    let mut body = answer.into_body();
    let mut lines = Lines::default();
    let mut ended = false;
    while !ended {
        let complete = match body.frame().await {
            Some(frame) => {
                let data = frame?.into_data();
                data.map(|data| lines.push(&data)).unwrap_or_default()
            }
            None => {
                ended = true;
                lines.rest().into_iter().collect()
            }
        };
        for line in complete.iter().filter(|line| !line.is_empty()) {
            if let (Some(line), Some(said)) = (read(line)?, said) {
                // Nobody listens any more.
                let _ = said.send(line).await;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(stream: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![stream, 0, 0, 0];
        frame.extend(u32::try_from(payload.len()).unwrap().to_be_bytes());
        frame.extend(payload);
        frame
    }

    #[test]
    fn puts_lines_together_from_frames_that_arrive_in_pieces() {
        let bytes = [
            frame(1, b"one\r\ntw"),
            frame(2, b"error\n"),
            frame(1, b"o\nlast"),
        ]
        .concat();
        let mut frames = Frames::default();
        let mut lines: Vec<String> = bytes
            .chunks(3)
            .flat_map(|piece| frames.push(piece))
            .collect();
        lines.extend(frames.rest());
        assert_eq!(lines, ["one", "error", "two", "last"]);
    }
}
