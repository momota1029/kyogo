# K02 移行予行と保存形式の安定性

**判定は実験形式の継続。** 合成データの移行予行は成立した。公開形式の安定宣言と実プロジェクトの切替は、下記の条件を満たすまで保留する。

## 移行予行の操作

綴紐の `569ba0b8817b47e1bfeb8b39b1afc3b8df0d820b` が出力する v3 の確定 map と未処理 patch を、同じ基点の組として読み取る。予行には合成データと使い捨ての Git 作業コピーを使う。

```sh
kyogo --root "$rehearsal_repo" import-tojihimo-v3 synthetic rehearsal-01 map.json patch.json
kyogo --root "$rehearsal_repo" read-tojihimo-v3 "$receipt"
kyogo --root "$rehearsal_repo" verify --domain
```

最初のコマンドは受領 ID を JSON 文字列として返す。二つ目はその ID の `map` と `patch` を返す。TeX の観測にはそれぞれを `TexRegistration.confirmed`、`TexRegistration.patch` として渡せる。初回は親なしで取り込み、その後は対象の全先端を末尾の `HEAD` 引数に指定する。先端が複数ある場合は、指定した入力一組を結果とする解決イベントを明示的に作る。過去の受領 ID は読める。同じ操作 ID、親、内容の再送は健全なストア内で元の受領 ID を返す。

`migration/tojihimo/<artifact>` の k3 イベントが、スキーマ版 1 の `TrackingBase` 本文を一つ参照する。本文の `map` と `patch` はそれぞれ k1 ブロブの ID で、値は固定版の型から再符号化したコンパクト JSON である。旧注釈には小数も格納できるため、旧データの JSON と、整数だけを許す Kyogo の型付き本文の JSON を別々に検証する。各ブロブにはヘッダー込みの 4 MiB 上限が適用され、CLI の各 JSON 入力にも 4 MiB 上限がある。旧ファイルの空白やキー順には依存しない。安定 ID、確定順序、退役・統合先、保留理由、候補、適用時の情報を維持する。基点ハッシュが一致しない組は公開前に拒否する。綴紐で書込みが中断した場合は、綴紐の回復を済ませてから取り込む。

## 確認した範囲

| 項目 | 結果 |
| --- | --- |
| 論理同値 | 旧 JSON と再読込した map・patch の型付き全体、基点ハッシュ、全エントリの `show`、`current`、`compose`、適用と中断回復の結果を比較した。合成データには固定の定理 ID、退役 ID と統合先、小数を含む注釈、適用可能な変更、候補が複数あるため保留された差分を含めた。再読込からの Kyogo の TeX 観測でも定理 ID と観測結果が一致した。 |
| 凍結旧版と混在 | 凍結した k1/k2 ベクトルを現在の reader で再生し、同じ作業コピーで k3 取り込みを再生した。実際の `e4e8349` のライブラリは k1/k2 を読み書きし、v3 が加わると検証・個別読取・ブロブ書込み・操作確定を停止した。移行直前の `bdfa434` の CLI は混在ストアの物理検証を通したが、移行の `TrackingBase` 本文を論理検証で拒否した。 |
| 実 Git | 二枝で異なる保留状態を確定し、merge と rebase の結果が同じツリー、同じ二先端、同じ取得内容になることを確認した。新規 clone の `core.autocrlf=true` でも既知の世代と全追跡ファイルのバイトを比較した。Git インデックスからイベントだけを含むツリーを展開すると欠損本文で停止し、全参照をステージすると読めることを確認した。 |
| Linux の公開・回復 | WSL2 上の ext4 で同一ファイルシステム内のハードリンク公開、ディレクトリ同期、既存バイトの保持、シンボリックリンクの拒否を確認した。ext4 から tmpfs へのハードリンクは `EXDEV` となり、対象ファイルは公開されなかった。既存の子プロセス停止試験は本文公開後とイベント公開後の再試行を確認した。 |
| Linux の Git 属性 | 通常の実効属性を検査した。ローカル属性が LF を CRLF に上書きできる状態では、チェックアウト前の物理検証は通る。Git が変換した後は検証が失敗し、属性を除いてチェックアウトし直すと回復した。 |

## 安定宣言までに残る条件

- **版と意味の契約を確定する。** 物理の世代・配置・種別・参照制約、論理本文の版、対象ごとの必須本文と個数、ID の制約を公開仕様として凍結する。未知の必須世代・論理本文に対する旧 reader/writer の停止条件を決める。`bdfa434` は k3 の存在だけでは汎用の物理書込みを停止できないため、既存の k3 を読める版に必須の意味を追加する際の停止境界が要る。
- **互換性の受入範囲を広げる。** 凍結ベクトルを独立した実装や配布ツール版でも検証し、UTF-8・正準 JSON・長さ・異種参照・未知必須の境界を固定する。今回の合成移行は、保留付きの変更と退役・統合履歴を扱った。分割・統合の保留、無記名の損傷観測、手動判断、入力が単件上限を超える場合について、同値性と切替手順を追加で確認する。
- **操作 ID の衝突から回復できるようにする。** 枝の間で同じ操作 ID が異なる内容に使われた場合の診断に両オブジェクト、対象、場所を含め、影響する履歴を特定して回復できる手順を用意する。健全なストアに限る再送契約と、他対象への影響を遮断できる範囲を仕様化する。
- **容量の診断と運用を検証する。** 到達済みと未到達を分けた容量診断、安全に回収できる条件、上限超過後の検証と追記の手順をそろえる。代表的な規模の合成原稿で最大時の時間・メモリ量と Git pack の容量を計測し、公開上限を決める。
- **Git の検査を操作として用意する。** 属性ファイルの欠落・差異と実効属性の優先順位を診断し、インデックスと任意のコミットツリーの到達性を検査できるようにする。今回のインデックス試験は合成ツリーを展開して検査した。通常の検証は作業コピーを読む。
- **クラッシュの境界を検証する。** ハードリンク成立後から親ディレクトリ同期までの停止、同期失敗、実際の電源断後の回復を試す。失敗時にイベントが公開されたか、同じ操作 ID で再試行できるかを OS・ファイルシステム別の契約に含める。Linux でのシステムコール成功と子プロセス停止だけでは、電源断時の耐久性は確定しない。
- **Windows と macOS の項目は未検証。** Windows の NTFS で fresh clone・checkout・merge/rebase と保存バイトを比較し、ハードリンク、ファイル・ディレクトリ同期、ロック、再解析ポイント、大小文字、長いパスと失敗時の回復を検証する。macOS の APFS でも同じ Git と公開・回復の試験を行い、大小文字と Unicode 正規化の違いを確認する。両 OS でハードリンクが使えないボリュームのエラー契約を確かめる。
- **作業コピーの信頼境界を定める。** 通常のリンク拒否は Linux で確認した。パス検査とファイルを開く操作の間に、外部プロセスがディレクトリを差し替える場合の越境拒否は未検証。保証に含めるなら OS ごとの非追従オープンとルートを固定した操作を用意する。固定された信頼済み作業コピーを前提とするなら、その契約と作業サーバー側のアクセス制御を定める。

## 凍結 reader を含めた再実行

次は、依存をローカルに保持している環境で実行する。二つの旧ソースは現在のリポジトリのローカル履歴から取り出す。

```sh
src=$PWD
scratch=$(mktemp -d)
export CARGO_TARGET_DIR="$scratch/old-build"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
export CARGO_BUILD_JOBS=2 CARGO_NET_OFFLINE=true

git clone --no-local --no-checkout "$src" "$scratch/old"
git -C "$scratch/old" checkout --detach e4e8349d2b8e674deb06088870132f43ad26c797
cargo build --locked --offline --lib --manifest-path "$scratch/old/Cargo.toml"
rustc --edition=2024 --extern "kyogo=$CARGO_TARGET_DIR/debug/libkyogo.rlib" \
  -L "dependency=$CARGO_TARGET_DIR/debug/deps" tests/fixtures/frozen-reader.rs \
  -o "$scratch/frozen-reader"
git -C "$scratch/old" checkout --detach bdfa434f291a4a3ee3d7e312eece2c9a0c186fc5
cargo build --locked --offline --bin kyogo --manifest-path "$scratch/old/Cargo.toml"
cp "$CARGO_TARGET_DIR/debug/kyogo" "$scratch/preimport-kyogo"

KYOGO_FROZEN_READER="$scratch/frozen-reader" KYOGO_PREIMPORT_CLI="$scratch/preimport-kyogo" \
  KYOGO_REQUIRE_FROZEN_READER=1 KYOGO_REQUIRE_LEAN=1 \
  CARGO_TARGET_DIR="$scratch/current-build" \
  cargo test --locked --offline --workspace -- --test-threads=1
```

Linux で別マウントへのハードリンク失敗を必ず検査する場合は、`TMPDIR` に `/dev/shm` とデバイスの異なる場所を指定し、`KYOGO_REQUIRE_CROSS_DEVICE=1` を加える。Lean の検査にはローカルに導入済みの 4.35.0 と 4.36.0 を使う。
