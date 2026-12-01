# 版付きモデル照合と著者への問い

校合は、現在の対応群を再観測し、全構成単位と依存を特定してから比較する。既存の確認がそのまま使える場合は `already_confirmed` を返す。許可済みの改名を機械確認できる場合は `mechanical_available` と基準を返すので、同じ入力と改名表を `confirm-rename` に渡す。初回や実質的な変更など、残った比較にだけモデル要求を作る。観測不能、群の競合、改名検査で見つかった衝突は照会前に処理する。[改名の機械確認](rename.md)

## ローカルで要求を作る

`REVIEW.json` は `prepare` と同じ合成入力、TeX、または TeX と Lean の登録を使う。以下は合成フィクスチャの例。生成した要求には観測した主張原文が含まれる。

```sh
repo=$(mktemp -d)
fixture=tests/fixtures/k02
kyogo --root "$repo" revise "$fixture/group.json" register
kyogo --root "$repo" review bounds --plan "$fixture/review.json" OPTIONS.json
kyogo --root "$repo" review bounds --emit-request "$fixture/review.json" OPTIONS.json > "$repo/request.json"
```

`OPTIONS.json` では照合規則、プロンプトの改訂、比較に使う言語、許可する改名の一覧を指定する。照合規則は観測側の `context.ruleset` と揃える。

```json
{
  "task_policy": {
    "ruleset": "fixture-1",
    "prompt_revision": "synthetic-1",
    "comparison_language": "ja"
  },
  "permitted_renames": []
}
```

`kyogo.review.request.v1` には版付き基準、前回と現在の主張、半開 UTF-8 バイト範囲付き抜粋、依存、差分、該当する記号と用語、機械検査、比較義務が入る。比較義務は面の組ごとに両面のすべての構成単位を含み、複数の Lean 補題が一つの主張を表せる。過去の確認が見つかる場合は削除したメンバーも `removed_members` と差分で参照できる。基準のダイジェストは正準 JSON の SHA-256 で、入力のダイジェストは `payload_digest` 自身を除いた要求の正準 JSON から計算する。制限は要求 512 KiB、応答 128 KiB、比較義務と現メンバーはそれぞれ最大 256 件。要求が上限を超えると `blocked / input_budget` を返す。

共有の記号表・用語集を使う場合は、既存の `ReviewContext` の `symbol_table_revision`、`glossary_revision`、`shared_heads` で版を指定する。本文は `schema=1`、`payload=<blob ID>` の `SymbolTable`／`Glossary` ボディで、正準 JSON の `entries` に `ScopedSymbolEntry`／`ScopedGlossaryEntry` を持つ。Rust の `SymbolTableV1` と `GlossaryV1` が本文型。

## 応答を記録する

`kyogo.review.response.v1` は要求 ID と二つのダイジェストを返し、比較義務のそれぞれに `match`、`mismatch`、`uncertain` のいずれかを付ける。義務ごとに `covered_members`、`reason_code`、`rationale` と一つ以上の `evidence` を返す。根拠は要求内の `excerpt` と任意の `relative_byte_range` で指定する。全体判定は `mismatch`、`uncertain`、`match` の順で優先する。不一致と判断不能には `question` を付け、その `prompt` と二つ以上の異なる `choices` を返す。各選択肢には後述の `action` と表示用の `label` を指定する。

```sh
kyogo --root "$repo" review bounds --apply-response review-bounds \
  "$fixture/review.json" OPTIONS.json "$repo/request.json" RESPONSE.json synthetic-importer synthetic-model
```

取込時に観測と要求を作り直し、版、義務の完全な集合、メンバー、根拠の所属と UTF-8 境界を確認する。現観測のすべての義務が一致すると、`model` 由来の確認を一件記録する。来歴には規則、要求と応答のダイジェスト、検証済み要約を保存する。CLI 取込の来歴では実行者を `importer`、任意のモデル名を未検証の `claimed_model` に記録する。ライブラリの `ReviewModel` では実行側が提供元とモデル識別子を設定する。Lean の証明検査はスナップショットの独立した記録として残る。

`Correspondence::review` は CLI と同じ処理を提供する。アダプター障害やタイムアウト、不正な応答の後は同じ操作 ID を再試行できる。同じ観測と内容で確定済みの操作を再送すると元の受領 ID が返る。アダプター経由の再送ではモデルを再実行しない。別の内容への操作 ID の流用や、観測が進んだ後の古い結果は拒否される。現行実装の実行用アダプターはテストの偽物のみ。

## 著者に聞く

取込結果が `questions` のときは `receipt` と `kyogo.review.question.v1` の配列を返す。不一致・判断不能の比較義務だけを、群、位置、捕捉した原文から描画した引用、選択肢付きで照会する。`--plan` で照会を再表示でき、`review-history` で記録済みの照会と再観測の指示を読める。

```sh
kyogo --root "$repo" review-answer bounds author-bounds QUESTIONS_RECEIPT \
  "$fixture/review.json" OPTIONS.json DECISION.json
kyogo --root "$repo" verify --domain
```

`DECISION.json` は `author` と `answers` の配列を持つ。各回答の `schema` は `kyogo.review.answer.v1`、必須フィールドは `question_id`、`request_id`、`basis_digest`、`chosen_action`、`rationale`。選べる行動はその問いが提示した次の値。

- `confirm_correspondence` は現在の対応を確認する。未解決の問いすべてにこの回答をそろえて取り込むと、著者名を持つ `human` 由来の確認になる。
- `change_structure`、`change_table`、`change_source` は、群の構成、表、原文をそれぞれ変更する場合に使う。一件でも含むと再観測を要求し、旧基準での照合を閉じる。対応する変更を普段の操作で行い、新しい観測から要求を作る。観測前の回答は新しい版の確認には使えない。

同じ回答を再送できるのは対応する基準が有効な間。確認済みの回答の再送は同じ確認を返す。照会や再観測の記録は群の現在先端を変えず、`verify --domain` で履歴と保存済みの引用を照合する。保存形式は実験中。
