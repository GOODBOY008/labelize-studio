//! Positions are computed from the bytes actually sent to the engine.
//! The editor may navigate only while its snapshot still matches.
use crate::engine::protocol::{JobFailure, JobReportV2};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePosition {
    pub line: usize,
    pub column: usize,
}

impl SourcePosition {
    /// One-based Unicode character positions. Binary data and offsets
    /// splitting UTF-8 have only the original byte location.
    pub fn at(data: &[u8], offset: usize) -> Option<Self> {
        let text = std::str::from_utf8(data).ok()?;
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
        {
            return None;
        }
        let prefix = text.get(..offset)?;
        let mut pos = Self { line: 1, column: 1 };
        let mut cr = false;
        for ch in prefix.chars() {
            match ch {
                '\n' if cr => {}
                '\r' | '\n' => {
                    pos.line += 1;
                    pos.column = 1;
                }
                _ => pos.column += 1,
            }
            cr = ch == '\r';
        }
        Some(pos)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobProblem {
    pub failure: JobFailure,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_issues: Vec<crate::engine::protocol::LocatedIssue>,
    pub position: Option<SourcePosition>,
    pub format_position: Option<SourcePosition>,
    pub input_sha256: String,
}

impl JobProblem {
    pub fn new(failure: JobFailure, input: &[u8]) -> Self {
        let position = failure
            .bytes
            .as_ref()
            .and_then(|r| SourcePosition::at(input, r.start));
        let format_position = failure
            .integrity
            .as_ref()
            .and_then(|c| c.format_start)
            .and_then(|start| SourcePosition::at(input, start));
        Self {
            failure,
            device_issues: Vec::new(),
            position,
            format_position,
            input_sha256: JobReportV2::input_digest(input),
        }
    }
}

impl fmt::Display for JobProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.failure.fmt(f)?;
        if let Some(pos) = self.position {
            write!(f, " · line {}, column {}", pos.line, pos.column)?;
        }
        if let Some(bytes) = &self.failure.bytes {
            write!(f, " · bytes {}..{}", bytes.start, bytes.end)?;
        }
        if let Some(expected) = self
            .failure
            .integrity
            .as_ref()
            .and_then(|c| c.expected_terminator.as_deref())
        {
            write!(f, " · expected {expected}")?;
        }
        Ok(())
    }
}

impl std::error::Error for JobProblem {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_byte_boundaries_map_to_unicode_characters_and_mixed_line_endings() {
        let text = "一😀X\r\ntwo\r三\n🦀";
        let at = |n| SourcePosition::at(text.as_bytes(), n).map(|p| (p.line, p.column));
        assert_eq!(at(0), Some((1, 1)));
        assert_eq!(at(1), None);
        assert_eq!(at(7), Some((1, 3)));
        assert_eq!(at(text.find("two").unwrap()), Some((2, 1)));
        assert_eq!(at(text.find('三').unwrap()), Some((3, 1)));
        assert_eq!(at(text.len()), Some((4, 2)));
        assert_eq!(at(text.len() + 1), None);
        assert_eq!(SourcePosition::at(b"ABC\0XYZ", 1), None);
        assert_eq!(SourcePosition::at(b"ABC\xffXYZ", 7), None);
    }
}
