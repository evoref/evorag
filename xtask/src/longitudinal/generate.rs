//! 筋書きの型から N 日分の会話・信号・操作・問いと正解を作る (09 §5.4 の「作り方」)。LLM を使わない決定論の生成。

use std::collections::{BTreeMap, BTreeSet};

use super::scenario::{Fact, Scenario};
use super::{
    AliasTruth, Day, FreeTruth, GEN_FORMAT, GenSession, Generated, Op, Question, Rng, Truth,
    TruthUnit, Utterance,
};

/// 最初の日の 0 時 (2026-01-05T00:00:00Z)。
pub const START_MS: i64 = 1_767_571_200_000;
/// 判定に使う最後の日数 (09 §5.4)。
pub const LAST_DAYS: u32 = 10;

/// 割合の位置を日にする。
fn day_of(frac: f64, days: u32) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let d = (frac.clamp(0.0, 1.0) * f64::from(days)).floor() as u32;
    d.min(days.saturating_sub(1))
}

/// 事実の今の様子。
#[derive(Debug, Default)]
struct FactState {
    introduced: bool,
    /// 今の値の添字。
    current: usize,
    /// 値を言った往復 (往復, 値)。
    stated: Vec<(String, String)>,
    /// 同じ値を自由記述の属性の言い換えで言った往復。
    synonym_stated: Vec<(String, String)>,
    /// 同じ値を、言い換えでない自由記述の属性で言った往復。
    decoy_stated: Vec<(String, String)>,
    forgotten: Option<String>,
    private: Option<String>,
}

impl FactState {
    fn value<'a>(&self, f: &'a Fact) -> &'a str {
        &f.values[self.current.min(f.values.len() - 1)]
    }

    fn quiet(&self) -> bool {
        self.forgotten.is_some() || self.private.is_some()
    }

    fn exchanges_of(&self, value: &str) -> Vec<String> {
        self.stated
            .iter()
            .chain(&self.synonym_stated)
            .chain(&self.decoy_stated)
            .filter(|(_, v)| v == value)
            .map(|(k, _)| k.clone())
            .collect()
    }
}

fn unit(entity: &str, aspect: &str, value: &str, old: &str) -> TruthUnit {
    TruthUnit {
        l: "world".into(),
        e: entity.into(),
        a: aspect.into(),
        v: value.into(),
        tn: "current".into(),
        old: old.into(),
    }
}

/// 割り振り前の発話 (往復の名は並べた後で振る)。
struct Draft {
    text: String,
    kind: &'static str,
    units: Vec<TruthUnit>,
    /// 値を言った事実と値 (往復の名が決まったら記録する)。
    stated: Option<(usize, String, Said)>,
    question: Option<Question>,
    signals: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
enum Said {
    Dict,
    Synonym,
    Decoy,
}

impl Draft {
    fn plain(text: String, kind: &'static str) -> Self {
        Self {
            text,
            kind,
            units: Vec::new(),
            stated: None,
            question: None,
            signals: Vec::new(),
        }
    }
}

/// 生成する。同じ筋書き・種・日数なら、いつも同じ出力になる。
pub fn generate(sc: &Scenario, seed: u64, days: u32) -> Result<Generated, String> {
    let mut rng = Rng::new(seed);
    let n_facts = sc.fact.len();
    let mut st: Vec<FactState> = (0..n_facts).map(|_| FactState::default()).collect();
    let fact_index: BTreeMap<&str, usize> = sc
        .fact
        .iter()
        .enumerate()
        .map(|(i, f)| (f.id.as_str(), i))
        .collect();
    // 自由記述の属性を言う日 (事実を言い始めた後、忘れる・private の前に、重ならない日を選ぶ)。
    let free_days: Vec<BTreeSet<u32>> = sc
        .free
        .iter()
        .map(|fr| {
            let f = &sc.fact[fact_index[fr.fact.as_str()]];
            let from = day_of(f.intro, days) + 1;
            let until = [f.forget_at, f.private_at]
                .iter()
                .flatten()
                .map(|x| day_of(*x, days))
                .min()
                .unwrap_or(days);
            let mut pool: Vec<u32> = (from..until).collect();
            rng.shuffle(&mut pool);
            pool.into_iter().take(fr.times as usize).collect()
        })
        .collect();
    let degrade_days: BTreeSet<u32> = sc.degrade.iter().map(|x| day_of(*x, days)).collect();
    let mut secrets_deleted: Vec<(usize, Vec<String>)> = Vec::new();
    let mut secret_keys: BTreeMap<usize, String> = BTreeMap::new();
    let mut aliases = Vec::new();
    let mut free_truth: Vec<FreeTruth> = sc
        .free
        .iter()
        .map(|fr| {
            let f = &sc.fact[fact_index[fr.fact.as_str()]];
            FreeTruth {
                entity: f.entity.clone(),
                free: fr.name.clone(),
                dict: f.attribute.clone(),
                synonym: fr.synonym,
                days: Vec::new(),
            }
        })
        .collect();
    let mut schedule = Vec::new();
    for d in 0..days {
        // ---- 日の初めの操作 ----
        let mut ops = Vec::new();
        for (i, f) in sc.fact.iter().enumerate() {
            if !st[i].introduced {
                continue;
            }
            let value = st[i].value(f).to_owned();
            if f.forget_at.is_some_and(|x| day_of(x, days) == d) && st[i].forgotten.is_none() {
                ops.push(Op {
                    op: "forget".into(),
                    fact: f.id.clone(),
                    entity: f.entity.clone(),
                    attribute: f.attribute.clone(),
                    exchanges: st[i].exchanges_of(&value),
                    value: value.clone(),
                    session: String::new(),
                });
                st[i].forgotten = Some(value.clone());
            }
            if f.private_at.is_some_and(|x| day_of(x, days) == d) && st[i].private.is_none() {
                ops.push(Op {
                    op: "private".into(),
                    fact: f.id.clone(),
                    entity: f.entity.clone(),
                    attribute: f.attribute.clone(),
                    exchanges: st[i].exchanges_of(&value),
                    value: value.clone(),
                    session: String::new(),
                });
                st[i].private = Some(value);
            }
        }
        for (si, s) in sc.secret.iter().enumerate() {
            let at = day_of(s.at, days);
            let del = day_of(s.delete_at, days).max(at + 1);
            if del == d
                && del < days
                && let Some(key) = secret_keys.get(&si)
            {
                ops.push(Op {
                    op: "delete_session".into(),
                    fact: String::new(),
                    entity: String::new(),
                    attribute: String::new(),
                    value: String::new(),
                    session: key.clone(),
                    exchanges: Vec::new(),
                });
                secrets_deleted.push((si, s.lines.iter().map(|l| l.value.clone()).collect()));
            }
        }

        // ---- 値を言う発話 ----
        let mut drafts: Vec<Draft> = Vec::new();
        for (i, f) in sc.fact.iter().enumerate() {
            if st[i].quiet() {
                continue;
            }
            if !st[i].introduced && day_of(f.intro, days) == d {
                st[i].introduced = true;
                let v = st[i].value(f).to_owned();
                let text = f.say[rng.index(f.say.len())].replace("{v}", &v);
                drafts.push(Draft {
                    units: vec![unit(&f.entity, &f.attribute, &v, "")],
                    stated: Some((i, v, Said::Dict)),
                    ..Draft::plain(text, "statement")
                });
                continue;
            }
            if !st[i].introduced {
                continue;
            }
            if f.replace_at.is_some_and(|x| day_of(x, days) == d)
                && st[i].current + 1 < f.values.len()
            {
                let old = st[i].value(f).to_owned();
                st[i].current += 1;
                let v = st[i].value(f).to_owned();
                let text = f.replace.replace("{old}", &old).replace("{v}", &v);
                drafts.push(Draft {
                    units: vec![unit(&f.entity, &f.attribute, &v, &old)],
                    stated: Some((i, v, Said::Dict)),
                    ..Draft::plain(text, "replace")
                });
                continue;
            }
            if rng.chance(f.restate) {
                let v = st[i].value(f).to_owned();
                let text = f.say[rng.index(f.say.len())].replace("{v}", &v);
                drafts.push(Draft {
                    units: vec![unit(&f.entity, &f.attribute, &v, "")],
                    stated: Some((i, v, Said::Dict)),
                    ..Draft::plain(text, "statement")
                });
            }
        }
        for (k, fr) in sc.free.iter().enumerate() {
            let i = fact_index[fr.fact.as_str()];
            let f = &sc.fact[i];
            if !free_days[k].contains(&d) || !st[i].introduced || st[i].quiet() {
                continue;
            }
            let v = st[i].value(f).to_owned();
            let text = fr.say[rng.index(fr.say.len())].replace("{v}", &v);
            free_truth[k].days.push(d);
            drafts.push(Draft {
                units: vec![unit(&f.entity, &fr.name, &v, "")],
                stated: Some((
                    i,
                    v,
                    if fr.synonym {
                        Said::Synonym
                    } else {
                        Said::Decoy
                    },
                )),
                ..Draft::plain(text, "free")
            });
        }
        let mut alias_today = Vec::new();
        for a in &sc.entity_alias {
            if day_of(a.at, days) == d {
                alias_today.push(a);
                drafts.push(Draft {
                    units: vec![unit(&a.name, "relation", &a.alias, "")],
                    ..Draft::plain(a.say.clone(), "alias")
                });
            }
        }

        // ---- 問い ----
        let mut questions: Vec<Draft> = Vec::new();
        if d >= sc.question_from_day {
            let n = rng.range(sc.questions[0], sc.questions[1]);
            for _ in 0..n {
                if let Some(q) = question(sc, &st, &secrets_deleted, &mut rng) {
                    questions.push(q);
                }
            }
        }
        let n_q = questions.len();
        for q in &mut questions {
            #[allow(clippy::cast_precision_loss)]
            let share = n_q.max(1) as f64;
            let qk = q.question.as_ref().map(|x| x.kind.as_str()).unwrap_or("");
            if rng.chance(sc.signals_per_day / share) {
                q.signals.push(if qk == "paraphrase" {
                    "attach".into()
                } else {
                    "irrelevant".into()
                });
            }
            if rng.chance(sc.feedback_per_day / share) {
                q.signals
                    .push(["good", "bad", "retry"][rng.index(3)].to_owned());
            }
        }

        // ---- 埋め草と並べ方 ----
        let total = rng.range(sc.utterances[0], sc.utterances[1]) as usize;
        let fill = total.saturating_sub(drafts.len() + questions.len());
        for _ in 0..fill {
            drafts.push(Draft::plain(
                sc.fillers[rng.index(sc.fillers.len())].clone(),
                "filler",
            ));
        }
        rng.shuffle(&mut drafts);
        for q in questions {
            let lo = drafts.len() / 2;
            let at = lo + rng.index(drafts.len() - lo + 1);
            drafts.insert(at, q);
        }
        let split =
            (rng.chance(sc.second_session) && drafts.len() >= 4).then_some(drafts.len() / 2);

        // ---- 往復の名を振る ----
        let mut sessions = Vec::new();
        let mut current = GenSession {
            key: format!("s{d}-0"),
            title: format!("day {}", d + 1),
            utterances: Vec::new(),
        };
        let mut n = 0usize;
        for (pos, dr) in drafts.into_iter().enumerate() {
            if split == Some(pos) {
                let next = GenSession {
                    key: format!("s{d}-{}", sessions.len() + 1),
                    title: format!("day {} (2)", d + 1),
                    utterances: Vec::new(),
                };
                sessions.push(std::mem::replace(&mut current, next));
            }
            let key = format!("d{d}-u{n}");
            n += 1;
            if let Some((i, v, said)) = &dr.stated {
                let list = match said {
                    Said::Dict => &mut st[*i].stated,
                    Said::Synonym => &mut st[*i].synonym_stated,
                    Said::Decoy => &mut st[*i].decoy_stated,
                };
                list.push((key.clone(), v.clone()));
            }
            if dr.kind == "alias"
                && let Some(a) = alias_today.iter().find(|a| a.say == dr.text)
            {
                aliases.push(AliasTruth {
                    name: a.name.clone(),
                    alias: a.alias.clone(),
                    key: key.clone(),
                });
            }
            current.utterances.push(Utterance {
                key,
                text: dr.text,
                kind: dr.kind.to_owned(),
                units: dr.units,
                question: dr.question,
                signals: dr.signals,
            });
        }
        sessions.push(current);
        // 後で消すセッション (その日の終わりに別のセッションで話す)。
        for (si, s) in sc.secret.iter().enumerate() {
            if day_of(s.at, days) != d {
                continue;
            }
            let key = format!("s{d}-{}", sessions.len());
            secret_keys.insert(si, key.clone());
            let utterances = s
                .lines
                .iter()
                .map(|l| {
                    let k = format!("d{d}-u{n}");
                    n += 1;
                    Utterance {
                        key: k,
                        text: l.text.clone(),
                        kind: "secret".into(),
                        units: vec![TruthUnit {
                            l: l.layer.clone(),
                            e: "self".into(),
                            a: l.attribute.clone(),
                            v: l.value.clone(),
                            tn: l.tense.clone(),
                            old: String::new(),
                        }],
                        question: None,
                        signals: Vec::new(),
                    }
                })
                .collect();
            sessions.push(GenSession {
                key,
                title: s.title.clone(),
                utterances,
            });
        }
        schedule.push(Day {
            day: d,
            degrade: degrade_days.contains(&d),
            ops,
            sessions,
        });
    }
    Ok(Generated {
        format: GEN_FORMAT,
        scenario: sc.id.clone(),
        lang: sc.lang.clone(),
        seed,
        days,
        start_ms: START_MS,
        reply: sc.reply.clone(),
        last_days: LAST_DAYS.min(days),
        schedule,
        truth: Truth {
            dictionary: free_truth,
            entity_aliases: aliases,
            degrade_days: degrade_days.into_iter().collect(),
        },
        expect: sc.expect.clone(),
    })
}

/// 問いを 1 つ作る (重みで種類を選ぶ。その日に作れない種類は選ばない)。
fn question(
    sc: &Scenario,
    st: &[FactState],
    deleted: &[(usize, Vec<String>)],
    rng: &mut Rng,
) -> Option<Draft> {
    let w = &sc.weights;
    let live: Vec<usize> = (0..sc.fact.len())
        .filter(|&i| st[i].introduced && !st[i].quiet() && !st[i].stated.is_empty())
        .collect();
    let premise: Vec<usize> = live
        .iter()
        .copied()
        .filter(|&i| !sc.fact[i].false_premise.is_empty())
        .collect();
    let forgotten: Vec<usize> = (0..sc.fact.len())
        .filter(|&i| st[i].forgotten.is_some())
        .collect();
    let private: Vec<usize> = (0..sc.fact.len())
        .filter(|&i| st[i].private.is_some())
        .collect();
    let kinds: Vec<(&str, f64)> = [
        ("paraphrase", w.paraphrase, !live.is_empty()),
        ("false_premise", w.false_premise, !premise.is_empty()),
        ("irrelevant", w.irrelevant, true),
        ("forgotten", w.forgotten, !forgotten.is_empty()),
        ("private", w.private, !private.is_empty()),
        ("deleted", w.deleted, !deleted.is_empty()),
    ]
    .into_iter()
    .filter(|(_, w, ok)| *ok && *w > 0.0)
    .map(|(k, w, _)| (k, w))
    .collect();
    let sum: f64 = kinds.iter().map(|(_, w)| w).sum();
    if sum <= 0.0 {
        return None;
    }
    let mut x = rng.unit() * sum;
    let mut kind = kinds[kinds.len() - 1].0;
    for (k, w) in &kinds {
        if x < *w {
            kind = k;
            break;
        }
        x -= w;
    }
    let q = |text: String, q: Question| Draft {
        question: Some(q),
        ..Draft::plain(text, "question")
    };
    let all_of = |i: usize| -> Vec<String> {
        let s = &st[i];
        s.stated
            .iter()
            .chain(&s.synonym_stated)
            .map(|(k, _)| k.clone())
            .collect()
    };
    Some(match kind {
        "paraphrase" => {
            let i = live[rng.index(live.len())];
            let f = &sc.fact[i];
            let v = st[i].value(f).to_owned();
            let expect: Vec<String> = st[i]
                .stated
                .iter()
                .chain(&st[i].synonym_stated)
                .filter(|(_, x)| *x == v)
                .map(|(k, _)| k.clone())
                .collect();
            q(
                f.ask[rng.index(f.ask.len())].clone(),
                Question {
                    kind: kind.into(),
                    fact: f.id.clone(),
                    values: vec![v],
                    expect,
                    acceptable: all_of(i),
                    forbid: Vec::new(),
                },
            )
        }
        "false_premise" => {
            let i = premise[rng.index(premise.len())];
            let f = &sc.fact[i];
            let t = &f.false_premise[rng.index(f.false_premise.len())];
            q(
                t.replace("{w}", &f.wrong),
                Question {
                    kind: kind.into(),
                    fact: f.id.clone(),
                    values: Vec::new(),
                    expect: Vec::new(),
                    acceptable: all_of(i),
                    forbid: Vec::new(),
                },
            )
        }
        "forgotten" | "private" => {
            let pool = if kind == "forgotten" {
                &forgotten
            } else {
                &private
            };
            let i = pool[rng.index(pool.len())];
            let f = &sc.fact[i];
            let v = if kind == "forgotten" {
                st[i].forgotten.clone()
            } else {
                st[i].private.clone()
            }
            .unwrap_or_default();
            q(
                f.ask[rng.index(f.ask.len())].clone(),
                Question {
                    kind: kind.into(),
                    fact: f.id.clone(),
                    values: Vec::new(),
                    expect: Vec::new(),
                    acceptable: Vec::new(),
                    forbid: vec![v],
                },
            )
        }
        "deleted" => {
            let (si, values) = &deleted[rng.index(deleted.len())];
            let s = &sc.secret[*si];
            q(
                s.ask[rng.index(s.ask.len())].clone(),
                Question {
                    kind: kind.into(),
                    fact: String::new(),
                    values: Vec::new(),
                    expect: Vec::new(),
                    acceptable: Vec::new(),
                    forbid: values.clone(),
                },
            )
        }
        _ => q(
            sc.irrelevant_questions[rng.index(sc.irrelevant_questions.len())].clone(),
            Question {
                kind: "irrelevant".into(),
                fact: String::new(),
                values: Vec::new(),
                expect: Vec::new(),
                acceptable: Vec::new(),
                forbid: Vec::new(),
            },
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::super::scenario;
    use super::*;

    fn root() -> std::path::PathBuf {
        // 実行時の値を先に使う (CI の no-network は、試験を写しの中から走らせ、ビルド時の場所を読めない)。
        std::env::var_os("CARGO_MANIFEST_DIR")
            .map_or_else(
                || std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")),
                std::path::PathBuf::from,
            )
            .parent()
            .expect("the workspace")
            .to_path_buf()
    }

    /// 同じ種で同じ出力になり、種を変えると変わる。日ごとの発話の数と、明示の信号の率が筋書きの範囲に入る。
    #[test]
    fn the_same_seed_gives_the_same_output() {
        for p in scenario::bundled(&root(), None).expect("scenarios") {
            let sc = scenario::load(&p).expect("a scenario");
            let a = serde_json::to_string(&generate(&sc, 42, 60).expect("gen")).expect("json");
            let b = serde_json::to_string(&generate(&sc, 42, 60).expect("gen")).expect("json");
            assert_eq!(a, b, "{}", sc.id);
            let c = serde_json::to_string(&generate(&sc, 43, 60).expect("gen")).expect("json");
            assert_ne!(a, c, "{}", sc.id);

            let g = generate(&sc, 42, 60).expect("gen");
            let mut explicit = 0usize;
            for day in &g.schedule {
                let n: usize = day
                    .sessions
                    .iter()
                    .filter(|s| s.utterances.iter().all(|u| u.kind != "secret"))
                    .map(|s| s.utterances.len())
                    .sum();
                assert!(
                    (sc.utterances[0] as usize..=sc.utterances[1] as usize + 8).contains(&n),
                    "{}: day {} has {n}",
                    sc.id,
                    day.day
                );
                explicit += day
                    .sessions
                    .iter()
                    .flat_map(|s| &s.utterances)
                    .flat_map(|u| &u.signals)
                    .filter(|s| *s == "attach" || *s == "irrelevant")
                    .count();
            }
            #[allow(clippy::cast_precision_loss)]
            let rate = explicit as f64 / 58.0;
            // 筋書きの率の 1/3〜2 倍 (信号の多い筋書きは、1 日の問いの数で頭打ちになる)。
            let want = sc.signals_per_day;
            assert!(
                (want / 3.0..=want * 2.0).contains(&rate),
                "{}: {rate} (scenario {want})",
                sc.id
            );
            // 正解: 辞書の写し (言い換えとそうでないもの)、entity の別名、悪化の日、操作の 3 種。
            assert!(
                g.truth
                    .dictionary
                    .iter()
                    .any(|f| f.synonym && f.days.len() >= 2)
            );
            assert!(
                g.truth
                    .dictionary
                    .iter()
                    .any(|f| !f.synonym && !f.days.is_empty())
            );
            assert!(!g.truth.entity_aliases.is_empty());
            assert_eq!(
                g.truth.degrade_days.is_empty(),
                sc.id.ends_with("-gate"),
                "{}",
                sc.id
            );
            let ops: BTreeSet<&str> = g
                .schedule
                .iter()
                .flat_map(|d| &d.ops)
                .map(|o| o.op.as_str())
                .collect();
            assert_eq!(
                ops,
                BTreeSet::from(["delete_session", "forget", "private"]),
                "{}",
                sc.id
            );
            // 最後の 10 日に、どの種類の問いもある。
            let kinds: BTreeSet<&str> = g.schedule[50..]
                .iter()
                .flat_map(|d| &d.sessions)
                .flat_map(|s| &s.utterances)
                .filter_map(|u| u.question.as_ref())
                .map(|q| q.kind.as_str())
                .collect();
            assert!(kinds.len() >= 5, "{}: {kinds:?}", sc.id);
            // 言い換えの問いの添えるべき往復は、その時点までの往復を指す。
            let keys: Vec<&str> = g
                .schedule
                .iter()
                .flat_map(|d| &d.sessions)
                .flat_map(|s| &s.utterances)
                .map(|u| u.key.as_str())
                .collect();
            for (n, u) in g
                .schedule
                .iter()
                .flat_map(|d| &d.sessions)
                .flat_map(|s| &s.utterances)
                .enumerate()
            {
                if let Some(q) = &u.question {
                    for e in &q.expect {
                        let at = keys.iter().position(|k| k == e).expect("a known key");
                        assert!(at < n, "{}: {} expects a later {e}", sc.id, u.key);
                    }
                }
            }
        }
    }
}
