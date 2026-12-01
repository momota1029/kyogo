# 合成アダプターで対応群を確かめる

校合の合成実装はすべての面を対等に扱い、群ごとに確認を記録する。面は文書またはパッケージ、単位はその中の安定 ID で識別する。群をまたいで単位やスナップショットを共有できる。ファイル位置、ラベル、完全修飾名は観測属性として保存する。このページの例は TeX と Lean の観測に合成フィクスチャの値を用いる。実際の TeX を入力とする操作は [TeX 原稿と翻訳の対応](tex.md)、合成 Lake パッケージの実観測は [Lean 宣言の観測](lean.md) を参照。

## 実行例

リポジトリのルートから実行する。保存先を一時ディレクトリに切り替え、標準出力の JSON を次の操作に渡す。

```sh
repo=$(mktemp -d)
fixture=tests/fixtures/k02
cargo run --locked -- --root "$repo" revise "$fixture/group.json" register-bounds
cargo run --locked -- --root "$repo" prepare bounds "$fixture/review.json" > "$repo/basis.json"
cargo run --locked -- --root "$repo" confirm bounds confirm-bounds "$repo/basis.json" "$fixture/review.json" "$fixture/evidence.json"
cargo run --locked -- --root "$repo" status bounds "$fixture/review.json"
cargo run --locked -- --root "$repo" diff bounds "$fixture/review.json"
cargo run --locked -- --root "$repo" verify --domain
```

フィクスチャには和文、英訳、二つの補題を含む Lean 面がある。依存する補助単位の相互参照は単位 ID で表し、保存オブジェクトの循環を作らない。確認結果の `members` から本文 ID を選び、`snapshot SNAPSHOT_ID` で確認当時の原文と、半開 UTF-8 バイト範囲、正規化形、依存、証明の情報を表示できる。

TeX と Lean の実観測を組み合わせた操作や、確認済みの群の更新手順は [改名の機械確認](rename.md) を参照。モデル照合の入出力と著者回答は [版付きモデル照合と著者への問い](review.md) を参照。

## 観測・確定・競合

- `revise REVISION.json OPERATION [HEAD]` は群の構成全体を追記する。現在の構成を改訂するときは先端を指定する。各群には二面以上、各面には一単位以上を置く。役割と範囲はメンバーごとに記録し、順序は明示した `ordinal` でだけ指定する。群・面・文書・単位・メンバー・操作の ID は英数字・ピリオド・ハイフン・アンダースコアからなる 1–128 バイトとする。
- `prepare` は読取り専用。基準に群の先端、構成、直前の確認、ソースの相対パスと内容ハッシュ、アダプターの版、規則、共有対象の期待先端と観測入力のダイジェストを含める。`confirm` は現在の合成入力と基準を比較し、依存を含むすべての単位が観測された場合に確定する。規則や記号表などの共有対象の先端は群の先端と同じロックで検証する。
- `status` と `diff` は各先端について、主張や依存が変わった面、欠落、観測不能、改名候補、証明の差と検査結果を返す。完全な走査で明示した欠落を `missing` とする。証明だけが変わったときは主張の確認状態を保つ。長期に記録する原文は主張の範囲だけであり、観測時に全ファイルのハッシュと範囲を記録する。
- 競合時は `status` に全先端が出る。`resolve GROUP OPERATION SELECTED_HEAD HEAD HEAD [HEAD ...]` にその全先端と採用する先端を渡す。改訂・競合解決の直後は採用した構成を未確認として扱う。過去の確認は履歴から読める。
- `verify` は物理検証、`verify --domain` は型と履歴も含む検証。CLI の終了値は成功が 0、引数・入力・検証エラーが 2、基準の陳腐化・競合が 3、未対応の形式が 4、入出力エラーが 5。

保存形式は **不安定** である。オブジェクト公開の順序と容量制限は [実験用ストアの使い方](store.md) を参照。
