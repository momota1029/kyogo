use std::{collections::BTreeMap, ops::Range};

use tojihimo::{Snapshot, SourceSpan as ScannedSpan};

use crate::{ObjectId, correspondence::SourceSpan};

use super::{Diagnostic, DiagnosticKind, TexRange};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Kind<'a> {
    Command(&'a str),
    Character(char),
    Space,
    Comment,
    Boundary,
}

#[derive(Clone, Debug)]
pub(super) struct Token<'a> {
    pub kind: Kind<'a>,
    pub text: &'a str,
    pub bytes: Range<usize>,
}

struct Piece<'a> {
    text: &'a str,
    start: usize,
    position: TexRange,
}

pub(super) struct Input<'a> {
    pieces: Vec<Piece<'a>>,
    pub tokens: Vec<Token<'a>>,
    pub len: usize,
}

impl<'a> Input<'a> {
    pub fn new(
        snapshot: &'a Snapshot,
        sources: &BTreeMap<&str, (&'a str, ObjectId)>,
        indices: impl IntoIterator<Item = usize>,
    ) -> Self {
        let mut input = Self { pieces: Vec::new(), tokens: Vec::new(), len: 0 };
        let mut previous: Option<&ScannedSpan> = None;
        for occurrence in indices {
            let span = &snapshot.traversal[occurrence];
            let (file, file_hash) = sources[span.source_path.as_str()];
            let text = &file[span.range.start..span.range.end];
            if let Some(previous) = previous {
                if previous.source_path != span.source_path || previous.range.end != span.range.start {
                    input.tokens.push(Token {
                        kind: Kind::Boundary, text: "", bytes: input.len..input.len,
                    });
                }
            }
            input.pieces.push(Piece {
                text,
                start: input.len,
                position: TexRange {
                    traversal: occurrence,
                    span: SourceSpan {
                        path: span.source_path.clone(), file_hash,
                        start: span.range.start as u64, end: span.range.end as u64,
                    },
                },
            });
            tokenize(text, input.len, &mut input.tokens);
            input.len += text.len();
            previous = Some(span);
        }
        input
    }

    pub fn ranges(&self, bytes: Range<usize>) -> Vec<TexRange> {
        if bytes.is_empty() {
            return Vec::new();
        }
        ranges(&self.pieces, bytes)
    }

    pub fn diagnostic(
        &self, kind: DiagnosticKind, code: &'static str, message: impl Into<String>, at: usize,
    ) -> Diagnostic {
        let bytes = self.tokens.get(at).map(|token| token.bytes.clone())
            .filter(|bytes| !bytes.is_empty());
        let ranges = if let Some(bytes) = bytes {
            self.ranges(bytes)
        } else {
            let position = self.tokens.get(at).map_or(self.len, |token| token.bytes.start);
            let mut ranges = self.ranges(position.saturating_sub(1)..position);
            for range in &mut ranges {
                range.span.start = range.span.end;
            }
            ranges
        };
        Diagnostic::new(kind, code, message, ranges)
    }
}

fn ranges(pieces: &[Piece<'_>], bytes: Range<usize>) -> Vec<TexRange> {
    let first = pieces.partition_point(|piece| piece.start + piece.text.len() <= bytes.start);
    pieces[first..].iter().take_while(|piece| piece.start < bytes.end).map(|piece| {
        let mut position = piece.position.clone();
        let start = bytes.start.saturating_sub(piece.start);
        let end = (bytes.end - piece.start).min(piece.text.len());
        position.span.end = position.span.start + end as u64;
        position.span.start += start as u64;
        position
    }).collect()
}

pub(super) fn tokenize<'a>(text: &'a str, offset: usize, tokens: &mut Vec<Token<'a>>) {
    let mut chars = text.char_indices().peekable();
    while let Some((start, character)) = chars.next() {
        let kind = match character {
            '\\' => {
                let name = start + 1;
                if chars.peek().is_some_and(|(_, ch)| ch.is_ascii_alphabetic()) {
                    while chars.next_if(|(_, ch)| ch.is_ascii_alphabetic()).is_some() {}
                } else {
                    chars.next();
                }
                let end = chars.peek().map_or(text.len(), |&(index, _)| index);
                Kind::Command(&text[name..end])
            }
            '%' => {
                while chars.next_if(|(_, ch)| !matches!(ch, '\n' | '\r')).is_some() {}
                if chars.next_if(|(_, ch)| *ch == '\r').is_some() {
                    chars.next_if(|(_, ch)| *ch == '\n');
                } else {
                    chars.next_if(|(_, ch)| *ch == '\n');
                }
                Kind::Comment
            }
            ' ' | '\t' | '\n' | '\r' => Kind::Space,
            ch => Kind::Character(ch),
        };
        let end = chars.peek().map_or(text.len(), |&(index, _)| index);
        tokens.push(Token { kind, text: &text[start..end], bytes: offset + start..offset + end });
    }
}

pub(super) fn trivia(kind: &Kind<'_>) -> bool {
    matches!(kind, Kind::Space | Kind::Comment | Kind::Boundary)
}
