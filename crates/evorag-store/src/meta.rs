//! `meta` の表のキー (03 §3.1.1)。キーと値の意味は v0.1 から変えない。足すだけにする。

pub const FORMAT_VERSION: &str = "format.version";
pub const FORMAT_MIN_READ: &str = "format.min_read";
pub const FORMAT_MIN_WRITE: &str = "format.min_write";
pub const KEY_ENCODING_VERSION: &str = "key_encoding.version";
/// 封筒の値の配置の版 (03 §3.2)。記録ごとにも先頭の 1 バイトに持つ。
pub const ENVELOPE_LAYOUT: &str = "envelope.layout";
pub const DATA_ROOT_ID: &str = "data_root.id";
pub const CREATED_BY: &str = "created_by";
pub const LAST_WRITER: &str = "last_writer";
pub const MAX_WRITER: &str = "max_writer";
/// 開くときにジャーナルの削除の行から消し、まだ索引と退避の整理の job にしていない記録の ID (空白区切り、
/// 03 §7.3)。`Store::pending_deletes` が読み、job を書く依頼が消す。
pub const PENDING_DELETES: &str = "cleanup.pending_deletes";
/// 次の起動で compact が要ること (値は `1`、03 §3.1.1)。書き換えてよいキーで、ジャーナルには書かない。
/// 無い・知らない値は「要らない」として読む。`Store::compact_pending` が読む。
pub const COMPACT_PENDING: &str = "compact.pending";
/// 起動時に、すべての忘れるの指示の退避の写し直しの job を作り直すこと (値は `1`、03 §4.2 の規則 12 の (1) と
/// restore の後、03 §10)。`last_writer` が 0.3.0 より古いデータ根を書き込みで開いたときは `last_writer` を書き換える
/// のと同じコミットで、restore は戻した DB に書く。コアが job を書くのと同じ依頼で消す
/// ([`crate::WriteOp::ClearForgetRecheck`])。書き換えてよいキーで、ジャーナルには書かない。compact の写しにも残す。
/// 無い・知らない値は「要らない」として読む。
pub const FORGET_RECHECK: &str = "forget.recheck";
/// [`FORGET_RECHECK`] の値。
pub const FORGET_RECHECK_SET: &str = "1";
/// `writer.<semver>`:その版が最初に書き込みで開いた時刻 (UTC、ミリ秒)。
pub const WRITER_PREFIX: &str = "writer.";
pub const MIGRATION_STATE: &str = "migration.state";
pub const MIGRATION_NONE: &str = "none";
pub const JOURNAL_LAST_SEQ: &str = "journal.last_seq";
pub const PROMPT_LANGUAGE: &str = "prompt.language";
/// 値の鍵と再び覚えない印の HMAC の鍵 (03 §3.1.1、04 §5.6、v0.3)。一度だけ書く。
pub const FORGET_KEY: &str = "memory.forget_key";
/// 今の単位を作った導出の指紋と、起動時の軽い検査に使う成分 (03 §3.1.1、04 §5.3、v0.5)。上書きしてよいキーで、
/// ジャーナルにも退避にも書き出しにも写さない (導き直せる派生、03 §7.1・§11)。
pub const DERIVE_FINGERPRINT: &str = "memory.derive_fingerprint";
/// DB が、ジャーナルの末尾の書きかけの組をコミットしたか分からないこと (値は `1`、03 §6 の「組の行」、v0.5)。restore
/// で戻した DB と、repair で作り直した DB に書く。立っている間 (と、DB を新しく作ったとき) は、末尾の組を切り詰めずに
/// 読める行を当てる。開くときの取り込みのコミットで消す。書き換えてよいキーで、ジャーナルには書かない。
pub const JOURNAL_TAIL_UNKNOWN: &str = "journal.tail_unknown";
/// 行の欠けた組 (03 §6) の読める行を当てたときの、その組の `put` の行の記録の ID (空白区切り、v0.5)。忘れるの組で
/// `forget` の指示があるのに `end` が欠けたときに、`end` を計画し直す印にする (04 §7.4。計画し直しと印を消すのは
/// M5.4)。足すだけにし、ジャーナルには書かない。
pub const JOURNAL_PARTIAL_GROUPS: &str = "journal.partial_groups";
/// `import-v04` で作った根の取り込み元 (03 §3.1.1・§12.4、v0.5)。取り込み元の `data_root.id`・入れ替えの後の古い根の
/// パス・取り込んだ時刻と evorag の版・古い根の `journal.last_seq` とファイルの要約を、1 つの JSON の文字列で書く。
/// 一度だけ書き、ジャーナルにも `meta` の行として書く。
pub const IMPORT_SOURCE: &str = "import.source";
/// 取り込みの照合の結果 (03 §12.4 の「照合」、v0.5)。JSON の文字列。一度だけ書き、ジャーナルにも
/// `meta` の行として書く (DB を失っても、照合を終えた根と分かるように)。
pub const IMPORT_REPORT: &str = "import.report";
/// v0.4 で今の値でなかった値の表と、照らし終えたかの印 (03 §3.1.1・§12.4、v0.5)。JSON の文字列。照らし終えた印だけは
/// 書き換えてよい。ジャーナルにも `meta` の行として書き、取り込みは連番の最も大きい行の値を採る。
pub const IMPORT_V04_ENDED: &str = "import.v04_ended";
/// 古い根の処分の状態 (03 §3.1.1、v0.5): [`IMPORT_OLD_ROOT_KEPT`] か `disposed:<UTC の時刻>`。上書きしてよいキーで、
/// ジャーナルにも `meta` の行として書く。取り込みは連番の最も大きい行の値を採るが、`disposed` を `kept` に戻さない。
pub const IMPORT_OLD_ROOT: &str = "import.old_root";
/// [`IMPORT_OLD_ROOT`] の値: 古い根がまだ残っている。
pub const IMPORT_OLD_ROOT_KEPT: &str = "kept";
/// [`IMPORT_OLD_ROOT`] の値の頭: 古い根を消し終えた (`disposed:<UTC の時刻>`)。
pub const IMPORT_OLD_ROOT_DISPOSED: &str = "disposed:";
/// この根が退避を書いたことのある、データ根の外の置き場所の一覧 (03 §3.1.1、v0.6、OQ-58)。JSON の文字列 (v1:
/// `{"v":1, "dirs": [<絶対パス>]}`)。足すだけで、消さない。ジャーナルには足すたびに `meta` の行として書き、読むときは
/// すべての読める行と DB の値の和を採る ([`crate::meta_values::BackupsDirs`])。
pub const BACKUPS_DIRS: &str = "backups.dirs";
/// 前に索引に合わせてから変わった区切りと単位の ID (03 §3.1.1、v0.6)。JSON の文字列
/// ([`crate::meta_values::IndexChanged`])。上書きしてよいキーで、ジャーナルにも退避にも写さない (派生)。
pub const INDEX_CHANGED: &str = "index.changed";
/// 話題の群を作った入力の指紋 (03 §3.1.1、04 §5.7、v0.6)。上書きしてよいキーで、ジャーナルにも退避にも写さない (派生)。
pub const ORGANIZE_FINGERPRINT: &str = "memory.organize_fingerprint";
/// 別名の鍵を全件で作り直した時点の版 (03 §3.1.1、04 §5.9、v0.6)。上書きしてよいキーで、ジャーナルにも退避にも写さない
/// (派生)。
pub const ALIAS_STATE: &str = "memory.alias_state";
