# kyogo

原稿、訳文、Lean の対応と確認の記録を `.kyogo/` に持ち、突き合わせる道具（校合）。

仕様: [docs/spec.md](docs/spec.md)

仕様内のファイルと行の参照は、特記がない限り fuzukue リポジトリ（コミット fa3e05a 前後）を指す。

[TeX の節を Yumark に移したあとの校合](docs/yumark.md)では、対応表を使って下書きの候補と編集差分を確認できます。

## 実験実装

Rust ライブラリとして、内容アドレス付きレコードの保存、検証、イベントの再生を提供します。
レコードは Git diff で読める UTF-8 テキストで保存し、スナップショットなどの大きな内容はブロブとして共有します。
保存形式は **不安定** です。ディレクトリ名の `v1` は実験用で、公開形式の互換性を約束するものではありません。
対応群の登録、確認、差分表示、競合解決を CLI と Rust ライブラリで試せます。実験用 TeX と Lean アダプターで観測し、確認済みの群の改名を機械で検証できます。
[TeX の対応範囲と操作](docs/tex.md)、[Lean 宣言の観測](docs/lean.md)、[合成フィクスチャでの実行手順](docs/correspondence.md)、[改名の機械確認](docs/rename.md)、[版付きモデル照合と著者への問い](docs/review.md)、[保存形式の詳細](docs/store.md)、[移行予行と安定性の判定](docs/stability.md) を参照してください。

```sh
cargo test --locked
```

## ライセンス

`MIT OR Apache-2.0` のデュアルライセンスです。[MIT License](LICENSE-MIT) か [Apache License 2.0](LICENSE-APACHE) を選んで利用できます。
