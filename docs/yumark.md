# TeX の節を移したあとの校合

原稿の節を Yumark に移すとき、移行元の TeX と生成直後の Yumark を対で読み、編集後にもう一度突き合わせる。どちらの操作も結果を標準出力に JSON で返す。原稿を実行せず、`.kyogo/` を読み書きしない。元の群が確認済みでも、新しい原稿の `review` は常に `pending` のまま残す。

## 手順

fuzukue で保存した下書きと対応表を使う。リポジトリの見本でも次の操作を試せる。

```sh
cd tests/fixtures/yumark
kyogo yumark-scan source.tex main.yu main.yu.map.json
kyogo yumark-scan source.tex main.yu main.yu.map.json --units draft.json
```

`candidates` は対応表の順に、移行元の `original` と生成時の `draft_text` を並べる。`label` と `target` はそれぞれ TeX のラベルと変換後の名前、`warnings` は変換時に確認を求められた項目。元の綴紐の識別子は `tojihimo[].artifact` と `unit`、既存の校合群は `groups` に残る。これらは対応表の記録であり、現在のストアの登録状況を保証しない。

本文を編集したら同じ対応表で差分を見る。最初の下書きは `draft.source` に入っている。手元では `main.yu` をそのまま編集できる。

```sh
kyogo yumark-diff source.tex main.yu main.yu.map.json
```

- `changes` の各要素は、編集前の `yu_start..yu_end` から切り出した `before` と、編集後の `edited_start..edited_end` にある `after` を示す。範囲はすべてファイル先頭から数えた UTF-8 バイト単位、終端を含まない。
- `changes[i].candidates` はその差分に触れる移行時の候補番号（0 始まり）。段落境界への挿入では両隣を挙げる。前置きだけの変更など、対応する元の節がない差分も省かない。
- 両方に一度だけ現れ、順に揃う行を目印にする。その間の共通部分を前後から取り除く。繰り返しや移動によって複数の編集をまとめて表示することがある。分割・統合や移動後の対応先は人が判断する。

## マクロを変えた後に数式を見直す

対応表に `math` があれば、`yumark-diff` は変更した文字列を `changes` に、見直す数式を `recheck` に分けて返す。たとえば移行時に `\G` の定義で `\R` を使い、本文の最初の式で `\G{x}` を使っていたとする。前置きの `my texmR` だけを書き換えても、次のように本文の式までたどれる。

```json
{"formula":0,"item":0,"direct":false,"definitions":["R"],"uncertain":false}
```

- `formula` は対応表の `math.formulas`、`item` は `items`（出力の `candidates`）の添字で、両方とも 0 始まり。移動後も生成時の位置を指す。
- `direct` は式自体の範囲にテキスト差分が重なった印。`definitions` はその式から直接・間接に呼んでいた定義のうち、変更された TeX 名の一覧。式と定義を両方直した場合は両方を示す。
- `uncertain` は名前や呼び出しの変更、範囲をまたぐ編集、行の順序の逆転、同名の宣言の追加など、移行時の対応が崩れた可能性を示す。判定は文字列によるもので、編集後のプログラムを実行したり新たな依存を確定したりしない。新しい式には移行時の添字がないため `changes` で確認する。移動や編集が一つの差分にまとまると、間の式も対象になり得る。
- `math` を持たない従来の v1 対応表もそのまま使える。その場合と未編集の下書きでは `recheck` は空になる。いずれの結果も確認済みの扱いにはならない。

`math.revision` は `math` から `revision` を除き、全階層のオブジェクトのキーをソートした空白なしの UTF-8 JSON の SHA-256（小文字の十六進表記）。検査対象は元の TeX と `draft.source`。宣言名と引数の数、式と呼び出しの範囲、呼び出し先が先に出力された定義であることを調べる。変換できなかった式は `reason` を持ち、定義への依存は空になる。

## 綴紐の識別子を併記する

Yumark に対応した綴紐で `init`、編集後に `update` を実行した場合、各時点の v2 公開ファイルを任意で指定できる。

```sh
kyogo yumark-diff source.tex main.yu main.yu.map.json --units edited.json
```

生成時の候補には `draft_units`、差分の編集後の範囲には `edited_units` を付ける。どちらも Yumark 側で独立に採番した ID で、未割当や削除では空になり得る。単一ファイルのスナップショットが対象。編集後の版と現在のファイルが一致し、生成時の版を履歴から一意に引けることを要求する。参照する版の範囲、単位の内容ハッシュ、逆引きの整合性を検査する。Yumark の見出しを TeX として再解釈することは避け、綴紐の履歴全体や確認操作の検証は行わない。

## 入力と停止条件

対応表は `yumark-tex-map` v1、`utf8-bytes`、`sha256`。指定した各入力は 4 MiB まで。パスはコマンド引数からだけ読み、対応表内のパスを開かない。改行を含む元の TeX 全体と生成時の下書きの SHA-256、選んだ節の範囲、各ブロックの TeX 原文と両側の範囲を照合する。`spans_revision` は各項目の `start`、`end`、`yu_start`、`yu_end` を順に 8 バイトのビッグエンディアン符号なし整数として連結した列の SHA-256。本文を変えずに区切りだけずらした場合も検出する。版ずれは終了コード 3、範囲や JSON の不整合は 2。元の TeX が変わったら対応表を作り直す。対応表と出力は原文を含むので扱いに注意する。

Rust の入口は `kyogo::correspondence::yumark` の `scan`、`diff` と `Report::attach_units`。既存の群、登録処理、確認の規則には変更を加えない。
