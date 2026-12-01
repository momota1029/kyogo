use std::{fs, path::{Path, PathBuf}, process::Command, sync::Mutex};

use sha2::{Digest, Sha256};
use kyogo::correspondence::lean::{
    BinderInfo, BuildReceipt, DeclKind, Expr, LeanError, LeanObservation, LeanRegistration, LeanToolchain, Name,
    TrackedDeclaration, build, observe,
};

static LAKE: Mutex<()> = Mutex::new(());

const SOURCES: &[(&str, &str)] = &[
    ("lakefile.toml", include_str!("fixtures/lean/lakefile.toml")),
    ("Synthetic.lean", include_str!("fixtures/lean/Synthetic.lean")),
    ("Synthetic/Dependency.lean", include_str!("fixtures/lean/Synthetic/Dependency.lean")),
    ("Synthetic/Main.lean", include_str!("fixtures/lean/Synthetic/Main.lean")),
];

fn fixture(base: &Path, version: &str) {
    fs::create_dir(base.join("Synthetic")).unwrap();
    for (path, source) in SOURCES {
        fs::write(base.join(path), source).unwrap();
    }
    fs::write(base.join("lean-toolchain"), format!("leanprover/lean4:v{version}\n")).unwrap();
}

fn registration(unit: &str, name: &str) -> LeanRegistration {
    LeanRegistration {
        artifact: "synthetic".into(),
        module: Name::from_dotted("Synthetic.Main"),
        declarations: vec![TrackedDeclaration { unit: unit.into(), name: Name::from_dotted(name) }],
    }
}

fn toolchain_dir(version: &str) -> Option<PathBuf> {
    let elan = std::env::var_os("ELAN_HOME").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".elan")))?;
    Some(elan.join("toolchains").join(format!("leanprover--lean4---v{version}")))
}

fn installed(version: &str) -> Option<LeanToolchain> {
    if let Some(root) = toolchain_dir(version).filter(|root| root.join("bin/lean").is_file()) {
        return Some(LeanToolchain::open(&root).unwrap());
    }
    assert!(std::env::var_os("KYOGO_REQUIRE_LEAN").is_none(), "Lean {version} is required");
    eprintln!("skipping Lean {version}: toolchain is not installed");
    None
}

#[test]
fn unknown_declarations_and_stale_builds_stop_observation() {
    let _build_lock = LAKE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for version in ["4.35.0", "4.36.0"] {
        let Some(toolchain) = installed(version) else { continue };
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fixture(base, version);
        let receipt = build(base, &toolchain).unwrap();
        let known = registration("bounds", "Synthetic.bound_eq");
        observe(base, &toolchain, &receipt, &known).unwrap();

        for name in ["Synthetic.unknown", "Synthetic.bound", "Synthetic.ignored"] {
            let unknown = registration("bounds", name);
            assert!(matches!(
                observe(base, &toolchain, &receipt, &unknown),
                Err(LeanError::UnknownDeclaration(_))
            ), "{version}: {name}");
        }

        let source = base.join("Synthetic/Main.lean");
        fs::write(&source, format!("{}\n", SOURCES[3].1)).unwrap();
        assert!(matches!(
            observe(base, &toolchain, &receipt, &known), Err(LeanError::Stale(_))
        ), "{version}: changed target");
        fs::write(&source, SOURCES[3].1).unwrap();
        let dependency = base.join("Synthetic/Dependency.lean");
        fs::write(&dependency, SOURCES[2].1.replace(":= 2", ":= 3")).unwrap();
        assert!(matches!(
            observe(base, &toolchain, &receipt, &known), Err(LeanError::Stale(_))
        ), "{version}: changed dependency source");
        fs::write(&dependency, SOURCES[2].1).unwrap();
        let olean = receipt.library_dir(base).unwrap().join("Synthetic/Dependency.olean");
        let mut bytes = fs::read(&olean).unwrap();
        bytes[0] ^= 1;
        fs::write(&olean, bytes).unwrap();
        assert!(matches!(
            observe(base, &toolchain, &receipt, &known), Err(LeanError::Stale(_))
        ), "{version}: changed dependency artifact");
        fs::remove_file(&olean).unwrap();
        assert!(matches!(
            observe(base, &toolchain, &receipt, &known), Err(LeanError::Stale(_))
        ), "{version}: missing dependency artifact");
        fs::write(&source, SOURCES[3].1.replace("bound = bound := rfl", "True := 42")).unwrap();
        assert!(matches!(
            build(base, &toolchain), Err(LeanError::Process { .. })
        ), "{version}: elaboration failure");
    }
}

#[test]
fn observes_elaborated_types_locations_and_separate_proof_evidence() {
    let _build_lock = LAKE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for version in ["4.35.0", "4.36.0"] {
        let Some(toolchain) = installed(version) else { continue };
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fixture(base, version);
        let mut registration: LeanRegistration =
            serde_json::from_str(include_str!("fixtures/lean/registration.json")).unwrap();
        for (unit, name) in [("inferred", "Synthetic.inferred"), ("inherited", "Synthetic.inherited")] {
            registration.declarations.push(TrackedDeclaration { unit: unit.into(), name: Name::from_dotted(name) });
        }
        let crlf_proof = ":= by\r\n  -- 証明 😀\n  rfl";
        let source = SOURCES[3].1.replace('\n', "\r\n").replace(
            "bound = bound := rfl",
            &format!("bound = bound {crlf_proof}"),
        );
        let source_file = base.join("Synthetic/Main.lean");
        fs::write(&source_file, &source).unwrap();
        let toolchain_path = toolchain_dir(version).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_kyogo"))
            .arg("--root").arg(base).arg("lean-build").arg(&toolchain_path).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let receipt: BuildReceipt = serde_json::from_slice(&output.stdout).unwrap();
        let first = observe(base, &toolchain, &receipt, &registration).unwrap();
        let find = |unit: &str| first.declarations.iter().find(|d| d.unit.unit == unit).unwrap();
        let reflexivity = find("reflexivity");
        assert_eq!(reflexivity.kind, DeclKind::Theorem);
        assert_eq!(reflexivity.universe_parameters, [Name::from_dotted("u")]);
        let Expr::Forall { info: BinderInfo::Implicit, body, .. } = &reflexivity.r#type else {
            panic!("missing implicit binder in {:?}", reflexivity.r#type);
        };
        assert!(matches!(body.as_ref(), Expr::Forall { info: BinderInfo::InstanceImplicit, .. }));
        let slice = |span: &kyogo::correspondence::SourceSpan| &source[span.start as usize..span.end as usize];
        assert_eq!(slice(&reflexivity.name_span), "«同じ»");
        assert!(slice(&reflexivity.command).contains("theorem «同じ»"));
        assert!(slice(&reflexivity.signature).contains("[Inhabited α]"));
        assert_eq!(slice(&reflexivity.proof.as_ref().unwrap().source), ":= rfl");
        assert!(!reflexivity.check.has_sorry);
        let bounds = find("bounds");
        assert_eq!(bounds.kind, DeclKind::Lemma);
        let proof = bounds.proof.as_ref().unwrap();
        assert_eq!(slice(&proof.source), crlf_proof);
        assert_eq!(proof.source.start as usize, source.find(crlf_proof).unwrap());
        assert_eq!(proof.source.file_hash.to_string(), hex::encode(Sha256::digest(source.as_bytes())));
        assert_eq!(proof.source_hash.to_string(), hex::encode(Sha256::digest(crlf_proof.as_bytes())));
        let value = find("value");
        assert_eq!(value.kind, DeclKind::Def);
        assert!(value.proof.is_none());
        assert!(value.definition_hash.is_some());
        assert_eq!(find("inferred").signature.start, find("inferred").signature.end);
        let axiom = Name::from_dotted("sorryAx");
        for unit in ["unfinished", "inherited"] {
            assert!(find(unit).check.has_sorry);
            assert!(find(unit).check.axioms.contains(&axiom));
        }
        let dep = |obs: &LeanObservation, name: &str| {
            let name = Name::from_dotted(name);
            obs.dependencies.iter().find(|dep| dep.reference.name == name).unwrap().definition_hash.unwrap()
        };
        let bound = Name::from_dotted("Synthetic.bound");
        assert!(find("bounds").type_dependencies.iter().any(|r| {
            r.name == bound && r.module == Name::from_dotted("Synthetic.Dependency")
        }));
        let seed_hash = dep(&first, "Synthetic.seed");

        let reg_file = base.join("registration.json");
        let receipt_file = base.join("receipt.json");
        fs::write(&reg_file, serde_json::to_vec(&registration).unwrap()).unwrap();
        fs::write(&receipt_file, serde_json::to_vec(&receipt).unwrap()).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_kyogo"))
            .arg("--root").arg(base).arg("lean-scan").arg(&toolchain_path)
            .arg(&receipt_file).arg(&reg_file).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(serde_json::from_slice::<LeanObservation>(&output.stdout).unwrap(), first);

        let variant = source
            .replace("(x : α) : x = x := rfl", "(y : α) : y = y := rfl")
            .replace(crlf_proof, ":= Eq.trans rfl rfl")
            .replace("def value : Nat := bound", "def value (_extra : Nat) : Nat := bound");
        assert_ne!(source, variant);
        fs::write(&source_file, &variant).unwrap();
        let receipt = build(base, &toolchain).unwrap();
        let second = observe(base, &toolchain, &receipt, &registration).unwrap();
        let changed = second.declarations.iter().find(|d| d.unit.unit == "reflexivity").unwrap();
        assert_eq!(reflexivity.unit, changed.unit);
        assert_eq!(reflexivity.type_hash, changed.type_hash);
        assert_ne!(reflexivity.r#type, changed.r#type);
        let after = |unit: &str| second.declarations.iter().find(|d| d.unit.unit == unit).unwrap();
        let proof_before = find("bounds").proof.as_ref().unwrap();
        let proof_after = after("bounds").proof.as_ref().unwrap();
        assert_eq!(find("bounds").type_hash, after("bounds").type_hash);
        assert_ne!(proof_before.source_hash, proof_after.source_hash);
        assert_ne!(proof_before.term_hash, proof_after.term_hash);
        assert_ne!(value.type_hash, after("value").type_hash);
        assert_eq!(dep(&second, "Synthetic.seed"), seed_hash);

        let dependency = base.join("Synthetic/Dependency.lean");
        fs::write(&dependency, SOURCES[2].1.replace(":= 2", ":= 3")).unwrap();
        let receipt = build(base, &toolchain).unwrap();
        let third = observe(base, &toolchain, &receipt, &registration).unwrap();
        let latest = third.declarations.iter().find(|d| d.unit.unit == "reflexivity").unwrap();
        assert_eq!(changed.type_hash, latest.type_hash);
        assert_eq!(changed.proof, latest.proof);
        assert_eq!(dep(&second, "Synthetic.bound"), dep(&third, "Synthetic.bound"));
        assert_ne!(dep(&third, "Synthetic.seed"), seed_hash);
    }
}

#[test]
fn mixed_rename_observes_lean_constants_and_definition_closure() {
    use kyogo::{Store, correspondence::{
        ArtifactKind, Correspondence, Evidence, GroupRevision, LeanReviewInput, Member, RenameNamespace,
        RenameOutcome, RenameReviewReason, ReviewContext, ReviewSources, ScopedRename, Side, UnitKey,
        tex::{TexInput, TexRegistration},
    }};
    use tojihimo::{tex::ScanOptions, v3::{self, ConfirmedMap, EntryKind, Patch}};

    let _lock = LAKE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let version = "4.36.0";
    let Some(toolchain) = installed(version) else { return };
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    fixture(base, version);
    let lean_path = base.join("Synthetic/Main.lean");
    let old = r#"namespace Synthetic
class Marker where
  value : Nat
instance marker : Marker := ⟨1⟩
def finish (n : Nat) : Nat := n + Marker.value
theorem checked (n : Nat) : finish n = Synthetic.finish n := rfl
end Synthetic
"#;
    fs::write(&lean_path, old).unwrap();
    let paper = base.join("claim.tex");
    fs::write(&paper, r"\begin{theorem}\label{theorem:finish}A statement about natural numbers.\end{theorem}").unwrap();
    let empty = ConfirmedMap::default();
    let options = ScanOptions { base: Some(base.into()) };
    let scanned = v3::current_with_options(&empty, &Patch::empty(&empty).unwrap(), &paper, &options).unwrap();
    let (confirmed, patch, _) = v3::apply_all(&empty, &scanned.patch, &[EntryKind::Add]).unwrap();
    let paper_unit = confirmed.units[0].id.as_str().to_owned();
    let tex = TexInput { artifacts: vec![TexRegistration {
        artifact: "paper".into(), root: "claim.tex".into(), confirmed, patch: Some(patch),
        equation_ids: Default::default(), citation_ids: Default::default(),
    }] };

    let member = |artifact: &str, unit: &str| Member {
        unit: UnitKey { artifact: artifact.into(), unit: unit.into() },
        role: "statement".into(), scope: "claim".into(), ordinal: None,
    };
    let group = GroupRevision {
        group_id: "mixed".into(), retired: false,
        sides: [
            ("text".into(), Side {
                artifact: "paper".into(), kind: ArtifactKind::Tex, language: Some("en".into()),
                members: [("paper-claim".into(), member("paper", &paper_unit))].into(),
            }),
            ("formal".into(), Side {
                artifact: "synthetic".into(), kind: ArtifactKind::Lean, language: None,
                members: [("lean-claim".into(), member("synthetic", "claim"))].into(),
            }),
        ].into(),
    };
    let context = ReviewContext {
        ruleset: "synthetic-1".into(), symbol_table_revision: None, glossary_revision: None,
        shared_heads: Default::default(),
    };
    let review = |claim: &str, helper: &str, build| {
        let mut registration = registration("claim", claim);
        registration.declarations.push(TrackedDeclaration { unit: "definition".into(), name: Name::from_dotted(helper) });
        ReviewSources {
            tex: Some(tex.clone()),
            tex_terms: Vec::new(),
            lean: vec![LeanReviewInput {
                package: ".".into(), toolchain: toolchain_dir(version).unwrap(), build, registration,
            }],
        }
    };

    let store = Store::new(base);
    let domain = Correspondence::new(&store);
    domain.revise("register", &Default::default(), &group).unwrap();
    let initial = review("Synthetic.checked", "Synthetic.finish", build(base, &toolchain).unwrap());
    let basis = domain.prepare_sources("mixed", base, &initial, &context).unwrap();
    let prior = domain.confirm_sources("mixed", "human", &basis, base, &initial, &context, &Evidence {
        method: "human".into(), actor: "synthetic".into(), note: "baseline".into(),
    }).unwrap();

    let next = old.replace("finish", "done").replace("checked", "witness");
    let rename = |id: &str, old: &str, new: &str| ScopedRename {
        side: "formal".into(), namespace: RenameNamespace::LeanDeclaration, scope: "synthetic".into(),
        identity: id.into(), old: old.into(), new: new.into(),
    };
    let permitted = [rename("claim", "Synthetic.checked", "Synthetic.witness"),
        rename("definition", "Synthetic.finish", "Synthetic.done")];
    let attempt = |input: &ReviewSources| {
        let basis = domain.prepare_sources("mixed", base, input, &context).unwrap();
        let outcome = domain.confirm_sources_rename("mixed", "rename", &basis, base, input, &context, &permitted).unwrap();
        (basis, outcome)
    };

    fs::write(&lean_path, &next).unwrap();
    let stale = review("Synthetic.witness", "Synthetic.done", initial.lean[0].build.clone());
    assert!(matches!(attempt(&stale).1, RenameOutcome::NeedsReview {
        reason: RenameReviewReason::IncompleteObservation { .. },
    }));

    for changed in [
        next.replace("n + Marker.value", "n + Marker.value + 1"),
        next.replace("⟨1⟩", "⟨2⟩"),
        next.replace("(n : Nat) : done n", "(done : Nat → Nat) (n : Nat) : done n")
            .replace(" = Synthetic.done n", " = done n"),
        next.replace("theorem witness (n : Nat)", "theorem witness [Inhabited Nat] (n : Nat)"),
        next.replace("theorem witness (n : Nat) : done n = Synthetic.done n",
            "theorem witness (m : Nat) : done m = Synthetic.done m"),
        next.replace(":= rfl", ":= by sorry"),
    ] {
        fs::write(&lean_path, &changed).unwrap();
        let input = review("Synthetic.witness", "Synthetic.done", build(base, &toolchain).unwrap());
        let (_, outcome) = attempt(&input);
        assert!(matches!(outcome, RenameOutcome::NeedsReview { .. }), "{outcome:?} on {changed}");
        assert_eq!(domain.heads("mixed").unwrap(), [prior].into());
    }

    fs::write(&lean_path, &next).unwrap();
    let verified_build = build(base, &toolchain).unwrap();
    let unknown = review("Synthetic.witness", "Synthetic.missing", verified_build.clone());
    assert!(matches!(attempt(&unknown).1, RenameOutcome::NeedsReview {
        reason: RenameReviewReason::IncompleteObservation { .. },
    }));
    let input = review("Synthetic.witness", "Synthetic.done", verified_build);
    let (basis, completed) = attempt(&input);
    let RenameOutcome::Confirmed { receipt } = completed else { panic!("{completed:?}") };
    let history = domain.replay().unwrap();
    let confirmation = history[&receipt].confirmation.as_ref().unwrap();
    assert_eq!(confirmation.basis, basis);
    assert_eq!(confirmation.snapshots["synthetic"].len(), 2);
    let record = confirmation.mechanical.as_ref().unwrap();
    let definition = record.witness.iter().find(|entry| entry.rename.identity == "definition").unwrap();
    assert_eq!(definition.occurrences.len(), 3);
}
