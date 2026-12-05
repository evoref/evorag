use super::*;

/// 試験の表: 既定の行に、モデルの行 `rows` (TOML の `[[<表>.row]]` の並び) を足したもの。
fn tables_with(table: TableKind, rows: &str) -> String {
    let mut text = bundled_text("ja").to_owned();
    // 表の節の頭の直後に行を足す (`[[<表>.row]]` の並びはどこに置いてもよい)。
    let head = format!("[{}]\nversion = 1\n", table.name());
    let at = text.find(&head).expect("the section exists") + head.len();
    text.insert_str(at, &format!("\n{rows}\n"));
    text
}

fn model_row(table: TableKind, key: &str, meta: (u64, u64, u64), value: &str) -> String {
    format!(
        "[[{t}.row]]\nmodel_key = \"{key}\"\nn_params = {}\nsize = {}\nn_vocab = {}\n{value}\n\
         commit = \"0123abc\"\ncases = \"ja-1:00ff\"\nmeasured = \"2026-12-20\"\n",
        meta.0,
        meta.1,
        meta.2,
        t = table.name()
    )
}

const KEY_A: &str = "aaaaaaaaaaaa";
const META_A: (u64, u64, u64) = (4_000_000_000, 2_500_000_000, 151_936);

fn meta(m: (u64, u64, u64)) -> Meta {
    Meta {
        n_params: Some(m.0),
        size: Some(m.1),
        n_vocab: Some(m.2),
    }
}

/// verifies: AC-FR-611-2 (表にある変種の名前が、すべて同梱の変種にある)
#[test]
fn the_bundled_tables_load() {
    for lang in LANGS {
        let t = load_bundled(lang).unwrap_or_else(|e| panic!("{lang}: {e}"));
        assert_eq!(t.lang(), *lang);
        for (kind, version) in t.versions() {
            assert!(version >= 1, "{lang} {kind}");
        }
        for (kind, table) in [
            (TableKind::B2Variant, &t.b2_variant),
            (TableKind::KeysVariant, &t.keys_variant),
            (TableKind::Instruction, &t.instruction),
        ] {
            let bundled = kind.variants().unwrap();
            for row in table.rows() {
                assert!(
                    bundled.contains(&row.value.variant.as_str()),
                    "{lang} {kind}"
                );
            }
        }
        // 初版の既定の行は、今のコードの定数と同じ値 (13 §10.3)。
        assert_eq!(
            t.b2_variant.default_row().value.variant,
            evorag_memory::b2::VARIANT
        );
        let r = &t.recall.default_row().value;
        assert_eq!(r.floor, crate::recall::DEFAULT_FLOOR);
        assert_eq!((r.top, r.count_top, r.priority_r), (6, 10, 0.25));
        assert_eq!(t.enumerate.default_row().value.threshold, None);
        assert_eq!(
            t.budget.default_row().value,
            Budget {
                small: 800,
                large: 800
            }
        );
        assert_eq!(
            t.instruction.default_row().value.variant,
            INSTRUCTION_VARIANT
        );
        // 同梱の表は一度だけ読む。
        assert!(std::ptr::eq(bundled(lang), bundled(lang)));
    }
    // 表の無い言語は ja の表。
    assert_eq!(bundled("de").lang(), "ja");
}

/// verifies: AC-FR-611-2 (同梱に無い変種の名前は読み込みの誤り)
#[test]
fn a_variant_that_is_not_bundled_is_an_error() {
    let text = bundled_text("ja").replacen("variant = \"sr2\"", "variant = \"sr9\"", 1);
    let err = Tables::parse("ja", &text).unwrap_err();
    assert!(
        matches!(&err, TableError::UnknownVariant { name, at, .. } if name == "sr9" && at == "ja.b2_variant.row[1]"),
        "{err}"
    );
    let text = tables_with(
        TableKind::Instruction,
        &model_row(TableKind::Instruction, KEY_A, META_A, "variant = \"core9\""),
    );
    assert!(matches!(
        Tables::parse("ja", &text),
        Err(TableError::UnknownVariant { name, .. }) if name == "core9"
    ));
}

/// verifies: AC-FR-611-1 (ファイル名だけが違うモデルが meta で表の行に一致する。doctor への表示は evorag-core)
#[test]
fn a_renamed_model_matches_by_meta() {
    let text = tables_with(
        TableKind::Recall,
        &model_row(
            TableKind::Recall,
            KEY_A,
            META_A,
            "floor = 0.4\ntop = 6\ncount_top = 10\npriority_r = 0.25",
        ),
    );
    let t = Tables::parse("ja", &text).unwrap();
    // (1) model_key の先頭が一致する。
    let full_a = format!("{KEY_A}{}", "0".repeat(20));
    let s = t.recall.select(&full_a, &Meta::default());
    assert_eq!(s.matched, MatchKind::Key);
    assert_eq!(s.value().floor, 0.4);
    assert!(t.recall.has_model(&full_a, &Meta::default()));
    // (2) ファイル名を変えたので model_key は違うが、meta の 3 値が同じ。
    let renamed = "b".repeat(32);
    let s = t.recall.select(&renamed, &meta(META_A));
    assert_eq!(s.matched, MatchKind::Meta);
    assert_eq!(s.value().floor, 0.4);
    assert!(s.in_table());
    // meta が 1 つでも分からなければ (2) では当てない。
    let partial = Meta {
        n_vocab: None,
        ..meta(META_A)
    };
    assert_eq!(
        t.recall.select(&renamed, &partial).matched,
        MatchKind::Default
    );
    // (3) 表に無いモデルは既定の行。
    let s = t.recall.select(&renamed, &meta((1, 2, 3)));
    assert_eq!(s.matched, MatchKind::Default);
    assert_eq!(s.value().floor, 0.5);
    assert!(!t.recall.has_model(&renamed, &meta((1, 2, 3))));
    // ほかの表には行が無いので既定。
    assert!(!t.b2_variant.has_model(&full_a, &meta(META_A)));
}

#[test]
fn model_key_wins_over_meta() {
    let rows = model_row(TableKind::Budget, KEY_A, META_A, "small = 600\nlarge = 900")
        + &model_row(
            TableKind::Budget,
            "cccccccccccc",
            (1, 2, 3),
            "small = 700\nlarge = 1000",
        );
    let t = Tables::parse("ja", &tables_with(TableKind::Budget, &rows)).unwrap();
    // model_key は 2 行目、meta は 1 行目に当たる: model_key を先にする。
    let s = t.budget.select(&"c".repeat(32), &meta(META_A));
    assert_eq!(s.matched, MatchKind::Key);
    assert_eq!(
        *s.value(),
        Budget {
            small: 700,
            large: 1000
        }
    );
}

#[test]
fn malformed_tables_are_errors() {
    let parse = |text: &str| Tables::parse("ja", text).unwrap_err();
    let base = bundled_text("ja");
    // 言語が違う。
    assert!(matches!(
        Tables::parse("en", base),
        Err(TableError::Invalid { .. })
    ));
    // 知らない欄。
    let e = parse(&base.replacen("floor = 0.5", "floor = 0.5\nfloors = 1", 1));
    assert!(matches!(e, TableError::UnknownField { field, .. } if field == "floors"));
    // 既定の行が無い・2 つある。
    let e = parse(&base.replacen(
        "[[budget.row]]\ndefault = true",
        "[[budget.row]]\ndefault = false",
        1,
    ));
    assert!(matches!(e, TableError::Invalid { .. }), "{e}");
    let e = parse(&tables_with(
        TableKind::Budget,
        "[[budget.row]]\ndefault = true\nsmall = 800\nlarge = 800",
    ));
    assert!(matches!(e, TableError::Defaults { count: 2, .. }), "{e}");
    // 既定の行はモデルを持たない。
    let e = parse(&base.replacen(
        "[[enumerate.row]]\ndefault = true",
        "[[enumerate.row]]\ndefault = true\nmodel_key = \"aaaaaaaaaaaa\"",
        1,
    ));
    assert!(matches!(e, TableError::Invalid { .. }), "{e}");
    // モデルの行は出どころを持つ。
    let row = model_row(TableKind::Enumerate, KEY_A, META_A, "threshold = 0.3")
        .replace("measured = \"2026-12-20\"\n", "");
    let e = parse(&tables_with(TableKind::Enumerate, &row));
    assert!(e.to_string().contains("measured"), "{e}");
    // 日付の形。
    let row = model_row(TableKind::Enumerate, KEY_A, META_A, "threshold = 0.3")
        .replace("2026-12-20", "2026-13-01");
    assert!(matches!(
        parse(&tables_with(TableKind::Enumerate, &row)),
        TableError::Invalid { .. }
    ));
    // model_key の形。
    let row = model_row(
        TableKind::Enumerate,
        "ABCDEF012345",
        META_A,
        "threshold = 0.3",
    );
    assert!(matches!(
        parse(&tables_with(TableKind::Enumerate, &row)),
        TableError::Invalid { .. }
    ));
    // 範囲の外。
    let e = parse(&base.replacen("small = 800", "small = 2000", 1));
    assert!(e.to_string().contains("small"), "{e}");
    let e = parse(&base.replacen("floor = 0.5", "floor = 1.5", 1));
    assert!(e.to_string().contains("floor"), "{e}");
    // 同じモデルの行が 2 つ (model_key の先頭が重なる・meta が同じ)。
    let v = "threshold = 0.3";
    let rows = model_row(TableKind::Enumerate, KEY_A, META_A, v)
        + &model_row(TableKind::Enumerate, &format!("{KEY_A}00"), (1, 2, 3), v);
    let e = parse(&tables_with(TableKind::Enumerate, &rows));
    assert!(matches!(e, TableError::Duplicate { other: 1, .. }), "{e}");
    let rows = model_row(TableKind::Enumerate, KEY_A, META_A, v)
        + &model_row(TableKind::Enumerate, "dddddddddddd", META_A, v);
    assert!(matches!(
        parse(&tables_with(TableKind::Enumerate, &rows)),
        TableError::Duplicate { .. }
    ));
    // 表が欠ける。
    let cut = base.find("[instruction]").unwrap();
    assert!(parse(&base[..cut]).to_string().contains("instruction"));
    // TOML として読めない。
    assert!(matches!(parse("lang = "), TableError::Parse { .. }));
}

#[test]
fn diff_lists_the_rows_that_changed() {
    let old = bundled("ja");
    assert!(old.diff(old).is_empty());
    // 既定の値を替え、版を上げ、モデルの行を足す。
    let rows = model_row(
        TableKind::Recall,
        KEY_A,
        META_A,
        "floor = 0.4\ntop = 6\ncount_top = 10\npriority_r = 0.25",
    );
    let text = tables_with(TableKind::Recall, &rows)
        .replacen("[recall]\nversion = 1", "[recall]\nversion = 2", 1)
        .replacen("small = 800", "small = 600", 1)
        .replacen("[budget]\nversion = 1", "[budget]\nversion = 2", 1);
    let new = Tables::parse("ja", &text).unwrap();
    let changes = old.diff(&new);
    assert_eq!(
        changes,
        vec![
            Change {
                table: TableKind::Recall,
                row: RowKey::Model(KEY_A.to_owned()),
                from_version: 1,
                to_version: 2,
                before: None,
                after: Some("floor=0.4 top=6 count_top=10 priority_r=0.25".to_owned()),
            },
            Change {
                table: TableKind::Budget,
                row: RowKey::Default,
                from_version: 1,
                to_version: 2,
                before: Some("small=800 large=800".to_owned()),
                after: Some("small=600 large=800".to_owned()),
            },
        ]
    );
    // 逆向きでは、モデルの行が無くなる。
    let back = new.diff(old);
    assert_eq!(back[0].row, RowKey::Model(KEY_A.to_owned()));
    assert_eq!(back[0].after, None);
    // 出どころだけが違う行は替わったものに入れない。
    let moved = text.replace("measured = \"2026-12-20\"", "measured = \"2026-12-21\"");
    let moved = Tables::parse("ja", &moved).unwrap();
    assert!(new.diff(&moved).is_empty());
}
