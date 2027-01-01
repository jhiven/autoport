//! Splitting a byte stream into lines without trusting its length.

use std::io::{self, BufRead};

/// The longest accepted line, in bytes, without its newline.
pub const MAX_LINE_BYTES: usize = 256;

/// One line of input, without its newline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// A line within [`MAX_LINE_BYTES`].
    Complete(Vec<u8>),
    /// A longer line. Its content was discarded while reading.
    TooLong,
}

/// Reads lines while never holding more than [`MAX_LINE_BYTES`] of one.
#[derive(Debug)]
pub struct LineReader<R> {
    input: R,
}

impl<R: BufRead> LineReader<R> {
    /// Wraps a buffered reader.
    pub fn new(input: R) -> Self {
        Self { input }
    }

    /// Returns the next line, or `None` at the end of the input.
    ///
    /// An unterminated last line is dropped: a connection cut inside `close 5173` must not be
    /// read as `close 51`.
    ///
    /// # Errors
    ///
    /// Returns any error of the underlying reader, except interruptions, which are retried.
    pub fn next_line(&mut self) -> io::Result<Option<Line>> {
        let mut line = Vec::new();
        let mut too_long = false;
        loop {
            let available = match self.input.fill_buf() {
                Ok([]) => return Ok(None),
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            let chunk = available.split(|&byte| byte == b'\n').next().unwrap_or(&[]);
            let ended = chunk.len() < available.len();
            let used = chunk.len() + usize::from(ended);

            too_long = too_long || line.len() + chunk.len() > MAX_LINE_BYTES;
            if !too_long {
                line.extend_from_slice(chunk);
            }
            self.input.consume(used);

            if ended {
                return Ok(Some(if too_long {
                    Line::TooLong
                } else {
                    Line::Complete(line)
                }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;

    use super::*;

    fn lines(input: &[u8], buffer: usize) -> Vec<Line> {
        let mut reader = LineReader::new(BufReader::with_capacity(buffer, input));
        std::iter::from_fn(|| reader.next_line().unwrap()).collect()
    }

    fn complete(text: &str) -> Line {
        Line::Complete(text.into())
    }

    #[test]
    fn splits_lines_whatever_the_buffer_size() {
        for buffer in 1..20 {
            assert_eq!(
                lines(b"ready\n\nclose 5173\n", buffer),
                [complete("ready"), complete(""), complete("close 5173")]
            );
        }
    }

    #[test]
    fn drops_an_unterminated_last_line() {
        assert_eq!(lines(b"ready\nclose 51", 8), [complete("ready")]);
    }

    #[test]
    fn accepts_the_limit_and_rejects_one_byte_more() {
        let limit = "a".repeat(MAX_LINE_BYTES);
        for buffer in [1, 100, 1000] {
            let input = format!("{limit}\n{limit}a\nready\n");
            assert_eq!(
                lines(input.as_bytes(), buffer),
                [complete(&limit), Line::TooLong, complete("ready")]
            );
        }
    }

    #[test]
    fn recovers_after_a_huge_line() {
        let mut input = vec![b'x'; 5_000_000];
        input.extend_from_slice(b"\nready\n");
        assert_eq!(lines(&input, 4096), [Line::TooLong, complete("ready")]);
    }
}
