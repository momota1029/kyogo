use std::{collections::BTreeMap, ops::Range};

use serde::{Deserialize, Serialize};

use super::{
    Diagnostic, DiagnosticKind, TexRange,
    lex::{Input, Kind},
    math,
    syntax::{Body, Cursor, Label, Macro, Macros, NodeForm, Stop, TexNode, environment_char},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TexStatement {
    pub environment: String,
    pub title: Vec<TexNode>,
    pub body: Vec<TexNode>,
    pub labels: Vec<Label>,
    pub environment_ranges: Vec<TexRange>,
    pub claim_ranges: Vec<TexRange>,
    pub body_ranges: Vec<TexRange>,
    pub proofs: Vec<TexProof>,
    pub proof_ambiguous: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TexProof {
    pub basis: ProofBasis,
    pub ranges: Vec<TexRange>,
    pub title: Vec<TexNode>,
    pub body: Vec<TexNode>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofBasis {
    Internal,
    Adjacent,
    Reference,
}

pub(super) struct ExternalProof {
    pub title: Vec<TexNode>,
    pub body: Vec<TexNode>,
    pub ranges: Vec<TexRange>,
}

#[derive(Serialize)]
pub(super) struct TheoremDeclaration {
    pub numbered: bool,
    heading: String,
}

#[derive(Default)]
pub(super) struct Document {
    macros: Macros,
    pub environments: BTreeMap<String, TheoremDeclaration>,
    body: bool,
    open: bool,
    closed: bool,
    class: bool,
}

impl Document {
    pub fn statement(&mut self, input: &Input<'_>) -> Result<TexStatement, Diagnostic> {
        let mut cursor = Cursor::new(input);
        self.start_body(&cursor)?;
        let environment = cursor.environment("begin")?;
        if !matches!(environment.as_str(), "theorem" | "lemma" | "definition")
            && !self.environments.contains_key(&environment)
        {
            return Err(cursor.error("statement_environment", format!("unregistered theorem environment {environment}")));
        }
        let title = title(&mut cursor, &self.macros)?;
        let body_start = cursor.position();
        let mut labels = Vec::new();
        let body = nodes(&mut cursor, Stop::Environment, &mut labels, &self.macros)?;
        let body_end = cursor.position();
        let mut proofs = Vec::new();
        let mut claim = 0..input.len;
        if cursor.peek() == Some(Kind::Command("begin")) {
            let start = cursor.index;
            let proof = proof(&mut cursor, &self.macros)?;
            if !proof.title.is_empty() {
                return Err(input.diagnostic(
                    DiagnosticKind::Unsupported, "internal_proof_title",
                    "an internal proof must use the enclosing theorem as its only attribution", start,
                ));
            }
            proofs.push(TexProof { basis: ProofBasis::Internal, ranges: proof.ranges, title: proof.title, body: proof.body });
            cursor.skip();
            claim.end = body_end;
        }
        let close = cursor.position();
        expect_end(&mut cursor, &environment)?;
        let end = cursor.position();
        cursor.skip();
        if cursor.peek().is_some() {
            return Err(cursor.error("statement_boundary", "content follows the statement's closing delimiter"));
        }
        let mut claim_ranges = input.ranges(claim);
        if !proofs.is_empty() {
            claim_ranges.extend(input.ranges(close..end));
        }
        if body.iter().all(|node| matches!(&node.form, NodeForm::Text { text } if text.trim().is_empty())) {
            return Err(cursor.error("empty_statement", "statement has no supported body content"));
        }
        Ok(TexStatement {
            environment, title, body, labels, claim_ranges, proofs, proof_ambiguous: false,
            environment_ranges: input.ranges(0..input.len),
            body_ranges: input.ranges(body_start..body_end),
        })
    }

    pub fn proof(&mut self, input: &Input<'_>) -> Result<ExternalProof, Diagnostic> {
        let mut cursor = Cursor::new(input);
        self.start_body(&cursor)?;
        let proof = proof(&mut cursor, &self.macros)?;
        cursor.skip();
        if cursor.peek().is_some() {
            return Err(cursor.error("proof_boundary", "content follows the proof's closing delimiter"));
        }
        Ok(proof)
    }

    pub fn outside(&mut self, input: &Input<'_>, root: &str) -> Result<Vec<TexNode>, Diagnostic> {
        let mut cursor = Cursor::new(input);
        let mut content = Vec::new();
        cursor.skip();
        while let Some(token) = cursor.peek() {
            let start = cursor.index;
            match token {
                Kind::Command("documentclass" | "usepackage" | "newtheorem" | "newcommand") => {
                    if self.body || self.closed {
                        return Err(cursor.error("preamble_scope", "declarations are supported only in the root preamble"));
                    }
                    self.preamble(&mut cursor, token)?;
                    let ranges = cursor.ranges(start);
                    if ranges.iter().any(|range| range.span.path != root) {
                        return Err(Diagnostic::new(
                            DiagnosticKind::Unsupported, "preamble_scope",
                            "declarations are supported only in the root preamble", ranges,
                        ));
                    }
                }
                Kind::Command("begin" | "end") => {
                    let command = if token == Kind::Command("begin") { "begin" } else { "end" };
                    let env = cursor.environment(command)?;
                    if env == "document" {
                        if command == "begin" && !self.body {
                            self.open = true;
                            self.body = true;
                        } else if command == "end" && self.open && !self.closed {
                            self.closed = true;
                        } else {
                            return Err(cursor.error("document_boundary", "unexpected document delimiter"));
                        }
                    } else if command == "begin" && math::MathMode::environment(&env).is_some() {
                        self.start_body(&cursor)?;
                        cursor.index = start;
                        content.push(self.outside_node(&mut cursor)?);
                    } else {
                        return Err(cursor.error("unsupported_environment", format!("unsupported environment {env}")));
                    }
                }
                Kind::Command("section" | "subsection" | "subsubsection" | "appendix" | "maketitle") => {
                    self.start_body(&cursor)?;
                    cursor.bump();
                    if matches!(token, Kind::Command("section" | "subsection" | "subsubsection")) {
                        cursor.eat(Kind::Character('*'));
                        plain_group(&mut cursor)?;
                    }
                }
                Kind::Command("title" | "author" | "date") if !self.body && !self.closed => {
                    cursor.bump();
                    plain_group(&mut cursor)?;
                }
                _ => {
                    self.start_body(&cursor)?;
                    content.push(self.outside_node(&mut cursor)?);
                }
            }
            cursor.skip();
        }
        Ok(content)
    }

    fn outside_node(&self, cursor: &mut Cursor<'_, '_>) -> Result<TexNode, Diagnostic> {
        Body { nodes: Vec::new(), labels: &mut Vec::new(), macros: &self.macros }.node(cursor, 0)
    }

    fn start_body(&mut self, cursor: &Cursor<'_, '_>) -> Result<(), Diagnostic> {
        if self.closed || self.class && !self.open {
            return Err(cursor.error("document_boundary", "content falls outside the document"));
        }
        self.body = true;
        Ok(())
    }

    fn preamble(&mut self, cursor: &mut Cursor<'_, '_>, token: Kind<'_>) -> Result<(), Diagnostic> {
        let start = cursor.index;
        cursor.bump();
        match token {
            Kind::Command("documentclass") => {
                if self.class || cursor.literal(|ch| ch.is_ascii_alphabetic())? != "article" {
                    return Err(cursor.error("document_class", "only one literal article class is supported"));
                }
                self.class = true;
            }
            Kind::Command("usepackage") => {
                let packages = cursor.literal(|ch| ch.is_ascii_alphabetic() || ch == ',')?;
                if !packages.split(',').all(|package| matches!(package, "amsmath" | "amssymb" | "amsthm")) {
                    return Err(cursor.error("unsupported_package", "only amsmath, amssymb and amsthm are supported"));
                }
            }
            Kind::Command("newtheorem") => {
                cursor.skip_local();
                let numbered = !cursor.eat(Kind::Character('*'));
                let env = cursor.literal(|ch| ch.is_ascii_alphabetic())?;
                if matches!(env.as_str(), "document" | "proof" | "equation" | "align")
                    || self.environments.contains_key(&env)
                {
                    return Err(cursor.error("statement_environment", "reserved or repeated theorem environment"));
                }
                let heading = plain_group(cursor)?;
                self.environments.insert(env, TheoremDeclaration { numbered, heading });
            }
            Kind::Command("newcommand") => {
                cursor.skip();
                cursor.expect(Kind::Character('{'), "macro_definition")?;
                let Some(Kind::Command(name)) = cursor.peek() else {
                    return Err(cursor.error("macro_definition", "expected a literal control word"));
                };
                // A private prefix excludes all supported structural and kernel commands.
                if !name.starts_with("kyogo") || name.len() == "kyogo".len() || self.macros.contains_key(name)
                    || math::builtin(name)
                {
                    return Err(cursor.error("macro_definition", "expected a unique control word beginning with kyogo"));
                }
                cursor.bump();
                cursor.expect(Kind::Character('}'), "macro_definition")?;
                cursor.skip();
                if cursor.eat(Kind::Character('[')) {
                    cursor.expect(Kind::Character('0'), "macro_arity")?;
                    cursor.expect(Kind::Character(']'), "macro_arity")?;
                }
                let form = math::macro_body(cursor)?;
                let index = self.macros.len();
                self.macros.insert(name.into(), Macro { index, form, definition: cursor.ranges(start) });
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

fn plain_group(cursor: &mut Cursor<'_, '_>) -> Result<String, Diagnostic> {
    cursor.skip_local();
    cursor.expect(Kind::Character('{'), "literal_text")?;
    let mut text = String::new();
    while matches!(cursor.peek(), Some(Kind::Space | Kind::Comment))
        || matches!(cursor.peek(), Some(Kind::Character(ch)) if !ch.is_control()
            && !matches!(ch, '{' | '}' | '#' | '&' | '^' | '_' | '~' | '$'))
    {
        if cursor.peek() != Some(Kind::Comment) {
            text.push_str(cursor.input.tokens[cursor.index].text);
        }
        cursor.bump();
    }
    cursor.expect(Kind::Character('}'), "literal_text")?;
    Ok(text.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
}

fn title(cursor: &mut Cursor<'_, '_>, macros: &Macros) -> Result<Vec<TexNode>, Diagnostic> {
    let start = cursor.index;
    cursor.skip_local();
    if !cursor.eat(Kind::Character('[')) {
        cursor.index = start;
        return Ok(Vec::new());
    }
    let body = nodes(cursor, Stop::Title, &mut Vec::new(), macros)?;
    if body.iter().all(|node| matches!(&node.form, NodeForm::Text { text } if text.trim().is_empty())) {
        return Err(cursor.error("empty_title", "explicit titles must contain supported text"));
    }
    cursor.expect(Kind::Character(']'), "title_boundary")?;
    Ok(body)
}

fn nodes(
    cursor: &mut Cursor<'_, '_>, stop: Stop, labels: &mut Vec<Label>, macros: &Macros,
) -> Result<Vec<TexNode>, Diagnostic> {
    let mut body = Body { nodes: Vec::new(), labels, macros };
    body.parse(cursor, stop)?;
    Ok(body.nodes)
}

fn proof(cursor: &mut Cursor<'_, '_>, macros: &Macros) -> Result<ExternalProof, Diagnostic> {
    let start = cursor.index;
    if cursor.environment("begin")? != "proof" {
        return Err(cursor.error("nested_statement", "nested statements and unknown environments need their own scope"));
    }
    let title = title(cursor, macros)?;
    let mut labels = Vec::new();
    let body = nodes(cursor, Stop::Environment, &mut labels, macros)?;
    expect_end(cursor, "proof")?;
    if !labels.is_empty() || labelled_math(&title) || labelled_math(&body) {
        return Err(cursor.error("proof_label", "labels inside proofs are outside the statement profile"));
    }
    Ok(ExternalProof { title, body, ranges: cursor.ranges(start) })
}

fn labelled_math(nodes: &[TexNode]) -> bool {
    nodes.iter().any(|node| match &node.form {
        NodeForm::Math { formula } => formula.rows.iter().any(|row| row.label.is_some()),
        NodeForm::Group { body } | NodeForm::Command { body, .. } => labelled_math(body),
        _ => false,
    })
}

fn expect_end(cursor: &mut Cursor<'_, '_>, expected: &str) -> Result<(), Diagnostic> {
    cursor.expect(Kind::Command("end"), "environment_boundary")?;
    if cursor.literal(environment_char)? != expected {
        return Err(cursor.error("environment_boundary", format!("expected closing delimiter for {expected}")));
    }
    Ok(())
}

pub(super) fn raw(ranges: &[TexRange], sources: &std::collections::BTreeMap<&str, (&str, crate::ObjectId)>) -> String {
    ranges.iter().map(|range| {
        let bytes: Range<usize> = range.span.start as usize..range.span.end as usize;
        &sources[range.span.path.as_str()].0[bytes]
    }).collect()
}
