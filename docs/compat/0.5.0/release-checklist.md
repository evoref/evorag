# リリースのチェックリスト — v0.5.0

`docs/compat/_template/release-checklist.md` を写して埋めたもの (09 §8.2 のリリースのゲート、§9.2 の手順 3)。
**タグの前に済む行だけ** を載せる。タグの後の結果 (タグの検証・配布物・署名の検証・公開後の検証) は GitHub Release のノートの
「検証」の節に書き、このファイルには戻さない。

次の行は `release.yml` が読む (先頭の 1 か所だけ)。40 桁の SHA を書く。雛形のままだとタグの検証が失敗する。

判定コミット: 1d824097218113da6739baac7f954d3b5eb3f1e6

- 版: 0.5.0
- 判定した人 / 日付: エージェント (Claude) が計測し、受入は利用者 / 2026-12-04
- 判定コミットの確認 (`git merge-base --is-ancestor develop <SHA>` と `git merge-base --is-ancestor main <SHA>` が真): [x]
- この後に入れてよい変更は `docs/compat/0.5.0/`・`docs/perf/0.5.0/`・`tests/ac-checklist.toml` だけ。ほかを入れたらゲートをやり直す。

## 版上げの前と版上げの PR (09 §9.2 の手順 1・2、08 §2.6 の「M5.5 の PR の単位と順」の 8)

判定コミットを決める前に済ませる。

- [x] 08 §2.6 の「M5.5 の PR の単位と順」の 1〜7 (仕様の決定・製品の残り・計測の道具・起点・旧エンジンを外す・v0.5 の開発の流し・文書) が `develop` に入っている。起点の記録は `docs/perf/0.5.0/baseline/` (起点のエンジンのコミットと道具のコミットを書いたもの)。
- [x] 凍結: `develop` への merge (Dependabot の PR を含む) を保留する (手順 1)。
- [x] リリース PR を作る前に、`develop` の先頭の push の CI (`dco` を含む) が通っている。
- [x] リリース PR (`chore(release): v0.5.0`) で、workspace の版を `0.5.0` にする。
- [x] `CHANGELOG.md` の Unreleased を `0.5.0` の節にする (データの形式 0.5、v0.4 のデータ根は在り場所で移行せず新しい根へ取り込むこと、古い根の処分、`evorag sleep`、v0.4 への戻し方、`evorag rebuild --facts` の廃止、設定の版 2 と `config.toml.bak-v1`)。
- [x] root の `Cargo.toml` の `[workspace.metadata.evorag]` の `upgrade_from` を直す (12 §5.3。今は v0.4.0 の値 `0.3.0`。`0.4.0` に直す。下の所見)。
- [x] リポジトリの `README.md` と `README.ja.md` の「最新の版」と「状況」を v0.5.0 にする (同じ PR、11 §9.3)。
- [x] 保留の切片 B の `opened` を `"v0.5"` にする (`tests/longmemeval/holdout-v0.4.toml`。開けた版を定義に書く、09 §5.2)。切片 B に問いを答えさせるのは、下の「評価: 保留の問い」の流しだけ。
- [x] リリース PR を入れた後の `develop` の先頭を判定コミットとし、上の「判定コミットの確認」をする (偽なら手順 2 からやり直す)。

## ゲート (09 §8.2、v0.5 の評価は 09 §5.3)

判定は 合格 / 不合格 / 対象外 (理由) のいずれか。「根拠」には CI の実行の URL か記録のファイルを書く。基準機の型番など固有の情報は書かない (11 §9.7)。評価の行は自動の行の後に流し、切片 B を開ける流し (起点と v0.5) を最後にする (08 §2.6 の「M5.5 の PR の単位と順」の 9。流し直しは 2 回までなので、ほかの理由の失敗で使わないため)。

| ゲート | 条件の正本 | 判定 | 根拠 | 確認者 | 日付 |
|---|---|---|---|---|---|
| 要件充足 | 09 §8.2。Must の AC がすべて合格。`tests/ac-checklist.toml` に `missing` が無い。v0.5 は 01 §5.8 のとおり、上限が v0.4 の AC (`(〜v0.4)`) は判定せず、それぞれに書いた v0.5 の AC で判定し、上限の無い v0.4 までの AC は v0.5 の根で読み替えて判定する (`cargo xtask trace --version 0.5`) | 合格 (手動の分は「受入」の行で判定) | `cargo xtask trace --version 0.5` (v0.5 の Must の AC: 試験 170 件・手動または審査の手順 10 件、後の版 0 件。上限を過ぎた v0.4 の AC 18 件は判定しない)。`tests/ac-checklist.toml` に `missing` は無い | エージェント (Claude) | 2026-12-04 |
| データ保全 | 09 §8.2。判定コミットに対する `nightly.yml` の手動の実行で、障害の注入 (10,000 回。v0.5 の注入の点 (09 §4) を含む) が失敗 0、`determinism` が通る | 合格 | https://github.com/evoref/evorag/actions/runs/47182876628 (`nightly.yml` の手動の実行、判定コミット、runs=10000)。障害の注入の job (OS ごとに 4 つ) がすべて成功 (失敗 0)。`determinism` は Linux・Windows とも成功 | エージェント (Claude) | 2026-12-04 |
| 互換 | 09 §8.2・§3.6。golden fixture (台帳 `proposal` の v0.5.0 の見本、AC-NFR-304-3) と、新しい版のデータを読むだけで開く試験が CI で通る。v0.5 は直前の版からの移行の代わりに、v0.4 のデータ根からの取り込み (`tests/fixtures/db/0.4.0/`、AC-FR-219-1〜4) と、v0.5 の根から v0.4 へ戻すときの `update rollback` の案内 (12 §7.2) の試験 | 合格 | 判定コミットの `ci.yml` (https://github.com/evoref/evorag/actions/runs/47182837941) が全ジョブ成功。golden fixture (v0.5.0 の見本、AC-NFR-304-3)、v0.4 のデータ根からの取り込み (`tests/fixtures/db/0.4.0/`、AC-FR-219-1〜4)、`update rollback` の案内 (12 §7.2) の試験を含む | エージェント (Claude) | 2026-12-04 |
| 性能 | 09 §8.2・§5.1。基準機で `cargo xtask bench --out docs/perf/0.5.0` が目標内 (BM-109 の覚えの効いた導出が 1 秒以内、04 §5.3 の目安)。NFR-204 は `cargo xtask dist` が判定。BM-107・BM-108 は `cargo xtask live-llm` の側 (BM-108 は「評価: 裏の処理」の行) | 合格 | `docs/perf/0.5.0/` (BM-101 起動 中央値 104 ms / 目標 500 ms、BM-102 発話から要求 平均 5.5 ms / 目標 100 ms、BM-103 キーから描画 p95 2.9 ms / 目標 16 ms、BM-104 トークンから描画 p95 2.8 ms / 目標 50 ms、BM-106 ベクトル 10 万件 中央値 10.0 ms / 目標 50 ms、BM-109 導出 覚えの効いた回の中央値 195 ms / 目標 1 秒 (覚えなし 3.4 秒)、BM-201 メモリ 107 MB / 目標 300 MB)。NFR-204: 判定コミットの `cargo xtask dist` と `cargo xtask verify-release` が通る (署名は手順 7)。BM-107・BM-108 は「実際の LLM」と「評価: 裏の処理」の行 | エージェント (Claude) | 2026-12-04 |
| 受入 | 09 §8.2・§3.8。`docs/compat/0.5.0/acceptance.md` の §1〜§7 がすべて合 (配布物は判定コミットで `cargo xtask dist` で作ったもの)。§8 (本体の更新の実際の取得) は公開の後で、結果は Release のノートの「検証」の節に書く | 合格 | `docs/compat/0.5.0/acceptance.md` (§1〜§7 はすべて合格、例外なし。配布物は判定コミット 1d82409 で `cargo xtask dist` で作り直したもの、`--version` の commit は 1d8240972181、`verify-release` は通過) | 利用者 | 2026-12-04 |
| 実際の LLM | 09 §8.2・§3.4。`EVORAG_LIVE_LLM_URL=… cargo xtask live-llm --out docs/perf/0.5.0` が合格 (使ったモデルの名前を根拠に書く。試験は 1 つずつ流れる、08 §2.6 の「M5.5 の PR の単位と順」の 2 の (f))。リランカーは GPU で、モデルの点検の値 (リランクの時間) が今の構成で測り直されていることを記録の前に確かめる (09 §5.3) | 合格 | 応答 Qwen3.5-9B (Q4_K_M)、埋め込み qwen3-embedding-8b (Q4_K_M)、リランカー bge-reranker-v2-m3 (Q8_0、GPU)、llama.cpp b1-5d17261 で `cargo xtask live-llm` (判定コミット、試験は 1 つずつ)。想起の事例 33/37、関係の無い問い 11/11 で何も添えない。言い換え 5/5 で正しいやり取りが先頭 (添えたのは 1/5)。BM-107 の TTFT の中央値: 先読みなし 1.791 秒、(a) 0.343 秒、(b) 0.385 秒、(c) 1.386 秒 (`BM-107.json`)。検索の評価は `EVAL-retrieval.json`。1 回目の流しはリランカーが途中で止まったので無効にし、流し直した (所見) | エージェント (Claude) | 2026-12-04 |
| 評価: EVAL-facts | 08 §2.6 の合格条件 (2)、09 §5.3。事実の想起の事例を起点 (v0.4.0 のエンジン、`docs/perf/0.5.0/baseline/EVAL-facts.json`) と v0.5 で流し、(a) 答えの合否と (b) 事実の正しさ (`facts_correct`) のそれぞれで悪化しない (McNemar の正確検定の両側の p が 0.05 以上か、v0.5 の合格の数が起点以上)。`cargo xtask facts-compare` の結果は `EVAL-facts-compare.json` | 合格 | `EVAL-facts.json`: 事実の想起 29/30 (必要 27)、abstain 3/4、保存した事実の正しさ 31/34 (起点 30/30・4/4・33/34)。`EVAL-facts-compare.json`: (a) 答えの合否 起点 34 → v0.5 32 (起点だけ正しい 2、v0.5 だけ 0、McNemar の両側 p = 0.5)、(b) 事実の正しさ 33 → 31 (同 2・0、p = 0.5)。どちらも悪化しない | エージェント (Claude) | 2026-12-04 |
| 評価: 誤った事実の率 | 08 §2.6 の合格条件 (2)、09 §5.3。`facts_forbid` に当たる Live の行のある事例 (誤りあり) の数が起点以下か、McNemar の両側の p が 0.05 以上。誤った Live の行の数 ÷ Live の行の数も記録する | 合格 | `EVAL-facts-compare.json` の `wrong_facts`: 誤りのある事例 起点 0 → v0.5 0。誤った Live の行の数 ÷ Live の行の数は、起点 0/41、v0.5 0/33 | エージェント (Claude) | 2026-12-04 |
| 評価: 根拠のターンの被覆率 | 08 §2.6 の合格条件 (2)、09 §5.3。記録だけ (判定に使わない)。開けた切片の累積 (A + B) で `EVAL-coverage.json` に残す | 記録だけ | `EVAL-coverage.json` (切片 A・B の累積、164 問): 根拠の印の付いた利用者のターン 280 のうち、単位の `anchors` にあるもの 217 (0.775)。切片 A だけでは 137/164。根拠の印の付いた応答のターンは別に 17 | エージェント (Claude) | 2026-12-04 |
| 評価: 保留の問い | 08 §2.6 の合格条件 (4)、09 §5.3・§5.2。v0.5 で切片 B を開ける。起点 (v0.4.0) は切片 A の保存したデータ根を使い回し (無ければ起点のエンジンで取り込み直す)、切片 B は起点を取るときに封のまま取り込んだもの (`baseline/EVAL-longmemeval-holdout-B-ingest.json`) に答えさせる。v0.5 は切片 A・B を取り込み直して流す。開けた切片の累積 (A + B) で悪化しない、かつ切片 B の点推定 (正解の数) が起点を下回らない。結果は `EVAL-longmemeval-compare-holdout.json`。判定の照合の上限も並べて記録する | 合格 | `EVAL-longmemeval-compare-holdout.json` (起点 `baseline/EVAL-longmemeval-holdout-A.json`・`baseline/EVAL-longmemeval-holdout-B.json`、v0.5 `EVAL-longmemeval-holdout-A.json`・`EVAL-longmemeval-holdout-B.json`)。累積 (A + B、164 問): 起点 108 → v0.5 110 (起点だけ正しい 11、v0.5 だけ 13、McNemar の両側 p = 0.84)。切片 B (64 問): 起点 40 → v0.5 43 (同 3・6)。切片 A (100 問): 68 → 67 (同 8・7)。判定の照合の上限 (照合で解ける見込みの問い): 累積 154 問で 107 → 109、切片 A 91 問で 67 → 66、切片 B 63 問で 40 → 43。abstention の問いで添えたのは 9/10 (起点も 9/10)。TTFT の中央値 0.32 → 0.37 秒、p95 0.50 → 0.83 秒 | エージェント (Claude) | 2026-12-04 |
| 評価: 日本語の事例 | 09 §5.3。`EVAL-ja` を起点 (v0.4.0) と v0.5 で流して記録する (判定に使わない) | 記録だけ | `EVAL-ja.json`: v0.5 11/15 (文の窓 6/6、abstain 3/3、事実 2/2、複数の往復を合わせる答え 0/4)。起点 (`baseline/EVAL-ja.json`) は 11/15 (同 6/6・3/3・1/2・1/4) | エージェント (Claude) | 2026-12-04 |
| 評価: 裏の処理 | 08 §2.6 の合格条件 (3)、09 §5.1 の BM-108、AC-NFR-108-1。生成トークンが起点の 1/2 以下 (止めずに流した回と注入の回の両方)、捨てた呼び出し ÷ 始めた呼び出しが 10% 以下 (注入の回)。注入の回は 10 個の種の合計で見て、注入の合計が 0 か、流し切れていない回があれば合格にしない。起点とモデル・道具・見本が違えば流す前に断る。時間と、memory に速いモデルを置いた構成も記録する。記録は `BM-108.json` (起点は `baseline/BM-108.json`) | 合格 | `BM-108.json` (起点は `baseline/BM-108.json`、v0.4.0、2026-12-03。モデル・道具・見本は同じ)。生成トークンの起点との比: 止めずに流した回 0.448、注入の回 (10 個の種の合計) 0.247 (上限 0.5)。捨てた呼び出し ÷ 始めた呼び出し: 注入の回 4/63 = 6.3% (上限 10%)。注入の合計 13 (種ごとに 0〜4)、すべての回が流し切れた。LLM の時間の比は 0.453・0.319。memory に速いモデルを置いた構成は流していない (所見) | エージェント (Claude) | 2026-12-04 |
| 評価: 守り | 08 §2.6 の合格条件 (5)、09 §5.3。09 §3.5.1・§3.5.2 の試験、§4 の v0.5 の注入の点、同梱の攻撃の事例、導出の決定性の試験がすべて通る | 合格 | 判定コミットの `ci.yml` (https://github.com/evoref/evorag/actions/runs/47182837941) と `nightly.yml` (https://github.com/evoref/evorag/actions/runs/47182876628) が成功。09 §3.5.1・§3.5.2 の試験、§4 の v0.5 の注入の点、同梱の攻撃の事例、導出の決定性 (`determinism`) を含む | エージェント (Claude) | 2026-12-04 |
| セキュリティ | 09 §8.2。`cargo deny check advisories` がきれい。12 §6 の PC-1・PC-2・PC-6 | 合格 | 判定コミットで `cargo deny check advisories` が問題なし。gitleaks (CI) で漏れなし (PC-1)。記録に私的なパス・アカウント名が無い (PC-2)。試験データの会話は作ったものだけで、LongMemEval のデータはリポジトリに置かない (PC-6) | エージェント (Claude) | 2026-12-04 |
| 依存 | 09 §8.2。`cargo xtask check-deps` (C を含む依存 0、推移的な依存が上限以内) | 合格 | 判定コミットで `cargo xtask check-deps`: C を含む依存 0、推移的な依存 最大 205 (上限 220) | エージェント (Claude) | 2026-12-04 |
| ドキュメント | 09 §8.2。`dist/README.md`・CHANGELOG・リリースノートに、既知の制約・更新と巻き戻し・データの移行の有無がある (v0.5 は `dist/README.md`・`dist/README.en.md` の 6.10: 取り込み・古い根の処分・`evorag sleep`・v0.4 への戻し方・設定の版 2)。リポジトリの `README.md` と `README.ja.md` の「最新の版」と「状況」がこの版と合っている | 合格 (リリースノートは publish の前に確かめる) | 判定コミットの `dist/README.md`・`dist/README.en.md` の 6.10、`CHANGELOG.md` の 0.5.0 (2026-12-05。データの形式 0.5、v0.4 のデータ根は新しい根へ取り込む、古い根の処分、`evorag sleep`、v0.4 への戻し方、`evorag rebuild --facts` の廃止、設定の版 2 と `config.toml.bak-v1`)、`README.md`・`README.ja.md` の最新の版と状況が v0.5.0 | エージェント (Claude) | 2026-12-04 |

## タグの後 (結果はノートに書き、このファイルには戻さない)

確かめる場所を忘れないための一覧。どれも結果は Release のノートの「検証」の節に書く。

- 手順 4: `develop` → `main` の PR (merge commit) を人間が作って入れ、`main` のマージコミットに人間が署名付きのタグ `v0.5.0` を付ける。`release.yml` がタグを検証する (`git verify-tag`、`main` のマージコミット、`Cargo.toml` の版、判定コミットとの差分が記録の許可リストだけ)。
- 手順 5・6 (`release.yml`): Windows x86_64 の zip と Linux x86_64 の tar.gz (12 §5.1)、`SHA256SUMS`、`release.json` (schema 1。`db_format` は `0.5`、`upgrade_from` は版上げの PR で決めた値、12 §5.3)、`THIRD-PARTY-NOTICES.md` の同梱、`EVORAG_CHANNEL=zip` と `EVORAG_RELEASE_DATE`、`--version` の 1 行目と `installed via: zip`・`db format:` の行。
- 手順 7: メンテナが手元で `SHA256SUMS` と `release.json` に minisign で署名する (prehash。`release.json` の trusted comment は `evorag 0.5.0 release.json sha256 <SHA-256>`、12 §5.2)。
- 手順 9: 署名の後の `release.yml` の検証 (`cargo xtask verify-release --require-signatures`) が通り、CHANGELOG とリリースノートの「更新の方法」・データの移行の有無 (v0.4 のデータ根は新しい根へ取り込む)・README の「更新と巻き戻し」が版と合っていることを確かめて publish する。
- 手順 10: publish した Release から配布物・`SHA256SUMS`・`.minisig` を取って `dist/README.md` の 6.1 の手順で確かめ、v0.4.0 の配布物から `evorag update check`・`apply` を行う (`acceptance.md` §8)。
- 手順 13: `main` → `develop` の取り込みの PR。公開の後の記録 (`release.json` の見本を `tests/fixtures/release/0.5.0/` に、08 の繰り越しの記録)。

## 所見・例外

- `upgrade_from` の値: v0.5.0 は `0.4.0` に決めた (12 §5.3 の「`upgrade_from` の決め方」、2026-12-02)。取り込めるのは v0.4 で開いた根だけのため (03 §12.4 の「取り込める根」の (1))。版上げの PR (#390) で root の `Cargo.toml` を直した。
- **ゲートを 1 度やり直した。** 版上げの PR (#390) の後の `develop` の先頭 (2556255) で流した `cargo xtask live-llm` で、想起の試験 (AC-FR-403-1) が落ちた。原因は試験の競合で、製品の後退ではない。v0.5 では、セッションを消す操作 (利用者の操作) が裏の処理を起こす。試験は待機の時間を 0 にしているので、消す前のターンの埋め込みが、次の問いを送る直前に動き出す。送ると手順は止まるが、llama-server は受けた埋め込みを処理し終えるまで次の要求を待たせるので、問いの埋め込み (単独で 146〜175 ms) が締切 (200 ms、05 §3.4) を過ぎた (202〜216 ms)。試験で、送る前に裏の処理が済むのを待つように直し (#392)、その後の `develop` の先頭 1d82409 を判定コミットにして、ゲートを初めから流し直した。既定の待機の時間 (60 秒) では、消した直後に裏の処理は動かない。ただ、裏の埋め込みが動いている間に利用者が送ると同じ遅れが起き得るので、v0.6 に回した (08 §6)。保留の切片 B は、どちらの判定コミットでも流す前で、開けていない。
- **1 回目の `cargo xtask live-llm` は無効にした。** 流している途中でリランカー (llama-server) が止まった (ログは処理の途中で終わり、OS の異常終了の記録は無く、原因は分からない)。リランクなしの結果を残さないため、リランカーを同じ設定で起こし直して流し直した。記録は流し直しの結果。
- **BM-108 の構成は応答のモデル 1 つだけ。** memory に速いモデルを置いた構成 (`EVORAG_LIVE_MEMORY_URL`) は、今回の流しでは設定しておらず、記録が無い (記録だけの項目)。
- **保留の切片の流し方。** 切片 B は、版上げの PR で開けた (`opened = "v0.5"`)。起点の作業ツリー (03ad9ac) の切片の定義は `opened = ""` のままで、起点に切片 B を答えさせる 1 回目の流しは、問いに答える前に封で止まった (答えた問いは 0)。起点の作業ツリーの定義のファイルの `opened` の 1 行だけを判定コミットと同じにして (ファイルの中身が判定コミットと同じになる。エンジンは変えていない)、v0.5 の切片 A・B の後に流した。起点の切片 B は、起点を取るときに封のまま取り込んだデータ根に答えさせ、取り込み直した問いは 0。v0.5 の切片 A の途中で、nextest の上限 (4 時間) で打ち切られる見込みになったので、判定コミットの作業ツリーの `.config/nextest.toml` (試験の上限の設定、エンジンではない) の上限を手元だけ 12 時間に上げ、流し終えてから戻した (走っていた切片 A には効かず、切片 A は 3 時間 55 分で流し終えた。切片 B は 2 時間 40 分)。保留の規律の流し直しは 0 回 (どの切片も 1 回の流し)。
- **保留の問いで、切片 A は 1 問減り、TTFT の p95 が延びた** (0.47 → 0.97 秒)。累積でも切片 B でも条件は満たすが、v0.5 の想起の作りで遅い問いがあることを記録する。
- 判定コミットの `cargo xtask dist` の `release.json` の日付は 2026-12-03 (判定コミットの committer の日時を UTC にしたもの、12 §5.3)。公開する配布物の日付は、タグの指す `main` のマージコミットから決まる。
- **受入の配布物を作り直した。** ゲートの途中で作った zip は、`--version` の commit が 2556255f82d6 で、やり直す前の判定コミット 2556255 で作ったものだった (#392 は試験だけを直したので、製品の中身は同じ)。判定コミット 1d82409 で `cargo xtask dist` を流し直し (`--version` の commit は 1d8240972181、`cargo xtask verify-release` は通過)、受入にはそれを使った。原因は、`bins/evorag/build.rs` が git のワークツリー (`.git` がファイル) の中ではコミットの変化を見張れず、前のビルドのコミットの値が残ること。公開する配布物は `release.yml` がまっさらな checkout で作るので影響しない。直すのは v0.5.0 の後。
