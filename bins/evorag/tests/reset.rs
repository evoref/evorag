//! `evorag reset [--old] [--yes]` の確認・終了コード・文言 (03 §10.2、07 §5)。実行ファイルを起動して確かめる。
//! 見本 `tests/fixtures/db/0.4.0/root` を一時のフォルダの `data` に写して使う (`--old` は、写した見本を
//! `import-v04` で取り込んでから)。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

mod common;

use evorag_store::lock::DataRootLock;
use evorag_store::meta;
use evorag_store::root_rename::read_meta;
use evorag_store::testutil::{TempDir, raw_mark_deleting, raw_remove_meta, raw_set_meta};
use evorag_store::{DB_FILE, JOURNAL_DIR};

fn fixture_root() -> PathBuf {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    dir.join("../../tests/fixtures/db/0.4.0/root")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create the copy");
    for e in std::fs::read_dir(from).expect("read the fixture") {
        let e = e.expect("an entry");
        let target = to.join(e.file_name());
        if e.file_type().expect("a file type").is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).expect("copy a file");
        }
    }
}

/// 見本を `<一時>/data` に写す。
fn fixture(label: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new(label);
    let data = tmp.path().join("data");
    copy_dir(&fixture_root(), &data);
    (tmp, data)
}

fn evorag(dir: &Path, args: &[&str], stdin: &str) -> Output {
    evorag_with(common::evorag_command(dir), dir, args, stdin)
}

/// 一時のフォルダを使えない (無い) まま動かす (DB の写しを作れない)。
fn evorag_without_temp(dir: &Path, args: &[&str], stdin: &str) -> Output {
    let gone = dir.join("no-such-temp");
    let mut c = common::evorag_command(dir);
    c.env("TMP", &gone).env("TEMP", &gone).env("TMPDIR", &gone);
    evorag_with(c, dir, args, stdin)
}

fn evorag_with(mut command: Command, dir: &Path, args: &[&str], stdin: &str) -> Output {
    let cfg = dir.join("config.toml");
    if !cfg.exists() {
        // 既定の接続先 (利用者の llama-server) に触れない。
        std::fs::write(
            &cfg,
            "[llm.chat]
url = \"http://127.0.0.1:9\"
",
        )
        .expect("write the config");
    }
    let mut child = command
        .arg("--config")
        .arg(&cfg)
        .arg("--data-root")
        .arg(dir.join("data"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start evorag");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// 見本を取り込んで、改名した古い根 (`data-v0.4-*`) を返す。
fn import(tmp: &Path) -> PathBuf {
    let out = evorag(tmp, &["import-v04"], "y\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let mut renamed: Vec<PathBuf> = std::fs::read_dir(tmp)
        .expect("read")
        .map(|e| e.expect("an entry").path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("data-v0.4-"))
        })
        .collect();
    assert_eq!(renamed.len(), 1, "{renamed:?}");
    renamed.remove(0)
}

/// 正しく閉じていない DB にする (redb の頭の、修復の要る印を立てる)。
fn unclean(root: &Path) {
    let db = root.join(DB_FILE);
    let mut b = std::fs::read(&db).expect("read");
    b[9] |= 2;
    std::fs::write(&db, &b).expect("write");
    read_meta(root).expect_err("the database needs a repair");
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .expect("read")
        .map(|e| e.expect("entry").file_name().into_string().expect("utf-8"))
        .collect();
    v.sort();
    v
}

/// 消す範囲を示して尋ね、y のときだけ消す。y 以外 (入力の終わりを含む) は何も変えずに 1。消した後も設定は残る。
/// `--yes` は尋ねないが、消す範囲と元に戻せないことは示す。
///
/// verifies: AC-FR-218-1 (確認の後にだけ消し、設定は残る)
#[test]
fn reset_asks_first_then_deletes_the_data_root_and_keeps_the_config() {
    let (tmp, data) = fixture("cli-reset");
    for answer in ["n\n", ""] {
        let out = evorag(tmp.path(), &["reset"], answer);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "{t}");
        assert!(
            t.contains("丸ごと消します") && t.contains("元に戻せません"),
            "{t}"
        );
        assert!(t.contains("消しませんでした"), "{t}");
        assert!(data.join(DB_FILE).is_file());
    }
    let out = evorag(tmp.path(), &["reset"], "y\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(
        t.contains("消しました") && t.contains("新しいデータ根"),
        "{t}"
    );
    assert_eq!(names(tmp.path()), ["config.toml"]);

    // もう無い: データ根でないとして 1 (何も作らない)。
    let out = evorag(tmp.path(), &["reset", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("データ根ではない"), "{t}");
    assert_eq!(names(tmp.path()), ["config.toml"]);

    let (tmp, _) = fixture("cli-reset-yes");
    let out = evorag(tmp.path(), &["reset", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(!t.contains("消しますか"), "{t}");
    assert!(
        t.contains("丸ごと消します") && t.contains("元に戻せません"),
        "{t}"
    );
    assert_eq!(names(tmp.path()), ["config.toml"]);
}

/// ほかの evorag がデータ根を使っていれば、PID を示して 2 で終わる (何も消さない)。
#[test]
fn reset_exits_with_2_while_the_root_is_in_use() {
    let (tmp, data) = fixture("cli-reset-locked");
    let held = DataRootLock::acquire(&data).expect("another evorag");
    for args in [&["reset", "--yes"][..], &["reset", "--old", "--yes"][..]] {
        let out = evorag(tmp.path(), args, "");
        let t = text(&out);
        assert_eq!(out.status.code(), Some(2), "{t}");
        assert!(t.contains(&std::process::id().to_string()), "{t}");
    }
    drop(held);
    assert!(data.join(DB_FILE).is_file());
}

/// `--old`: 取り込みの後の古い根を、忘れた値が残ることと除いたターンの数を示して確かめてから消し、今の根の
/// `import.old_root` を `disposed:<時刻>` にする (DB とジャーナル)。もう一度は、処分してあると示して 1。
/// 取り込みで作った根でなければ、何もせずに 1。
///
/// verifies: AC-FR-218-1 (`--old`), AC-FR-220-1 (CLI の層: 古い根が消え、import.old_root が disposed になる)
#[test]
fn reset_old_deletes_the_imported_old_root_and_records_the_disposal() {
    let (tmp, data) = fixture("cli-reset-old");
    let out = evorag(tmp.path(), &["reset", "--old"], "y\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("import-v04 で作った根ではない"), "{t}");
    assert!(!t.contains("消しますか"), "{t}");

    let old = import(tmp.path());
    let out = evorag(tmp.path(), &["reset", "--old"], "n\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains(&old.display().to_string()), "{t}");
    assert!(
        t.contains("取り込みの後に忘れた 0 件の値") && t.contains("取り込みで除いたターンは"),
        "{t}"
    );
    assert!(old.join(DB_FILE).is_file());

    let out = evorag(tmp.path(), &["reset", "--old"], "y\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(t.contains("処分したこと"), "{t}");
    assert!(!old.exists());
    assert_eq!(names(tmp.path()), ["config.toml", "data"]);
    let disposed = read_meta(&data).expect("meta")[meta::IMPORT_OLD_ROOT].clone();
    assert!(
        disposed.starts_with(meta::IMPORT_OLD_ROOT_DISPOSED),
        "{disposed}"
    );
    // ジャーナルにも `meta` の行として書いた (DB を失って戻しても、処分を求め直さないため)。
    let journaled = std::fs::read_dir(data.join(JOURNAL_DIR))
        .expect("journal")
        .filter_map(Result::ok)
        .any(|e| std::fs::read_to_string(e.path()).is_ok_and(|s| s.contains(disposed.as_str())));
    assert!(journaled, "the disposal is in the journal");

    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("もう処分してあります"), "{t}");
}

/// `--old`: 取り込みの後に古い根へ v0.4 で会話か操作を足していれば、増えたジャーナルの行の数と、一緒に消えること・
/// v0.4 で書き出せることを示し、その数を打たせる (`--yes` でも省かない)。y や違う数・入力の終わりでは何も消さず
/// 1、数を打てば消して処分を記録する。取り込み直しの案内 (`import-v04 --from`) は出さない。
///
/// verifies: AC-FR-220-2 (CLI の層: 足した古い根は増えた行の数を打たせてから消す)
#[test]
fn reset_old_asks_for_the_added_line_count_before_deleting_an_old_root_used_after_the_import() {
    let (tmp, data) = fixture("cli-reset-old-used");
    let old = import(tmp.path());
    let seq: u64 = read_meta(&old).expect("meta")[meta::JOURNAL_LAST_SEQ]
        .parse()
        .expect("a number");
    raw_set_meta(&old, meta::JOURNAL_LAST_SEQ, &(seq + 2).to_string());
    // v0.4 の日次の退避 (根より新しくないので、数で確かめる)。
    let day = old.join("backups").join("daily").join("20261202");
    std::fs::create_dir_all(&day).expect("a backup folder");
    std::fs::copy(old.join(DB_FILE), day.join(DB_FILE)).expect("a backup");
    for (args, answer) in [
        (&["reset", "--old"][..], "y\n"),
        (&["reset", "--old", "--yes"][..], "3\n"),
        (&["reset", "--old", "--yes"][..], ""),
    ] {
        let out = evorag(tmp.path(), args, answer);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "{args:?} {answer:?}: {t}");
        assert!(
            t.contains("ジャーナルの行が 2 件増えています")
                && t.contains("evorag export <古い根の外のフォルダ>")
                && t.contains("2 と入力してください")
                && t.contains("この根の退避 1 個も一緒に消えます")
                && !t.contains("どの根のものか読めないもの"),
            "{t}"
        );
        assert!(
            !t.contains("import-v04 --from") && !t.contains("取り込み直"),
            "{t}"
        );
        assert!(t.contains("消しませんでした"), "{t}");
        assert!(old.join(DB_FILE).is_file());
        assert_eq!(
            read_meta(&data).expect("meta")[meta::IMPORT_OLD_ROOT],
            meta::IMPORT_OLD_ROOT_KEPT
        );
    }
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "2\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(!old.exists(), "{t}");
    assert!(
        read_meta(&data).expect("meta")[meta::IMPORT_OLD_ROOT]
            .starts_with(meta::IMPORT_OLD_ROOT_DISPOSED)
    );
}

/// `--old`: 古い根の DB の連番が取り込みのときより減っていれば (前の写しに置き換わった)、「0 件」とは示さずに、
/// 数えられないことを示し、`discard` を打ったときだけ消す (数では消さない)。
///
/// verifies: AC-FR-220-2 (CLI の層: 数えられない古い根)
#[test]
fn reset_old_asks_for_discard_when_the_added_lines_cannot_be_counted() {
    let (tmp, _) = fixture("cli-reset-old-back");
    let old = import(tmp.path());
    raw_set_meta(&old, meta::JOURNAL_LAST_SEQ, "1");
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "0\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("数えられません") && t.contains("discard と入力してください"),
        "{t}"
    );
    assert!(!t.contains("件増えています"), "{t}");
    assert!(old.join(DB_FILE).is_file());
    // 全角で打っても同じ語とみなす。
    let out = evorag(tmp.path(), &["reset", "--old"], "ｄｉｓｃａｒｄ\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!old.exists());
}

/// `--old`: DB の壊れた古い根は、その理由を示して `discard` で消せる。別の根に替わっていれば消さずに、次にすること
/// (v0.4 で開いて閉じる・手で消して続ける) を示し、フォルダを手で消した後は処分を記録できる。
///
/// verifies: AC-FR-220-2 (CLI の層: 壊れた古い根・別の根・次にすること)
#[test]
fn reset_old_handles_broken_and_replaced_old_roots() {
    let (tmp, _) = fixture("cli-reset-old-broken");
    let old = import(tmp.path());
    std::fs::write(old.join(DB_FILE), b"not a database").expect("damage");
    let out = evorag(tmp.path(), &["reset", "--old"], "discard\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(t.contains("データベースが無いか壊れていて"), "{t}");
    // 書き出しと v0.4 で開くことは行き止まりなので勧めず、フォルダごと写すことを示す。
    assert!(
        t.contains("フォルダごと別の場所へ写してください")
            && t.contains("書き出せず")
            && t.contains("今のデータ根に無い会話を含むかもしれず")
            && t.contains("evorag restore")
            && t.contains("ジャーナルの会話で見分けました"),
        "{t}"
    );
    assert!(!t.contains("evorag export"), "{t}");
    assert!(!old.exists());

    // 壊れていて、古い根と示すものも無い。
    let (tmp, _) = fixture("cli-reset-old-unconfirmed");
    let old = import(tmp.path());
    std::fs::write(old.join(DB_FILE), b"not a database").expect("damage");
    for dir in [JOURNAL_DIR, "backups"] {
        let _ = std::fs::remove_dir_all(old.join(dir));
    }
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "discard\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("示すものがありません")
            && t.contains("v0.4 の evorag で開かないでください")
            && t.contains("フォルダごと別の場所へ写してください")
            && t.contains("手で消して"),
        "{t}"
    );
    assert!(!t.contains("と入力してください"), "{t}");
    assert!(old.join(DB_FILE).is_file());

    let (tmp, data) = fixture("cli-reset-old-replaced");
    let old = import(tmp.path());
    raw_set_meta(&old, meta::DATA_ROOT_ID, "another");
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "discard\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("別の根なので") && t.contains("次にすること") && t.contains("手で消して"),
        "{t}"
    );
    assert!(old.join(DB_FILE).is_file());
    std::fs::remove_dir_all(&old).expect("delete by hand");
    let out = evorag(tmp.path(), &["reset", "--old"], "ｙ\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        read_meta(&data).expect("meta")[meta::IMPORT_OLD_ROOT]
            .starts_with(meta::IMPORT_OLD_ROOT_DISPOSED)
    );
}

/// 退避の置き場所 `<一時>/shared` を設定に書き、そこに古い根 `old` の退避 `name` を作る。
fn shared_backup(tmp: &Path, old: &Path, name: &str) -> PathBuf {
    let shared = tmp.join("shared");
    let backup = shared.join("daily").join(name);
    std::fs::create_dir_all(&backup).expect("a backup folder");
    std::fs::copy(old.join(DB_FILE), backup.join(DB_FILE)).expect("a backup");
    let dir = shared.to_string_lossy().replace('\\', "/");
    std::fs::write(
        tmp.join("config.toml"),
        format!("[llm.chat]\nurl = \"http://127.0.0.1:9\"\n[storage]\nbackup_dir = \"{dir}\"\n"),
    )
    .expect("write the config");
    backup
}

/// 古い根を別の場所へ移してやり直すと消える外の退避を、断る案内でも、見つからない古い根の確認でも、置き場所とパスで示す。
/// 退避を消すことは 2 つ目の y で確かめ、断れば何も消さず、記録もしない。終わりの文は「消した」と分ける。
///
/// verifies: AC-FR-220-2 (CLI の層: 移した根の退避を黙って消さない), 03 §10.2 (古い根が無いとき・次にすること)
#[test]
fn reset_old_asks_separately_for_the_backups_of_a_missing_old_root() {
    let (tmp, data) = fixture("cli-reset-old-missing-backups");
    let old = import(tmp.path());
    let backup = shared_backup(tmp.path(), &old, "20261101");
    let state = || read_meta(&data).expect("meta")[meta::IMPORT_OLD_ROOT].clone();
    raw_set_meta(&old, meta::DATA_ROOT_ID, "another");
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("にある古い根の退避も消えます")
            && t.contains("その退避も先に別の場所へ写して")
            && t.contains("古い根が見つからないものとして、処分したと記録して"),
        "{t}"
    );

    std::fs::rename(&old, tmp.path().join("moved")).expect("move it away");
    // 中身の無い消しかけがあっても同じ。
    let mut left = old.clone().into_os_string();
    left.push(".deleting-20261127T000000000Z");
    std::fs::create_dir(&left).expect("an empty leftover");
    for answers in ["", "n\n", "y\nn\n", "y\n"] {
        let out = evorag(tmp.path(), &["reset", "--old"], answers);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "{answers:?}: {t}");
        assert!(
            t.contains("見つかりません")
                && t.contains("古い根の退避 1 個も消します")
                && t.contains("20261101")
                && t.contains("リンクの先のデータは残っています"),
            "{t}"
        );
        assert!(backup.exists(), "{answers:?}");
        assert_eq!(state(), meta::IMPORT_OLD_ROOT_KEPT, "{answers:?}");
    }
    let out = evorag(tmp.path(), &["reset", "--old"], "y\ny\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(
        t.contains("見つからなかったので、フォルダは消していません")
            && t.contains("退避 1 個を消し"),
        "{t}"
    );
    assert!(!backup.exists());
    assert!(state().starts_with(meta::IMPORT_OLD_ROOT_DISPOSED));

    // 取り込みより新しい退避があれば、`--yes` でも `discard` を打たせる。
    let (tmp, _) = fixture("cli-reset-old-missing-newer");
    let old = import(tmp.path());
    let backup = shared_backup(tmp.path(), &old, "20261101");
    raw_set_meta(&backup, meta::JOURNAL_LAST_SEQ, "99999");
    std::fs::rename(&old, tmp.path().join("moved")).expect("move it away");
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "y\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("取り込みより新しい") && t.contains("discard"),
        "{t}"
    );
    assert!(backup.exists());
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "discard\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!backup.exists());

    // `--yes` は、消すものを示して 2 つ目の問いを省く。
    let (tmp, _) = fixture("cli-reset-old-missing-yes");
    let old = import(tmp.path());
    let backup = shared_backup(tmp.path(), &old, "20261101");
    std::fs::rename(&old, tmp.path().join("moved")).expect("move it away");
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(
        t.contains("古い根の退避 1 個も消します") && t.contains("20261101"),
        "{t}"
    );
    assert!(!backup.exists());
}

/// 途中で止まった処分の続きでも、足した記録は数を打って確かめる (`--yes` でも省かない)。読める古い根の中の、別の根の
/// 退避は、数を示してから一緒に消す。
///
/// verifies: AC-FR-220-2 (CLI の層: 消しかけの足した記録・中の退避), 03 §10.2 (途中で止まった後の続き・中の退避)
#[test]
fn reset_old_asks_for_records_in_a_leftover_and_shows_the_databases_inside() {
    let (tmp, _) = fixture("cli-reset-old-leftover-added");
    let old = import(tmp.path());
    let seq = read_meta(&old).expect("meta")[meta::JOURNAL_LAST_SEQ]
        .parse::<u64>()
        .expect("a number");
    raw_set_meta(&old, meta::JOURNAL_LAST_SEQ, &(seq + 2).to_string());
    let other = old.join("broken").join("20261128T000000000Z");
    std::fs::create_dir_all(&other).expect("a folder");
    std::fs::copy(old.join(DB_FILE), other.join(DB_FILE)).expect("a database");
    raw_set_meta(&other, meta::DATA_ROOT_ID, "another");
    let mut name = old.file_name().expect("a name").to_owned();
    name.push(".deleting-20261127T000000000Z");
    let left = tmp.path().join(name);
    std::fs::rename(&old, &left).expect("the rename of a stopped disposal");
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "y\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("2 と入力してください"), "{t}");
    assert!(
        t.contains("読めないもの 1 個")
            && t.contains("別のデータ根の退避でも、古い根と一緒に消えます"),
        "{t}"
    );
    assert!(left.join(DB_FILE).is_file());
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "2\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!left.exists());
}

/// 壊れた DB で redb が panic しても、panic の文や 101 で終わらず、確かめの語を求めるか理由を示す。
///
/// verifies: AC-FR-220-2 (CLI の層: 壊れた DB で止まらない), 03 §10.2 (古い根の読み方)
#[test]
fn reset_old_does_not_crash_on_a_damaged_database() {
    let (tmp, _) = fixture("cli-reset-old-crash");
    let old = import(tmp.path());
    let good = std::fs::read(old.join(DB_FILE)).expect("read");
    let mut asked = 0;
    for page in (0..good.len()).step_by(4096) {
        let mut b = good.clone();
        let end = (page + 4096).min(b.len());
        b[page..end].fill(0);
        std::fs::write(old.join(DB_FILE), &b).expect("damage");
        let out = evorag(tmp.path(), &["reset", "--old"], "");
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "page {page}: {t}");
        assert!(!t.contains("panicked"), "page {page}: {t}");
        asked += usize::from(t.contains("データベースが無いか壊れていて"));
    }
    assert!(asked > 0);
    assert!(old.join(DB_FILE).is_file());
}

/// 今の根の DB が壊れていても落ちない。忘れるの数を数えられない・今の根を開けないときは、古い根を消さない。処分を記録
/// できなければ、そのことを示す。
///
/// verifies: AC-FR-220-2 (壊れた DB で止まらない), 03 §10.2 (古い根の読み方)
#[test]
fn reset_does_not_crash_on_a_damaged_current_root() {
    let (tmp, data) = fixture("cli-reset-current-crash");
    let old = import(tmp.path());
    let saved = tmp.path().join("saved");
    copy_dir(&old, &saved.join("old"));
    copy_dir(&data, &saved.join("data"));
    let good = std::fs::read(data.join(DB_FILE)).expect("read");
    let (mut unreadable, mut next) = (0, 0);
    for page in (0..good.len()).step_by(4096) {
        let mut b = good.clone();
        let end = (page + 4096).min(b.len());
        if b[page..end].iter().all(|x| *x == 0) {
            continue;
        }
        b[page..end].fill(0);
        std::fs::write(data.join(DB_FILE), &b).expect("damage");
        let t = text(&evorag(tmp.path(), &["reset"], "n\n"));
        assert!(
            !t.contains("panicked") && !t.contains("写しを作れませんでした"),
            "page {page}: {t}"
        );
        next += usize::from(t.contains("読めませんでした") && t.contains("次にすること"));

        let out = evorag(tmp.path(), &["reset", "--old"], "y\n");
        let t = text(&out);
        assert!(!t.contains("panicked"), "page {page}: {t}");
        let refused = t.contains("読めませんでした") || t.contains("正しく閉じていないか");
        match out.status.code() {
            Some(0) => assert!(!old.exists(), "page {page}: {t}"),
            Some(1) => assert!(
                old.join(DB_FILE).is_file() && refused
                    || !old.exists() && t.contains("記録できませんでした"),
                "page {page}: {t}"
            ),
            other => panic!("page {page}: {other:?}: {t}"),
        }
        unreadable += usize::from(t.contains("読めませんでした"));
        std::fs::remove_dir_all(&data).expect("remove");
        copy_dir(&saved.join("data"), &data);
        if !old.exists() {
            copy_dir(&saved.join("old"), &old);
        }
    }
    assert!(unreadable > 0 && next > 0, "{unreadable} {next}");

    // 示す次の手順 (DB だけをほかへ移して、退避から戻す) が通る。
    let day = data.join("backups").join("daily").join("20261202");
    std::fs::create_dir_all(&day).expect("a backup folder");
    std::fs::rename(data.join(DB_FILE), day.join(DB_FILE)).expect("make a backup");
    let out = evorag(
        tmp.path(),
        &["restore", &day.to_string_lossy()],
        "y
",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

/// `--old` なしの `reset` が、消しかけに見えないフォルダで止まったら、次にすることを示す。
///
/// verifies: AC-FR-218-1 (似た名前の別のフォルダを消さない), NFR-604
#[test]
fn reset_says_what_to_do_with_an_unknown_leftover() {
    let (tmp, data) = fixture("cli-reset-unknown-leftover");
    let left = tmp.path().join("data.deleting-20261127T000000000Z");
    std::fs::create_dir(&left).expect("a folder");
    std::fs::write(left.join("memo.txt"), b"mine").expect("a file");
    let out = evorag(tmp.path(), &["reset", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    let next = format!("次にすること: {} の中身を確かめ", left.display());
    assert!(t.contains(&next), "{t}");
    assert!(left.join("memo.txt").is_file() && data.join(DB_FILE).is_file());
}

/// 古い根がリンクなら、先を示して、リンクを消しても先のデータは消えないと案内する (`--data-root` で指すことは勧めない)。
/// 今の根の中に無いはずの置き場所 (古い根の中の `storage.backup_dir`) は、中身を移してから設定を直す順で案内する。
///
/// verifies: AC-FR-220-2 (CLI の層: 次にすること), 03 §10.2 (次にすること)
#[test]
fn reset_old_guides_for_links_and_backup_folders_inside() {
    let (tmp, _) = fixture("cli-reset-old-inside-backups");
    let old = import(tmp.path());
    let dir = old.join("my-backups");
    std::fs::create_dir(&dir).expect("a folder");
    let shown = dir.to_string_lossy().replace('\\', "/");
    std::fs::write(
        tmp.path().join("config.toml"),
        format!("[llm.chat]\nurl = \"http://127.0.0.1:9\"\n[storage]\nbackup_dir = \"{shown}\"\n"),
    )
    .expect("write the config");
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("先に退避の置き場所") && t.contains("その後で設定 storage.backup_dir"),
        "{t}"
    );
    assert!(!t.contains("手で消してから"), "{t}");

    let (tmp, _) = fixture("cli-reset-old-link");
    let old = import(tmp.path());
    let real = tmp.path().join("real-old");
    std::fs::rename(&old, &real).expect("move the root");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&real, &old).is_ok();
    #[cfg(windows)]
    let linked = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&old)
        .arg(&real)
        .output()
        .is_ok_and(|o| o.status.success());
    if !linked {
        eprintln!("skipped: this system cannot make a directory link here");
        return;
    }
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("real-old") && t.contains("リンクを消しても、リンクの先のデータは消えません"),
        "{t}"
    );
    assert!(!t.contains("--data-root で指して"), "{t}");
    assert!(real.join(DB_FILE).is_file());
}

/// DB を読むための写しを作れないときは、壊れた DB とみなさずに理由を示して断る (`--old` は一時のフォルダに空きを作る
/// 案内も示す)。今の根では、データ根でないとは言わない。写せるようになれば続けられる。
///
/// verifies: AC-FR-220-2 (CLI の層: 写せない DB を壊れたとみなさない), 03 §10.2 (古い根の読み方)
#[test]
fn reset_says_when_the_database_cannot_be_copied() {
    let (tmp, data) = fixture("cli-reset-no-temp");
    let old = import(tmp.path());
    unclean(&old);
    let out = evorag_without_temp(tmp.path(), &["reset", "--old", "--yes"], "discard\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("写しを作れませんでした") && t.contains("一時のフォルダ (TMP・TMPDIR)"),
        "{t}"
    );
    assert!(!t.contains("discard と入力してください"), "{t}");
    assert!(old.join(DB_FILE).is_file());

    unclean(&data);
    let out = evorag_without_temp(tmp.path(), &["reset", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("写しを作れませんでした"), "{t}");
    assert!(!t.contains("データ根ではないので"), "{t}");
    assert!(data.join(DB_FILE).is_file());

    let out = evorag(tmp.path(), &["reset", "--yes"], "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

/// 古い根を読むための写し (会話を含む) を作っている間に `reset --old` が強制終了しても、次の起動が写しを消す。古い根は
/// 変わらない。
///
/// verifies: 03 §2.3 (残りの片付け), 03 §10.2 (古い根の読み方: 写しは §2.3 の置き場所に作る)
#[test]
fn a_copy_left_by_a_killed_reset_is_removed_by_the_next_start() {
    let (tmp, _) = fixture("cli-reset-killed");
    let old = import(tmp.path());
    unclean(&old);
    // 写す間に止められるように、DB のファイルを大きくする。
    std::fs::OpenOptions::new()
        .write(true)
        .open(old.join(DB_FILE))
        .and_then(|f| f.set_len(128 * 1024 * 1024))
        .expect("grow the database");
    let before = names(&old);
    let temp = tmp.path().join("temp");
    std::fs::create_dir(&temp).expect("the temporary folder");
    let start = |args: &[&str]| {
        common::evorag_command(tmp.path())
            .arg("--config")
            .arg(tmp.path().join("config.toml"))
            .arg("--data-root")
            .arg(tmp.path().join("data"))
            .args(args)
            .env("TMP", &temp)
            .env("TEMP", &temp)
            .env("TMPDIR", &temp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start evorag")
    };
    // DB を写し始めたら止める (写しのファイルが見える前に止めると、空のフォルダしか残らない)。止める前に終わったときだけ、
    // やり直す。
    let copies = || -> Vec<String> {
        let mut v = names(&temp);
        v.retain(|n| temp.join(n).join(DB_FILE).exists());
        v
    };
    let left = (0..20)
        .find_map(|_| {
            let mut child = start(&["reset", "--old"]);
            while copies().is_empty() && child.try_wait().expect("the child").is_none() {
                std::hint::spin_loop();
            }
            let _ = child.kill();
            child.wait().expect("the child ends");
            copies().pop()
        })
        .expect("a copy is left");
    assert!(left.starts_with("evorag-probe-"), "{left}");

    start(&["backups", "list"]).wait().expect("the next start");
    assert_eq!(names(&temp), Vec::<String>::new());
    assert_eq!(names(&old), before);
}

/// 今の根が正しく閉じていないとき: `reset` は、そのことと残っている古い根を示してから尋ねる。`reset --old` は、取り込みで
/// 作った根でないとは言わずに、一度起動して終えてからやり直すよう示す。
///
/// verifies: 03 §10.2 (今の根が正しく閉じていないとき)
#[test]
fn reset_tells_when_the_current_root_was_not_closed_properly() {
    let (tmp, data) = fixture("cli-reset-unclean");
    let old = import(tmp.path());
    let out = evorag(tmp.path(), &["reset"], "n\n");
    let t = text(&out);
    assert!(
        t.contains("取り込みの前の古いデータ根") && !t.contains("正しく閉じていません"),
        "{t}"
    );

    unclean(&data);
    let out = evorag(tmp.path(), &["reset"], "n\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("正しく閉じていません"), "{t}");
    assert!(
        t.contains("取り込みの前の古いデータ根") && t.contains(&old.display().to_string()),
        "{t}"
    );

    let out = evorag(tmp.path(), &["reset", "--old"], "y\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("evorag を一度起動して終えてから"), "{t}");
    assert!(!t.contains("import-v04"), "{t}");
    assert!(old.join(DB_FILE).is_file());
}

/// データ根の中には書き出せない (根を消すときに一緒に消えるため)。古い根に利用者のファイルがあれば、`--yes` でも消さずに
/// その名前を示し、外へ移せば消せる。
///
/// verifies: AC-FR-220-2 (CLI の層: 利用者のファイルを黙って消さない), 03 §11
#[test]
fn reset_old_and_export_keep_the_files_of_the_user() {
    let (tmp, data) = fixture("cli-reset-old-files");
    let old = import(tmp.path());
    let inside = old.join("backups").join("export");
    // 書き出す根の中にも、ほかのデータ根の中にも書き出さない。
    for from in [&old, &data] {
        let out = common::evorag_command(tmp.path())
            .arg("--config")
            .arg(tmp.path().join("config.toml"))
            .arg("--data-root")
            .arg(from)
            .arg("export")
            .arg(&inside)
            .output()
            .expect("start evorag");
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "{t}");
        assert!(
            t.contains("書き出し先") && t.contains("の中にあります"),
            "{t}"
        );
        assert!(!inside.exists(), "{t}");
    }

    std::fs::create_dir_all(&inside).expect("a folder");
    std::fs::write(inside.join("turn.jsonl"), b"mine").expect("a file");
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "y\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("backups/export") && t.contains("の外へ移して"),
        "{t}"
    );
    assert!(inside.join("turn.jsonl").is_file());
    std::fs::rename(&inside, tmp.path().join("kept")).expect("move it out");
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(tmp.path().join("kept").join("turn.jsonl").is_file());
}

/// `--old`: 取り込みの後に v0.4 で開いて閉じただけ (DB と退避のファイルは変わるが、ジャーナルは同じ) の古い根は、
/// いつもの確認 (y) で消せる。
///
/// verifies: AC-FR-220-2 (CLI の層: 開いただけの古い根は消せる)
#[test]
fn reset_old_deletes_an_old_root_that_v04_only_opened() {
    let (tmp, data) = fixture("cli-reset-old-opened");
    let old = import(tmp.path());
    raw_set_meta(&old, "last_opened_by_v04", "1");
    let day = old.join("backups").join("daily").join("20991231");
    std::fs::create_dir_all(&day).expect("a backup folder");
    std::fs::copy(old.join(DB_FILE), day.join(DB_FILE)).expect("a daily backup");
    let out = evorag(tmp.path(), &["reset", "--old"], "y\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(!t.contains("と入力してください"), "{t}");
    assert!(!old.exists(), "{t}");
    assert!(
        read_meta(&data).expect("meta")[meta::IMPORT_OLD_ROOT]
            .starts_with(meta::IMPORT_OLD_ROOT_DISPOSED)
    );
}

/// 古い根が残っているときに今の根を消そうとすると、古い根のパスを示し、先に `--old` で消すことを勧める。
/// 消しかけの続きを消すときも今の根を消すことを明示し、古い根の消しかけはこの操作では消えず `--old` で消すと
/// 示す。`doctor` は、今の根の消しかけ (今の根も一緒に消えると添える) と古い根の消しかけ (`--old` を案内する) を
/// 分けて示す。`--old` は古い根の消しかけも消す。
#[test]
fn reset_guides_to_the_command_that_deletes_each_leftover() {
    let (tmp, data) = fixture("cli-reset-kept");
    let old = import(tmp.path());
    let current_left = tmp.path().join("data.deleting-20261127T000000000Z");
    std::fs::create_dir_all(current_left.join(JOURNAL_DIR)).expect("a leftover");
    raw_mark_deleting(&current_left, "an-id");
    let old_name = old
        .file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned();
    let old_left = tmp
        .path()
        .join(format!("{old_name}.deleting-20261127T000000000Z"));
    std::fs::create_dir_all(old_left.join(JOURNAL_DIR)).expect("a leftover");
    raw_mark_deleting(
        &old_left,
        &read_meta(&old).expect("meta")[meta::DATA_ROOT_ID],
    );

    let out = evorag(tmp.path(), &["reset"], "n\n");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    let shown = |p: &Path| t.contains(&p.display().to_string());
    assert!(
        t.contains("evorag reset --old で消すことを勧めます") && shown(&old),
        "{t}"
    );
    assert!(
        t.contains("消しかけの続きだけでなく、今のデータ根") && shown(&data),
        "{t}"
    );
    assert!(
        t.contains("この操作では消えません (evorag reset --old で消します)") && shown(&old_left),
        "{t}"
    );
    assert!(data.join(DB_FILE).is_file());

    let out = evorag(tmp.path(), &["doctor"], "");
    let t = text(&out);
    let line = |needle: &str| {
        t.lines()
            .find(|l| l.contains(needle))
            .unwrap_or_default()
            .to_owned()
    };
    let current_line = line(&current_left.display().to_string());
    assert!(
        current_line.contains("evorag reset で続きを消せます")
            && current_line.contains("も一緒に消えます"),
        "{t}"
    );
    let old_line = line(&old_left.display().to_string());
    assert!(
        old_line.contains("evorag reset --old で続きを消せます"),
        "{t}"
    );

    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(!old.exists() && !old_left.exists(), "{t}");
    assert!(current_left.exists() && data.join(DB_FILE).is_file(), "{t}");
}

/// 取り込みの途中 (`<名前>.v05-import` がある) の `reset` と、照合を終えていない取り込みの根の `--old` は、何も
/// 消さずに 1 で断り、`import-v04` を案内する。
#[test]
fn reset_refuses_while_an_import_is_unfinished() {
    let (tmp, data) = fixture("cli-reset-import-pending");
    let old = import(tmp.path());
    let pending = tmp.path().join("data.v05-import");
    std::fs::create_dir_all(&pending).expect("a leftover import");
    let out = evorag(tmp.path(), &["reset", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("途中です") && t.contains("evorag import-v04"),
        "{t}"
    );
    assert!(data.join(DB_FILE).is_file());
    std::fs::remove_dir(&pending).expect("remove");

    raw_remove_meta(&data, meta::IMPORT_REPORT);
    let out = evorag(tmp.path(), &["reset", "--old", "--yes"], "");
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("照合を終えた記録 (import.report) が無い") && !t.contains("evorag import-v04"),
        "{t}"
    );
    assert!(old.join(DB_FILE).is_file());
}
