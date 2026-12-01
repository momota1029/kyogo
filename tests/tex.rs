use std::{
    collections::BTreeMap,
    fs,
    path::Path,
};

use kyogo::correspondence::tex::{
    DiagnosticKind, MathMode, NodeForm, ProofBasis, TexObservation, TexRange, TexRegistration, TexTarget, observe,
};
use sha2::{Digest, Sha256};
use tojihimo::{UnitKind, tex::ScanOptions, v3::{self, ConfirmedMap, EntryKind, Patch}};

const JA: &[(&str, &str)] = &[
    ("ja/main.tex", include_str!("fixtures/tex/ja/main.tex")),
    ("ja/other.tex", include_str!("fixtures/tex/ja/other.tex")),
    ("ja/sections/bounds.tex", include_str!("fixtures/tex/ja/sections/bounds.tex")),
    ("ja/parts/statement.tex", include_str!("fixtures/tex/ja/parts/statement.tex")),
];

fn put(base: &Path, path: &str, text: &str) {
    let path = base.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn registration(artifact: &str, root: &str) -> TexRegistration {
    TexRegistration {
        artifact: artifact.into(), root: root.into(), confirmed: ConfirmedMap::default(), patch: None,
        equation_ids: BTreeMap::new(), citation_ids: BTreeMap::new(),
    }
}

fn current(base: &Path, registration: &TexRegistration) -> v3::CurrentView {
    let root = base.join(&registration.root);
    let options = ScanOptions { base: Some(base.into()) };
    let patch = Patch::empty(&registration.confirmed).unwrap();
    v3::current_with_options(&registration.confirmed, &patch, root, &options).unwrap()
}

fn confirm_ids(base: &Path, registration: &mut TexRegistration) {
    let view = current(base, registration);
    let (confirmed, patch, _) = v3::apply_all(&registration.confirmed, &view.patch, &[EntryKind::Add]).unwrap();
    registration.confirmed = confirmed;
    registration.patch = Some(patch);
}

fn japanese_parts() -> String {
    JA[3].1.replace('\n', "\r\n")
}

fn japanese(base: &Path) -> TexRegistration {
    for &(name, contents) in &JA[..3] {
        put(base, name, contents);
    }
    put(base, JA[3].0, &japanese_parts());
    let mut registration = registration("ja-paper", "ja/main.tex");
    registration.equation_ids = [
        ("eq:upper".into(), "upper".into()), ("eq:other".into(), "other".into()), ("eq:last".into(), "last".into()),
    ].into();
    registration.citation_ids = [("source-ja".into(), "source".into())].into();
    registration
}

fn raw(base: &Path, ranges: &[TexRange]) -> String {
    ranges.iter().map(|range| {
        let source = fs::read_to_string(base.join(&range.span.path)).unwrap();
        assert_eq!(range.span.file_hash.to_string(), hex::encode(Sha256::digest(source.as_bytes())));
        source[range.span.start as usize..range.span.end as usize].to_owned()
    }).collect()
}

fn diagnostics(view: &TexObservation) -> Vec<(&str, DiagnosticKind)> {
    view.diagnostics.iter().chain(&view.proof_diagnostics)
        .chain(view.candidates.iter().flat_map(|candidate| &candidate.diagnostics))
        .map(|diagnostic| (diagnostic.code.as_str(), diagnostic.kind)).collect()
}

#[test]
fn pinned_scan_observes_fragments_ranges_formulas_labels_and_proofs() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let mut registration = japanese(base);
    let initial = observe(base, &registration).unwrap();
    assert_eq!(initial.candidates.len(), 1, "{initial:#?}");
    assert!(initial.candidates[0].unit.is_none());
    assert!(diagnostics(&initial).contains(&("unconfirmed_identity", DiagnosticKind::Ambiguous)));
    confirm_ids(base, &mut registration);
    let view = observe(base, &registration).unwrap();
    assert!(view.complete, "{:?}", diagnostics(&view));
    assert!(diagnostics(&view).is_empty(), "{:?}", diagnostics(&view));
    let candidate = &view.candidates[0];
    assert!(candidate.unit.is_some());
    let statement = candidate.statement.as_ref().unwrap();
    assert_eq!(statement.environment, "claim");
    assert_eq!(statement.labels[0].key, "thm:bounds");
    let parts = japanese_parts();
    assert!(parts.contains("\r\n") && !parts.ends_with('\n'));
    assert!(raw(base, &statement.body_ranges).contains(&parts));
    let claim = raw(base, &statement.claim_ranges);
    assert!(claim.starts_with("\\begin{claim}") && claim.ends_with("\\end{claim}"));
    assert!(!claim.contains("\\begin{proof}"));
    assert!(raw(base, &statement.environment_ranges).contains("第一の式から従う"));
    assert_eq!(statement.proofs.iter().map(|proof| proof.basis).collect::<Vec<_>>(), [
        ProofBasis::Internal, ProofBasis::Adjacent, ProofBasis::Reference,
    ]);
    let formulas = statement.body.iter().filter_map(|node| match &node.form {
        NodeForm::Math { formula } => Some(formula),
        _ => None,
    }).collect::<Vec<_>>();
    assert!(formulas.iter().any(|formula| formula.mode == MathMode::Display));
    let usage = formulas.iter().find_map(|formula| formula.macros.first()).unwrap();
    assert_eq!(raw(base, &usage.invocation), r"\kyogobound");
    assert_eq!(raw(base, &usage.definition), r"\newcommand{\kyogobound}{b}");
    let equations: BTreeMap<_, _> = view.equations.iter().map(|eq| (eq.label.key.as_str(), eq)).collect();
    assert_eq!(equations["eq:other"].cells.len(), 2);
    assert_eq!(equations["eq:last"].row, 1);
    assert!(raw(base, &equations["eq:other"].ranges).contains(r"\label{eq:other}"));
    assert!(statement.body.iter().any(|node| matches!(
        &node.form, NodeForm::Reference { target: Some(TexTarget::Citation { local, .. }), .. } if local == "source"
    )));
}

#[test]
fn unsupported_syntax_and_resolution_have_diagnostics() {
    let cases = [
        (r"\begin{theorem}$x \unknown y$\end{theorem}", "unsupported_math_command"),
        (r"\begin{theorem}[]Empty title.\end{theorem}", "empty_title"),
        (r"\begin{theorem}\begin{align*} x &= y \\ \end{align*}\end{theorem}", "empty_formula"),
        (r"\begin{theorem}{\label{k}Grouped label.}\end{theorem}", "unsupported_command"),
        (r"\begin{theorem}\cite{one,two}\end{theorem}", "literal_argument"),
        (r"\begin{theorem}\include{part}\end{theorem}", "unsupported_command"),
        (r"\begin{theorem}$x^{2}^{3}$\end{theorem}", "math_script"),
        (r"\begin{theorem}$$x$$\end{theorem}", "empty_formula"),
        (r"\begin{theorem}$x \sqrt[2]{3}$\end{theorem}", "math_argument"),
        (r"\begin{theorem}\begin{equation*}x \label{e}\end{equation*}\end{theorem}", "unsupported_math_command"),
        (r"\begin{theorem}\begin{align}x &= y \label{e} z\end{align}\end{theorem}", "formula_label"),
        (r"\begin{theorem}\begin{proof}Proof.\end{proof}More.\end{theorem}", "environment_boundary"),
        (r"\begin{theorem}\begin{lemma}Nested.\end{lemma}\end{theorem}", "nested_statement"),
        (r"\begin{theorem}\ref{\dynamic}\end{theorem}", "literal_argument"),
        (r"\begin{theorem}\cite{unknown}\end{theorem}", "unregistered_citation"),
        (r"\begin{theorem}\ref{unknown}\end{theorem}", "unresolved_reference"),
        (r"\begin{theorem}\label{k}\eqref{k}\end{theorem}", "reference_kind"),
        (r"\begin{theorem}\label{k}First.\end{theorem}\begin{lemma}\label{k}Second.\end{lemma}", "duplicate_label"),
        (r"\begin{theorem}\begin{equation}x\label{e}\end{equation}\end{theorem}", "unregistered_equation"),
        (r"\newcommand{\kyogorecur}{\kyogorecur}\begin{theorem}$x$\end{theorem}", "unsupported_math_command"),
        (r"\newcommand{\kyogoarg}[1]{#1}\begin{theorem}$x$\end{theorem}", "macro_arity"),
        (r"\begin{theorem}\newcommand{\kyogoc}{a}$x$\end{theorem}", "unsupported_command"),
        (r"\newcommand{\kyogoc}{a}\newcommand{\kyogoc}{b}\begin{theorem}$x$\end{theorem}", "macro_definition"),
        (r"\usepackage{unregistered}\begin{theorem}$x$\end{theorem}", "unsupported_package"),
        (r"\begin{theorem}Broken.", "tojihimo_scan"),
        (r"\iftrue \input{other} \fi \begin{theorem}Still here.\end{theorem}", "unsupported_command"),
        (r"\input{main}", "tojihimo_scan"),
    ];
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    for (input, expected) in cases {
        put(base, "main.tex", input);
        let mut registration = registration("paper", "main.tex");
        if expected == "reference_kind" {
            confirm_ids(base, &mut registration);
        }
        let view = observe(base, &registration).unwrap();
        let observed = diagnostics(&view);
        assert!(observed.iter().any(|(code, _)| *code == expected), "{input}: expected {expected}, got {observed:?}");
    }
}

#[test]
fn repeated_and_unconfirmed_inputs_are_not_continuity_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    put(base, "part.tex", r"\begin{theorem}\label{k}One.\end{theorem}");
    put(base, "main.tex", r"\input{part}");
    let mut registration = registration("paper", "main.tex");
    confirm_ids(base, &mut registration);
    let id = registration.confirmed.units.iter().find(|unit| unit.kind == UnitKind::Theorem).unwrap().id.as_str();
    let clean = observe(base, &registration).unwrap();
    assert_eq!(clean.candidates[0].unit.as_ref().unwrap().unit, id);
    put(base, "main.tex", r"\input{part}\input{part}");
    let repeated = observe(base, &registration).unwrap();
    assert!(!repeated.complete);
    assert!(diagnostics(&repeated).contains(&("repeated_source", DiagnosticKind::Ambiguous)));
    assert!(repeated.deleted_ids.is_empty());
    assert_ne!(repeated.candidates[0].ranges[0].traversal, repeated.candidates[1].ranges[0].traversal);
}
