use super::*;

fn id(n: u32) -> Id {
    let mut b = [0u8; 16];
    b[12..].copy_from_slice(&n.to_be_bytes());
    Id::from_bytes(b)
}

const V: Versions = Versions {
    unit_index: 1,
    rules: 1,
};

fn derive(c: char) -> String {
    std::iter::repeat_n(c, 64).collect()
}

fn entry(n: u32, terms: &[&str]) -> Entry {
    Entry {
        unit: id(n),
        terms: terms.iter().map(|s| (*s).to_owned()).collect(),
        vector: None,
    }
}

fn temp() -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "evorag-unit-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn gens(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(GEN_PREFIX))
        .collect();
    v.sort();
    v
}

fn hits(g: &Generation, q: &[&str]) -> Vec<Id> {
    let s = g.snapshot();
    let mut v: Vec<_> = s.score(q, &|_| false).into_iter().collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    v.into_iter().map(|(r, _)| s.doc(r).id).collect()
}

/// 書いた世代は、開き直しても同じ項目と導出の指紋で読める。入れ替えたら前の世代は消える。
///
/// verifies: 05 §2.3 (unit/ の CURRENT と gen-<id>/)、05 §2.5 (作り直しと入れ替え)
#[test]
fn a_generation_is_written_swapped_and_read_back() {
    let dir = temp();
    let (ix, opened) = UnitIndex::open(&dir, V).unwrap();
    assert_eq!(opened, Opened::Empty);
    assert!(ix.current().is_none());
    ix.publish(
        &derive('a'),
        None,
        &[entry(1, &["函館", "旅行"]), entry(2, &["京都"])],
    )
    .unwrap();
    let first = gens(&dir);
    assert_eq!(first.len(), 1);
    ix.publish(
        &derive('b'),
        None,
        &[entry(1, &["函館", "旅行"]), entry(3, &["札幌"])],
    )
    .unwrap();
    let second = gens(&dir);
    assert_eq!(second.len(), 1, "the old generation is removed");
    assert_ne!(first, second);
    drop(ix);
    let (ix, opened) = UnitIndex::open(&dir, V).unwrap();
    assert_eq!(opened, Opened::Ok);
    let g = ix.current().expect("a generation");
    assert_eq!(g.derive(), derive('b'));
    assert_eq!(g.units(), [id(1), id(3)].into());
    assert_eq!(hits(&g, &["札幌"]), [id(3)]);
    let header: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(g.name()).join("header.json")).unwrap())
            .unwrap();
    assert_eq!(header["format"], "evorag-unit-index");
    assert_eq!(header["unit_index"], 1);
    assert_eq!(header["units"], 2);
    assert!(header["embed"].is_null());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 消した ID を含む世代は、その ID を除いた世代に書き直す (導出の指紋は前のまま)。語は世代のファイルにも残らない。
///
/// verifies: 05 §2.5 (忘れる・削除の後)
#[test]
fn removing_ids_rewrites_the_generation_without_them() {
    let dir = temp();
    let (ix, _) = UnitIndex::open(&dir, V).unwrap();
    ix.publish(
        &derive('a'),
        None,
        &[entry(1, &["ひみつのあじ"]), entry(2, &["京都"])],
    )
    .unwrap();
    assert!(!ix.remove(&[id(9)].into()).unwrap(), "nothing to remove");
    assert!(ix.remove(&[id(1)].into()).unwrap());
    let g = ix.current().unwrap();
    assert_eq!(g.units(), [id(2)].into());
    assert_eq!(g.derive(), derive('a'));
    for name in gens(&dir) {
        let lex = std::fs::read(dir.join(name).join("lex.bin")).unwrap();
        assert!(
            !lex.windows("ひみつのあじ".len())
                .any(|w| w == "ひみつのあじ".as_bytes()),
            "the removed term is not on disk"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 外すと、世代も `CURRENT` も無くなる。
///
/// verifies: 05 §2.5 (作りの細目の「外す」)
#[test]
fn withdrawing_removes_every_generation() {
    let dir = temp();
    let (ix, _) = UnitIndex::open(&dir, V).unwrap();
    ix.publish(&derive('a'), None, &[entry(1, &["京都"])])
        .unwrap();
    ix.withdraw().unwrap();
    assert!(ix.current().is_none());
    assert!(gens(&dir).is_empty());
    assert!(!dir.join(CURRENT).exists());
    let (_, opened) = UnitIndex::open(&dir, V).unwrap();
    assert_eq!(opened, Opened::Empty);
    let _ = std::fs::remove_dir_all(&dir);
}

/// ハッシュが合わない・版が違う世代は使わない (作り直す)。
///
/// verifies: 05 §2.3 (ハッシュが合わなければ作り直す)、05 §2.5 (版)
#[test]
fn a_broken_or_other_version_generation_is_not_used() {
    let dir = temp();
    let (ix, _) = UnitIndex::open(&dir, V).unwrap();
    ix.publish(&derive('a'), None, &[entry(1, &["京都"])])
        .unwrap();
    let name = ix.current().unwrap().name().to_owned();
    drop(ix);
    let other = Versions {
        unit_index: 2,
        rules: 1,
    };
    let (ix, opened) = UnitIndex::open(&dir, other).unwrap();
    assert!(matches!(opened, Opened::NeedsRebuild(_)));
    assert!(ix.current().is_none());
    drop(ix);
    let dir2 = temp();
    let (ix, _) = UnitIndex::open(&dir2, V).unwrap();
    ix.publish(&derive('a'), None, &[entry(1, &["京都"])])
        .unwrap();
    let name2 = ix.current().unwrap().name().to_owned();
    drop(ix);
    std::fs::write(dir2.join(&name2).join("lex.bin"), b"EVLX\0\0\0\0").unwrap();
    let (ix, opened) = UnitIndex::open(&dir2, V).unwrap();
    assert!(matches!(opened, Opened::NeedsRebuild(_)), "{name}");
    assert!(ix.current().is_none());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

/// 1 万件の世代でも、作り直しと 1 回の引きは応答を待たせない速さ (作り直しは 05 §2.5 の 200 ms の目安。引きは
/// NFR-109 の v0.6 で足す分 30 ms の中)。試験のビルド (最適化なし) でも収まる幅で確かめる。
///
/// verifies: 05 §2.5 (作り直しと入れ替え)、NFR-109
#[test]
fn ten_thousand_units_are_built_and_searched_quickly() {
    let dir = temp();
    let (ix, _) = UnitIndex::open(&dir, V).unwrap();
    let words = [
        "京都", "函館", "旅行", "茶葉", "将棋", "週末", "仕事", "家族", "料理", "映画",
    ];
    let entries: Vec<Entry> = (0..10_000u32)
        .map(|i| {
            let terms: Vec<String> = (0..8)
                .map(|k| format!("{}{}", words[((i + k) % 10) as usize], (i * 7 + k) % 500))
                .collect();
            Entry {
                unit: id(i + 1),
                terms,
                vector: None,
            }
        })
        .collect();
    let t = std::time::Instant::now();
    ix.publish(&derive('a'), None, &entries).unwrap();
    let built = t.elapsed();
    let g = ix.current().unwrap();
    let mut times = Vec::new();
    for k in 0..20u32 {
        let q: Vec<String> = (0..6)
            .map(|j| format!("{}{}", words[((k + j) % 10) as usize], (k * 13 + j) % 500))
            .collect();
        let q: Vec<&str> = q.iter().map(String::as_str).collect();
        let t = std::time::Instant::now();
        let n = g.snapshot().score(&q, &|_| false).len();
        times.push(t.elapsed());
        assert!(n > 0);
    }
    times.sort();
    let p95 = times[times.len() * 95 / 100 - 1];
    assert!(built < std::time::Duration::from_secs(5), "{built:?}");
    assert!(p95 < std::time::Duration::from_millis(30), "{p95:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn with_vector(n: u32, terms: &[&str], v: &[f32]) -> Entry {
    Entry {
        vector: Some(v.to_vec()),
        ..entry(n, terms)
    }
}

/// 埋め込みの済んだ項目だけがベクトルの行を持ち、開き直しても model_key と行が読める。近いベクトルの単位が先に
/// 当たる。消した ID はベクトルの行からも除く。行が無ければ `vec.i8` を置かず `embed` は `null`。
///
/// verifies: 05 §2.5 (ベクトル・ベクトルの細目・忘れる・削除の後)
#[test]
fn vectors_are_kept_per_generation_and_removed_with_the_unit() {
    let dir = temp();
    let (ix, _) = UnitIndex::open(&dir, V).unwrap();
    ix.publish(
        &derive('a'),
        Some("m1"),
        &[
            with_vector(1, &["函館"], &[1.0, 0.0, 0.0]),
            with_vector(2, &["京都"], &[0.0, 1.0, 0.0]),
            entry(3, &["札幌"]),
            // 次元の違うベクトルは行に入れない。
            with_vector(4, &["奈良"], &[1.0, 0.0]),
        ],
    )
    .unwrap();
    drop(ix);
    let (ix, opened) = UnitIndex::open(&dir, V).unwrap();
    assert_eq!(opened, Opened::Ok);
    let g = ix.current().unwrap();
    assert_eq!(g.units(), [id(1), id(2), id(3), id(4)].into());
    assert_eq!(g.embed_key(), Some("m1"));
    assert_eq!(g.vector_units(), [id(1), id(2)].into());
    let found = g.vectors().unwrap().search(&[0.1, 0.9, 0.0], 2, &|_| false);
    assert_eq!(found.first().map(|(r, _)| r.id), Some(id(2)));
    let header: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(g.name()).join("header.json")).unwrap())
            .unwrap();
    assert_eq!(header["embed"]["model_key"], "m1");
    assert_eq!(header["embed"]["dim"], 3);
    let seen = UnitIndex::inspect(&dir, V).unwrap().unwrap();
    assert_eq!((seen.units, seen.vectors), (4, 2));
    assert_eq!(seen.embed_key.as_deref(), Some("m1"));

    assert!(ix.remove(&[id(2)].into()).unwrap());
    let g = ix.current().unwrap();
    assert_eq!(g.vector_units(), [id(1)].into());
    drop(ix);
    let (ix, _) = UnitIndex::open(&dir, V).unwrap();
    assert_eq!(ix.current().unwrap().vector_units(), [id(1)].into());
    // 最後のベクトルの行を除くと、ベクトルの無い世代になる。
    assert!(ix.remove(&[id(1)].into()).unwrap());
    let g = ix.current().unwrap();
    assert_eq!(g.embed_key(), None);
    assert!(!dir.join(g.name()).join("vec.i8").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
