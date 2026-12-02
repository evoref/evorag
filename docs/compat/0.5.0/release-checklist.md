# リリースのチェックリスト — v0.5.0

`docs/compat/_template/release-checklist.md` を写して埋めたもの (09 §8.2 のリリースのゲート、§9.2 の手順 3)。
**タグの前に済む行だけ** を載せる。タグの後の結果 (タグの検証・配布物・署名の検証・公開後の検証) は GitHub Release のノートの
「検証」の節に書き、このファイルには戻さない。

次の行は `release.yml` が読む (先頭の 1 か所だけ)。40 桁の SHA を書く。雛形のままだとタグの検証が失敗する。

判定コミット: <ゲートを判定した、版上げの後の develop の先頭の SHA (40 桁)>

- 版: 0.5.0
- 判定した人 / 日付: <名前> / <YYYY-MM-DD>
- 判定コミットの確認 (`git merge-base --is-ancestor develop <SHA>` と `git merge-base --is-ancestor main <SHA>` が真): [ ]
- この後に入れてよい変更は `docs/compat/0.5.0/`・`docs/perf/0.5.0/`・`tests/ac-checklist.toml` だけ。ほかを入れたらゲートをやり直す。

## 版上げの前と版上げの PR (09 §9.2 の手順 1・2、08 §2.6 の「M5.5 の PR の単位と順」の 8)

判定コミットを決める前に済ませる。

- [ ] 08 §2.6 の「M5.5 の PR の単位と順」の 1〜7 (仕様の決定・製品の残り・計測の道具・起点・旧エンジンを外す・v0.5 の開発の流し・文書) が `develop` に入っている。起点の記録は `docs/perf/0.5.0/baseline/` (起点のエンジンのコミットと道具のコミットを書いたもの)。
- [ ] 凍結: `develop` への merge (Dependabot の PR を含む) を保留する (手順 1)。
- [ ] リリース PR を作る前に、`develop` の先頭の push の CI (`dco` を含む) が通っている。
- [ ] リリース PR (`chore(release): v0.5.0`) で、workspace の版を `0.5.0` にする。
- [ ] `CHANGELOG.md` の Unreleased を `0.5.0` の節にする (データの形式 0.5、v0.4 のデータ根は在り場所で移行せず新しい根へ取り込むこと、古い根の処分、`evorag sleep`、v0.4 への戻し方、`evorag rebuild --facts` の廃止、設定の版 2 と `config.toml.bak-v1`)。
- [ ] root の `Cargo.toml` の `[workspace.metadata.evorag]` の `upgrade_from` を直す (12 §5.3。今は v0.4.0 の値 `0.3.0`。v0.5 の決め方は下の所見)。
- [ ] リポジトリの `README.md` と `README.ja.md` の「最新の版」と「状況」を v0.5.0 にする (同じ PR、11 §9.3)。
- [ ] 保留の切片 B の `opened` を `"v0.5"` にする (`tests/longmemeval/holdout-v0.4.toml`。開けた版を定義に書く、09 §5.2)。切片 B に問いを答えさせるのは、下の「評価: 保留の問い」の流しだけ。
- [ ] リリース PR を入れた後の `develop` の先頭を判定コミットとし、上の「判定コミットの確認」をする (偽なら手順 2 からやり直す)。

## ゲート (09 §8.2、v0.5 の評価は 09 §5.3)

判定は 合格 / 不合格 / 対象外 (理由) のいずれか。「根拠」には CI の実行の URL か記録のファイルを書く。基準機の型番など固有の情報は書かない (11 §9.7)。評価の行は自動の行の後に流し、切片 B を開ける流し (起点と v0.5) を最後にする (08 §2.6 の「M5.5 の PR の単位と順」の 9。流し直しは 2 回までなので、ほかの理由の失敗で使わないため)。

| ゲート | 条件の正本 | 判定 | 根拠 | 確認者 | 日付 |
|---|---|---|---|---|---|
| 要件充足 | 09 §8.2。Must の AC がすべて合格。`tests/ac-checklist.toml` に `missing` が無い。v0.5 は 01 §5.8 のとおり、上限が v0.4 の AC (`(〜v0.4)`) は判定せず、それぞれに書いた v0.5 の AC で判定し、上限の無い v0.4 までの AC は v0.5 の根で読み替えて判定する (`cargo xtask trace --version 0.5`) | | | | |
| データ保全 | 09 §8.2。判定コミットに対する `nightly.yml` の手動の実行で、障害の注入 (10,000 回。v0.5 の注入の点 (09 §4) を含む) が失敗 0、`determinism` が通る | | | | |
| 互換 | 09 §8.2・§3.6。golden fixture (台帳 `proposal` の v0.5.0 の見本、AC-NFR-304-3) と、新しい版のデータを読むだけで開く試験が CI で通る。v0.5 は直前の版からの移行の代わりに、v0.4 のデータ根からの取り込み (`tests/fixtures/db/0.4.0/`、AC-FR-219-1〜4) と、v0.5 の根から v0.4 へ戻すときの `update rollback` の案内 (12 §7.2) の試験 | | | | |
| 性能 | 09 §8.2・§5.1。基準機で `cargo xtask bench --out docs/perf/0.5.0` が目標内 (BM-109 の覚えの効いた導出が 1 秒以内、04 §5.3 の目安)。NFR-204 は `cargo xtask dist` が判定。BM-107・BM-108 は `cargo xtask live-llm` の側 (BM-108 は「評価: 裏の処理」の行) | | | | |
| 受入 | 09 §8.2・§3.8。`docs/compat/0.5.0/acceptance.md` の §1〜§7 がすべて合 (配布物は判定コミットで `cargo xtask dist` で作ったもの)。§8 (本体の更新の実際の取得) は公開の後で、結果は Release のノートの「検証」の節に書く | | | | |
| 実際の LLM | 09 §8.2・§3.4。`EVORAG_LIVE_LLM_URL=… cargo xtask live-llm --out docs/perf/0.5.0` が合格 (使ったモデルの名前を根拠に書く。試験は 1 つずつ流れる、08 §2.6 の「M5.5 の PR の単位と順」の 2 の (f))。リランカーは GPU で、モデルの点検の値 (リランクの時間) が今の構成で測り直されていることを記録の前に確かめる (09 §5.3) | | | | |
| 評価: EVAL-facts | 08 §2.6 の合格条件 (2)、09 §5.3。事実の想起の事例を起点 (v0.4.0 のエンジン、`docs/perf/0.5.0/baseline/EVAL-facts.json`) と v0.5 で流し、(a) 答えの合否と (b) 事実の正しさ (`facts_correct`) のそれぞれで悪化しない (McNemar の正確検定の両側の p が 0.05 以上か、v0.5 の合格の数が起点以上)。`cargo xtask facts-compare` の結果は `EVAL-facts-compare.json` | | | | |
| 評価: 誤った事実の率 | 08 §2.6 の合格条件 (2)、09 §5.3。`facts_forbid` に当たる Live の行のある事例 (誤りあり) の数が起点以下か、McNemar の両側の p が 0.05 以上。誤った Live の行の数 ÷ Live の行の数も記録する | | | | |
| 評価: 根拠のターンの被覆率 | 08 §2.6 の合格条件 (2)、09 §5.3。記録だけ (判定に使わない)。開けた切片の累積 (A + B) で `EVAL-coverage.json` に残す | | | | |
| 評価: 保留の問い | 08 §2.6 の合格条件 (4)、09 §5.3・§5.2。v0.5 で切片 B を開ける。起点 (v0.4.0) は切片 A の保存したデータ根を使い回し (無ければ起点のエンジンで取り込み直す)、切片 B は起点を取るときに封のまま取り込んだもの (`baseline/EVAL-longmemeval-holdout-B-ingest.json`) に答えさせる。v0.5 は切片 A・B を取り込み直して流す。開けた切片の累積 (A + B) で悪化しない、かつ切片 B の点推定 (正解の数) が起点を下回らない。結果は `EVAL-longmemeval-compare-holdout.json`。判定の照合の上限も並べて記録する | | | | |
| 評価: 日本語の事例 | 09 §5.3。`EVAL-ja` を起点 (v0.4.0) と v0.5 で流して記録する (判定に使わない) | | | | |
| 評価: 裏の処理 | 08 §2.6 の合格条件 (3)、09 §5.1 の BM-108、AC-NFR-108-1。生成トークンが起点の 1/2 以下 (止めずに流した回と注入の回の両方)、捨てた呼び出し ÷ 始めた呼び出しが 10% 以下 (注入の回)。注入の回は 10 個の種の合計で見て、注入の合計が 0 か、流し切れていない回があれば合格にしない。起点とモデル・道具・見本が違えば流す前に断る。時間と、memory に速いモデルを置いた構成も記録する。記録は `BM-108.json` (起点は `baseline/BM-108.json`) | | | | |
| 評価: 守り | 08 §2.6 の合格条件 (5)、09 §5.3。09 §3.5.1・§3.5.2 の試験、§4 の v0.5 の注入の点、同梱の攻撃の事例、導出の決定性の試験がすべて通る | | | | |
| セキュリティ | 09 §8.2。`cargo deny check advisories` がきれい。12 §6 の PC-1・PC-2・PC-6 | | | | |
| 依存 | 09 §8.2。`cargo xtask check-deps` (C を含む依存 0、推移的な依存が上限以内) | | | | |
| ドキュメント | 09 §8.2。`dist/README.md`・CHANGELOG・リリースノートに、既知の制約・更新と巻き戻し・データの移行の有無がある (v0.5 は `dist/README.md`・`dist/README.en.md` の 6.10: 取り込み・古い根の処分・`evorag sleep`・v0.4 への戻し方・設定の版 2)。リポジトリの `README.md` と `README.ja.md` の「最新の版」と「状況」がこの版と合っている | | | | |

## タグの後 (結果はノートに書き、このファイルには戻さない)

確かめる場所を忘れないための一覧。どれも結果は Release のノートの「検証」の節に書く。

- 手順 4: `develop` → `main` の PR (merge commit) を人間が作って入れ、`main` のマージコミットに人間が署名付きのタグ `v0.5.0` を付ける。`release.yml` がタグを検証する (`git verify-tag`、`main` のマージコミット、`Cargo.toml` の版、判定コミットとの差分が記録の許可リストだけ)。
- 手順 5・6 (`release.yml`): Windows x86_64 の zip と Linux x86_64 の tar.gz (12 §5.1)、`SHA256SUMS`、`release.json` (schema 1。`db_format` は `0.5`、`upgrade_from` は版上げの PR で決めた値、12 §5.3)、`THIRD-PARTY-NOTICES.md` の同梱、`EVORAG_CHANNEL=zip` と `EVORAG_RELEASE_DATE`、`--version` の 1 行目と `installed via: zip`・`db format:` の行。
- 手順 7: メンテナが手元で `SHA256SUMS` と `release.json` に minisign で署名する (prehash。`release.json` の trusted comment は `evorag 0.5.0 release.json sha256 <SHA-256>`、12 §5.2)。
- 手順 9: 署名の後の `release.yml` の検証 (`cargo xtask verify-release --require-signatures`) が通り、CHANGELOG とリリースノートの「更新の方法」・データの移行の有無 (v0.4 のデータ根は新しい根へ取り込む)・README の「更新と巻き戻し」が版と合っていることを確かめて publish する。
- 手順 10: publish した Release から配布物・`SHA256SUMS`・`.minisig` を取って `dist/README.md` の 6.1 の手順で確かめ、v0.4.0 の配布物から `evorag update check`・`apply` を行う (`acceptance.md` §8)。
- 手順 13: `main` → `develop` の取り込みの PR。公開の後の記録 (`release.json` の見本を `tests/fixtures/release/0.5.0/` に、08 の繰り越しの記録)。

## 所見・例外

- `upgrade_from` の値: 12 §5.3 の「`upgrade_from` の決め方」と 09 §9.2 の手順 2 は v0.1〜v0.4 (直前の機能版の `.0`) だけを書き、v0.5 を書いていない。v0.5 は在り場所の移行ではなく取り込みで、取り込めるのは v0.4 で開いた根だけ (03 §12.4 の「取り込める根」の (1)) なので、`0.4.0` が見込み。版上げの PR の前に仕様に書いて決める。

(不合格・対象外の理由と、その扱い (繰り越し先など) を書く。)
