//! Byte offsets ↔ LSP positions (0-based lines, UTF-16 columns).

use lsp_types::{Position, Range};

/// Line starts of a text, for position conversions.
#[derive(Debug, Clone)]
pub struct LineMap {
    starts: Vec<usize>,
}

impl LineMap {
    /// Indexes the lines of `text` (`\n`, `\r\n` and lone `\r` end a line).
    pub fn new(text: &str) -> LineMap {
        let mut starts = vec![0];
        let b = text.as_bytes();
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'\n' => starts.push(i + 1),
                b'\r' if b.get(i + 1) != Some(&b'\n') => starts.push(i + 1),
                _ => {}
            }
            i += 1;
        }
        LineMap { starts }
    }

    /// The position of a byte offset of `text`.
    pub fn position(&self, text: &str, offset: usize) -> Position {
        let mut offset = offset.min(text.len());
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        let line = self.starts.partition_point(|&s| s <= offset) - 1;
        let start = self.starts[line];
        let col: usize = text[start..offset].chars().map(char::len_utf16).sum();
        Position::new(line as u32, col as u32)
    }

    /// The range of a byte range of `text`.
    pub fn range(&self, text: &str, start: usize, end: usize) -> Range {
        Range::new(self.position(text, start), self.position(text, end))
    }

    /// The byte offset of a position of `text` (clamped to the line / the text).
    pub fn offset(&self, text: &str, pos: Position) -> usize {
        let Some(&start) = self.starts.get(pos.line as usize) else {
            return text.len();
        };
        let end = self
            .starts
            .get(pos.line as usize + 1)
            .copied()
            .unwrap_or(text.len());
        let mut units = 0usize;
        for (i, c) in text[start..end].char_indices() {
            if units >= pos.character as usize || c == '\n' || c == '\r' {
                return start + i;
            }
            units += c.len_utf16();
        }
        end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let text = "ab\nπé x\r\nz";
        let m = LineMap::new(text);
        let p = m.position(text, text.find('x').unwrap());
        assert_eq!(p, Position::new(1, 3));
        assert_eq!(m.offset(text, p), text.find('x').unwrap());
        assert_eq!(m.position(text, text.len()), Position::new(2, 1));
        assert_eq!(
            m.offset(text, Position::new(1, 99)),
            text.find('\r').unwrap()
        );
    }
}
