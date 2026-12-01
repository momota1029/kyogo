# 改名の機械確認

改名前に確認済みの対応群を、TeX と Lean の各面で個別に比較する。各面の前回と現在の観測から、安定 ID、主張の構造、解決済み参照、推移的な依存が、指定した改名の下で保存されることを検証する。モデル呼出しはゼロ。モデル照合の計画でも、許可した改名の機械確認を先に判定する。[版付きモデル照合](review.md)

## 実行手順

1. `revise` で群を登録し、改名前の観測を `prepare` と `confirm` で確認する。確認には `{"method":"human","actor":"author","note":"..."}` のように由来を指定する。TeX は確定済みの tojihimo ID、Lean は手動追跡 ID を使う。
2. 改名を行い、観測の登録も更新する。式と引用の登録は ID を保ってキーを変更する。Lean の登録は追跡 ID を保って完全修飾名を変更し、同じインストール済みツールチェーンで新しいビルド証跡を作る。
3. 改名後の入力で `prepare` を行い、許可する改名の表を JSON 配列にして `confirm-rename` に渡す。

```sh
kyogo --root "$repo" prepare bounds review-after.json > basis-after.json
kyogo --root "$repo" confirm-rename bounds rename-bounds basis-after.json review-after.json renames.json
kyogo --root "$repo" verify --domain
```

TeX だけなら従来の `{"tex":{"artifacts":[…]},"context":{…}}` を使用できる。Lean または TeX の用語表を含む場合は `{"sources":{…},"context":{…}}` を使う。`sources` のフィールドは以下のとおり。

| フィールド | 内容 |
| --- | --- |
| `tex` | 任意。従来の `{"artifacts":[…]}` と同じ内容。 |
| `lean` | `{ "package", "toolchain", "build", "registration" }` の配列。`package` は `--root` 内の相対パスで、ルート自身には `"."` を使う。`toolchain` はインストール済み配布物の絶対パス。`build` と `registration` にはビルド証跡と宣言登録の JSON オブジェクトを入れる。 |
| `tex_terms` | 任意。用語を登録する `{"unit":{"artifact":"paper-en","unit":"theorem-id"},"concept":"upper","spelling":"ceiling"}` の配列。改名前後の入力で同じ成果物・単位・概念 ID を保持する。 |

次は英訳面で式のラベルを変更する表。すべての変更行に `side`、`namespace`、`scope`、`identity`、`old`、`new` を指定する。

```json
[
  {
    "side": "en",
    "namespace": "tex_label",
    "scope": "paper-en",
    "identity": "tex-eq.upper",
    "old": "eq:upper",
    "new": "eq:ceiling"
  }
]
```

| `namespace` | `scope` | `identity` と表記 |
| --- | --- | --- |
| `tex_label` | 成果物 ID | 定理の永続 ID、または `tex-eq.<登録した式の ID>`。表記はラベルのキー。 |
| `tex_citation` | 成果物 ID | 登録した文献のローカル ID。表記は引用キー。 |
| `tex_macro` | 成果物 ID | ルート前置部の対応するリテラルマクロの宣言順（0 始まり）。表記はバックスラッシュなしの制御語。宣言位置の対応、名前以外の定義原文、展開構造が一致すること。 |
| `tex_binder` | `<定理 ID>.formula.<番号>` | `binder.0`。タイトル、本文の順に数式を 0 から数える。単一の `∀` または `∃` と一文字の変数で始まり、比較の両辺が一文字の変数と数値の単純な算術式であるインライン数式を扱う。 |
| `tex_term` | 定理 ID | `tex_terms` で登録した概念 ID。文字だけで構成される単語を、対応する範囲の平文で大文字・小文字を区別して照合する。 |
| `lean_declaration` | 成果物 ID | 手動追跡 ID。表記は完全修飾名。原文の名前と、その宣言を一意に指す elaboration の識別子範囲を対応させる。 |

## 判定と記録

`confirmed` では確認イベントの `receipt` を返す。履歴は `evidence.method = "mechanical"`、`actor = "kyogo"` と、規則版、旧確認 ID、前後の基準、適用した改名と出現位置を保持する。人の確認とモデルの確認はそれぞれ `human` と `model` で区別する。通常の `confirm` に `mechanical` を指定すると拒否する。同じ入力と操作 ID の再送は、同じ現在先端の確認を返す。

`needs_review` では理由を返し、新しい確認は発行しない。初回、競合、メンバーや役割の改訂、失効した観測、規則・共有表の変更、依存や仮定の変更、未解決・複数解決、衝突、捕獲、未許可または一部だけの置換が該当する。曖昧な TeX 継続や参照の詳細、読めなかった Lean 入力は `status` で調べられる。観測時に一意に解決できる構文だけを置換対象にし、残りの主張原文は同じであることを要求する。証明は別に指紋化し、Lean の推移依存に `sorryAx` がある場合は保留する。

現在の Lean プロファイルではローカル追跡単位の宣言名を扱う。公開・暗黙の引数名や入れ子の束縛子の改名、未登録の依存宣言の改名、共有の記号表・用語集レコードの改訂はレビューに回る。TeX の入れ子の量化や、式をまたいで推測する束縛、複数語・非字句的な用語置換も同様に扱う。既存の確認に解決済み構造が含まれない場合は、現行アダプターで明示確認してから使う。

Rust API の入口は `Correspondence::confirm_tex_rename` と `Correspondence::confirm_sources_rename`。確認と観測の記録形式は実験段階。
