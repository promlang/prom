//! Positions: prom spans are byte offsets, LSP positions are a line and a
//! column counted in UTF-16 code units.

use std::borrow::Cow;

/// A place in a file as the editor counts: a line and a column (in UTF-16
/// units), both from 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

impl Position {
    pub fn new(line: u32, character: u32) -> Position {
        Position { line, character }
    }
}

/// From one position to another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

impl Range {
    pub fn new(start: Position, end: Position) -> Range {
        Range { start, end }
    }

    /// The protocol's `Range` written as JSON text at the end of `out`, as
    /// [`Range::json`] writes.
    pub fn write_json(&self, out: &mut String) {
        use std::fmt::Write;
        let _ = write!(
            out,
            "{{\"end\":{{\"character\":{},\"line\":{}}},\"start\":{{\"character\":{},\"line\":{}}}}}",
            self.end.character, self.end.line, self.start.character, self.start.line
        );
    }

    /// The protocol's `Range`, as `lsp-types` wrote it.
    pub fn json(&self) -> serde_json::Value {
        let at = |p: Position| serde_json::json!({"line": p.line, "character": p.character});
        serde_json::json!({"start": at(self.start), "end": at(self.end)})
    }
}

/// Byte offsets where each line starts, to turn offsets into positions and back.
pub struct LineIndex<'t> {
    text: &'t str,
    starts: Cow<'t, [usize]>,
}

/// Where each line of `text` starts, in bytes.
pub fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    starts
}

impl<'t> LineIndex<'t> {
    pub fn new(text: &'t str) -> Self {
        LineIndex {
            text,
            starts: Cow::Owned(line_starts(text)),
        }
    }

    /// The index of `text`, whose lines start at `starts` ([`line_starts`]).
    pub fn with_starts(text: &'t str, starts: &'t [usize]) -> Self {
        LineIndex {
            text,
            starts: Cow::Borrowed(starts),
        }
    }

    /// The LSP position of a byte offset. Offsets past the end, or inside a
    /// character, move back to the nearest character start.
    pub fn position(&self, offset: usize) -> Position {
        let offset = floor_char(self.text, offset);
        let line = match self.starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let start = self.starts[line];
        let character = self.text[start..offset].encode_utf16().count();
        Position::new(line as u32, character as u32)
    }

    pub fn range(&self, start: usize, end: usize) -> Range {
        Range::new(self.position(start), self.position(end.max(start)))
    }

    /// The byte offset of an LSP position. A column past the end of its line
    /// means the end of the line; a line past the end means the end of the text.
    pub fn offset(&self, pos: Position) -> usize {
        let Some(&start) = self.starts.get(pos.line as usize) else {
            return self.text.len();
        };
        let line = &self.text[start..];
        let line = &line[..line.find('\n').unwrap_or(line.len())];
        let line = line.strip_suffix('\r').unwrap_or(line);
        let mut units = 0u32;
        for (i, c) in line.char_indices() {
            if units >= pos.character {
                return start + i;
            }
            units += c.len_utf16() as u32;
        }
        start + line.len()
    }

    /// The text from the start of the line holding `offset` up to `offset`.
    pub fn line_before(&self, offset: usize) -> &'t str {
        let offset = floor_char(self.text, offset);
        let line = match self.starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        &self.text[self.starts[line]..offset]
    }
}

fn floor_char(text: &str, offset: usize) -> usize {
    let mut o = offset.min(text.len());
    while !text.is_char_boundary(o) {
        o -= 1;
    }
    o
}

/// `s` as a JSON text at the end of `out`, escaped as `serde_json` escapes
/// it.
pub fn write_json_text(out: &mut String, s: &str) {
    use std::fmt::Write;
    out.push('"');
    let mut from = 0;
    for (i, b) in s.bytes().enumerate() {
        let escaped = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x08 => "\\b",
            0x0c => "\\f",
            0..=0x1f => "",
            _ => continue,
        };
        out.push_str(&s[from..i]);
        if escaped.is_empty() {
            let _ = write!(out, "\\u{b:04x}");
        } else {
            out.push_str(escaped);
        }
        from = i + 1;
    }
    out.push_str(&s[from..]);
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_written_as_serde_json_writes_it() {
        let mut all: String = (0u8..0x80).map(char::from).collect();
        all.push_str("ữ😀\u{7f}\u{2028}/");
        for s in ["", "plain", "a\"b\\c", all.as_str()] {
            let mut out = String::new();
            write_json_text(&mut out, s);
            assert_eq!(out, serde_json::to_string(s).unwrap());
        }
        let r = Range::new(Position::new(1, 2), Position::new(30, 4));
        let mut out = String::new();
        r.write_json(&mut out);
        assert_eq!(out, r.json().to_string());
    }

    #[test]
    fn utf16_columns() {
        // `ữ` is 3 bytes and 1 unit; `😀` is 4 bytes and 2 units.
        let text = "a\nxữ😀b\n";
        let ix = LineIndex::new(text);
        let b = text.find('b').unwrap();
        assert_eq!(ix.position(b), Position::new(1, 4));
        assert_eq!(ix.offset(Position::new(1, 4)), b);
        assert_eq!(ix.offset(Position::new(1, 2)), text.find('😀').unwrap());
        // Past the end of a line or of the text.
        assert_eq!(ix.offset(Position::new(1, 99)), text.len() - 1);
        assert_eq!(ix.offset(Position::new(9, 0)), text.len());
        // Inside a character.
        assert_eq!(ix.position(b - 1), Position::new(1, 2));
    }

    #[test]
    fn crlf() {
        let text = "ab\r\ncd";
        let ix = LineIndex::new(text);
        assert_eq!(ix.offset(Position::new(0, 9)), 2);
        assert_eq!(ix.position(5), Position::new(1, 1));
    }
}
