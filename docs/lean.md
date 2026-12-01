# Lean 宣言の観測

実験実装は、単一の合成 Lake パッケージから、登録した宣言の型・ソース位置・証明の観測を返します。観測とビルド証跡は JSON で出力します。対応群の確認イベントに取り込む操作は後続段階で扱います。

## パッケージと実行環境

- Linux で検証した Lean は `4.35.0`（`eb6cafb7290e8bd5f2937522d8d804f58f02bafc`）と `4.36.0`（`611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9`）です。コマンドにはインストール済みのツールチェーンディレクトリを渡します。`lean-toolchain` には一致する `leanprover/lean4:v…` を指定します。
- `lakefile.toml` は `name`、省略可能な `defaultTargets`、`name` のみを持つ一つの `[[lean_lib]]` を受け付けます。ライブラリのルートと配下の通常の Lean モジュールを対象とし、依存は同じパッケージ内のモジュールとインストール先の同梱ライブラリに限ります。
- パッケージとインストール済みの Lean は信頼できるものを使ってください。Lean の elaboration はインポートの初期化処理やパッケージ内のコードを実行し得ます。

## ビルドと観測

リポジトリのルートから、合成パッケージを一時ディレクトリへコピーします。普段の Lake ビルドと並行して扱えるよう、検証用の成果物はパッケージ内の `.lake/kyogo/build-…/lib` に置きます。

```sh
pkg=$(mktemp -d)
cp -R tests/fixtures/lean/. "$pkg"
printf '%s\n' 'leanprover/lean4:v4.36.0' > "$pkg/lean-toolchain"
toolchain="${ELAN_HOME:-$HOME/.elan}/toolchains/leanprover--lean4---v4.36.0"

cargo run --locked --offline -- --root "$pkg" lean-build "$toolchain" > "$pkg/build.json"
cargo run --locked --offline -- --root "$pkg" lean-scan "$toolchain" \
  "$pkg/build.json" "$pkg/registration.json"
```

`lean-build` はソースのスナップショットから新しい Lake ビルドを作り、パッケージのソース、設定、ローカルの `.olean` などの成果物、ツールチェーンの版と実行ファイルを証跡に記録します。Lake のダウンロードキャッシュを無効にし、設定で依存パッケージを受け付けないため、Lake による依存の取得やツールチェーンのインストールは行いません。同梱ライブラリは指定したツールチェーンの配布物として扱います。

`lean-scan` はビルド証跡と現在のファイルを照合し、検証したソースと成果物のコピーを使って一つのモジュールを elaboration します。変更・欠落した前提があれば終了コード 3 を返します。新しい版の観測には `lean-build` を明示的に実行します。不要になったビルドディレクトリは削除できます。

[`registration.json`](../tests/fixtures/lean/registration.json) の `artifact` と `unit` は手動で割り当てます。各 `name` は現在の完全修飾名で、一つの名前と一つの ID を対応させます。Lean の名前は文字列成分と数値成分からなる配列です。数値成分には十進文字列を使います。対象は元のコマンドの識別子と位置が一致する `theorem`、`lemma`、`def` です。合成パッケージの `lemma` は通常の定理宣言に展開する構文です。未知の名前、インポートされた名前、`abbrev` などの対象外の宣言は終了コード 4 で観測全体を止めます。匿名・private 宣言、相互定義、モジュールシステムを使う観測対象、自動生成名の追跡は将来の範囲です。

## 観測の読み方

- `command`、`name_span`、`signature` は元ファイルのハッシュと UTF-8 の半開バイト範囲を持ちます。型注釈を省略した定義では `signature` を識別子直後の空範囲で表します。
- `type` は Lean の elaboration 後の式を表します。束縛子の表示名、引数種別、de Bruijn index、universe の適用を保持します。`type_hash` は束縛子の表示名と位置情報を除いた構造の指紋で、簡約や定義的等しさの判定は行いません。
- `proof` は定理と補題の右辺の原文・証明項を別々に指紋化します。`def` の値は `definition` と `definition_hash` に記録します。型と値の参照はモジュール付きで返します。ローカル依存の型と定義値を辿り、定理の証明依存は型の依存と独立に扱います。
- `check.axioms` は Lean の `collectAxioms` による推移的な公理一覧です。`check.has_sorry` は `sorryAx` を含むことを表します。elaboration の成功と公理の採否は別の判断です。

TeX と Lean の混在群にビルド証跡を登録する手順と、宣言名の機械確認で扱う範囲は [改名の機械確認](rename.md) を参照してください。

Rust API は `kyogo::correspondence::lean` の `LeanToolchain::open`、`build`、`observe` です。両方のインストール済み Lean を必須として統合試験を実行するには `KYOGO_REQUIRE_LEAN=1 cargo test --locked --offline --test lean` を使います。JSON のスキーマと指紋の形式は実験段階です。
