//! The line-preserving document: parsing, block structure and edits.

use std::ops::Range;

use super::keywords::canonical_keyword;
use super::lex::{self, LINE_END_WS};

/// Line terminator of one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Eol {
    None,
    Lf,
    CrLf,
}

impl Eol {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::None => b"",
            Self::Lf => b"\n",
            Self::CrLf => b"\r\n",
        }
    }
}

/// A line with its terminator and classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Line {
    pub raw: Vec<u8>,
    pub eol: Eol,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Kind {
    Blank,
    Comment,
    /// Not valid UTF-8, broken quotes or otherwise unparseable: never edited.
    Opaque,
    Directive(Dir),
}

/// A parsed `keyword [=] args [# comment]` line; offsets are into `raw`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Dir {
    /// Lowercase keyword.
    pub keyword: String,
    kw_start: usize,
    kw_end: usize,
    head_len: usize,
    arg_end: usize,
    pub args: Vec<String>,
}

impl Line {
    fn new(raw: Vec<u8>, eol: Eol) -> Self {
        let kind = classify(&raw);
        Self { raw, eol, kind }
    }

    fn text(text: String, eol: Eol) -> Self {
        Self::new(text.into_bytes(), eol)
    }

    fn is_blank(&self) -> bool {
        self.kind == Kind::Blank
    }

    fn dir(&self) -> Option<&Dir> {
        match &self.kind {
            Kind::Directive(d) => Some(d),
            _ => None,
        }
    }

    fn is_header(&self) -> bool {
        self.dir()
            .is_some_and(|d| d.keyword == "host" || d.keyword == "match")
    }
}

fn skip_ws(s: &str, mut i: usize) -> usize {
    while s[i..].starts_with([' ', '\t', '\r']) {
        i += 1;
    }
    i
}

fn classify(raw: &[u8]) -> Kind {
    let Ok(text) = std::str::from_utf8(raw) else {
        return Kind::Opaque;
    };
    let body = text.trim_end_matches(LINE_END_WS);
    let kw_start = body.len() - body.trim_start_matches([' ', '\t', '\r']).len();
    let rest = &body[kw_start..];
    if rest.is_empty() {
        return Kind::Blank;
    }
    if rest.starts_with('#') {
        return Kind::Comment;
    }
    let kw_len = rest.find([' ', '\t', '\r', '"', '=']).unwrap_or(rest.len());
    let kw_end = kw_start + kw_len;
    if kw_len == 0 || body[kw_end..].starts_with('"') {
        return Kind::Opaque;
    }
    let mut head_len = skip_ws(body, kw_end);
    if body[head_len..].starts_with('=') {
        head_len = skip_ws(body, head_len + 1);
    }
    let Some(tokens) = lex::argv_split(&body[head_len..]) else {
        return Kind::Opaque;
    };
    let arg_end = tokens.last().map_or(head_len, |t| head_len + t.end);
    Kind::Directive(Dir {
        keyword: body[kw_start..kw_end].to_ascii_lowercase(),
        kw_start,
        kw_end,
        head_len,
        arg_end,
        args: tokens.into_iter().map(|t| t.text).collect(),
    })
}

/// What kind of section a block is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// Lines before the first `Host` or `Match`.
    Global,
    /// A `Host` block.
    Host,
    /// A `Match` block.
    Match,
}

/// Read-only description of one block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockInfo {
    /// Kind of block.
    pub kind: BlockKind,
    /// `Host`: the patterns including `!` negations. `Match`: the criteria.
    pub args: Vec<String>,
    /// Raw header line without terminator (empty for the global section).
    pub header: String,
    /// Normalized header: the merge key. Empty for the global section.
    pub key: String,
    /// Line index of the header (`None` for the global section).
    pub header_line: Option<usize>,
    /// Lines of the block without trailing blank lines and without comments
    /// attached to the next header.
    pub lines: Range<usize>,
}

impl BlockInfo {
    /// `Host *` (or any block with a plain `*`) and `Match all`.
    pub fn is_catch_all(&self) -> bool {
        match self.kind {
            BlockKind::Global => false,
            BlockKind::Host => self.args.iter().any(|a| a == "*"),
            BlockKind::Match => self.args.len() == 1 && self.args[0].eq_ignore_ascii_case("all"),
        }
    }
}

/// One directive line inside a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectiveInfo {
    /// Line index in the document (0-based).
    pub index: usize,
    /// Keyword as written.
    pub keyword: String,
    /// Arguments split like OpenSSH `argv_split`.
    pub args: Vec<String>,
}

/// Why an edit was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    /// The block index does not exist.
    #[error("no block {0}")]
    NoSuchBlock(usize),
    /// The line index is not an editable directive.
    #[error("line {0} is not a directive")]
    NoSuchDirective(usize),
    /// The operation needs a `Host` block.
    #[error("not a Host block")]
    NotHost,
    /// The global section cannot be deleted.
    #[error("the global section cannot be deleted")]
    GlobalBlock,
    /// A directive needs at least one argument.
    #[error("missing arguments")]
    NoArgs,
    /// Values must not contain line breaks.
    #[error("value contains a line break")]
    LineBreak,
    /// The keyword is empty or contains separators.
    #[error("invalid keyword {0:?}")]
    BadKeyword(String),
    /// Text for a new block must start with comments or a `Host`/`Match` line.
    #[error("text is not a Host or Match block")]
    NotABlock,
    /// The last pattern of a `Host` line cannot be removed.
    #[error("cannot remove the only pattern")]
    LastPattern,
}

/// Internal block layout, `[seg_start, seg_end)` partitions the document.
#[derive(Debug, Clone)]
pub(super) struct Span {
    pub kind: BlockKind,
    pub header: Option<usize>,
    /// Includes the leading comments attached to the header.
    pub seg_start: usize,
    pub content_end: usize,
    pub seg_end: usize,
}

/// Normalized header used as merge key.
pub(super) fn block_key(kind: BlockKind, args: &[String]) -> String {
    match kind {
        BlockKind::Global => String::new(),
        BlockKind::Host => {
            let mut sorted: Vec<&str> = args.iter().map(String::as_str).collect();
            sorted.sort_unstable();
            format!("host {}", sorted.join(" "))
        }
        BlockKind::Match => {
            let quoted: Vec<String> = args.iter().map(|a| lex::quote_arg(a)).collect();
            format!("match {}", quoted.join(" "))
        }
    }
}

/// An `ssh_config` file that keeps every byte it does not change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Document {
    pub(super) lines: Vec<Line>,
}

impl Document {
    /// Parses any byte string; lines that are not understood stay raw.
    pub fn parse(bytes: &[u8]) -> Self {
        let mut lines = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let Some(p) = rest.iter().position(|&b| b == b'\n') else {
                lines.push(Line::new(rest.to_vec(), Eol::None));
                break;
            };
            let (raw, eol) = if p > 0 && rest[p - 1] == b'\r' {
                (&rest[..p - 1], Eol::CrLf)
            } else {
                (&rest[..p], Eol::Lf)
            };
            lines.push(Line::new(raw.to_vec(), eol));
            rest = &rest[p + 1..];
        }
        Self { lines }
    }

    /// The file content; identical to the parsed input if nothing was edited.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for line in &self.lines {
            out.extend_from_slice(&line.raw);
            out.extend_from_slice(line.eol.bytes());
        }
        out
    }

    /// Number of lines.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// All directives in file order with their line index.
    pub(super) fn dirs(&self) -> impl Iterator<Item = (usize, &Dir)> {
        self.lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| Some((i, l.dir()?)))
    }

    pub(super) fn spans(&self) -> Vec<Span> {
        let headers: Vec<usize> = (0..self.lines.len())
            .filter(|&i| self.lines[i].is_header())
            .collect();
        let attached = |h: usize| {
            let mut k = h;
            while k > 0 && self.lines[k - 1].kind == Kind::Comment {
                k -= 1;
            }
            k
        };
        let mut starts: Vec<(BlockKind, Option<usize>, usize)> = vec![(BlockKind::Global, None, 0)];
        for &h in &headers {
            let kind = match self.lines[h].dir().map(|d| d.keyword.as_str()) {
                Some("host") => BlockKind::Host,
                _ => BlockKind::Match,
            };
            starts.push((kind, Some(h), attached(h)));
        }
        (0..starts.len())
            .map(|i| {
                let (kind, header, seg_start) = starts[i];
                let seg_end = starts.get(i + 1).map_or(self.lines.len(), |s| s.2);
                let floor = header.map_or(0, |h| h + 1);
                let mut content_end = seg_end;
                while content_end > floor && self.lines[content_end - 1].is_blank() {
                    content_end -= 1;
                }
                Span {
                    kind,
                    header,
                    seg_start,
                    content_end,
                    seg_end,
                }
            })
            .collect()
    }

    /// The blocks in file order; index 0 is always the global section.
    pub fn blocks(&self) -> Vec<BlockInfo> {
        self.spans()
            .into_iter()
            .map(|s| {
                let dir = s.header.and_then(|h| self.lines[h].dir());
                let args = dir.map(|d| d.args.clone()).unwrap_or_default();
                BlockInfo {
                    kind: s.kind,
                    header: s.header.map_or_else(String::new, |h| {
                        String::from_utf8_lossy(&self.lines[h].raw).into_owned()
                    }),
                    key: block_key(s.kind, &args),
                    args,
                    header_line: s.header,
                    lines: s.header.unwrap_or(0)..s.content_end,
                }
            })
            .collect()
    }

    /// The directives of a block (without its header line).
    pub fn directives(&self, block: usize) -> Vec<DirectiveInfo> {
        let Some(span) = self.spans().into_iter().nth(block) else {
            return Vec::new();
        };
        self.block_dirs(&span)
            .into_iter()
            .filter_map(|i| {
                let d = self.lines[i].dir()?;
                Some(DirectiveInfo {
                    index: i,
                    keyword: self.keyword_text(i),
                    args: d.args.clone(),
                })
            })
            .collect()
    }

    /// The keyword of a directive line as written.
    pub(super) fn keyword_text(&self, index: usize) -> String {
        match self.lines.get(index).and_then(Line::dir) {
            Some(d) => {
                String::from_utf8_lossy(&self.lines[index].raw[d.kw_start..d.kw_end]).into_owned()
            }
            None => String::new(),
        }
    }

    fn block_dirs(&self, span: &Span) -> Vec<usize> {
        (span.header.map_or(0, |h| h + 1)..span.content_end)
            .filter(|&i| self.lines[i].dir().is_some())
            .collect()
    }

    fn span(&self, block: usize) -> Result<Span, EditError> {
        self.spans()
            .into_iter()
            .nth(block)
            .ok_or(EditError::NoSuchBlock(block))
    }

    /// The raw text of a block (header to last non-blank line), as shown in a
    /// raw editor.
    pub fn block_text(&self, block: usize) -> Option<String> {
        let span = self.span(block).ok()?;
        let range = span.header.unwrap_or(0)..span.content_end;
        let mut out = Vec::new();
        for l in &self.lines[range] {
            out.extend_from_slice(&l.raw);
            out.extend_from_slice(l.eol.bytes());
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    fn eol_style(&self) -> Eol {
        self.lines
            .iter()
            .map(|l| l.eol)
            .find(|&e| e != Eol::None)
            .unwrap_or(Eol::Lf)
    }

    fn ensure_final_eol(&mut self) {
        let style = self.eol_style();
        if let Some(last) = self.lines.last_mut()
            && last.eol == Eol::None
        {
            last.eol = style;
        }
    }

    fn other_indent(&self) -> String {
        let spans = self.spans();
        for span in spans.iter().skip(1) {
            if let Some(&i) = self.block_dirs(span).first()
                && let Some(d) = self.lines[i].dir()
            {
                return String::from_utf8_lossy(&self.lines[i].raw[..d.kw_start]).into_owned();
            }
        }
        "    ".to_owned()
    }

    fn check_args(args: &[String]) -> Result<(), EditError> {
        if args.is_empty() {
            return Err(EditError::NoArgs);
        }
        if args.iter().any(|a| a.contains(['\n', '\r'])) {
            return Err(EditError::LineBreak);
        }
        Ok(())
    }

    fn check_keyword(keyword: &str) -> Result<(), EditError> {
        let header = keyword.eq_ignore_ascii_case("host") || keyword.eq_ignore_ascii_case("match");
        if header || keyword.is_empty() || keyword.contains([' ', '\t', '\r', '\n', '"', '=', '#'])
        {
            return Err(EditError::BadKeyword(keyword.to_owned()));
        }
        Ok(())
    }

    fn join_args(args: &[String]) -> String {
        args.iter()
            .map(|a| lex::quote_arg(a))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Replaces the arguments of the directive on line `index`, keeping
    /// indentation, keyword spelling, separator and trailing comment.
    pub fn set_args(&mut self, index: usize, args: &[String]) -> Result<(), EditError> {
        Self::check_args(args)?;
        let line = self
            .lines
            .get(index)
            .ok_or(EditError::NoSuchDirective(index))?;
        let d = line.dir().ok_or(EditError::NoSuchDirective(index))?;
        let mut raw = line.raw[..d.head_len].to_vec();
        if d.head_len == d.kw_end {
            raw.push(b' ');
        }
        raw.extend_from_slice(Self::join_args(args).as_bytes());
        let tail = &line.raw[d.arg_end..];
        if tail.first().is_some_and(|b| !b.is_ascii_whitespace()) {
            raw.push(b' ');
        }
        raw.extend_from_slice(tail);
        let eol = line.eol;
        self.lines[index] = Line::new(raw, eol);
        Ok(())
    }

    /// Removes the directive on line `index`.
    pub fn remove_line(&mut self, index: usize) -> Result<(), EditError> {
        if self.lines.get(index).and_then(Line::dir).is_none() {
            return Err(EditError::NoSuchDirective(index));
        }
        self.lines.remove(index);
        Ok(())
    }

    /// Appends a directive after the last directive of the block, copying
    /// its indentation and separator. Returns the new line index.
    pub fn add(
        &mut self,
        block: usize,
        keyword: &str,
        args: &[String],
    ) -> Result<usize, EditError> {
        Self::check_keyword(keyword)?;
        Self::check_args(args)?;
        let span = self.span(block)?;
        let last = self.block_dirs(&span).last().copied();
        let (indent, sep) = match last.and_then(|i| self.lines[i].dir().map(|d| (i, d))) {
            Some((i, d)) => {
                let raw = &self.lines[i].raw;
                let sep = String::from_utf8_lossy(&raw[d.kw_end..d.head_len]).into_owned();
                (
                    String::from_utf8_lossy(&raw[..d.kw_start]).into_owned(),
                    if sep.is_empty() { " ".to_owned() } else { sep },
                )
            }
            None if span.kind == BlockKind::Global => (String::new(), " ".to_owned()),
            None => (self.other_indent(), " ".to_owned()),
        };
        let at = last.map_or_else(
            || span.header.map_or(span.content_end, |h| h + 1),
            |i| i + 1,
        );
        if at == self.lines.len() {
            self.ensure_final_eol();
        }
        let style = self.eol_style();
        let text = format!("{indent}{keyword}{sep}{}", Self::join_args(args));
        let mut new = vec![Line::text(text, style)];
        if span.kind == BlockKind::Global && span.content_end == 0 && self.lines.len() > at {
            new.push(Line::new(Vec::new(), style));
        }
        self.lines.splice(at..at, new);
        Ok(at)
    }

    /// Sets a single-valued keyword: the first occurrence in the block is
    /// rewritten, further ones are removed, a missing one is appended.
    pub fn set(&mut self, block: usize, keyword: &str, args: &[String]) -> Result<(), EditError> {
        let wanted = canonical_keyword(&keyword.to_ascii_lowercase()).to_owned();
        let span = self.span(block)?;
        let found: Vec<usize> = self
            .block_dirs(&span)
            .into_iter()
            .filter(|&i| {
                self.lines[i]
                    .dir()
                    .is_some_and(|d| canonical_keyword(&d.keyword) == wanted)
            })
            .collect();
        let Some((&first, rest)) = found.split_first() else {
            return self.add(block, keyword, args).map(drop);
        };
        self.set_args(first, args)?;
        for &i in rest.iter().rev() {
            self.lines.remove(i);
        }
        Ok(())
    }

    /// Removes all occurrences of a keyword from the block; returns how many.
    pub fn remove(&mut self, block: usize, keyword: &str) -> Result<usize, EditError> {
        let wanted = canonical_keyword(&keyword.to_ascii_lowercase()).to_owned();
        let span = self.span(block)?;
        let found: Vec<usize> = self
            .block_dirs(&span)
            .into_iter()
            .filter(|&i| {
                self.lines[i]
                    .dir()
                    .is_some_and(|d| canonical_keyword(&d.keyword) == wanted)
            })
            .collect();
        for &i in found.iter().rev() {
            self.lines.remove(i);
        }
        Ok(found.len())
    }

    /// Replaces the patterns of a `Host` line.
    pub fn set_host_patterns(
        &mut self,
        block: usize,
        patterns: &[String],
    ) -> Result<(), EditError> {
        let span = self.span(block)?;
        match (span.kind, span.header) {
            (BlockKind::Host, Some(h)) => self.set_args(h, patterns),
            _ => Err(EditError::NotHost),
        }
    }

    /// Removes one pattern from a `Host` line; `Ok(false)` if it is not
    /// there. The last pattern cannot be removed, delete the block instead.
    pub fn remove_alias(&mut self, block: usize, alias: &str) -> Result<bool, EditError> {
        let span = self.span(block)?;
        let Some(d) = span
            .header
            .and_then(|h| self.lines[h].dir())
            .filter(|_| span.kind == BlockKind::Host)
        else {
            return Err(EditError::NotHost);
        };
        let mut patterns = d.args.clone();
        let Some(pos) = patterns.iter().position(|p| p == alias) else {
            return Ok(false);
        };
        if patterns.len() == 1 {
            return Err(EditError::LastPattern);
        }
        patterns.remove(pos);
        self.set_host_patterns(block, &patterns)?;
        Ok(true)
    }

    /// Deletes a block with the comments directly above it and one adjoining
    /// blank line.
    pub fn delete_block(&mut self, block: usize) -> Result<(), EditError> {
        let span = self.span(block)?;
        if span.kind == BlockKind::Global {
            return Err(EditError::GlobalBlock);
        }
        let (mut start, end) = (span.seg_start, span.content_end);
        let mut stop = end;
        if span.seg_end > end {
            stop += 1;
        } else if start > 0 && self.lines[start - 1].is_blank() {
            start -= 1;
        }
        self.lines.drain(start..stop);
        Ok(())
    }

    /// Replaces header and body of a block (not its attached comments or the
    /// blank lines after it) with raw text.
    pub fn replace_block(&mut self, block: usize, text: &str) -> Result<(), EditError> {
        let span = self.span(block)?;
        let range = span.header.unwrap_or(0)..span.content_end;
        let new = self.text_lines(text);
        self.lines.splice(range, new);
        Ok(())
    }

    /// Lines of `text` with the document's terminator style, without
    /// trailing blank lines.
    fn text_lines(&self, text: &str) -> Vec<Line> {
        let style = self.eol_style();
        let mut lines = Self::parse(text.as_bytes()).lines;
        while lines.last().is_some_and(Line::is_blank) {
            lines.pop();
        }
        for l in &mut lines {
            l.eol = style;
        }
        lines
    }

    /// Inserts a new `Host`/`Match` block (optionally preceded by comment
    /// lines) before the first catch-all block, else at the end. Returns the
    /// index of the new block.
    pub fn insert_block(&mut self, text: &str) -> Result<usize, EditError> {
        let mut new = self.text_lines(text);
        let header_pos = new
            .iter()
            .position(Line::is_header)
            .ok_or(EditError::NotABlock)?;
        if new[..header_pos].iter().any(|l| l.kind != Kind::Comment) {
            return Err(EditError::NotABlock);
        }
        let spans = self.spans();
        let catch_all = self
            .blocks()
            .iter()
            .position(BlockInfo::is_catch_all)
            .map(|i| spans[i].seg_start);
        let style = self.eol_style();
        let blank = || Line::new(Vec::new(), style);
        let (at, lead) = match catch_all {
            Some(p) => {
                new.push(blank());
                (p, p > 0 && !self.lines[p - 1].is_blank())
            }
            None => {
                self.ensure_final_eol();
                (
                    self.lines.len(),
                    self.lines.last().is_some_and(|l| !l.is_blank()),
                )
            }
        };
        if lead {
            new.insert(0, blank());
        }
        let header_line = at + header_pos + usize::from(lead);
        self.lines.splice(at..at, new);
        self.spans()
            .iter()
            .position(|s| s.header == Some(header_line))
            .ok_or(EditError::NotABlock)
    }

    /// Adds a `Host` block with the given directives (see
    /// [`Document::insert_block`] for the position).
    pub fn add_host(
        &mut self,
        patterns: &[String],
        directives: &[(String, Vec<String>)],
    ) -> Result<usize, EditError> {
        Self::check_args(patterns)?;
        let indent = self.other_indent();
        let mut text = format!("Host {}\n", Self::join_args(patterns));
        for (keyword, args) in directives {
            Self::check_keyword(keyword)?;
            Self::check_args(args)?;
            text.push_str(&format!("{indent}{keyword} {}\n", Self::join_args(args)));
        }
        self.insert_block(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::testutil::line_strategy;
    use proptest::prelude::*;

    fn doc(s: &str) -> Document {
        Document::parse(s.as_bytes())
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn text(d: &Document) -> String {
        String::from_utf8(d.to_bytes()).unwrap()
    }

    const SAMPLE: &str = "# top\nInclude config.d/*\n\n# web\nHost web1 web2 # c\n    HostName=10.0.0.1\n\tUser   bob\n\nHost db\n  Port 22\n\nHost *\n  ServerAliveInterval 30\n";

    #[test]
    fn untouched_documents_are_byte_identical() {
        for input in [
            SAMPLE,
            "",
            "\n",
            "Host a\r\n  User x\r\n",
            "Host a\n  User x",
            "Host a\r\nUser x\n\r\n\r",
            "Host \"a b\" 'c'\n  IdentityFile \"~/x y\"\n",
        ] {
            assert_eq!(text(&doc(input)), input);
        }
        let raw = b"Host a\n\xff\xfe\nUser \xc3\n";
        assert_eq!(Document::parse(raw).to_bytes(), raw);
    }

    #[test]
    fn classifies_lines() {
        let d = Document::parse(b"  # c\n\n \t\nUser=bob # x\nHost\nUser \"a\nHost\"a\n\xff\n");
        let kinds: Vec<&str> = d
            .lines
            .iter()
            .map(|l| match &l.kind {
                Kind::Blank => "blank",
                Kind::Comment => "comment",
                Kind::Opaque => "opaque",
                Kind::Directive(_) => "dir",
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "comment", "blank", "blank", "dir", "dir", "opaque", "opaque", "opaque"
            ]
        );
    }

    #[test]
    fn blocks_and_directives() {
        let d = doc(SAMPLE);
        let blocks = d.blocks();
        assert_eq!(blocks.len(), 4);
        assert_eq!(blocks[0].kind, BlockKind::Global);
        assert_eq!(blocks[1].args, ["web1", "web2"]);
        assert_eq!(blocks[1].header, "Host web1 web2 # c");
        assert_eq!(blocks[1].key, "host web1 web2");
        assert!(blocks[3].is_catch_all());
        let dirs = d.directives(1);
        assert_eq!(dirs.len(), 2);
        assert_eq!(dirs[0].keyword, "HostName");
        assert_eq!(dirs[0].args, ["10.0.0.1"]);
        assert_eq!(dirs[1].args, ["bob"]);
        assert_eq!(d.directives(0)[0].keyword, "Include");
        assert!(d.directives(9).is_empty());
    }

    #[test]
    fn match_block_header_is_raw() {
        let d = doc("Match host *.x user \"a b\"\n  User q\n");
        let b = &d.blocks()[1];
        assert_eq!(b.kind, BlockKind::Match);
        assert_eq!(b.args, ["host", "*.x", "user", "a b"]);
        assert_eq!(b.header, "Match host *.x user \"a b\"");
        assert!(!b.is_catch_all());
        assert!(doc("Match all\n").blocks()[1].is_catch_all());
    }

    #[test]
    fn set_keeps_style_and_comment() {
        let mut d = doc(SAMPLE);
        d.set(1, "hostname", &s(&["h.example"])).unwrap();
        d.set(1, "User", &s(&["a b"])).unwrap();
        assert_eq!(
            text(&d),
            SAMPLE
                .replace("HostName=10.0.0.1", "HostName=h.example")
                .replace("User   bob", "User   \"a b\"")
        );
        let mut d = doc("Host a\n  User x   # who\n");
        d.set_args(1, &s(&["y"])).unwrap();
        assert_eq!(text(&d), "Host a\n  User y   # who\n");
    }

    #[test]
    fn set_on_a_directive_without_arguments_keeps_the_comment_apart() {
        let mut d = doc("Host a\n  Port #c\n  User\n");
        d.set_args(1, &s(&["2"])).unwrap();
        d.set_args(2, &s(&["u"])).unwrap();
        assert_eq!(text(&d), "Host a\n  Port 2 #c\n  User u\n");
    }

    #[test]
    fn set_removes_duplicates_and_adds_missing() {
        let mut d = doc("Host a\n  Port 1\n  User x\n  Port 2\n\nHost b\n");
        d.set(1, "Port", &s(&["9"])).unwrap();
        assert_eq!(text(&d), "Host a\n  Port 9\n  User x\n\nHost b\n");
        d.set(1, "IdentityFile", &s(&["~/.ssh/k"])).unwrap();
        d.set(2, "User", &s(&["z"])).unwrap();
        assert_eq!(
            text(&d),
            "Host a\n  Port 9\n  User x\n  IdentityFile ~/.ssh/k\n\nHost b\n  User z\n"
        );
    }

    #[test]
    fn add_copies_indent_and_separator() {
        let mut d = doc("Host a\r\n\tUser = x\r\n\r\nHost b\r\n");
        d.add(1, "LocalForward", &s(&["80", "h:80"])).unwrap();
        d.add(2, "Port", &s(&["1"])).unwrap();
        assert_eq!(
            text(&d),
            "Host a\r\n\tUser = x\r\n\tLocalForward = 80 h:80\r\n\r\nHost b\r\n\tPort 1\r\n"
        );
    }

    #[test]
    fn add_to_global_section() {
        let mut d = doc("Host a\n");
        d.add(0, "IgnoreUnknown", &s(&["UseKeychain"])).unwrap();
        assert_eq!(text(&d), "IgnoreUnknown UseKeychain\n\nHost a\n");
        let mut d = doc("# c\n\nHost a\n");
        d.add(0, "Include", &s(&["x"])).unwrap();
        assert_eq!(text(&d), "# c\nInclude x\n\nHost a\n");
    }

    #[test]
    fn add_without_final_newline() {
        let mut d = doc("Host a\n  User x");
        d.add(1, "Port", &s(&["1"])).unwrap();
        assert_eq!(text(&d), "Host a\n  User x\n  Port 1\n");
    }

    #[test]
    fn remove_directives() {
        let mut d = doc("Host a\n  Port 1\n  User x\n  port 2\n");
        assert_eq!(d.remove(1, "Port").unwrap(), 2);
        assert_eq!(text(&d), "Host a\n  User x\n");
        let mut d = doc("Host a\n  User x\n  # c\n  Port 2\n");
        d.remove_line(3).unwrap();
        assert!(d.remove_line(2).is_err());
        assert_eq!(text(&d), "Host a\n  User x\n  # c\n");
    }

    #[test]
    fn rejects_bad_values() {
        let mut d = doc("Host a\n");
        assert_eq!(d.add(1, "User", &s(&["a\nb"])), Err(EditError::LineBreak));
        assert_eq!(d.add(1, "User", &[]), Err(EditError::NoArgs));
        assert!(matches!(
            d.add(1, "Us er", &s(&["a"])),
            Err(EditError::BadKeyword(_))
        ));
        assert_eq!(d.add(7, "User", &s(&["a"])), Err(EditError::NoSuchBlock(7)));
        assert_eq!(text(&d), "Host a\n");
    }

    #[test]
    fn host_patterns_and_alias_removal() {
        let mut d = doc("Host a b !c # k\n  User x\n");
        d.set_host_patterns(1, &s(&["a", "b", "d e"])).unwrap();
        assert_eq!(text(&d), "Host a b \"d e\" # k\n  User x\n");
        assert_eq!(d.remove_alias(1, "b"), Ok(true));
        assert_eq!(d.remove_alias(1, "zz"), Ok(false));
        assert_eq!(text(&d), "Host a \"d e\" # k\n  User x\n");
        d.remove_alias(1, "a").unwrap();
        assert_eq!(d.remove_alias(1, "d e"), Err(EditError::LastPattern));
        assert_eq!(d.set_host_patterns(0, &s(&["x"])), Err(EditError::NotHost));
    }

    #[test]
    fn delete_block_takes_comments_and_one_blank() {
        let mut d = doc(SAMPLE);
        d.delete_block(1).unwrap();
        assert_eq!(
            text(&d),
            "# top\nInclude config.d/*\n\nHost db\n  Port 22\n\nHost *\n  ServerAliveInterval 30\n"
        );
        let mut d = doc(SAMPLE);
        d.delete_block(3).unwrap();
        assert_eq!(
            text(&d),
            "# top\nInclude config.d/*\n\n# web\nHost web1 web2 # c\n    HostName=10.0.0.1\n\tUser   bob\n\nHost db\n  Port 22\n"
        );
        assert_eq!(d.delete_block(0), Err(EditError::GlobalBlock));
    }

    #[test]
    fn delete_block_without_trailing_blank_and_with_multiple_blanks() {
        let mut d = doc("Host a\n\n\nHost b\n");
        d.delete_block(1).unwrap();
        assert_eq!(text(&d), "\nHost b\n");
        let mut d = doc("Host a\n# keep\n\nHost b\n# gone\nHost c\n");
        d.delete_block(3).unwrap();
        assert_eq!(text(&d), "Host a\n# keep\n\nHost b\n");
        let mut d = doc("Host a\nHost b");
        d.delete_block(2).unwrap();
        assert_eq!(text(&d), "Host a\n");
    }

    #[test]
    fn replace_block_keeps_surroundings() {
        let mut d = doc(SAMPLE);
        d.replace_block(2, "Host db db2\n  Port 2222\n  User q\n\n\n")
            .unwrap();
        assert_eq!(
            text(&d),
            SAMPLE.replace(
                "Host db\n  Port 22\n",
                "Host db db2\n  Port 2222\n  User q\n"
            )
        );
        let mut d = doc("Host a\r\n  X 1\r\n");
        d.replace_block(1, "Host b\n  Y 2").unwrap();
        assert_eq!(text(&d), "Host b\r\n  Y 2\r\n");
        assert_eq!(d.block_text(1).unwrap(), "Host b\r\n  Y 2\r\n");
    }

    #[test]
    fn new_host_goes_before_the_first_catch_all() {
        let mut d = doc(SAMPLE);
        let i = d
            .add_host(&s(&["new"]), &[("HostName".into(), s(&["n.example"]))])
            .unwrap();
        assert_eq!(i, 3);
        assert_eq!(
            text(&d),
            SAMPLE.replace("Host *\n", "Host new\n    HostName n.example\n\nHost *\n")
        );
        let mut d = doc("Host a\n  X 1\n\n# all\nMatch all\n  Y 2\n");
        d.add_host(&s(&["n"]), &[]).unwrap();
        assert_eq!(
            text(&d),
            "Host a\n  X 1\n\nHost n\n\n# all\nMatch all\n  Y 2\n"
        );
    }

    #[test]
    fn new_host_without_catch_all_goes_to_the_end() {
        let mut d = doc("Host a\n  X 1");
        d.add_host(&s(&["b"]), &[("User".into(), s(&["u"]))])
            .unwrap();
        assert_eq!(text(&d), "Host a\n  X 1\n\nHost b\n  User u\n");
        let mut d = Document::default();
        d.add_host(&s(&["b"]), &[]).unwrap();
        assert_eq!(text(&d), "Host b\n");
        let mut d = doc("Host *\n  X 1\n");
        d.insert_block("# n\nHost z\n").unwrap();
        assert_eq!(text(&d), "# n\nHost z\n\nHost *\n  X 1\n");
        assert_eq!(d.insert_block("User x\n"), Err(EditError::NotABlock));
    }

    proptest! {
        #[test]
        fn any_bytes_round_trip(bytes in proptest::collection::vec(any::<u8>(), 0..300)) {
            prop_assert_eq!(Document::parse(&bytes).to_bytes(), bytes);
        }

        #[test]
        fn generated_configs_round_trip(lines in proptest::collection::vec(line_strategy(), 0..20), crlf in any::<bool>(), final_nl in any::<bool>()) {
            let eol = if crlf { "\r\n" } else { "\n" };
            let mut text = lines.join(eol);
            if final_nl { text.push_str(eol); }
            prop_assert_eq!(Document::parse(text.as_bytes()).to_bytes(), text.as_bytes());
        }

        #[test]
        fn set_then_remove_equals_remove(lines in proptest::collection::vec(line_strategy(), 1..20), value in "[a-z ]{1,6}") {
            let original = Document::parse((lines.join("\n") + "\n").as_bytes());
            for b in 1..original.blocks().len() {
                let mut edited = original.clone();
                if edited.set(b, "Port", std::slice::from_ref(&value)).is_ok() {
                    edited.remove(b, "Port").unwrap();
                    let mut plain = original.clone();
                    plain.remove(b, "Port").unwrap();
                    prop_assert_eq!(edited, plain);
                }
            }
        }
    }
}

#[cfg(test)]
mod quoting_tests {
    use super::*;

    #[test]
    fn leading_equals_in_a_value_survives_set_and_add() {
        let mut d = Document::parse(b"Host a\n  User x\n");
        d.set(1, "User", &["=x".to_owned()]).unwrap();
        d.add(1, "Foo", &["=y".to_owned(), "=z".to_owned()])
            .unwrap();
        let again = Document::parse(&d.to_bytes());
        let dirs = again.directives(1);
        assert_eq!(dirs[0].args, ["=x"]);
        assert_eq!(dirs[1].args, ["=y", "=z"]);
    }

    #[test]
    fn header_keywords_cannot_be_added_as_directives() {
        let mut d = Document::parse(b"Host a\n  User x\n");
        assert!(d.add(1, "Host", &["b".to_owned()]).is_err());
        assert!(d.set(1, "match", &["all".to_owned()]).is_err());
        assert_eq!(d.to_bytes(), b"Host a\n  User x\n");
    }
}
