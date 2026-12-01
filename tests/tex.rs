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
const EN: &str = include_str!("fixtures/tex/en/main.tex");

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

fn english(base: &Path) -> TexRegistration {
    put(base, "en/main.tex", EN);
    let mut registration = registration("en-paper", "en/main.tex");
    registration.equation_ids = [("eq:translated-upper".into(), "upper".into())].into();
    registration.citation_ids = [("source-en".into(), "source".into())].into();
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

fn theorem_key(input: &TexRegistration) -> kyogo::correspondence::UnitKey {
    let id = input.confirmed.units.iter().find(|unit| unit.kind == UnitKind::Theorem).unwrap().id.as_str();
    kyogo::correspondence::UnitKey { artifact: input.artifact.clone(), unit: id.into() }
}

#[test]
fn translation_group_replays_claims_and_diffs_each_side_and_its_dependencies() {
    use kyogo::{Error, Store};
    use kyogo::correspondence::{
        ArtifactKind, Correspondence, Evidence, GroupRevision, Member, ProofCheck,
        ReviewContext, ReviewSources, Side, StatusKind, UnknownReason,
        tex::TexInput,
    };

    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let mut ja = japanese(base);
    let mut en = english(base);
    confirm_ids(base, &mut ja);
    confirm_ids(base, &mut en);
    let side = |registration: &TexRegistration, language: &str, role: &str| Side {
        artifact: registration.artifact.clone(), kind: ArtifactKind::Tex, language: Some(language.into()),
        members: [(format!("{language}-claim"), Member {
            unit: theorem_key(registration), role: role.into(), scope: "claim".into(), ordinal: None,
        })].into(),
    };
    let group = GroupRevision {
        group_id: "bounds".into(), retired: false, sides: [
            ("en".into(), side(&en, "en", "translation")),
            ("ja".into(), side(&ja, "ja", "statement")),
        ].into(),
    };
    let mut input = TexInput { artifacts: vec![ja.clone(), en.clone()] };
    let context = ReviewContext {
        ruleset: "manual-translation-1".into(), symbol_table_revision: None,
        glossary_revision: None, shared_heads: BTreeMap::new(),
    };
    let evidence = Evidence {
        method: "human".into(), actor: "synthetic-author".into(), note: "Reviewed both synthetic claims.".into(),
    };

    let store = Store::new(base);
    let correspondence = Correspondence::new(&store);
    correspondence.revise("register", &Default::default(), &group).unwrap();
    assert_eq!(correspondence.status_tex("bounds", base, &input, &context).unwrap().kind, StatusKind::Unconfirmed);
    let basis = correspondence.prepare_tex("bounds", base, &input, &context).unwrap();
    input.artifacts.reverse();
    assert_eq!(basis, correspondence.prepare_tex("bounds", base, &input, &context).unwrap());

    let edit = EN.replace("suppose", "assume");
    put(base, "en/main.tex", &edit);
    assert!(matches!(
        correspondence.confirm_tex("bounds", "stale", &basis, base, &input, &context, &evidence),
        Err(Error::StaleBasis(_))
    ));
    put(base, "en/main.tex", EN);
    let receipt = correspondence.confirm_tex("bounds", "review", &basis, base, &input, &context, &evidence).unwrap();
    put_json(base, "review.json", &serde_json::json!({ "tex": input, "context": context }));
    put_json(base, "basis.json", &basis);
    put_json(base, "evidence.json", &evidence);
    assert_eq!(cli(base, &["confirm", "bounds", "review", "basis.json", "review.json", "evidence.json"]),
        serde_json::to_value(receipt).unwrap());
    assert_eq!(cli(base, &["status", "bounds", "review.json"]),
        serde_json::to_value(correspondence.status_tex("bounds", base, &input, &context).unwrap()).unwrap());
    assert_eq!(cli(base, &["prepare", "bounds", "review.json"]),
        serde_json::to_value(correspondence.prepare_tex("bounds", base, &input, &context).unwrap()).unwrap());
    let replay = correspondence.replay().unwrap();
    let confirmation = replay[&receipt].confirmation.as_ref().unwrap();
    let (ja_snapshot, old_ja) = correspondence.snapshot(confirmation.members["ja-claim"]).unwrap();
    let (_, old_en) = correspondence.snapshot(confirmation.members["en-claim"]).unwrap();
    assert!(old_en.contains("For each"));
    assert!(old_ja.contains(&japanese_parts()));
    assert!(ja_snapshot.fragments.len() > 2);
    assert!(!old_ja.contains("第一の式から従う。"));
    assert_eq!(ja_snapshot.references["eq:other"].unit, "tex-eq.other");
    assert!(confirmation.snapshots["ja-paper"].contains_key("tex-eq.other"));

    let comparison = || correspondence.status_tex("bounds", base, &input, &context).unwrap().heads
        .remove(&receipt).unwrap().diff;
    assert_eq!(comparison().kind, StatusKind::Confirmed);
    assert_eq!(cli(base, &["diff", "bounds", "review.json"])[receipt.to_string()],
        serde_json::to_value(comparison()).unwrap());

    // Delimiter and built-in operator aliases share the limited formula normal form.
    let equivalent = EN.replace(r"\(n\)", "$n$").replace(r"\leq", r"\le");
    put(base, "en/main.tex", &equivalent);
    assert_eq!(comparison().kind, StatusKind::Confirmed);
    put(base, "en/main.tex", &edit);
    assert_eq!(comparison().changed_sides.into_iter().collect::<Vec<_>>(), ["en"]);
    put(base, "en/main.tex", EN);

    let proof_edit = JA[2].1.replace("第一の式から従う。", "第二の式から従う。");
    put(base, JA[2].0, &proof_edit);
    let proof_diff = comparison();
    assert_eq!(proof_diff.kind, StatusKind::Confirmed);
    assert_eq!(proof_diff.proof_changes.into_iter().collect::<Vec<_>>(), ["ja-claim"]);

    let proof_unknown = JA[2].1.replace(r"\ref{thm:bounds}", r"\ref{thm:missing}");
    put(base, JA[2].0, &proof_unknown);
    let proof_diff = comparison();
    assert_eq!(proof_diff.kind, StatusKind::Confirmed);
    assert!(proof_diff.proof_changes.is_empty());
    assert_eq!(proof_diff.proof_checks["ja-claim"], ProofCheck::Unknown);
    let sources = ReviewSources { tex: Some(input.clone()), ..ReviewSources::default() };
    let native_status = correspondence.status_sources("bounds", base, &sources, &context).unwrap();
    assert_eq!(native_status.heads[&receipt].diff, proof_diff);
    assert!(diagnostics(&observe(base, &ja).unwrap()).contains(&("proof_attribution", DiagnosticKind::Ambiguous)));
    let proof_unknown = JA[2].1.replace("第一の式から従う。", r"See \ref{thm:missing}.");
    put(base, JA[2].0, &proof_unknown);
    let proof_diff = comparison();
    assert_eq!(proof_diff.kind, StatusKind::Confirmed);
    assert_eq!(proof_diff.proof_checks["ja-claim"], ProofCheck::Unknown);
    put(base, JA[2].0, JA[2].1);

    let other = JA[1].1.replace("b^2", "b^3");
    put(base, JA[1].0, &other);
    assert_eq!(comparison().changed_sides.into_iter().collect::<Vec<_>>(), ["ja"]);
    put(base, JA[1].0, JA[1].1);

    let macro_change = JA[0].1.replace(r"\newcommand{\kyogobound}{b}", r"\newcommand{\kyogobound}{c}");
    put(base, JA[0].0, &macro_change);
    assert_eq!(comparison().changed_sides.into_iter().collect::<Vec<_>>(), ["ja"]);
    put(base, JA[0].0, JA[0].1);

    fs::remove_file(base.join(JA[3].0)).unwrap();
    let incomplete = comparison();
    assert!(matches!(incomplete.unknown_members["ja-claim"], UnknownReason::Unsupported { .. }));
    assert!(incomplete.missing_members.is_empty());
    assert!(!incomplete.unknown_members.contains_key("en-claim"));
    let blocked = correspondence.prepare_tex("bounds", base, &input, &context).unwrap();
    assert!(matches!(
        correspondence.confirm_tex("bounds", "blocked", &blocked, base, &input, &context, &evidence),
        Err(Error::IncompleteObservation { .. })
    ));
    assert_eq!(correspondence.snapshot(confirmation.members["ja-claim"]).unwrap().1, old_ja);
    assert_eq!(correspondence.replay().unwrap().len(), 2);
}

#[test]
fn cli_tex_scan_uses_the_same_adapter() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let mut registration = english(base);
    confirm_ids(base, &mut registration);
    put_json(base, "registration.json", &registration);
    assert_eq!(cli(base, &["tex-scan", "registration.json"]),
        serde_json::to_value(observe(base, &registration).unwrap()).unwrap());
}

fn put_json(base: &Path, name: &str, value: &impl serde::Serialize) {
    fs::write(base.join(name), serde_json::to_vec(value).unwrap()).unwrap();
}

fn cli(base: &Path, args: &[&str]) -> serde_json::Value {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_kyogo"))
        .current_dir(base)
        .args(["--root", base.to_str().unwrap()])
        .args(args)
        .output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn only_a_complete_singleton_deletion_is_reported_missing() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    put(base, "main.tex", r"\begin{theorem}\label{k}Unique theorem.\end{theorem}");
    let mut registration = registration("paper", "main.tex");
    registration.patch = Some(current(base, &registration).patch);
    let pending = observe(base, &registration).unwrap();
    assert!(pending.candidates[0].unit.is_none());
    assert!(pending.deleted_ids.is_empty());
    confirm_ids(base, &mut registration);
    let id = theorem_key(&registration).unit;

    put(base, "main.tex", "");
    let deleted = observe(base, &registration).unwrap();
    assert!(deleted.complete, "{:?}", diagnostics(&deleted));
    assert!(deleted.deleted_ids.contains(&id));

    put(base, "main.tex", r"\input{absent}");
    let unavailable = observe(base, &registration).unwrap();
    assert!(!unavailable.complete);
    assert!(unavailable.deleted_ids.is_empty());
    assert!(diagnostics(&unavailable).contains(&("tojihimo_scan", DiagnosticKind::Unsupported)));
}

#[test]
fn saved_split_and_merge_cannot_establish_identity_continuity() {
    use tojihimo::v3::{Before, PatchEntry};

    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let mut registration = registration("paper", "main.tex");
    let parent_text = r"\begin{theorem}\label{parent}A long statement with distinctive contents.\end{theorem}";
    let child_text = r"\begin{theorem}\label{child}An independently worded assertion.\end{theorem}";
    let both = format!("{parent_text}\n{child_text}");
    put(base, "main.tex", parent_text);
    confirm_ids(base, &mut registration);
    let parent = registration.confirmed.units[0].clone();
    put(base, "main.tex", &both);
    let added = current(base, &registration);
    let mut child = added.patch.entries.values().find(|entry| entry.kind == EntryKind::Add).unwrap().after[0].clone();
    child.split_parent = Some(parent.id.clone());
    let before = |unit: &v3::UnitRecord| Before { id: unit.id.clone(), content_hash: unit.content_hash.clone() };
    let mut split = Patch::empty(&registration.confirmed).unwrap();
    split.target_order = vec![parent.id.clone(), child.id.clone()];
    split.entries.insert(parent.id.clone().min(child.id.clone()), PatchEntry {
        kind: EntryKind::Split, before: vec![before(&parent)], after: vec![parent.clone(), child],
        after_anchor: None, merged_into: BTreeMap::new(), blocks: Vec::new(),
    });
    split.validate(&registration.confirmed).unwrap();
    registration.patch = Some(split);
    let split = observe(base, &registration).unwrap();
    assert!(split.complete, "{:?}", diagnostics(&split));
    assert!(split.candidates.iter().all(|candidate| candidate.unit.is_none()));
    assert!(split.ambiguous_ids.contains(parent.id.as_str()));

    confirm_ids(base, &mut registration);
    let child = registration.confirmed.units.iter().find(|unit| unit.id != parent.id).unwrap();
    let mut merge = Patch::empty(&registration.confirmed).unwrap();
    merge.target_order = vec![parent.id.clone()];
    merge.entries.insert(parent.id.clone().min(child.id.clone()), PatchEntry {
        kind: EntryKind::Merge, before: vec![before(&parent), before(child)], after: vec![parent.clone()],
        after_anchor: None, merged_into: [(child.id.clone(), parent.id.clone())].into(), blocks: Vec::new(),
    });
    merge.validate(&registration.confirmed).unwrap();
    registration.patch = Some(merge);
    put(base, "main.tex", parent_text);
    let merge = observe(base, &registration).unwrap();
    assert!(merge.complete, "{:?}", diagnostics(&merge));
    assert!(merge.candidates[0].unit.is_none());
    assert!(merge.ambiguous_ids.contains(parent.id.as_str()));
    assert!(merge.ambiguous_ids.contains(child.id.as_str()));
    assert!(merge.deleted_ids.is_empty());
}

#[test]
fn claim_bytes_keep_nested_include_order_and_original_line_endings() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let main = "\\begin{theorem}前\\input{parts/outer}後\\end{theorem}";
    let outer = "甲\r\n\\input{parts/inner}乙";
    let inner = "λ😀";
    put(base, "main.tex", main);
    put(base, "parts/outer.tex", outer);
    put(base, "parts/inner.tex", inner);
    let mut input = registration("paper", "main.tex");
    confirm_ids(base, &mut input);

    let view = observe(base, &input).unwrap();
    assert!(view.complete, "{:?}", diagnostics(&view));
    assert!(diagnostics(&view).is_empty());
    let statement = view.candidates[0].statement.as_ref().unwrap();
    assert_eq!(raw(base, &statement.body_ranges), "前甲\r\nλ😀乙後");
    let mut files: Vec<_> = statement.body_ranges.iter().map(|range| range.span.path.as_str()).collect();
    files.dedup();
    assert_eq!(files, ["main.tex", "parts/outer.tex", "parts/inner.tex", "parts/outer.tex", "main.tex"]);
    assert!(statement.body_ranges.windows(2).all(|pair| pair[0].traversal < pair[1].traversal));
}

#[test]
fn command_arguments_cannot_be_assembled_at_an_input_seam() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    put(base, "part.tex", "{cross-fragment argument}");
    put(base, "main.tex", r"\begin{theorem}Text \emph\input{part}\end{theorem}");
    let view = observe(base, &registration("paper", "main.tex")).unwrap();
    assert!(!view.complete);
    assert!(diagnostics(&view).contains(&("command_argument", DiagnosticKind::Unsupported)));
}

#[test]
fn literal_includes_stay_inside_the_registration_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("inside");
    put(temp.path(), "outside.tex", r"\begin{definition}Out of scope.\end{definition}");
    put(&base, "main.tex", r"\include{part}");
    put(&base, "part.tex", r"\begin{definition}\textbf{A} \textit{definition} with
        {grouped text}.
        \begin{equation*} x_{1}^2=\sqrt{16} \end{equation*}
        \begin{align*} x&=2\\ y&=3\end{align*}
        \end{definition}");
    let mut registration = registration("paper", "main.tex");
    confirm_ids(&base, &mut registration);
    let view = observe(&base, &registration).unwrap();
    assert!(view.complete, "{:?}", diagnostics(&view));
    assert!(diagnostics(&view).is_empty());
    assert_eq!(view.candidates[0].statement.as_ref().unwrap().environment, "definition");
    assert!(view.source.files.contains_key("part.tex"));

    put(&base, "main.tex", r"\input{../outside}");
    let outside = observe(&base, &registration).unwrap();
    assert!(diagnostics(&outside).contains(&("tojihimo_scan", DiagnosticKind::Unsupported)));
    assert!(outside.candidates.is_empty());
    assert!(outside.deleted_ids.is_empty());
    assert!(!outside.source.files.keys().any(|path| path.contains("outside")));
}

#[test]
fn unnumbered_theorem_label_does_not_resolve_to_the_theorem() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let source = r"\documentclass{article}
\usepackage{amsmath,amsthm}
\newtheorem*{theorem}{Conjecture}
\begin{document}
\begin{equation}x=1\label{eq:prior}\end{equation}
\begin{theorem}\label{thm:claim}A claim.\end{theorem}
See \ref{thm:claim}.
\end{document}";
    put(base, "main.tex", source);
    let mut registration = registration("paper", "main.tex");
    registration.equation_ids.insert("eq:prior".into(), "prior".into());
    confirm_ids(base, &mut registration);

    let view = observe(base, &registration).unwrap();
    let candidate = &view.candidates[0];
    assert!(candidate.unit.is_some());
    let diagnostic = candidate.diagnostics.iter()
        .find(|diagnostic| diagnostic.code == "unnumbered_theorem_label").unwrap();
    assert_eq!(diagnostic.kind, DiagnosticKind::Unsupported);
    assert_eq!(raw(base, &diagnostic.ranges), r"\label{thm:claim}");
    assert!(diagnostics(&view).contains(&("unconfirmed_target", DiagnosticKind::Ambiguous)));
}

#[test]
fn mechanical_rename_checks_scopes_structure_and_closure_before_publishing() {
    use kyogo::{Store, correspondence::{
        ArtifactKind, ConfirmationOrigin, Correspondence, Evidence, GroupRevision, Member,
        RenameNamespace, RenameOutcome, ReviewContext, ScopedRename, Side, StatusKind, tex::TexInput,
    }};

    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let mut en = english(base);
    let mut ja = japanese(base);
    confirm_ids(base, &mut en);
    confirm_ids(base, &mut ja);
    let group = GroupRevision {
        group_id: "bounds".into(), retired: false,
        sides: [("en", &en), ("ja", &ja)].map(|(side, registration)| (side.into(), Side {
            artifact: registration.artifact.clone(), kind: ArtifactKind::Tex, language: Some(side.into()),
            members: [(side.into(), Member {
                unit: theorem_key(registration), role: "statement".into(), scope: "claim".into(), ordinal: None,
            })].into(),
        })).into(),
    };
    let context = ReviewContext {
        ruleset: "synthetic-1".into(), symbol_table_revision: None, glossary_revision: None,
        shared_heads: Default::default(),
    };
    let store = Store::new(base);
    let domain = Correspondence::new(&store);
    let revision = domain.revise("register", &Default::default(), &group).unwrap();
    let initial = TexInput { artifacts: vec![en.clone(), ja.clone()] };
    let old_basis = domain.prepare_tex("bounds", base, &initial, &context).unwrap();
    assert!(matches!(
        domain.confirm_tex_rename("bounds", "first", &old_basis, base, &initial, &context, &[]).unwrap(),
        RenameOutcome::NeedsReview { .. }
    ));
    let human = Evidence { method: "human".into(), actor: "synthetic".into(), note: "baseline".into() };
    let spoof = Evidence { method: "mechanical".into(), ..human.clone() };
    assert!(domain.confirm_tex("bounds", "spoof", &old_basis, base, &initial, &context, &spoof).is_err());
    let prior = domain.confirm_tex("bounds", "human", &old_basis, base, &initial, &context, &human).unwrap();

    let renamed = EN.replace("eq:translated-upper", "eq:translated-ceiling")
        .replace("source-en", "citation-en");
    en.equation_ids = [("eq:translated-ceiling".into(), "upper".into())].into();
    en.citation_ids = [("citation-en".into(), "source".into())].into();
    let updated = TexInput { artifacts: vec![en.clone(), ja.clone()] };
    let notation = |namespace, identity: &str, old: &str, new: &str| ScopedRename {
        side: "en".into(), namespace, scope: en.artifact.clone(),
        identity: identity.into(), old: old.into(), new: new.into(),
    };
    let table = [
        notation(RenameNamespace::TexLabel, "tex-eq.upper", "eq:translated-upper", "eq:translated-ceiling"),
        notation(RenameNamespace::TexCitation, "source", "source-en", "citation-en"),
    ];

    let attempt = |text: &str, input: &TexInput, table: &[ScopedRename], context: &ReviewContext| {
        put(base, "en/main.tex", text);
        let basis = domain.prepare_tex("bounds", base, input, context).unwrap();
        let outcome = domain.confirm_tex_rename("bounds", "mechanical", &basis, base, input, context, table).unwrap();
        assert!(matches!(outcome, RenameOutcome::NeedsReview { .. }), "{outcome:?} on {text}");
        assert_eq!(domain.heads("bounds").unwrap(), [prior].into());
    };
    for text in [
        renamed.replace(r"\newtheorem{lemma}", r"\newtheorem*{lemma}"), // unnumbered theorem
        renamed.replace(r"\newtheorem{lemma}{Lemma}", r"\newtheorem{lemma}{Conjecture}"),
        renamed.replace("b+1", "b+2"),                         // dependency definition
        renamed.replace("For each", "For some"),               // quantification
        renamed.replace("suppose", "do not suppose"),          // negation
        renamed.replace("n \\le b+1", "n_1 \\le b+1"),        // subscript
        renamed.replace("See ", "Assume "),                    // prose / translation
        renamed.replace("eqref{eq:translated-ceiling}", "eqref{missing}"),
        renamed.replace("cite{citation-en}", "cite{source-en}"), // incomplete substitution
        renamed.replace("thm:upper-bounds", "eq:translated-ceiling"), // collision
        renamed.replace(r"\begin{document}", r"\begin{document}\input{missing}"),
        r"\begin{document}\end{document}".into(),
    ] {
        attempt(&text, &updated, &table, &context);
    }
    let mut retargeted = updated.clone();
    retargeted.artifacts[0].citation_ids = [("citation-en".into(), "different-concept".into())].into();
    attempt(&renamed, &retargeted, &table, &context);
    attempt(&renamed, &updated, &table[..1], &context);
    attempt(&renamed, &updated, &[table[0].clone(), table[0].clone()], &context);
    let mut wrong_scope = table.clone();
    wrong_scope[0].side = "ja".into();
    attempt(&renamed, &updated, &wrong_scope, &context);
    let mut changed_rules = context.clone();
    changed_rules.ruleset = "synthetic-2".into();
    attempt(&renamed, &updated, &table, &changed_rules);

    put(base, "en/main.tex", &renamed);
    let basis = domain.prepare_tex("bounds", base, &updated, &context).unwrap();
    use kyogo::correspondence::{ReviewObservation, review::{
        ModelFailure, ModelRun, ReviewModel, ReviewOptions, ReviewPlan, ReviewRequestV1, TaskPolicy,
    }};
    struct UncalledModel;
    impl ReviewModel for UncalledModel {
        fn provider(&self) -> &str { "synthetic" }
        fn model(&self) -> &str { "uncalled" }
        fn check(&self, _: &ReviewRequestV1) -> Result<Vec<u8>, ModelFailure> {
            panic!("mechanically resolvable rename must never call the model")
        }
    }
    let options = ReviewOptions {
        task_policy: TaskPolicy {
            ruleset: context.ruleset.clone(), prompt_revision: "fixture-1".into(), comparison_language: "en".into(),
        },
        permitted_renames: table.to_vec(),
    };
    let session = domain.review("bounds", ReviewObservation::Tex { base, input: &updated }, &context, &options);
    assert_eq!(session.run_model("skip-model", &UncalledModel).unwrap(),
        ModelRun::Plan { plan: ReviewPlan::MechanicalAvailable { basis: Box::new(basis.clone()) } });
    put(base, "en/main.tex", &renamed.replace("For each", "For some"));
    let ReviewPlan::Request { request } = session.prepare().unwrap() else {
        panic!("the quantifier change requires model review")
    };
    assert!(request.symbols.iter().any(|entry| {
        entry.side == "en" && entry.namespace == RenameNamespace::TexLabel
            && entry.spelling == "eq:translated-ceiling"
    }));
    put(base, "en/main.tex", &renamed);
    let stale = domain.confirm_tex_rename("bounds", "stale", &old_basis, base, &updated, &context, &table).unwrap();
    assert!(matches!(stale, RenameOutcome::NeedsReview { .. }));
    put_json(base, "review.json", &serde_json::json!({ "tex": updated, "context": context }));
    put_json(base, "basis.json", &basis);
    put_json(base, "renames.json", &table);
    let completed: RenameOutcome = serde_json::from_value(cli(base, &[
        "confirm-rename", "bounds", "mechanical", "basis.json", "review.json", "renames.json",
    ])).unwrap();
    let RenameOutcome::Confirmed { receipt } = completed else { panic!("{completed:?}") };
    assert_eq!(domain.confirm_tex_rename("bounds", "mechanical", &basis, base, &updated, &context, &table).unwrap(),
        completed);
    let history = domain.replay().unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[&revision].confirmation, None);
    let baseline = history[&prior].confirmation.as_ref().unwrap();
    assert_eq!(baseline.evidence.origin(), ConfirmationOrigin::Human);
    let confirmation = history[&receipt].confirmation.as_ref().unwrap();
    assert_eq!(confirmation.evidence.origin(), ConfirmationOrigin::Mechanical);
    assert_eq!(history.values().filter_map(|head| head.confirmation.as_ref())
        .filter(|confirmation| confirmation.evidence.origin() == ConfirmationOrigin::Model).count(), 0);
    let record = confirmation.mechanical.as_ref().unwrap();
    assert_eq!(record.old_confirmation, history[&prior].confirmation_id.unwrap());
    assert_eq!(record.before, baseline.basis);
    assert_eq!(record.after, basis);
    assert_eq!(record.witness.iter().map(|entry| entry.occurrences.len()).sum::<usize>(), 4);
    assert_eq!(domain.status_tex("bounds", base, &updated, &context).unwrap().kind, StatusKind::Confirmed);
    let mut revised = group;
    revised.sides.get_mut("en").unwrap().members.get_mut("en").unwrap().role = "translation".into();
    let new_head = domain.revise("change-role", &[receipt].into(), &revised).unwrap();
    let basis = domain.prepare_tex("bounds", base, &updated, &context).unwrap();
    assert!(matches!(domain.confirm_tex_rename("bounds", "after-revision", &basis, base, &updated, &context, &table).unwrap(),
        RenameOutcome::NeedsReview { .. }));
    assert_eq!(domain.heads("bounds").unwrap(), [new_head].into());
}

#[test]
fn explicit_tex_binder_macro_and_glossary_renames_require_unique_scopes() {
    use kyogo::{Store, correspondence::{
        ArtifactKind, Correspondence, Evidence, GroupRevision, Member, RenameNamespace, RenameOutcome,
        ReviewContext, ReviewSources, ScopedRename, Side, tex::{TexInput, TexTerm},
    }};

    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let mut en = english(base);
    let mut ja = japanese(base);
    let source = EN.replace(r"\begin{document}", "\\newcommand{\\kyogoOld}{b}\n\\begin{document}")
        .replace("For each", r"The ceiling is fixed. $\forall x, x + y = y + x$. $\kyogoOld$. For each");
    put(base, "en/main.tex", &source);
    confirm_ids(base, &mut en);
    confirm_ids(base, &mut ja);
    let en_key = theorem_key(&en);
    let group = GroupRevision {
        group_id: "notation".into(), retired: false,
        sides: [("en", &en), ("ja", &ja)].map(|(side, registration)| (side.into(), Side {
            artifact: registration.artifact.clone(), kind: ArtifactKind::Tex, language: Some(side.into()),
            members: [(side.into(), Member {
                unit: theorem_key(registration), role: "statement".into(), scope: "claim".into(), ordinal: None,
            })].into(),
        })).into(),
    };
    let context = ReviewContext {
        ruleset: "synthetic-1".into(), symbol_table_revision: None, glossary_revision: None,
        shared_heads: Default::default(),
    };
    let review = |word: &str| ReviewSources {
        tex: Some(TexInput { artifacts: vec![en.clone(), ja.clone()] }),
        tex_terms: vec![TexTerm { unit: en_key.clone(), concept: "bound".into(), spelling: word.into() }],
        ..Default::default()
    };
    let rename = |namespace, scope: &str, id: &str, old: &str, new: &str| ScopedRename {
        side: "en".into(), namespace, scope: scope.into(), identity: id.into(), old: old.into(), new: new.into(),
    };
    let mut permitted = vec![
        rename(RenameNamespace::TexBinder, &format!("{}.formula.0", en_key.unit), "binder.0", "x", "t"),
        rename(RenameNamespace::TexMacro, &en_key.artifact, "0", "kyogoOld", "kyogoNew"),
        rename(RenameNamespace::TexTerm, &en_key.unit, "bound", "ceiling", "limit"),
    ];
    let store = Store::new(base);
    let domain = Correspondence::new(&store);
    domain.revise("register", &Default::default(), &group).unwrap();
    let initial = review("ceiling");
    let old = domain.prepare_sources("notation", base, &initial, &context).unwrap();
    let prior = domain.confirm_sources("notation", "human", &old, base, &initial, &context, &Evidence {
        method: "human".into(), actor: "synthetic".into(), note: "baseline".into(),
    }).unwrap();

    let renamed = source.replace("ceiling", "limit").replace("kyogoOld", "kyogoNew")
        .replace("x, x + y = y + x", "t, t + y = y + t");
    let attempt = |text: &str, input: &ReviewSources, permitted: &[ScopedRename]|{
        put(base, "en/main.tex", text);
        let basis = domain.prepare_sources("notation", base, input, &context).unwrap();
        domain.confirm_sources_rename("notation", "rename", &basis, base, input, &context, permitted).unwrap()
    };
    let updated = review("limit");
    for (text, table) in [
        (renamed.replace("t, t + y = y + t", "y, y + y = y + y"), {
            let mut captured = permitted.clone();
            captured[0].new = "y".into();
            captured
        }),
        (renamed.replace("t, t + y = y + t", "t, t + y = y + x"), permitted.clone()),
        (renamed.replace(r"\newcommand{\kyogoNew}{b}", r"\newcommand{\kyogoNew}{c}"), permitted.clone()),
        (renamed.replace("limit is", "limit was"), permitted.clone()),
    ] {
        assert!(matches!(attempt(&text, &updated, &table), RenameOutcome::NeedsReview { .. }), "{text}");
    }
    let mut duplicate_term = updated.clone();
    duplicate_term.tex_terms.push(TexTerm { unit: en_key.clone(), concept: "other".into(), spelling: "limit".into() });
    assert!(matches!(attempt(&renamed, &duplicate_term, &permitted), RenameOutcome::NeedsReview { .. }));
    assert_eq!(domain.heads("notation").unwrap(), [prior].into());

    let renamed = renamed.replace("thm:upper-bounds", "thm:ceiling");
    permitted.push(rename(RenameNamespace::TexLabel, &en_key.artifact, &en_key.unit, "thm:upper-bounds", "thm:ceiling"));
    let result = attempt(&renamed, &updated, &permitted);
    let RenameOutcome::Confirmed { receipt } = result else { panic!("{result:?}") };
    let history = domain.replay().unwrap();
    let witness = &history[&receipt].confirmation.as_ref().unwrap().mechanical.as_ref().unwrap().witness;
    assert_eq!(witness.len(), 4);
    assert_eq!(witness.iter().find(|entry| entry.rename.namespace == RenameNamespace::TexBinder)
        .unwrap().occurrences.len(), 3);
}
