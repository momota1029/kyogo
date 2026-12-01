use std::collections::BTreeMap;

use serde::Serialize;

use super::{
    Diagnostic, DiagnosticKind, TexRange, TexRegistration, TexTarget, UnitKey,
    math::{Atom, MathMode, MathRow},
    syntax::{Label, MacroUse, NodeForm, ReferenceKind, TexNode},
};

#[derive(Clone, Debug, Serialize)]
pub struct Equation {
    pub label: Label,
    pub target: Option<TexTarget>,
    pub mode: MathMode,
    pub row: usize,
    pub cells: Vec<Vec<Atom>>,
    pub macros: Vec<MacroUse>,
    pub ranges: Vec<TexRange>,
}

#[derive(Clone)]
struct Definition {
    target: Option<TexTarget>,
    ranges: Vec<TexRange>,
}

pub(super) struct Resolver<'a> {
    registration: &'a TexRegistration,
    definitions: BTreeMap<String, Vec<Definition>>,
    equations: Vec<Equation>,
}

impl<'a> Resolver<'a> {
    pub fn new(registration: &'a TexRegistration) -> Self {
        Self { registration, definitions: BTreeMap::new(), equations: Vec::new() }
    }

    fn define(&mut self, label: &Label, target: Option<TexTarget>) {
        self.definitions.entry(label.key.clone()).or_default().push(Definition {
            target, ranges: label.ranges.clone(),
        });
    }

    pub fn statement(&mut self, labels: &[Label], unit: Option<&UnitKey>) {
        for label in labels {
            self.define(label, unit.cloned().map(|unit| TexTarget::Statement { unit }));
        }
    }

    pub fn formulas(&mut self, nodes: &[TexNode]) {
        for node in nodes {
            match &node.form {
                NodeForm::Group { body } | NodeForm::Command { body, .. } => self.formulas(body),
                NodeForm::Math { formula } => {
                    for (row, math) in formula.rows.iter().enumerate() {
                        if let Some(label) = &math.label {
                            let target = self.registration.equation_ids.get(&label.key).map(|local| {
                                let unit = UnitKey {
                                    artifact: self.registration.artifact.clone(), unit: format!("tex-eq.{local}"),
                                };
                                TexTarget::Equation { unit, local: local.clone() }
                            });
                            self.define(label, target.clone());
                            self.equations.push(Equation {
                                label: label.clone(), target, row, mode: formula.mode,
                                cells: math.cells.clone(), ranges: math.ranges.clone(),
                                macros: formula.macros.iter().filter(|item| item.invocation.iter().all(|part| {
                                    math.ranges.iter().any(|range| super::rename::contains(range, part))
                                })).cloned().collect(),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub fn finish(&mut self) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        for (key, definitions) in &self.definitions {
            if definitions.len() > 1 {
                diagnostics.push(Diagnostic::new(
                    DiagnosticKind::Ambiguous, "duplicate_label", format!("duplicate TeX label {key}"),
                    definitions.iter().flat_map(|definition| definition.ranges.clone()).collect(),
                ));
            }
        }
        for equation in &mut self.equations {
            if equation.target.is_none() {
                diagnostics.push(Diagnostic::new(
                    DiagnosticKind::Unsupported, "unregistered_equation",
                    format!("equation label {} needs a registered local ID", equation.label.key),
                    equation.label.ranges.clone(),
                ));
            } else if self.definitions[&equation.label.key].len() != 1 {
                equation.target = None;
            }
        }
        diagnostics
    }

    pub fn equations(self) -> Vec<Equation> {
        self.equations
    }

    pub fn nodes(&self, nodes: &mut [TexNode], diagnostics: &mut Vec<Diagnostic>) {
        for node in nodes {
            match &mut node.form {
                NodeForm::Group { body } | NodeForm::Command { body, .. } => self.nodes(body, diagnostics),
                NodeForm::Reference { command, key, target } => {
                    match self.reference(*command, key, &node.ranges) {
                        Ok(resolved) => *target = Some(resolved),
                        Err(diagnostic) => diagnostics.push(diagnostic),
                    }
                }
                _ => {}
            }
        }
    }

    fn reference(
        &self, command: ReferenceKind, key: &str, ranges: &[TexRange],
    ) -> Result<TexTarget, Diagnostic> {
        let diagnostic = |kind, code, message| Diagnostic::new(kind, code, message, ranges.to_vec());
        if command == ReferenceKind::Cite {
            return self.registration.citation_ids.get(key).map(|local| TexTarget::Citation {
                artifact: self.registration.artifact.clone(), local: local.clone(),
            }).ok_or_else(|| diagnostic(
                DiagnosticKind::Unsupported, "unregistered_citation", format!("citation key {key} needs a registered local ID"),
            ));
        }
        let Some(definitions) = self.definitions.get(key) else {
            return Err(diagnostic(DiagnosticKind::Ambiguous, "unresolved_reference", format!("unresolved reference {key}")));
        };
        let [definition] = definitions.as_slice() else {
            return Err(diagnostic(DiagnosticKind::Ambiguous, "ambiguous_reference", format!("reference {key} has multiple definitions")));
        };
        match &definition.target {
            Some(target) if command == ReferenceKind::Ref || matches!(target, TexTarget::Equation { .. }) => {
                Ok(target.clone())
            }
            Some(_) => Err(diagnostic(DiagnosticKind::Unsupported, "reference_kind", format!("eqref requires a numbered equation: {key}"))),
            None => Err(diagnostic(DiagnosticKind::Ambiguous, "unconfirmed_target", format!("reference target {key} has no confirmed identity"))),
        }
    }
}

pub(super) fn title_reference(nodes: &[TexNode], references: &mut Vec<(ReferenceKind, Option<TexTarget>)>) {
    for node in nodes {
        match &node.form {
            NodeForm::Group { body } | NodeForm::Command { body, .. } => title_reference(body, references),
            NodeForm::Reference { command, target, .. } => references.push((*command, target.clone())),
            _ => {}
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum NormalNode<'a> {
    Text { text: &'a str },
    Group { body: Vec<NormalNode<'a>> },
    Command { name: &'a str, body: Vec<NormalNode<'a>> },
    Math { mode: MathMode, rows: Vec<NormalRow<'a>> },
    Reference { command: ReferenceKind, target: &'a TexTarget },
}

#[derive(Serialize)]
pub(super) struct NormalRow<'a> {
    cells: &'a [Vec<Atom>],
    local: Option<&'a str>,
}

impl<'a> NormalRow<'a> {
    fn new(row: &'a MathRow, ids: &'a BTreeMap<String, String>) -> Self {
        Self { cells: &row.cells, local: row.label.as_ref().map(|label| ids[&label.key].as_str()) }
    }
}

pub(super) fn normal<'a>(
    nodes: &'a [TexNode], ids: &'a BTreeMap<String, String>, references: &mut BTreeMap<String, UnitKey>,
) -> Vec<NormalNode<'a>> {
    nodes.iter().map(|node| match &node.form {
        NodeForm::Text { text } => NormalNode::Text { text },
        NodeForm::Group { body } => NormalNode::Group { body: normal(body, ids, references) },
        NodeForm::Command { name, body } => NormalNode::Command { name, body: normal(body, ids, references) },
        NodeForm::Math { formula } => NormalNode::Math {
            mode: formula.mode, rows: formula.rows.iter().map(|row| NormalRow::new(row, ids)).collect(),
        },
        NodeForm::Reference { command, key, target } => {
            let target = target.as_ref().expect("only resolved claims are captured");
            if let TexTarget::Statement { unit } | TexTarget::Equation { unit, .. } = target {
                references.insert(key.clone(), unit.clone());
            }
            NormalNode::Reference { command: *command, target }
        }
    }).collect()
}
