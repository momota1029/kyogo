use std::{fs, path::{Path, PathBuf}};

use kyogo::correspondence::lean::{
    LeanError, LeanRegistration, LeanToolchain, Name, TrackedDeclaration, build, observe,
};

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

fn installed(version: &str) -> Option<LeanToolchain> {
    let elan = std::env::var_os("ELAN_HOME").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".elan")));
    let root = elan.map(|elan| elan.join("toolchains").join(format!("leanprover--lean4---v{version}")));
    if let Some(root) = root.filter(|root| root.join("bin/lean").is_file()) {
        return Some(LeanToolchain::open(&root).unwrap());
    }
    assert!(std::env::var_os("KYOGO_REQUIRE_LEAN").is_none(), "Lean {version} is required");
    eprintln!("skipping Lean {version}: toolchain is not installed");
    None
}

#[test]
fn unknown_declarations_and_stale_builds_stop_observation() {
    for version in ["4.35.0", "4.36.0"] {
        let Some(toolchain) = installed(version) else { continue };
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fixture(base, version);
        let receipt = build(base, &toolchain).unwrap();
        let known = registration("bounds", "Synthetic.bound_eq");
        observe(base, &toolchain, &receipt, &known).unwrap();

        for name in ["Synthetic.unknown", "Synthetic.bound"] {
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
        let olean = base.join(".lake/build/lib/lean/Synthetic/Dependency.olean");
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
    }
}
