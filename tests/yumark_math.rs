use kyogo::correspondence::yumark::{self, Map};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, process::Command};

const TEX: &str = r"\newcommand{\R}{\mathbb{R}}
\newcommand{\G}[1]{\R+#1}
\section{例}
One $\G{x}$.

Two $\R$.

Three \[x^2\]
";
const YU: &str = r"my texmR = '$ℝ$
my texmG arg = '$\texmR;+\arg;$
write_article manuscript::get()

...

# 例
One $ texmG(x) $.

Two $ \texmR; $.

Three $$ x^2 $$
";

fn sign(index: &mut Value) {
    index.as_object_mut().unwrap().remove("revision");
    index.sort_all_objects();
    index["revision"] = json!(hex::encode(Sha256::digest(index.to_string())));
}

fn span(t: &str, y: &str, dependency: Option<&str>) -> Value {
    let start = TEX.find(t).unwrap();
    let left = YU.find(y).unwrap();
    let mut uses = vec![];
    if let Some(name) = dependency {
        let at = start + t.find(&format!("\\{name}")).unwrap();
        let pos = left + y.find(&format!("texm{name}")).unwrap();
        uses.push(json!({"name":name, "start":at,"end":at+1+name.len(),
            "yu_start":pos,"yu_end":pos+4+name.len()}));
    }
    json!({"start":start,"end":start+t.len(),"yu_start":left,"yu_end":left+y.len(),"uses":uses})
}

fn sidecar() -> Value {
    let defs: Vec<_> = ["R", "G"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let mut def = span(
                TEX.lines().nth(i).unwrap(),
                YU.lines().nth(i).unwrap(),
                (i == 1).then_some("R"),
            );
            def["name"] = json!(name);
            def["yu_name"] = json!(format!("texm{name}"));
            def["arity"] = json!(i);
            def
        })
        .collect();
    let forms: Vec<_> = [
        (r"$\G{x}$", "$ texmG(x) $", Some("G")),
        (r"$\R$", r"$ \texmR; $", Some("R")),
        (r"\[x^2\]", "$$ x^2 $$", None),
    ]
    .into_iter()
    .map(|(t, y, name)| {
        let mut f = span(t, y, name);
        f["item"] = json!(0);
        f["kind"] = json!(if name.is_some() { "inline" } else { "display" });
        f
    })
    .collect();
    let mut math = json!({"definitions":defs,"formulas":forms});
    sign(&mut math);
    let start = TEX.find(r"\section").unwrap();
    let at = YU.find('#').unwrap();
    let mut hash = Sha256::new();
    for v in [start, TEX.len(), at, YU.len()] {
        hash.update((v as u64).to_be_bytes());
    }
    json!({
        "format":"yumark-tex-map","version":1,"offsets":"utf8-bytes","hash":"sha256",
        "origin":{"path":"source.tex","section_start":start,"revision":hex::encode(Sha256::digest(TEX))},
        "draft":{"path":"main.yu","review":"pending","source":YU,"revision":hex::encode(Sha256::digest(YU))},
        "section":{"start":start,"end":TEX.len(),"title":"例","level":1},
        "items":[{"kind":"text","original":&TEX[start..],"start":start,"end":TEX.len(),"yu_start":at,"yu_end":YU.len()}],
        "spans_revision":hex::encode(hash.finalize()),"math":math
    })
}

#[test]
fn cli_separates_unchanged_formulas_from_text_edits() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    write("source.tex", TEX);
    write("main.yu", &YU.replace('ℝ', "ℚ").replace("x^2", "x^3"));
    let mut map = sidecar();
    write("map.json", &map.to_string());
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_kyogo"))
            .current_dir(dir.path())
            .args(["yumark-diff", "source.tex", "main.yu", "map.json"])
            .output()
            .unwrap()
    };
    let result = run();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let v: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(v["review"], "pending");
    assert_eq!(v["changes"].as_array().unwrap().len(), 2);
    assert_eq!(v["changes"][0]["candidates"], json!([]));
    assert_eq!(
        v["recheck"],
        json!([
            {"formula":0,"item":0,"direct":false,"definitions":["R"],"uncertain":false},
            {"formula":1,"item":0,"direct":false,"definitions":["R"],"uncertain":false},
            {"formula":2,"item":0,"direct":true,"definitions":[],"uncertain":false}
        ])
    );
    map["math"]["definitions"][0]["arity"] = json!(1);
    write("map.json", &map.to_string());
    assert_eq!(run().status.code(), Some(2));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn unaffected_new_and_changed_dependencies() {
    let map: Map = serde_json::from_value(sidecar()).unwrap();
    assert!(yumark::scan(TEX, YU, &map).unwrap().recheck.is_empty());
    let edited = YU.replace("One", "題");
    assert!(yumark::diff(TEX, &edited, &map).unwrap().recheck.is_empty());
    let edited = YU.replace("+", "-");
    let report = yumark::diff(TEX, &edited, &map).unwrap();
    assert_eq!(report.recheck.len(), 1);
    assert_eq!(report.recheck[0].formula, 0);
    assert_eq!(
        report.recheck[0]
            .definitions
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        ["G"]
    );
    // A formula can be touched through both paths. Keep it as one entry.
    let both = YU.replace('ℝ', "ℚ").replace("texmG(x)", "texmG(y)");
    let report = yumark::diff(TEX, &both, &map).unwrap();
    assert_eq!(report.recheck.len(), 2);
    assert!(report.recheck[0].direct && report.recheck[0].definitions.contains("R"));
    assert!(!report.recheck[1].direct);
    let line = "One $ texmG(x) $.\n";
    let moved = format!("{}{line}", YU.replace(line, ""));
    let report = yumark::diff(TEX, &moved, &map).unwrap();
    assert!(report.recheck.iter().any(|r| r.formula == 0 && r.uncertain));
    for edited in [
        YU.replace("texmG(x)", "texmG(\\texmR;)"),
        YU.replace("texmG(x)", "texmH(x)"),
        YU.replace("my texmG", "my texmG = '$0$\nmy texmG"),
    ] {
        let report = yumark::diff(TEX, &edited, &map).unwrap();
        assert_eq!(report.recheck.len(), 1);
        assert!(report.recheck[0].uncertain);
    }
}

#[test]
fn reject_incoherent_math_even_with_fresh_hash() {
    for (pointer, bad) in [
        ("/definitions/0/arity", json!(2)),
        ("/definitions/0/yu_name", json!("texmOther")),
        ("/definitions/1/uses/0/name", json!("G")),
        ("/definitions/1/uses", json!([])),
        ("/formulas/1/item", json!(1)),
        ("/formulas/0/uses/0/yu_end", json!(YU.len())),
        ("/formulas/0/uses/0/start", json!(0)),
        ("/formulas/2/yu_start", json!(YU.find('例').unwrap() + 1)),
        ("/formulas/2/kind", json!("unknown")),
    ] {
        let mut map = sidecar();
        *map["math"].pointer_mut(pointer).unwrap() = bad;
        sign(&mut map["math"]);
        let map: Map = serde_json::from_value(map).unwrap();
        assert!(yumark::scan(TEX, YU, &map).is_err(), "{pointer}");
    }
    let mut map = sidecar();
    map["math"]["formulas"][0]["reason"] = json!("unknown");
    sign(&mut map["math"]);
    assert!(yumark::scan(TEX, YU, &serde_json::from_value(map).unwrap()).is_err());
}

#[test]
fn old_maps_still_diff_without_an_index_but_null_is_invalid() {
    let mut v = sidecar();
    v["math"] = Value::Null;
    assert!(serde_json::from_value::<Map>(v.clone()).is_err());
    v.as_object_mut().unwrap().remove("math");
    let map = serde_json::from_value(v).unwrap();
    let edited = YU.replace('ℝ', "ℚ");
    let report = yumark::diff(TEX, &edited, &map).unwrap();
    assert_eq!(report.changes.len(), 1);
    assert!(report.recheck.is_empty());
}

// Produced by Yuami 603980c640 with --tex-draft. Fuzukue represents an
// empty item review as null when it serializes the map.
const CURRENT_TEX: &str = include_str!("fixtures/yumark-modern/main.tex");

const CURRENT_MAP: &str = include_str!("fixtures/yumark-modern/main.yu.map.json");

fn current_yu() -> String {
    let value: Value = serde_json::from_str(CURRENT_MAP).unwrap();
    value["draft"]["source"].as_str().unwrap().to_owned()
}

#[test]
fn named_declarations_propagate_while_inline_alphabets_stay_local() {
    let yu = current_yu();
    let m: Map = serde_json::from_str(CURRENT_MAP).unwrap();
    let report = yumark::scan(CURRENT_TEX, &yu, &m).unwrap();
    assert!(report.candidates.iter().all(|c| c.item.warnings.is_empty()));
    assert!(report.changes.is_empty() && report.recheck.is_empty());
    let changed = yu.replace("bb(Q)", "bb(Z)");
    let report = yumark::diff(CURRENT_TEX, &changed, &m).unwrap();
    assert_eq!(
        report.recheck.iter().map(|f| f.formula).collect::<Vec<_>>(),
        [1, 2]
    );
    for f in &report.recheck {
        assert_eq!(f.definitions.iter().copied().collect::<Vec<_>>(), ["V"]);
        assert!(!f.direct && !f.uncertain);
    }
    let inline = yu.replace("bb(R)", "bb(C)");
    let change = yumark::diff(CURRENT_TEX, &inline, &m).unwrap().recheck;
    assert_eq!(change.len(), 1);
    assert!(change[0].direct && change[0].definitions.is_empty());
    assert_eq!(change[0].formula, 0);
    let shadow = format!("my V = '$x$\n{yu}");
    let shadowed = yumark::diff(CURRENT_TEX, &shadow, &m).unwrap().recheck;
    assert!(
        shadowed
            .iter()
            .any(|f| f.formula == 2 && f.uncertain && f.definitions.contains("V"))
    );
}

#[test]
fn reject_lost_dependencies_and_changed_inline_declaration_spans() {
    let yu = current_yu();
    for (path, bad) in [
        ("/definitions/1/uses", json!([])),
        ("/definitions/2/yu_name", json!("G")),
        ("/formulas/0/uses", json!([])),
        ("/formulas/0/uses/0/alphabet", json!([1, 27])),
        ("/formulas/3/uses/0/native", json!([0, 27])),
        ("/formulas/3/uses/1/inner", json!([0, 27])),
        ("/formulas/3/uses/0/yu_start", json!(0)),
    ] {
        let mut m: Value = serde_json::from_str(CURRENT_MAP).unwrap();
        *m["math"].pointer_mut(path).unwrap() = bad;
        sign(&mut m["math"]);
        let map: Map = serde_json::from_value(m).unwrap();
        assert!(yumark::scan(CURRENT_TEX, &yu, &map).is_err(), "{path}");
    }
    let mut m: Value = serde_json::from_str(CURRENT_MAP).unwrap();
    m["items"][0]["review"] = json!("not a list");
    assert!(serde_json::from_value::<Map>(m).is_err());
}

#[test]
fn a_generated_sidecar_may_exceed_a_record_but_keeps_its_own_limit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("main.tex"), CURRENT_TEX).unwrap();
    fs::write(dir.join("main.yu"), current_yu()).unwrap();
    let scan = || {
        Command::new(env!("CARGO_BIN_EXE_kyogo"))
            .current_dir(dir)
            .args(["yumark-scan", "main.tex", "main.yu", "map.json"])
            .output()
            .unwrap()
    };
    let file = dir.join("map.json");
    fs::write(
        &file,
        format!("{}{CURRENT_MAP}", " ".repeat(kyogo::MAX_RECORD_BYTES)),
    )
    .unwrap();
    let result = scan();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    fs::File::create(&file)
        .unwrap()
        .set_len(4 * kyogo::MAX_RECORD_BYTES as u64 + 1)
        .unwrap();
    let rejected = scan();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("JSON exceeds"));

    fs::write(file, CURRENT_MAP).unwrap();
    let units = dir.join("units.json");
    fs::File::create(units)
        .unwrap()
        .set_len(8 * kyogo::MAX_RECORD_BYTES as u64 + 1)
        .unwrap();
    let rejected = Command::new(env!("CARGO_BIN_EXE_kyogo"))
        .current_dir(dir)
        .args([
            "yumark-scan",
            "main.tex",
            "main.yu",
            "map.json",
            "--units",
            "units.json",
        ])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("JSON exceeds"));
}
