use std::collections::{BTreeMap, BTreeSet};

use crate::{ObjectId, Result, schema::canonical_json};
use crate::correspondence::{RenameNamespace, ResolvedClaim, ResolvedName};

use super::{
    Atom, Equation, Formula, Label, MacroUse, MathMode, NodeForm, TexNode, TexRange,
    TexStatement, TexTarget, TexTerm, UnitKey, extract::raw, lex::{Kind, tokenize}, resolve::normal,
};

type Sources<'a> = BTreeMap<&'a str, (&'a str, ObjectId)>;

pub(super) fn contains(container: &TexRange, part: &TexRange) -> bool {
    container.traversal == part.traversal && container.span.path == part.span.path
        && container.span.start <= part.span.start && part.span.end <= container.span.end
}

struct Names<'a> {
    unit: &'a UnitKey,
    claim: &'a [TexRange],
    sources: &'a Sources<'a>,
    names: Vec<ResolvedName>,
    definitions: BTreeMap<usize, (String, String)>,
    equations: Option<&'a BTreeMap<String, String>>,
    terms: BTreeMap<&'a str, &'a str>,
    next_formula: usize,
}

impl Names<'_> {
    fn push(
        &mut self, namespace: RenameNamespace, identity: &str, spelling: &str,
        ranges: &[TexRange], offset: usize, scope: &str,
    ) -> Option<()> {
        let [part] = ranges else { return None };
        let mut start = 0;
        for range in self.claim {
            if contains(range, part) {
                start += usize::try_from(part.span.start - range.span.start).ok()? + offset;
                self.names.push(ResolvedName {
                    namespace, scope: scope.into(), identity: identity.into(),
                    spelling: spelling.into(), canonical: None, bytes: (start, start + spelling.len()),
                });
                return Some(());
            }
            start += usize::try_from(range.span.end - range.span.start).ok()?;
        }
        None
    }

    fn key(
        &mut self, namespace: RenameNamespace, id: &str, key: &str, ranges: &[TexRange],
    ) -> Option<()> {
        // The parser checked that the exact literal key occupies the final braces.
        let text = raw(ranges, self.sources);
        let end = text.strip_suffix('}')?.strip_suffix(key)?;
        end.strip_suffix('{')?;
        self.push(namespace, id, key, ranges, end.len(), &self.unit.artifact)
    }

    fn label(&mut self, id: &str, label: &Label) -> Option<()> {
        self.key(RenameNamespace::TexLabel, id, &label.key, &label.ranges)
    }

    fn macro_use(&mut self, item: &MacroUse) -> Option<()> {
        let spelling = format!("\\{}", item.name);
        let definition = raw(&item.definition, self.sources);
        let (head, tail) = definition.split_once(&spelling)?;
        let id = item.definition_index;
        self.definitions.insert(id, (head.into(), tail.into()));
        self.push(RenameNamespace::TexMacro, &id.to_string(), &item.name, &item.invocation, 1, &self.unit.artifact)
    }

    fn nodes(&mut self, nodes: &mut [TexNode]) -> Option<()> {
        for node in nodes {
            match &mut node.form {
                NodeForm::Reference { key, target, .. } => {
                    let (namespace, identity) = match target.as_ref()? {
                        TexTarget::Statement { unit } | TexTarget::Equation { unit, .. } => {
                            if unit.artifact != self.unit.artifact {
                                return None;
                            }
                            (RenameNamespace::TexLabel, &unit.unit)
                        }
                        TexTarget::Citation { artifact, local } => {
                            if artifact != &self.unit.artifact {
                                return None;
                            }
                            (RenameNamespace::TexCitation, local)
                        }
                    };
                    self.key(namespace, identity, key, &node.ranges)?;
                }
                NodeForm::Group { body } | NodeForm::Command { body, .. } => self.nodes(body)?,
                NodeForm::Math { formula } => {
                    for item in &formula.macros {
                        self.macro_use(item)?;
                    }
                    let index = self.next_formula;
                    self.next_formula += 1;
                    self.binder(formula, &node.ranges, index)?;
                    for row in &formula.rows {
                        if let Some(label) = &row.label {
                            let id = &self.equations?[&label.key];
                            self.label(&format!("tex-eq.{id}"), label)?;
                        }
                    }
                }
                NodeForm::Text { text } => self.terms(text, &node.ranges)?,
            }
        }
        Some(())
    }

    fn binder(&mut self, formula: &mut Formula, ranges: &[TexRange], index: usize) -> Option<()> {
        if formula.mode != MathMode::Inline || !formula.macros.is_empty() {
            return Some(());
        }
        let [row] = formula.rows.as_mut_slice() else { return Some(()) };
        let [cell] = row.cells.as_mut_slice() else { return Some(()) };
        let Some(name) = quantified_variable(cell) else { return Some(()) };
        let text = raw(ranges, self.sources);
        let mut tokens = Vec::new();
        tokenize(&text, 0, &mut tokens);
        let offsets: Vec<_> = tokens.iter().filter_map(|token| match token.kind {
            Kind::Character(ch) if ch == name => Some(token.bytes.start),
            _ => None,
        }).collect();
        let spelling = name.to_string();
        let occurrences: Vec<_> = cell.iter_mut().filter_map(|atom| match atom {
            Atom::Symbol { text } if text == &spelling => Some(text),
            _ => None,
        }).collect();
        if offsets.len() != occurrences.len() {
            return None;
        }
        let scope = format!("{}.formula.{index}", self.unit.unit);
        for (offset, word) in offsets.into_iter().zip(occurrences) {
            self.push(RenameNamespace::TexBinder, "binder.0", &spelling, ranges, offset, &scope)?;
            *word = "\0".into();
        }
        Some(())
    }

    fn terms(&mut self, text: &mut String, ranges: &[TexRange]) -> Option<()> {
        if self.terms.is_empty() {
            return Some(());
        }
        let matches: Vec<_> = words(text).filter_map(|(start, word)| {
            self.terms.get(word).map(|&id| (start, word.to_owned(), id))
        }).collect();
        if !matches.is_empty() && raw(ranges, self.sources) != *text {
            return None;
        }
        for (start, word, id) in matches.into_iter().rev() {
            self.push(RenameNamespace::TexTerm, id, &word, ranges, start, &self.unit.unit)?;
            text.replace_range(start..start + word.len(), &format!("\0{id}\0"));
        }
        Some(())
    }

    fn finish(mut self, normalized: &str, guard: ObjectId) -> Result<Option<ResolvedClaim>> {
        self.names.sort_by_key(|name| name.bytes);
        Ok(Some(ResolvedClaim {
            shape: canonical_json(&(
                normalized, guard, self.definitions, self.terms.values().collect::<BTreeSet<_>>(),
            ))?,
            names: self.names,
        }))
    }
}

pub(super) fn statement(
    unit: &UnitKey, statement: &TexStatement, sources: &Sources<'_>,
    equations: &BTreeMap<String, String>, guard: ObjectId, terms: &[TexTerm],
) -> Result<Option<ResolvedClaim>> {
    let mut concepts = BTreeSet::new();
    let mut spellings = BTreeMap::new();
    for term in terms.iter().filter(|term| term.unit == *unit) {
        if term.spelling.is_empty() || !term.spelling.chars().all(char::is_alphabetic)
            || crate::correspondence::model::validate_id("concept", &term.concept).is_err()
            || !concepts.insert(&term.concept)
            || spellings.insert(term.spelling.as_str(), term.concept.as_str()).is_some()
        {
            return Ok(None);
        }
    }
    let mut names = Names {
        unit, claim: &statement.claim_ranges, sources,
        names: Vec::new(), definitions: BTreeMap::new(), equations: Some(equations),
        terms: spellings, next_formula: 0,
    };
    let mut title = statement.title.clone();
    let mut body = statement.body.clone();
    let complete = (|| {
        names.nodes(&mut title)?;
        names.nodes(&mut body)?;
        for label in &statement.labels {
            names.label(&unit.unit, label)?;
        }
        Some(())
    })();
    if complete.is_none() {
        return Ok(None);
    }
    let mut references = BTreeMap::new();
    let normalized = canonical_json(&(
        &statement.environment, normal(&title, equations, &mut references),
        normal(&body, equations, &mut references),
    ))?;
    names.finish(&normalized, guard)
}

pub(super) fn equation(
    unit: &UnitKey, equation: &Equation, sources: &Sources<'_>, normalized: &str,
    guard: ObjectId,
) -> Result<Option<ResolvedClaim>> {
    let mut names = Names {
        unit, claim: &equation.ranges, sources,
        names: Vec::new(), definitions: BTreeMap::new(), equations: None,
        terms: BTreeMap::new(), next_formula: 0,
    };
    if names.label(&unit.unit, &equation.label).is_none() {
        return Ok(None);
    }
    for item in &equation.macros {
        if names.macro_use(item).is_none() {
            return Ok(None);
        }
    }
    names.finish(normalized, guard)
}

/// A whole document guard catches references retargeted outside the compared closure.
pub(super) fn coverage(
    view: &super::TexObservation, outside: &[TexNode], registration: &super::TexRegistration,
    declarations: &BTreeMap<String, super::extract::TheoremDeclaration>,
) -> Result<Option<ObjectId>> {
    if !view.complete || !view.proof_diagnostics.is_empty() || !view.ambiguous_ids.is_empty()
        || view.candidates.iter().any(|candidate| {
            candidate.unit.is_none() || candidate.statement.is_none() || !candidate.diagnostics.is_empty()
        })
    {
        return Ok(None);
    }
    fn references<'a>(nodes: &'a [TexNode], out: &mut Vec<(super::ReferenceKind, &'a TexTarget)>) {
        for node in nodes {
            match &node.form {
                NodeForm::Reference { command, target: Some(target), .. } => out.push((*command, target)),
                NodeForm::Group { body } | NodeForm::Command { body, .. } => references(body, out),
                _ => {}
            }
        }
    }
    let mut document_refs = Vec::new();
    references(outside, &mut document_refs);
    let units: BTreeMap<_, _> = view.candidates.iter().map(|candidate| {
        let statement = candidate.statement.as_ref().unwrap();
        let mut claim_refs = Vec::new();
        references(&statement.title, &mut claim_refs);
        references(&statement.body, &mut claim_refs);
        for proof in &statement.proofs {
            references(&proof.title, &mut claim_refs);
            references(&proof.body, &mut claim_refs);
        }
        (candidate.unit.as_ref().unwrap().unit.as_str(), claim_refs)
    }).collect();
    let equations: std::collections::BTreeSet<_> = registration.equation_ids.values().collect();
    let citations: std::collections::BTreeSet<_> = registration.citation_ids.values().collect();
    let shape = canonical_json(&(document_refs, units, equations, citations, declarations))?;
    Ok(Some(ObjectId::digest(shape.as_bytes())))
}

fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut first = 0;
    text.char_indices().chain([(text.len(), ' ')]).filter_map(move |(end, ch)| {
        if ch.is_alphanumeric() || ch == '_' {
            return None;
        }
        let word = (first < end).then(|| (first, &text[first..end]));
        first = end + ch.len_utf8();
        word
    })
}

fn quantified_variable(atoms: &[Atom]) -> Option<char> {
    fn symbol(atom: &Atom) -> &str {
        match atom {
            Atom::Symbol { text } => text,
            _ => "",
        }
    }

    fn expression(atoms: &[Atom]) -> bool {
        !atoms.is_empty() && atoms.len() % 2 == 1 && atoms.iter().enumerate().all(|(i, atom)| {
            if i % 2 == 0 {
                matches!(atom, Atom::Number { .. }) || variable(symbol(atom)).is_some()
            } else {
                matches!(symbol(atom), "+" | "-" | "*")
            }
        })
    }

    fn variable(text: &str) -> Option<char> {
        let [letter] = text.as_bytes() else { return None };
        letter.is_ascii_alphabetic().then_some(char::from(*letter))
    }

    let [quantifier, binder, comma, body @ ..] = atoms else { return None };
    if !matches!(symbol(quantifier), "∀" | "∃") || symbol(comma) != "," {
        return None;
    }
    let mut operands = body.split(|atom| matches!(symbol(atom), "=" | "<" | ">" | "≤" | "≥" | "≠"));
    let (Some(left), Some(right), None) = (operands.next(), operands.next(), operands.next()) else {
        return None;
    };
    (expression(left) && expression(right)).then(|| variable(symbol(binder))).flatten()
}
