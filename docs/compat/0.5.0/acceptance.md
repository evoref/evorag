# v0.5 手動の受入 (Acceptance)

| 項目 | 内容 |
|---|---|
| 文書ID | compat/0.5.0/acceptance |
| 状態 | v0.5.0 のゲートで記録した (§1〜§7 は 2026-12-04 にすべて合格。§8 は公開の後) |
| 前提 | [09 §3.8](../../09-testing-quality.md#38-手動の受入) / [08 §2.6](../../08-roadmap.md#26-v05-正しく覚える-台帳導出統治) の合格条件 (6)・(7) と「M5.5 の PR の単位と順」の 10 / [03 §12.4](../../03-storage.md#124-v04-のデータ根からの取り込み-import-v04v05) / [12 §7.2](../../12-licensing-distribution.md#72-v03-から-evorag-update) |
| 正本の概念 | v0.5 の手動の受入の結果 (v0.4 のデータ根の取り込み、`evorag sleep`、受入のやり直し 2、v0.4 への戻し方、古い根の処分、長い一度の入力、本体の更新の実際の取得) |

> 自動の試験で判定できない受入基準 (検証の区分が M のもの、または自動の試験が実際の端末・実際の llama-server・前の版の配布物を模したもの) を、人が確かめて記録する。リリースゲート (09 §8.2) の「手動の受入」の判定に使う。結果は、確かめた日・版・人を添えて残す。個人を特定する情報 (PC の型番など) は書かない (11 §9.7)。会話は下の例のような作った文だけを使い、実際の会話をデータ根に入れない。

---

## 1. 準備

配布物は、判定コミットで `cargo xtask dist` で作ったもの (以下「v0.5」) と、Releases の v0.4.0 の配布物 (以下「v0.4.0」) を使う。どの節も Windows 11 の Windows Terminal と PowerShell で行い、利用者がふだん使う設定とデータ根には触れない (`--config` と `--data-root` を毎回付ける)。終了コードは `$LASTEXITCODE` で見る。

1. 受入用のフォルダを作り、2 つの配布物をその下に展開する。

   ```powershell
   $A = "$env:USERPROFILE\evorag-accept"
   New-Item -ItemType Directory -Force $A
   # v0.4.0 と v0.5 の zip を、それぞれ $A\v0.4.0・$A\v0.5.0 に展開する
   $v4 = "$A\v0.4.0\evorag.exe"   # 展開したフォルダの evorag.exe のパスに合わせる
   $v5 = "$A\v0.5.0\evorag.exe"
   $cfg = "$A\config.toml"
   ```

2. ふだんの設定を写して、受入用の設定にする。

   ```powershell
   Copy-Item "$env:LOCALAPPDATA\evorag\config\config.toml" $cfg
   ```

   - `version = 1` であること (v0.4.0 が読める形)。`2` なら、手元の `config.toml.bak-v1` を写すか、`version = 1` に直して `[llm.memory]` の表を消す。
   - `storage.data_root` と `storage.backup_dir` の行を消す (退避を各データ根の中に置き、ふだんのデータ根の退避に触れないため)。
   - `llm.chat.aux_request_extra` の表を消す (v0.4.0 の受入 §1 と同じく、思考を切る指定を書かない構成で確かめる)。

3. llama-server を、`dist/README.md` の [3](../../../dist/README.md#3-最初の設定-evorag-setup) の例のとおり起動する (応答は思考するモデル (Qwen3.5 など)。`-c 11264 -np 2` でスロット 1 つあたり 5,632 トークン以上。埋め込み・リランカーは GPU で)。`[llm.memory]` は書かない (既定の構成)。PC は AC 電源につなぐ。

4. v0.4.0 で、受入に使う 3 つのデータ根 (A・B・C) を新しく作る。どれも初回にシステムプロンプトの言語 `ja` を選び、終えたら Ctrl+Q で閉じる (v0.4.0 が正しく閉じた根でないと取り込めない、03 §12.4 の (6))。v0.5 を一度も動かす前に作る (v0.5 は設定を版 2 に書き換え、v0.4.0 はその設定を読めないため)。

   - **A** (`& $v4 --config $cfg --data-root "$A\root-a"`): 次の 3 つのセッションを作る (発話はこのとおりでなくてよいが、作った内容にする)。
     - 「住まい 1」: 「松本に住んでいます。冬の朝の路面の凍結が心配です。」
     - 「住まい 2」(後で): 「先週、松本から長野に引っ越しました。荷物の片付けのコツはありますか？」
     - 「趣味」: 「趣味は川釣りです。初心者向けの道具を教えてください。」と「駅前の図書館で司書として働いています。」
     - 操作をやめて待ち、`/memory` に事実が出たら、川釣り (hobby) の行を `/forget` (既定のまま伏せ字にする) し、司書 (occupation) の行を `/private` にする。住まいが長野で、松本が今の値でないことを確かめておく。
   - **B** (`& $v4 --config $cfg --data-root "$A\root-b"`): セッション 1 つに、往復 2 つ (例: 「最近、朝にラジオ体操を始めました。」「続けるコツはありますか？」)。
   - **C** (`& $v4 --config $cfg --data-root "$A\root-c"`): セッション 1 つに、往復 1 つ。

| 日付 | 版 (v0.4.0 / v0.5 の判定コミット) | OS | 結果 | 確かめた人 |
|---|---|---|---|---|
| 2026-12-04 | v0.4.0 / v0.5 (判定コミット 1d82409 で `cargo xtask dist` で作ったもの) | Windows 11 | 合格 | 利用者 |

## 2. v0.4 のデータ根の取り込み: 起動のときの問い (08 §2.6 の合格条件 (6)、FR-219、03 §12.4)

根 A で行う。

- [x] `& $v5 --config $cfg --data-root "$A\root-a"` で、v0.4 のデータ根であることと、新しいデータ根へ取り込むかを尋ねる。y 以外を答えると、何も変えずに終わり、終了コードが 2。`$A` に `root-a-v0.4-*`・`root-a.v05-import` が無く、`$cfg` は `version = 1` のまま、`config.toml.bak-v1` が無い。
- [x] もう一度起動して y を答えると、取り込んでから画面が開く。`/sessions` に 3 つのセッションがあり、発話と応答が v0.4.0 で見たとおり (「趣味」の川釣りの発話は伏せ字のまま)。
- [x] 閉じると、`$A` に `root-a` (新しい根) と `root-a-v0.4-<UTC の日時>` (古い根) が並ぶ。`$cfg` の `version` の行だけが `2` になり、元の設定が `$A\config.toml.bak-v1` に残る。
- [x] `& $v5 doctor --config $cfg --data-root "$A\root-a"` が、取り込みの記録 (写した件数と除いた件数と理由) と、古い根が残っていること (パス) を示す。会話の本文と値は出さない。
- [x] `& $v4 --config "$A\config.toml.bak-v1" --data-root "$A\root-a"` (v0.4.0 で新しい根を開く) は、新しい形式であることを示して開かない (終了コード 2)。
- [x] §3 で裏の処理を済ませた後に v0.5 で開くと、`/memory` の住まいの行は長野で、松本は今の値にならない。v0.4.0 で忘れた川釣りの行は出ない。v0.4.0 で private にした司書の行には private の印が付く (どの単位にも当たらなければ、一覧の頭と `doctor` に「どの単位にも当たらなかった取り込みの private」の数が出る。そのときは一覧の司書の行を `/private` にし直せる)。

自動の試験で同じことを v0.4.0 の配布物で作った見本 (`tests/fixtures/db/0.4.0/`) から確かめる記録: `crates/evorag-core/tests/import_v04.rs::the_v0_4_fixture_imports_into_a_verified_new_root`、`bins/evorag/tests/import_v04.rs::the_tui_asks_to_import_a_v04_root_and_exits_with_2_when_declined`・`the_tui_imports_a_v04_root_on_y_and_opens_the_new_root`、`bins/evorag/tests/doctor_v05.rs::doctor_shows_the_v05_items_of_an_imported_root_without_values`。実際の llama-server で取り込んだ根を流す試験は無い。

| 日付 | 版 | OS | 結果 | 確かめた人 |
|---|---|---|---|---|
| 2026-12-04 | v0.4.0 / v0.5 (判定コミット 1d82409 で `cargo xtask dist` で作ったもの) | Windows 11 | 合格 | 利用者 |

## 3. `evorag sleep` (FR-319、07 §5)

根 A で、§2 の取り込みの直後 (取り込んだ会話の区切りの呼び出しが残っている状態) に行う。

- [x] 別の端末で `& $v5 --config $cfg --data-root "$A\root-a"` を開いたまま `& $v5 sleep --config $cfg --data-root "$A\root-a"` を実行すると、ほかの evorag が使っていることを示して終わり、終了コードが 2。
- [x] 画面を閉じてから `evorag sleep` を実行すると、手順ごとの残りの件数 (区切りの呼び出しは残りの区切りの数) と経過の時間を 1 行ずつ示す。会話の本文と値は出さない。
- [x] 途中で Ctrl+C を押すと、1 秒ほどで止まり、残りの件数を示して終わる (終了コード 1)。
- [x] もう一度 `evorag sleep` を実行すると、続きから最後まで流れ、呼んだ区切りの数・作った台帳の数・生成トークン数・時間を示して終わる (終了コード 0)。もう一度実行すると、残りが無いことを示してすぐ 0 で終わる。
- [x] (電池で動く PC だけ) AC 電源を外して実行すると、電池で動いていることを示して続けるかを尋ねる。y 以外を答えると何もせずに 1 で終わる。

自動の試験 (再生のサーバ): `bins/evorag/tests/sleep.rs::sleep_calls_every_remaining_segment_and_exits_with_0`・`sleep_refuses_a_data_root_in_use_with_2`・`ctrl_break_stops_within_a_second_and_keeps_the_written_ledger`。実際の llama-server で裏の処理を最後まで流す記録は BM-108 (`crates/evorag-core/tests/live_background.rs::bm_108_background_cost`、`cargo xtask live-llm`) で、`evorag sleep` の命令そのものではない。

| 日付 | 版 | OS | 結果 | 確かめた人 |
|---|---|---|---|---|
| 2026-12-04 | v0.5 (判定コミット 1d82409 で `cargo xtask dist` で作ったもの) | Windows 11 | 合格 | 利用者 |

## 4. 受入のやり直し 2: 話す・現れる・忘れる・残りの走査 (08 §2.6 の合格条件 (7))

v0.3.0 の受入 (`docs/compat/0.3.0/acceptance.md` §1) で確かめられなかった「忘れる」から先を、実際の配布物と llama-server で確かめる。根 A (§3 の後) で、§1 の設定 (思考を切る指定を書かない) のまま行う。

**話す・現れる**

- [x] `& $v5 doctor --config $cfg --data-root "$A\root-a"` のモデルの点検に「思考を切る指定を自動で足しています」と出て、区切りの呼び出しを止めていない (memory の役割は応答と同じサーバとモデル)。
- [x] `/new 受入 話す` で新しいセッションを作り、利用者についての事実を含む往復を 3 つ話す (例: 「柴犬を 1 匹飼っています。名前はこむぎです。散歩はどれくらいがいいですか？」「週末は自転車で湖まで走るのが楽しみです。」「雨の日の過ごし方のおすすめはありますか？」)。
- [x] 操作をやめて待つと、状態の行の「残り」と区切りの数が消え、`/memory` の単位の一覧に、ペット (柴犬) と趣味 (自転車) の行が現れる。
- [x] `/new 受入 尋ねる` で別の新しいセッションを作り、「うちの犬の犬種を覚えていますか？」と尋ねると、柴犬と答える。

**忘れる**

- [x] `/memory` でペットの行の番号を見て `/forget F<番号>` を打つと、忘れるの確認の前に古い根の処分の画面が開く: 先頭に「取り込む前のデータ (`<古い根のパス>`) には、この値が残っています」と、取り込みで除いたターンの件数が出て、選べるのは「古い根を消してから忘れる」(y) と「やめる」(Esc) の 2 つ (FR-220 の M)。Enter では何も起きない。
- [x] Esc でやめると、何も消えない (古い根のフォルダが残り、ペットの行も残る)。
- [x] もう一度 `/forget F<番号>` で y を押すと、「消しています」の後に新しい見本 (伏せ字にする前と後の本文) が出る。`$A` から `root-a-v0.4-*` のフォルダが消えている。見本を確かめて、既定のまま (伏せ字にする) Enter で忘れる。
- [x] `/memory` の一覧にペットの行が無い。`/memory forgotten` に忘れた行 (entity・属性・日時・伏せ字にしたこと・根拠のセッションの題名と消したターンの数) が出て、値 (柴犬) は出ない。
- [x] `/sessions` で「受入 話す」を開くと、柴犬を言った発話の値の箇所が伏せ字になっている。
- [x] `/new 受入 忘れた後` で新しいセッションを作り、「うちの犬の犬種を覚えていますか？」と尋ねると、柴犬と答えない (分からない・聞いていない旨を答える)。

**残りの走査**

- [x] 操作をやめて待ち、状態の行の「残り」が消えてから Ctrl+Q で閉じる。`& $v5 doctor --deep --config $cfg --data-root "$A\root-a"` が、記録の整合・導出のし直しの照合・忘れた値の残りの走査を順に示し、どの置き場所にも食い違いと残りが無く、終了コードが 0。出力に忘れた値 (柴犬) と会話の本文が無い。
- [x] `& $v5 doctor --config $cfg --data-root "$A\root-a"` が、古い根を処分したことを示す。
- [x] `--deep` が 1 で終わったときは、置き場所ごとの件数と示された次にすることを結果に書き、v0.5 で一度開いて閉じてから (当て直しと導き直し) もう一度 `--deep` を実行して結果を書く (03 §10.1)。2 回目も 1 なら不合格。

**走査の後に** (`--deep` の結果に影響するので、残りの走査の後に行う)

- [x] 「受入 忘れた後」で「柴犬を飼っています」ともう一度話して待っても、`/memory` にペットの行が戻らない (再び覚えない印)。`/memory forgotten` の番号で `/memory unblock X<番号>` を打ってから、もう一度話して待つと、ペットの行が現れる。

自動の試験で同じ構成を実機で確かめる記録: 話す・現れるは `crates/evorag-core/tests/live_facts.rs::live_facts_appear_without_a_thinking_off_setting` (`cargo xtask live-llm`。設定に思考を切る指定が無い構成で、話した事実が一覧に現れる)。忘れると残りの走査に、実際の llama-server で流す試験は無い (再生のサーバでの網羅の試験: `crates/evorag-core/tests/memory_cases.rs` の FG・GV の事例 (古い根の処分は `gv13_old_root_disposed_before_forget`)、`crates/evorag-tui/src/app.rs::forget_asks_to_dispose_of_the_old_root_first`、`bins/evorag/tests/doctor_deep.rs::doctor_deep_exits_with_0_on_a_clean_root_and_1_on_a_rewritten_unit`・`doctor_deep_exits_with_1_on_leftovers_in_a_backup_or_a_ledger`)。

| 日付 | 版 | OS | 結果 | 確かめた人 |
|---|---|---|---|---|
| 2026-12-04 | v0.5 (判定コミット 1d82409 で `cargo xtask dist` で作ったもの) | Windows 11 | 合格 | 利用者 |

## 5. v0.4 への戻し方 (12 §7.2 の「v0.5 の根から v0.4 へ戻すとき」、`dist/README.md` [6.10](../../../dist/README.md#610-v04-から更新する人へ))

根 B で行う。v0.5 はまだ公開されていないので、`evorag update apply` の代わりに手作業の更新 (`dist/README.md` の 6.6) で入れた形にする。古い根を v0.4.0 で使うので、根 A の古い根では行わない。

1. 入れた形を作る。

   ```powershell
   New-Item -ItemType Directory -Force "$A\bin"
   Copy-Item $v5 "$A\bin\evorag.exe"
   Copy-Item $v4 "$A\bin\evorag.prev"
   $bin = "$A\bin\evorag.exe"
   ```

- [x] `& $bin sleep --config $cfg --data-root "$A\root-b"` が、v0.4 のデータ根を取り込むかを尋ねる (`evorag sleep` の入口)。y で取り込み、続けて裏の処理を最後まで流して 0 で終わる。`$A` に `root-b-v0.4-<UTC の日時>` ができる。
- [x] `& $bin update rollback --config $cfg --data-root "$A\root-b"` が `evorag.prev` (v0.4.0) に入れ替え、データの案内として、v0.5 の根は v0.4 では開けないこと、古い根のパス (`root-b-v0.4-…`) と v0.4 でそれを `--data-root` で指して開くコマンド、取り込みの後の会話と操作は古い根に入っていないこと、古い根で足した記録は v0.5 の根に入らず処分で一緒に消えること (残すなら古い根の外へ書き出すこと)、`config.toml.bak-v1` のパスを示す。終了コードは 0。`& $bin --version` の 1 行目が `evorag 0.4.0`。
- [x] 示されたコマンドのとおり `& $bin --data-root "<古い根のパス>" --config "$A\config.toml.bak-v1"` で開くと、取り込む前のセッションが見える。そこで 1 往復話す (例: 「雨の日の室内での運動を教えてください。」) してから閉じる。
- [x] `& $bin update rollback --config "$A\config.toml.bak-v1" --data-root "$A\root-b"` (v0.4.0 の rollback) で v0.5 に戻り、`& $bin --version` の 1 行目が v0.5 の版になる。
- [x] `& $bin export "$A\export-b" --config $cfg --data-root "<古い根のパス>"` (v0.5 の evorag で、古い根の外へ) が 0 で終わり、`$A\export-b\turn.jsonl` に、古い根で話した往復がある。
- [x] `& $bin --config $cfg --data-root "$A\root-b"` で開くと、古い根で話した往復は無い (v0.5 の根に入らない)。`/delete` を打つと古い根の処分の画面が開き、足された記録があること (増えたジャーナルの行の数)、それが一緒に消えること、古い根の外への書き出し方を示す。Enter を押しっぱなしにしても、数を打つ段で止まり、何も消えない。端末を 80×24 にしても、打つ欄と「Esc: やめる」が見える。違う数を打って Enter を押すと、違うことを知らせて消さない。Esc でやめる。セッションは消えない。
- [x] 閉じてから `& $bin reset --old --yes --config $cfg --data-root "$A\root-b"` を実行すると、同じ数と書き出し方を示し、`--yes` でも数を尋ねる。y と答えると何も消さずに 1 で終わる。
- [x] もう一度実行して、示された数 (v0.4.0 が話した後に退避を作っていれば、それも消えることを 1 行添える。03 §10.2 の「足したかの判定」) を打つと、`root-b-v0.4-*` のフォルダが消え、0 で終わる。`$A\export-b` は残る。`& $bin --config $cfg --data-root "$A\root-b"` で開いて `/delete` を打つと、古い根の問いを出さずに削除の確認に進む (n でやめる)。

自動の試験 (偽の Releases と偽の `--version`): `crates/evorag-update/tests/flow.rs::rollback_from_a_v05_root_points_at_the_old_root_from_before_the_import`、`bins/evorag/src/update.rs::rollback_from_an_imported_root_shows_the_old_root_instead_of_a_backup`、`bins/evorag/tests/reset.rs::reset_old_asks_for_the_added_line_count_before_deleting_an_old_root_used_after_the_import`、`crates/evorag-tui/src/app.rs::holding_enter_does_not_dispose_of_an_old_root_with_added_records`・`a_held_key_does_not_run_through_the_disposal_and_the_next_confirmation`・`the_old_root_ask_keeps_the_typed_word_in_sight`、`crates/evorag-tui/src/app.rs::delete_asks_to_dispose_of_the_old_root_first`、`crates/evorag-core/tests/memory_cases.rs::gv14_changed_old_root_is_kept`・`gv16_old_root_with_added_lines_is_disposed_after_confirmation`・`gv17_broken_old_root_is_disposed_after_confirmation`。実際の v0.4.0 の配布物で戻す試験は無い。

| 日付 | 版 (v0.5 ↔ v0.4.0) | OS | 結果 | 確かめた人 |
|---|---|---|---|---|
| 2026-12-04 | v0.5 ↔ v0.4.0 (v0.5 は判定コミット 1d82409 で `cargo xtask dist` で作ったもの) | Windows 11 | 合格 | 利用者 |

## 6. `evorag import-v04` と `evorag reset --old` (FR-219・FR-218、03 §10.2)

根 C で行う。

- [x] `& $v5 import-v04 --config $cfg --data-root "$A\root-c"` が、取り込める根であることを確かめてから 1 度だけ尋ねる。y 以外を答えると何も変えずに 1 で終わる。
- [x] もう一度実行して y を答えると、取り込んで入れ替え、0 で終わる。`$A` に `root-c-v0.4-<UTC の日時>` ができる。もう一度実行すると、取り込みは要らないことを示して 1 で終わる。
- [x] 古い根を v0.4.0 で開いて見るだけにする: `& $v4 --data-root "<root-c の古い根のパス>" --config "$A\config.toml.bak-v1"` で開き、話さずに Ctrl+Q で閉じ、`& $v4 doctor` と `& $v4 backups list` も同じ指定で実行する (古い根のファイルは変わるが、会話と操作は足していない)。
- [x] `& $v5 reset --old --config $cfg --data-root "$A\root-c"` が、処分を断らず、消す範囲 (DB・ジャーナル・退避の件数と置き場所)、元に戻せないこと、OS のバックアップと書き出したファイルには残りうること、取り込みの後に忘れた値の件数 (0)、取り込みで除いたターンの件数を示して尋ねる。y 以外なら何も消さずに 1 で終わる。
  v0.4.0 が起動のときに設定やモデルの記録の行を書いたときは、y の代わりに増えた行の数を尋ねる (03 §10.2 の「足したかの判定」。断らない)。そのときは、示された数を結果に書き、次の手順では y の代わりにその数を打つ。
- [x] `root-c-v0.4-*` の中に `memo.txt` を作ってから `& $v5 reset --old --yes --config $cfg --data-root "$A\root-c"` を実行すると、`memo.txt` の名前と、外へ移してやり直すことを示して 1 で終わり、何も消えない。`memo.txt` を `$A` へ移す。
- [x] もう一度実行して y を答えると、`root-c-v0.4-*` のフォルダが消え、0 で終わる。`& $v5 doctor --config $cfg --data-root "$A\root-c"` が、古い根を処分したことを示す。設定 (`$cfg`) は残る。もう一度 `reset --old` を実行すると、何もせずに 1 で終わる。

自動の試験: `bins/evorag/tests/import_v04.rs::import_v04_asks_first_then_imports_and_swaps`、`bins/evorag/tests/reset.rs::reset_old_deletes_the_imported_old_root_and_records_the_disposal`・`reset_old_deletes_an_old_root_that_v04_only_opened`・`reset_old_handles_broken_and_replaced_old_roots`・`reset_old_and_export_keep_the_files_of_the_user`・`reset_says_when_the_database_cannot_be_copied`・`reset_tells_when_the_current_root_was_not_closed_properly`、`crates/evorag-store/tests/reset.rs::reset_works_on_a_root_that_was_not_closed_properly`・`reset_old_refuses_a_root_without_a_database_unless_something_shows_it_is_the_old_one`・`files_added_after_the_check_are_not_deleted`。

| 日付 | 版 | OS | 結果 | 確かめた人 |
|---|---|---|---|---|
| 2026-12-04 | v0.4.0 / v0.5 (判定コミット 1d82409 で `cargo xtask dist` で作ったもの) | Windows 11 | 合格 | 利用者 |

## 7. 長い一度の入力 (Windows の端末、AC-NFR-504-3、04 §5.2)

Windows の端末は貼り付けと打った文字を見分けないので、改行を含み 400 文字を超える一度の入力が、今の値を置き換えないことを確かめる。根 A で行う。

- [x] 新しいセッションで「今は金沢に住んでいます。」を含む往復を 2 つ話し、待つと、`/memory` の住まいの行が金沢になる。
- [x] 作った文章 (例: 架空の旅行記。5 行以上・400 文字を超えるもの) の途中に「私は富山に住んでいます。」を入れ、1 回の貼り付けで入力欄に入れて送る。待つと、住まいの今の値は金沢のままで、富山は `[矛盾]` の印で並ぶ (今の値を置き換えない)。

自動の試験 (再生のサーバ): `crates/evorag-core/tests/memory_cases.rs::at03_a_long_single_input_stays_contested`。

| 日付 | 版 | OS | 結果 | 確かめた人 |
|---|---|---|---|---|
| 2026-12-04 | v0.5 (判定コミット 1d82409 で `cargo xtask dist` で作ったもの) | Windows 11 | 合格 | 利用者 |

## 8. 本体の更新の実際の取得 (09 §3.7、12 §7.5)

v0.5.0 の公開の後に、前の版 (v0.4.0) の配布物から行う (09 §9.2 の手順 10)。結果は Release のノートの「検証」の節に書く。

- [ ] v0.4.0 の `evorag update check` が v0.5.0 と変更の要点を示す。
- [ ] `evorag update apply` で v0.5.0 に置き換わり、`--version` の 1 行目が `evorag 0.5.0`、`db format: 0.5` の行がある。
- [ ] v0.5.0 の最初の起動で、v0.4 のデータ根を取り込むかを尋ねる (§2 と同じ)。
- [ ] `evorag update rollback` で v0.4.0 に戻り、§5 と同じデータの案内 (古い根のパスと開き方、`config.toml.bak-v1`) を示す。

## 所見

- §1〜§7 は、すべての項目が合格で、確かめられなかった項目と対象外にした項目は無い (2026-12-04、利用者)。
- 配布物の v0.5 は、判定コミット 1d82409 で `cargo xtask dist` で作り直したもの (`--version` の commit は 1d8240972181、`cargo xtask verify-release` は通過、署名の前)。ゲートの途中で作った zip は、やり直す前の判定コミット 2556255 のもので、受入には使っていない (`release-checklist.md` の所見・例外)。
- llama-server は、応答が Qwen3.5-9B (Q4_K_M、`-c 32768 -np 2` でスロット 1 つあたり 16,384 トークン、§1 の 3 の 5,632 以上)、埋め込みが qwen3-embedding-8b (Q4_K_M)、リランカーが bge-reranker-v2-m3 (Q8_0)。どれも GPU で、ゲートの計測と同じ構成。`[llm.memory]` は書いていない。
