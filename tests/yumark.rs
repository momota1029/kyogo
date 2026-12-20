//! A map is a review lead only. Diff the supplied buffers without visiting
//! the original paths, the Kyogo store, a TeX engine, or the Yulang VM.
use kyogo::{
    Error,
    correspondence::yumark::{self, Map},
};
use serde_json::{Value, json};
use std::{fs, process::Command};

const TEX: &str = include_str!("fixtures/yumark/source.tex");
const DRAFT: &str = include_str!("fixtures/yumark/main.yu");
const MAP: &str = include_str!("fixtures/yumark/main.yu.map.json");

fn mapped(mutator: impl FnOnce(&mut Value)) -> Map {
    let mut v: Value = serde_json::from_str(MAP).unwrap();
    mutator(&mut v);
    serde_json::from_value(v).unwrap()
}

#[test]
fn preserves_only_source_identities_and_review_warnings() {
    let m = mapped(|v| {
        let t = &mut v["items"][2];
        t["review"] = json!(["citation"]);
        t["tojihimo"] = json!([{"start":52,"end":133,"artifact":"text.ja","unit":"p-123456789abc",
            "groups":["old.ja-en"],"confirmed":true}]);
    });
    let report = yumark::scan(TEX, DRAFT, &m).unwrap();
    assert_eq!(report.candidates.len(), 5);
    assert_eq!(report.review, "pending");
    assert!(report.changes.is_empty());
    let theorem = &report.candidates[2];
    assert!(theorem.draft_text.starts_with("\\theorem:texref3"));
    assert_eq!(theorem.item.label.as_deref(), Some("thm:square"));
    assert_eq!(theorem.item.tojihimo[0].groups, ["old.ja-en"]);
    assert_eq!(theorem.item.warnings, ["citation"]);
    assert!(theorem.draft_units.is_empty());
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("confirmed")
    );
}

#[test]
fn rejects_forged_maps_stale_files_and_non_utf8_extents() {
    let m = mapped(|_| {});
    assert!(matches!(
        yumark::diff(&TEX.replace('\n', "\r\n"), DRAFT, &m),
        Err(Error::StaleBasis(_))
    ));
    assert!(matches!(
        yumark::scan(TEX, "edited", &m),
        Err(Error::StaleBasis(_))
    ));
    for change in [
        ("/draft/source", json!("altered")),
        ("/draft/review", json!("confirmed")),
        ("/origin/path", json!("../source.tex")),
        ("/items/0/original", json!("not a match")),
        ("/items/1/end", json!(55)),
        ("/items/0/yu_start", json!(261)),
        ("/items/0/yu_start", json!(0)),
        ("/items/0/yu_end", json!(333)),
        (
            "/items/0/tojihimo",
            json!([{"start":61,"end":99,"artifact":"a","unit":"p1","groups":[]} ]),
        ),
        ("/section/end", json!(223)),
        ("/offsets", json!("utf16")),
        ("/version", json!(2)),
    ] {
        let m = mapped(|v| {
            if change.0 == "/items/0/tojihimo" {
                v["items"][0]["tojihimo"] = change.1;
            } else {
                *v.pointer_mut(change.0).unwrap() = change.1;
            }
        });
        assert!(yumark::diff(TEX, DRAFT, &m).is_err(), "{}", change.0);
    }
}

#[test]
fn edits_include_unmapped_code_while_origin_ranges_stay_fixed() {
    let m = mapped(|_| {});
    let edited = format!(
        "// note\r\n{}",
        DRAFT
            .replace("準備", "準則")
            .replace("follows.", "holds.\n\n追記。")
    );
    let report = yumark::diff(TEX, &edited, &m).unwrap();
    assert_eq!(report.review, "pending");
    assert_ne!(report.draft_revision, report.current_revision);
    assert_eq!(report.changes.len(), 3);
    assert!(report.changes[0].candidates.is_empty());
    assert_eq!(report.changes[1].candidates, [0]);
    assert_eq!(report.changes[2].candidates, [3]);
    assert_eq!(report.changes[1].before, "備");
    assert_eq!(report.changes[1].after, "則");
    assert_eq!(report.candidates[3].item.yu_start, 342);
}

#[test]
fn deltas_reconstruct_exact_bytes_with_repetition_moves_and_deletion() {
    let m = mapped(|_| {});
    for edited in [
        String::new(),
        "🕊️\r\n".to_owned(),
        DRAFT.to_owned(),
        DRAFT.repeat(2),
        DRAFT.split_inclusive('\n').rev().collect(),
        DRAFT.replace('\n', "\r\n"),
        DRAFT.replace("First paragraph.\n\n", ""),
        format!("{DRAFT}Extra\n"),
    ] {
        let report = yumark::diff(TEX, &edited, &m).unwrap();
        let mut replay = DRAFT.to_string();
        for edit in report.changes.iter().rev() {
            assert_eq!(&DRAFT[edit.yu_start..edit.yu_end], edit.before);
            assert_eq!(&edited[edit.edited_start..edit.edited_end], edit.after);
            replay.replace_range(edit.yu_start..edit.yu_end, edit.after);
        }
        assert_eq!(replay, edited);
    }
}

#[test]
fn commands_read_only_the_three_explicit_inputs() {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in [("in.tex", TEX), ("book.yu", DRAFT), ("sidecar.json", MAP)] {
        fs::write(dir.path().join(path), text).unwrap();
    }
    let run = |cmd: &str| {
        Command::new(env!("CARGO_BIN_EXE_kyogo"))
            .current_dir(dir.path())
            .args([cmd, "in.tex", "book.yu", "sidecar.json"])
            .output()
            .unwrap()
    };
    assert!(run("yumark-scan").status.success());
    fs::write(dir.path().join("book.yu"), DRAFT.replace("square", "area")).unwrap();
    assert_eq!(run("yumark-scan").status.code(), Some(3));
    let diff = run("yumark-diff");
    assert!(diff.status.success());
    let v: Value = serde_json::from_slice(&diff.stdout).unwrap();
    assert_eq!(v["changes"][0]["candidates"], json!([2]));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn optional_tojihimo_projection_checks_content_and_reverse_index() {
    let pair = include_str!("fixtures/yumark/draft.json");
    let mut pair: tojihimo::publication::PublishedPair = serde_json::from_str(pair).unwrap();
    let map = mapped(|_| {});
    let mut report = yumark::scan(TEX, DRAFT, &map).unwrap();
    report.attach_units(&pair).unwrap();
    assert_eq!(
        report.candidates[2].draft_units.iter().next().unwrap(),
        "p-000000000003"
    );
    assert!(report.candidates[2].item.tojihimo.is_empty());
    assert_eq!(report.review, "pending");
    assert!(matches!(
        yumark::diff(TEX, "other", &map)
            .unwrap()
            .attach_units(&pair),
        Err(Error::StaleBasis(_))
    ));
    let mut corrupt = pair.clone();
    corrupt.source_map.snapshot.sources[0].range_index[0]
        .ids
        .clear();
    assert!(report.attach_units(&corrupt).is_err());
    let mut corrupt = pair.clone();
    corrupt.source_map.snapshot.units[1].spans[0] = usize::MAX;
    assert!(report.attach_units(&corrupt).is_err());
    pair.source_map.snapshot.units[1].content_hash =
        pair.source_map.snapshot.units[0].content_hash.clone();
    assert!(report.attach_units(&pair).is_err());
}
