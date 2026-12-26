//! Source files and byte spans.

use std::path::{Path, PathBuf};

/// Index of a file inside a [`SourceMap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub u32);

/// A half-open byte range `[start, end)` inside one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    pub file: FileId,
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(file: FileId, start: usize, end: usize) -> Self {
        Span {
            file,
            start: start as u32,
            end: end as u32,
        }
    }

    /// Smallest span covering both `self` and `other` (same file).
    pub fn to(self, other: Span) -> Span {
        Span {
            file: self.file,
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

/// Where a file built into prom finds its text, given its place among
/// such files ([`SourceMap::set_later`]).
#[cfg(not(target_arch = "wasm32"))]
pub type LaterText = fn(usize) -> &'static str;

pub struct SourceFile {
    pub path: PathBuf,
    /// The file's text: read, or, for the files built into prom (the
    /// selfhost programs'), theirs in the binary, not copied.
    text: std::borrow::Cow<'static, str>,
    /// For a file built into prom whose text is kept packed in the binary
    /// (the selfhost sources of a native build, spec/typed.md §6.67): the
    /// flow that gives it, unpacked the first time any is asked for, and
    /// the file's place among them. `text` is empty then.
    #[cfg(not(target_arch = "wasm32"))]
    later: Option<(LaterText, usize)>,
    /// Byte offset of the start of each line: found the first time a
    /// place in the file is asked for (most files loaded are never shown
    /// in a message: the selfhost programs').
    line_starts: std::sync::OnceLock<Vec<usize>>,
}

impl SourceFile {
    pub fn new(path: PathBuf, text: impl Into<std::borrow::Cow<'static, str>>) -> Self {
        SourceFile {
            path,
            text: text.into(),
            #[cfg(not(target_arch = "wasm32"))]
            later: None,
            line_starts: std::sync::OnceLock::new(),
        }
    }

    /// The file's text.
    #[inline]
    pub fn text(&self) -> &str {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((text, at)) = self.later {
            return text(at);
        }
        &self.text
    }

    fn line_starts(&self) -> &[usize] {
        self.line_starts.get_or_init(|| {
            let text = self.text();
            // The lines counted first (a quick pass), so the room is made
            // once.
            let lines = text.bytes().filter(|&b| b == b'\n').count();
            let mut line_starts = Vec::with_capacity(lines + 1);
            line_starts.push(0);
            line_starts.extend(
                text.bytes()
                    .enumerate()
                    .filter(|&(_, b)| b == b'\n')
                    .map(|(i, _)| i + 1),
            );
            line_starts
        })
    }

    /// 1-based line and column (column counted in characters). A place
    /// past the end of the text is the end of the text (the selfhost
    /// sources in the browser playground have none, spec/typed.md §6.66).
    pub fn line_col(&self, offset: usize) -> (usize, usize) {
        let offset = offset.min(self.text().len());
        let line = match self.line_starts().binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let col = self.text()[self.line_starts()[line]..offset]
            .chars()
            .count();
        (line + 1, col + 1)
    }

    /// The byte offset of a 1-based line and column (column counted in
    /// characters): the other way round from [`SourceFile::line_col`]. A
    /// place past the end of the text is the end of the text.
    pub fn offset(&self, line: usize, col: usize) -> usize {
        let Some(&start) = self.line_starts().get(line.saturating_sub(1)) else {
            return self.text().len();
        };
        let rest = &self.text()[start..];
        rest.char_indices()
            .nth(col.saturating_sub(1))
            .map_or(self.text().len(), |(i, _)| start + i)
    }

    /// Text of a 1-based line, without the trailing newline.
    pub fn line_text(&self, line: usize) -> &str {
        let start = self.line_starts()[line - 1];
        let end = self
            .line_starts()
            .get(line)
            .copied()
            .unwrap_or(self.text().len());
        self.text()[start..end].trim_end_matches(['\n', '\r'])
    }
}

#[derive(Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn add(
        &mut self,
        path: PathBuf,
        text: impl Into<std::borrow::Cow<'static, str>>,
    ) -> FileId {
        self.files.push(SourceFile::new(path, text));
        FileId(self.files.len() as u32 - 1)
    }

    /// Gives file `id` its text from `text` (given `at`), the first time
    /// it is asked for, rather than the one it was added with
    /// ([`SourceFile::text`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_later(&mut self, id: FileId, text: LaterText, at: usize) {
        let f = &mut self.files[id.0 as usize];
        f.later = Some((text, at));
        f.text = std::borrow::Cow::Borrowed("");
    }

    pub fn get(&self, id: FileId) -> &SourceFile {
        &self.files[id.0 as usize]
    }

    /// Every file, with its id, in the order they were added.
    pub fn files(&self) -> impl Iterator<Item = (FileId, &SourceFile)> {
        self.files
            .iter()
            .enumerate()
            .map(|(i, f)| (FileId(i as u32), f))
    }

    pub fn find(&self, path: &Path) -> Option<FileId> {
        self.files
            .iter()
            .position(|f| f.path == path)
            .map(|i| FileId(i as u32))
    }
}
