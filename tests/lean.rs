use std::{fs, path::{Path, PathBuf}, process::Command, sync::Mutex};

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
        bytes.push(0);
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
        let source = SOURCES[3].1.replace('\n', "\r\n");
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
        assert_eq!(find("bounds").kind, DeclKind::Lemma);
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
            .replace("bound = bound := rfl", "bound = bound := Eq.trans rfl rfl")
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
