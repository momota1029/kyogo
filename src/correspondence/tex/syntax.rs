use std::{collections::BTreeMap, ops::Range};

use serde::{Deserialize, Serialize};

use super::{
    Diagnostic, DiagnosticKind, TexRange, TexTarget,
    lex::{Input, Kind, trivia},
    math::{self, Formula, MathMode},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TexNode {
    pub ranges: Vec<TexRange>,
    pub form: NodeForm,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeForm {
    Text { text: String },
    Group { body: Vec<TexNode> },
    Command { name: String, body: Vec<TexNode> },
    Math { formula: Formula },
    Reference { command: ReferenceKind, key: String, target: Option<TexTarget> },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    Ref,
    Eqref,
    Cite,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Label {
    pub key: String,
    pub ranges: Vec<TexRange>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MacroUse {
    pub name: String,
    pub definition_index: usize,
    pub invocation: Vec<TexRange>,
    pub definition: Vec<TexRange>,
}

pub(super) struct Macro {
    pub index: usize,
    pub form: Vec<math::Atom>,
    pub definition: Vec<TexRange>,
}

pub(super) type Macros = BTreeMap<String, Macro>;

pub(super) struct Cursor<'a, 's> {
    pub input: &'a Input<'s>,
    pub index: usize,
}

impl<'a, 's> Cursor<'a, 's> {
    pub fn new(input: &'a Input<'s>) -> Self {
        Self { input, index: 0 }
    }

    pub fn peek(&self) -> Option<Kind<'s>> {
        self.input.tokens.get(self.index).map(|token| token.kind.clone())
    }

    pub fn bump(&mut self) -> Option<Kind<'s>> {
        let token = self.peek()?;
        self.index += 1;
        Some(token)
    }

    pub fn eat(&mut self, kind: Kind<'_>) -> bool {
        if self.peek() == Some(kind) {
            self.index += 1;
            return true;
        }
        false
    }

    pub fn skip(&mut self) {
        while self.peek().as_ref().is_some_and(trivia) {
            self.index += 1;
        }
    }

    pub fn skip_local(&mut self) {
        while matches!(self.peek(), Some(Kind::Space | Kind::Comment)) {
            self.index += 1;
        }
    }

    pub fn error(&self, code: &'static str, message: impl Into<String>) -> Diagnostic {
        self.input.diagnostic(DiagnosticKind::Unsupported, code, message, self.index)
    }

    pub fn expect(&mut self, kind: Kind<'_>, code: &'static str) -> Result<(), Diagnostic> {
        if self.eat(kind.clone()) {
            Ok(())
        } else {
            Err(self.error(code, format!("expected {kind:?}")))
        }
    }

    pub fn position(&self) -> usize {
        self.input.tokens.get(self.index).map_or(self.input.len, |token| token.bytes.start)
    }

    pub fn bytes(&self, start: usize) -> Range<usize> {
        if start == self.index {
            return self.position()..self.position();
        }
        self.input.tokens[start].bytes.start..self.input.tokens[self.index - 1].bytes.end
    }

    pub fn ranges(&self, start: usize) -> Vec<TexRange> {
        self.input.ranges(self.bytes(start))
    }

    pub fn literal(&mut self, valid: impl Fn(char) -> bool) -> Result<String, Diagnostic> {
        self.skip_local();
        self.expect(Kind::Character('{'), "literal_argument")?;
        let start = self.index;
        let mut value = String::new();
        while let Some(Kind::Character(ch)) = self.peek() {
            if !valid(ch) {
                break;
            }
            self.index += 1;
            value.push(ch);
        }
        if start == self.index || !self.eat(Kind::Character('}')) {
            return Err(self.error("literal_argument", "expected one nonempty literal argument"));
        }
        Ok(value)
    }

    pub fn environment(&mut self, command: &'static str) -> Result<String, Diagnostic> {
        self.expect(Kind::Command(command), "environment_boundary")?;
        self.literal(environment_char)
    }

    pub fn label(&mut self) -> Result<Label, Diagnostic> {
        let start = self.index;
        self.expect(Kind::Command("label"), "label")?;
        let key = self.literal(key_char)?;
        Ok(Label { key, ranges: self.ranges(start) })
    }
}

pub(super) fn environment_char(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '*'
}

pub(super) fn key_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, ':' | '.' | '_' | '-' | '/')
}

const MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug)]
pub(super) enum Stop {
    Environment,
    Group,
    Title,
}

pub(super) struct Body<'a> {
    pub nodes: Vec<TexNode>,
    pub labels: &'a mut Vec<Label>,
    pub macros: &'a Macros,
}

impl Body<'_> {
    pub fn parse(&mut self, cursor: &mut Cursor<'_, '_>, stop: Stop) -> Result<(), Diagnostic> {
        self.nodes = self.nodes(cursor, stop, 0)?;
        Ok(())
    }

    fn nodes(
        &mut self, cursor: &mut Cursor<'_, '_>, stop: Stop, depth: usize,
    ) -> Result<Vec<TexNode>, Diagnostic> {
        if depth >= MAX_DEPTH {
            return Err(cursor.error("nesting_limit", "TeX group nesting exceeds the profile limit"));
        }
        let mut nodes = Vec::new();
        while let Some(kind) = cursor.peek() {
            if matches!(
                (stop, &kind),
                (Stop::Environment, Kind::Command("begin" | "end"))
                    | (Stop::Group, Kind::Character('}'))
                    | (Stop::Title, Kind::Character(']'))
            ) {
                if let Kind::Command("begin") = kind {
                    let start = cursor.index;
                    let env = cursor.environment("begin")?;
                    cursor.index = start;
                    if MathMode::environment(&env).is_some() {
                        nodes.push(self.node(cursor, depth)?);
                        continue;
                    }
                }
                break;
            }
            match kind {
                Kind::Command("label") if depth == 0 && matches!(stop, Stop::Environment) => {
                    self.labels.push(cursor.label()?);
                }
                _ => nodes.push(self.node(cursor, depth)?),
            }
        }
        Ok(nodes)
    }

    pub(super) fn node(&mut self, cursor: &mut Cursor<'_, '_>, depth: usize) -> Result<TexNode, Diagnostic> {
        let start = cursor.index;
        let form = match cursor.peek().unwrap() {
            Kind::Character('{') => {
                cursor.bump();
                NodeForm::Group { body: self.group(cursor, depth)? }
            }
            Kind::Character('$') | Kind::Command("(" | "[" | "begin") => {
                NodeForm::Math { formula: math::parse(cursor, self.macros)? }
            }
            Kind::Command(name @ ("ref" | "eqref" | "cite")) => {
                cursor.bump();
                let key = cursor.literal(key_char)?;
                let command = match name {
                    "ref" => ReferenceKind::Ref,
                    "eqref" => ReferenceKind::Eqref,
                    _ => ReferenceKind::Cite,
                };
                NodeForm::Reference { command, key, target: None }
            }
            Kind::Command(name @ ("emph" | "textbf" | "textit")) => {
                cursor.bump();
                cursor.skip_local();
                cursor.expect(Kind::Character('{'), "command_argument")?;
                NodeForm::Command { name: name.into(), body: self.group(cursor, depth)? }
            }
            Kind::Command("%" | "&" | "#" | "_" | "$" | "{" | "}" | " ") => {
                let text = cursor.input.tokens[cursor.index].text.into();
                cursor.bump();
                NodeForm::Text { text }
            }
            Kind::Character(ch) if plain(ch) => text(cursor),
            Kind::Space | Kind::Comment | Kind::Boundary => text(cursor),
            Kind::Command(name) => {
                return Err(cursor.error("unsupported_command", format!("unsupported command \\{name}")));
            }
            _ => return Err(cursor.error("unsupported_text", "unsupported TeX token in text")),
        };
        Ok(TexNode { ranges: cursor.ranges(start), form })
    }

    fn group(&mut self, cursor: &mut Cursor<'_, '_>, depth: usize) -> Result<Vec<TexNode>, Diagnostic> {
        let body = self.nodes(cursor, Stop::Group, depth + 1)?;
        cursor.expect(Kind::Character('}'), "group_boundary")?;
        Ok(body)
    }
}

fn plain(ch: char) -> bool {
    !ch.is_control() && !matches!(ch, '{' | '}' | '$' | '#' | '&' | '_' | '^' | '~' | '[' | ']')
}

fn text(cursor: &mut Cursor<'_, '_>) -> NodeForm {
    let mut text = String::new();
    while let Some(token) = cursor.input.tokens.get(cursor.index) {
        match token.kind {
            Kind::Character(ch) if plain(ch) => text.push(ch),
            Kind::Space => text.push_str(token.text),
            Kind::Comment => {}
            Kind::Boundary => text.push(' '),
            _ => break,
        }
        cursor.index += 1;
    }
    NodeForm::Text { text }
}
