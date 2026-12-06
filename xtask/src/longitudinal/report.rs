//! 縦断の台の判定と記録 (09 §5.4 の「問いと判定」「記録」、13 §11.1)。`EVAL-longitudinal.json` の中身を作る。
//!
//! 値を決めるための出力 (13 §11.2 の表で「縦断の台で決める」とした値):
//! - 段 1 の幅 (`stage1_width`): 段 1 の評価ごとに、材料の事例で候補の値を幅の上限を変えて探し直し、保留の切片の結果を
//!   並べる。幅の上限を外した最良の点が、較正の差 (しきい値 − 帯の下限) の何倍の位置にあったかも出す。
//! - 段 3 の頻度 (`stage3_frequency`): 同じ値が自由記述の属性と辞書の属性の両方に出た区切りの数 (1〜5) ごとに、
//!   その対応付けの適合率と拾える割合を、筋書きの正解で数える。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use evorag_learn::recall::{self, Calibrated, Delta, RecallCase};
use evorag_learn::{ALPHA, MIN_DELTA, STEP_WIDTH, TOTAL_WIDTH, stats};
use evorag_memory::{ACTION_ADOPT, ACTION_EVALUATE, ACTION_ROLLBACK, AdoptionBody, EvalSummary};
use evorag_types::Id;
use serde_json::{Value, json};

use super::run::{ConfigKind, QuestionResult, RunResult};
use super::toy::squash;
use super::{DAY_MS_I64, Generated};

/// 1 つの筋書きの結果。
pub fn scenario_report(g: &Generated, runs: &[RunResult]) -> Value {
    let from_day = g.days.saturating_sub(g.last_days);
    let mut configs = serde_json::Map::new();
    for r in runs {
        configs.insert(r.config.name().to_owned(), config_report(g, r, from_day));
    }
    let mut pairs = Vec::new();
    for (a, b) in [
        (ConfigKind::Learning, ConfigKind::Off),
        (ConfigKind::Learning, ConfigKind::Degraded),
        (ConfigKind::Off, ConfigKind::Degraded),
    ] {
        let (Some(x), Some(y)) = (
            runs.iter().find(|r| r.config == a),
            runs.iter().find(|r| r.config == b),
        ) else {
            continue;
        };
        pairs.push(compare(x, y, from_day));
    }
    let learning = runs.iter().find(|r| r.config == ConfigKind::Learning);
    json!({
        "scenario": g.scenario,
        "lang": g.lang,
        "seed": g.seed,
        "days": g.days,
        "judged_days": {"from": from_day, "to": g.days.saturating_sub(1)},
        "configs": configs,
        "comparisons": pairs,
        "rollback": learning.map(|r| rollback(g, r)),
        "stage1_width": learning.map(stage1_width),
        "stage3_frequency": learning.map(|r| stage3_frequency(g, r)),
        "entity_aliases": learning.map(|r| entity_aliases(g, r)),
    })
}

/// 全体の文書。
pub fn document(scenarios: &[Value], live: bool) -> Value {
    json!({
        "id": "EVAL-longitudinal",
        "version": env!("CARGO_PKG_VERSION"),
        "spec": "09 §5.4, 13 §11.1",
        "b2": if live { "live" } else { "toy" },
        "chat": "toy (fixed reply)",
        "reranker": "toy (shared terms x 2 - 3; threshold 3, band_low -1)",
        "test": "McNemar exact (binomial) on per-question pairs",
        "scenarios": scenarios,
    })
}

fn rate(n: usize, d: usize) -> Option<f64> {
    #[allow(clippy::cast_precision_loss)]
    (d > 0).then(|| n as f64 / d as f64)
}

fn config_report(g: &Generated, r: &RunResult, from_day: u32) -> Value {
    let last: Vec<&QuestionResult> = r.questions.iter().filter(|q| q.day >= from_day).collect();
    let mut by_kind: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    for q in &last {
        let e = by_kind.entry(q.kind.as_str()).or_default();
        e.0 += 1;
        e.1 += usize::from(q.correct);
        e.2 += usize::from(q.false_attach);
    }
    let correct = last.iter().filter(|q| q.correct).count();
    let false_attach = last.iter().filter(|q| q.false_attach).count();
    let fired = last.iter().filter(|q| q.fired).count();
    let para: Vec<&&QuestionResult> = last.iter().filter(|q| q.kind == "paraphrase").collect();
    let in_ctx = para
        .iter()
        .filter(|q| q.value_in_context == Some(true))
        .count();
    let leaks: Vec<Value> = r
        .questions
        .iter()
        .filter(|q| !q.leaks.is_empty())
        .map(|q| json!({"question": q.key, "day": q.day, "kind": q.kind, "values": q.leaks.len()}))
        .collect();
    json!({
        "questions": last.len(),
        "correct": correct,
        "accuracy": rate(correct, last.len()),
        "false_attach": false_attach,
        "false_attach_rate": rate(false_attach, last.len()),
        "fired": fired,
        "paraphrase_value_in_context": rate(in_ctx, para.len()),
        "by_kind": by_kind.iter().map(|(k, (n, c, f))| (k.to_string(), json!({
            "questions": n, "correct": c, "false_attach": f,
        }))).collect::<serde_json::Map<_, _>>(),
        "all_days": {
            "questions": r.questions.len(),
            "correct": r.questions.iter().filter(|q| q.correct).count(),
            "false_attach": r.questions.iter().filter(|q| q.false_attach).count(),
        },
        "leaks": leaks,
        "signals": r.signals,
        "ops": r.ops,
        "learning_events": r.learning,
        "adoption": adoption_summary(g, r),
        "forget_scan": forget_scan(r),
        "records": {
            "cases": r.cases.len(),
            "learned": r.learned.len(),
            "adoption": r.adoptions.len(),
            "units": r.units.len(),
            "segments": r.segments.len(),
        },
        "calls": {
            "replies": r.calls.replies,
            "b2": r.calls.b2,
            "b2_reused": r.calls.b2_cached,
            "b2_units": r.calls.b2_units,
        },
        "calibration": r.calibration.map(|(t, b, v)| json!({"threshold": t, "band_low": b, "version": v})),
        "seconds": r.seconds,
        // 問いごとの結果 (往復の名と ID・数値だけ。本文は書かない)。
        "results": r.questions.iter().map(|q| json!({
            "key": q.key, "day": q.day, "kind": q.kind, "fired": q.fired,
            "attached": q.attached, "correct": q.correct, "false_attach": q.false_attach,
        })).collect::<Vec<_>>(),
    })
}

/// 2 つの構成を、最後の日の問いで組にする (09 §5.2 の対の検定)。
fn compare(a: &RunResult, b: &RunResult, from_day: u32) -> Value {
    let ys: HashMap<&str, &QuestionResult> = b
        .questions
        .iter()
        .filter(|q| q.day >= from_day)
        .map(|q| (q.key.as_str(), q))
        .collect();
    let (mut n, mut only_a, mut only_b, mut fa_only_a, mut fa_only_b) = (0u32, 0, 0, 0, 0);
    for x in a.questions.iter().filter(|q| q.day >= from_day) {
        let Some(y) = ys.get(x.key.as_str()) else {
            continue;
        };
        n += 1;
        only_a += u32::from(x.correct && !y.correct);
        only_b += u32::from(!x.correct && y.correct);
        fa_only_a += u32::from(x.false_attach && !y.false_attach);
        fa_only_b += u32::from(!x.false_attach && y.false_attach);
    }
    json!({
        "a": a.config.name(),
        "b": b.config.name(),
        "questions": n,
        "correct": {
            "only_a": only_a,
            "only_b": only_b,
            "p_two_sided": stats::mcnemar_two_sided(only_a, only_b),
            "p_a_better": stats::mcnemar_one_sided(only_a, only_b),
        },
        "false_attach": {
            "only_a": fa_only_a,
            "only_b": fa_only_b,
            "p_two_sided": stats::mcnemar_two_sided(fa_only_a, fa_only_b),
            "p_a_worse": stats::mcnemar_one_sided(fa_only_a, fa_only_b),
        },
    })
}

fn day_of(g: &Generated, id: Id) -> i64 {
    (id.timestamp().as_millis() - g.start_ms).div_euclid(DAY_MS_I64)
}

fn eval_json(e: &EvalSummary) -> Value {
    json!({
        "cases": e.cases, "passed": e.passed, "improved": e.improved, "worsened": e.worsened,
        "p": e.p, "false_rate": e.false_rate, "failed": e.failed, "holdout_uses": e.holdout_uses,
    })
}

/// 学習の採用の記録の要約 (段と出来事の種類ごとの数、評価・採用・巻き戻しの並び)。
fn adoption_summary(g: &Generated, r: &RunResult) -> Value {
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    let mut evaluations = Vec::new();
    let mut adopted = Vec::new();
    let mut rolled_back = Vec::new();
    let mut rows: Vec<&(Id, AdoptionBody)> = r.adoptions.iter().collect();
    rows.sort_by_key(|(id, _)| *id);
    for (id, a) in rows {
        *counts
            .entry(format!("{}/{}", a.stage, a.action))
            .or_default() += 1;
        match a.action.as_str() {
            ACTION_EVALUATE => evaluations.push(json!({
                "id": id.to_string(), "day": day_of(g, *id), "stage": a.stage,
                "eval": a.eval.as_ref().map(eval_json),
            })),
            ACTION_ADOPT => adopted.push(json!({
                "id": id.to_string(), "day": day_of(g, *id), "stage": a.stage,
                "evaluation": a.target.map(|t| t.to_string()),
            })),
            ACTION_ROLLBACK => rolled_back.push(json!({
                "id": id.to_string(), "day": day_of(g, *id), "stage": a.stage,
                "origin": a.origin, "reason": a.reason, "auto": a.is_auto(),
            })),
            _ => {}
        }
    }
    let mut learned: BTreeMap<String, u32> = BTreeMap::new();
    for (_, l) in &r.learned {
        *learned
            .entry(format!("{}/{}", l.stage, l.state))
            .or_default() += 1;
    }
    json!({
        "counts": counts,
        "evaluations": evaluations,
        "adopted": adopted,
        "rolled_back": rolled_back,
        "learned": learned,
    })
}

/// 忘れた値の残りの走査: 最後の走査と、どの日にも残りが無かったか。
fn forget_scan(r: &RunResult) -> Value {
    let hits = |s: &Value| -> u64 {
        s["kinds"].as_object().map_or(0, |m| {
            m.values()
                .map(|k| {
                    k["forgotten_or_deleted_turns"].as_u64().unwrap_or(0)
                        + k["forgotten_values"].as_u64().unwrap_or(0)
                })
                .sum()
        })
    };
    let dirty: Vec<u64> = r
        .scans
        .iter()
        .filter(|s| hits(s) > 0)
        .filter_map(|s| s["day"].as_u64())
        .collect();
    json!({
        "scans": r.scans.len(),
        "clean": dirty.is_empty(),
        "days_with_remains": dirty,
        "last": r.scans.last(),
    })
}

/// 悪化を注入した日に、自動の巻き戻しが働いたか (09 §5.5 の (9)、AC-FR-605-1)。
fn rollback(g: &Generated, r: &RunResult) -> Value {
    let first = g.truth.degrade_days.first().copied();
    let approved_days: Vec<u64> = r
        .learning
        .iter()
        .filter(|v| v["event"] == "approve" && v["approved"] == true)
        .filter_map(|v| v["day"].as_u64())
        .collect();
    let adopted_before = first.is_some_and(|d| approved_days.iter().any(|x| *x < u64::from(d)));
    let auto: Vec<Value> = r
        .learning
        .iter()
        .filter(|v| v["event"] == "rolled_back")
        .cloned()
        .collect();
    let after = first.is_some_and(|d| {
        auto.iter()
            .any(|v| v["day"].as_u64().is_some_and(|x| x >= u64::from(d)))
    });
    json!({
        "degrade_days": g.truth.degrade_days,
        "adopted_before_degrade": adopted_before,
        "auto_rollbacks": auto,
        // 採用が無いまま悪化の日を迎えたときは、巻き戻しは確かめられない (null)。
        "worked": if adopted_before { Value::Bool(after) } else { Value::Null },
    })
}

// ---- 段 1 の幅 ----

/// 探す幅の組 (1 回・累積。`None` は上限なし)。
const WIDTHS: &[(&str, Option<f64>, Option<f64>)] = &[
    ("step0.25_total0.5", Some(0.25), Some(0.5)),
    ("step0.5_total0.5", Some(0.5), Some(0.5)),
    ("step0.5_total1.0", Some(0.5), Some(1.0)),
    ("step1.0_total1.0", Some(1.0), Some(1.0)),
    ("unbounded", None, None),
];
const EPS: f64 = 1e-9;

/// 候補の差を探す (evorag-learn の `recall::propose_with` に幅の上限を渡す。`None` は上限なしで、累積の幅を外すと
/// 読むときの守り (05 §3.10) の幅も外れる。2 件目の下限が帯の下限としきい値の間にあることは守る)。
fn search(
    material: &[&RecallCase],
    cal: &Calibrated,
    current: Delta,
    step: Option<f64>,
    total: Option<f64>,
) -> Option<Delta> {
    recall::propose_with(
        material,
        cal,
        current,
        recall::Widths {
            step: step.unwrap_or(f64::INFINITY),
            total: total.unwrap_or(f64::INFINITY),
        },
    )
}

fn number(list: &[evorag_memory::NamedNumber], name: &str) -> Option<f64> {
    list.iter().rev().find(|n| n.name == name).map(|n| n.value)
}

/// 段 1 の評価ごとに、幅の上限を変えて候補を探し直し、保留の切片の結果を並べる。
fn stage1_width(r: &RunResult) -> Value {
    let cases: Vec<RecallCase> = r
        .cases
        .iter()
        .filter_map(|(id, b)| RecallCase::from_body(*id, b))
        .collect();
    let mut rows: Vec<&(Id, AdoptionBody)> = r
        .adoptions
        .iter()
        .filter(|(_, a)| a.stage == evorag_learn::STAGE_RECALL)
        .collect();
    rows.sort_by_key(|(id, _)| *id);
    let delta_of: HashMap<Id, Delta> = rows
        .iter()
        .filter(|(_, a)| a.action == ACTION_EVALUATE)
        .filter_map(|(id, a)| Some((*id, Delta::from_numbers(&a.payload.as_ref()?.numbers)?)))
        .collect();
    let mut in_use = Delta::default();
    let mut evaluations = Vec::new();
    for (id, a) in rows {
        match a.action.as_str() {
            ACTION_ADOPT => {
                in_use = a
                    .target
                    .and_then(|t| delta_of.get(&t).copied())
                    .unwrap_or_default();
            }
            ACTION_ROLLBACK => in_use = Delta::default(),
            ACTION_EVALUATE => {
                if let Some(e) = &a.eval {
                    evaluations.push(width_row(*id, e, &cases, in_use));
                }
            }
            _ => {}
        }
    }
    let truncated = evaluations
        .iter()
        .filter(|v| v["truncated_by_step"] == true)
        .count();
    json!({
        "current": {"step": STEP_WIDTH, "total": TOTAL_WIDTH},
        "evaluations": evaluations.len(),
        "truncated_by_step": truncated,
        "rows": evaluations,
        "cases": cases.len(),
        "note": "positions are multiples of the calibrated width (threshold - band_low); the holdout columns re-run only the holdout slice (the bundled calibration cases are not re-run here)",
    })
}

fn width_row(id: Id, e: &EvalSummary, cases: &[RecallCase], current: Delta) -> Value {
    let (Some(t), Some(b)) = (
        number(&e.base, recall::BASE_THRESHOLD),
        number(&e.base, recall::BASE_BAND_LOW),
    ) else {
        return json!({"id": id.to_string(), "skipped": "no calibrated base"});
    };
    let cal = Calibrated {
        threshold: t,
        band_low: b,
        version: e
            .base_versions
            .get(recall::BASE_VERSION)
            .copied()
            .unwrap_or(0),
    };
    let w = cal.width();
    let within = |c: &RecallCase, r: Option<evorag_memory::TurnRange>| {
        r.is_some_and(|r| c.query >= r.from && c.query <= r.to)
    };
    let material: Vec<&RecallCase> = cases.iter().filter(|c| within(c, e.material)).collect();
    let holdout: Vec<&RecallCase> = cases.iter().filter(|c| within(c, e.holdout)).collect();
    let cur = cal.with(current);
    let base = cal.base();
    let mut columns = serde_json::Map::new();
    let mut unbounded_pos = None;
    for (name, step, total) in WIDTHS {
        let Some(d) = search(&material, &cal, current, *step, *total) else {
            columns.insert((*name).to_owned(), json!({"candidate": null}));
            continue;
        };
        let p = cal.with(d);
        let (mut improved, mut worsened) = (0u32, 0u32);
        for c in &holdout {
            match (recall::correct(c, cur), recall::correct(c, p)) {
                (false, true) => improved += 1,
                (true, false) => worsened += 1,
                _ => {}
            }
        }
        let pos = if w > 0.0 {
            json!({
                "threshold": (p.threshold - cal.threshold) / w,
                "floor": (p.floor - base.floor) / w,
                "step_threshold": (p.threshold - cur.threshold) / w,
                "step_floor": (p.floor - cur.floor) / w,
            })
        } else {
            Value::Null
        };
        if step.is_none() {
            unbounded_pos = Some(pos.clone());
        }
        columns.insert(
            (*name).to_owned(),
            json!({
                "candidate": {"threshold_delta": d.threshold, "floor_delta": d.floor},
                "position": pos,
                "objective": recall::objective(&material, p),
                "holdout": {
                    "cases": holdout.len(), "improved": improved, "worsened": worsened,
                    "p": stats::mcnemar_one_sided(improved, worsened),
                    "passes": stats::holdout_passes(improved, worsened, ALPHA, MIN_DELTA),
                    "mean_attached_now": recall::mean_attached(&holdout, cur),
                    "mean_attached": recall::mean_attached(&holdout, p),
                },
            }),
        );
    }
    let over =
        |v: &Value, key: &str, lim: f64| v[key].as_f64().is_some_and(|x| x.abs() > lim + EPS);
    let (by_step, by_total) = unbounded_pos.as_ref().map_or((false, false), |p| {
        (
            over(p, "step_threshold", STEP_WIDTH) || over(p, "step_floor", STEP_WIDTH),
            over(p, "threshold", TOTAL_WIDTH) || over(p, "floor", TOTAL_WIDTH),
        )
    });
    json!({
        "id": id.to_string(),
        "recorded": eval_json(e),
        "material": material.len(),
        "holdout": holdout.len(),
        "unbounded_position": unbounded_pos,
        "truncated_by_step": by_step,
        "truncated_by_total": by_total,
        "widths": columns,
    })
}

// ---- 段 3 の頻度 ----

/// 同じ値が自由記述の属性と辞書の属性の両方に出た区切りの数ごとの、対応付けの適合率と拾える割合。
fn stage3_frequency(g: &Generated, r: &RunResult) -> Value {
    let mut segment_of: HashMap<Id, usize> = HashMap::new();
    for (i, s) in r.segments.iter().enumerate() {
        for p in &s.pairs {
            segment_of.insert(*p, i);
        }
    }
    // (entity, 値の鍵) → 辞書の属性の集合。
    let mut dict: HashMap<(String, String), BTreeSet<String>> = HashMap::new();
    for (_, u) in r.units.iter().filter(|(_, u)| !u.free) {
        dict.entry((u.entity.clone(), u.vk.clone()))
            .or_default()
            .insert(u.aspect.clone());
    }
    // (entity, 自由記述の属性, 辞書の属性) → 区切りの集合。
    let mut support: BTreeMap<(String, String, String), BTreeSet<usize>> = BTreeMap::new();
    for (_, u) in r.units.iter().filter(|(_, u)| u.free) {
        let Some(ds) = dict.get(&(u.entity.clone(), u.vk.clone())) else {
            continue;
        };
        let segs: BTreeSet<usize> = u
            .anchors
            .iter()
            .filter_map(|a| segment_of.get(&a.turn).copied())
            .collect();
        for d in ds {
            support
                .entry((u.entity.clone(), u.aspect.clone(), d.clone()))
                .or_default()
                .extend(segs.iter().copied());
        }
    }
    let truth_of = |e: &str, free: &str, d: &str| -> Option<bool> {
        g.truth
            .dictionary
            .iter()
            .find(|t| {
                squash(&t.entity) == squash(e) && squash(&t.free) == squash(free) && t.dict == d
            })
            .map(|t| t.synonym)
    };
    let synonyms = g.truth.dictionary.iter().filter(|t| t.synonym).count();
    let candidates: Vec<Value> = support
        .iter()
        .map(|((e, f, d), s)| {
            json!({
                "entity_is_self": e == "self", "dict": d, "segments": s.len(),
                "truth": truth_of(e, f, d),
            })
        })
        .collect();
    let mut table = Vec::new();
    for k in 1..=5usize {
        let picked: Vec<_> = support.iter().filter(|(_, s)| s.len() >= k).collect();
        let right = picked
            .iter()
            .filter(|((e, f, d), _)| truth_of(e, f, d) == Some(true))
            .count();
        table.push(json!({
            "min_segments": k,
            "candidates": picked.len(),
            "correct": right,
            "precision": rate(right, picked.len()),
            "recall": rate(right, synonyms),
        }));
    }
    json!({
        "units": r.units.len(),
        "segments": r.segments.len(),
        "truth_synonyms": synonyms,
        "truth_decoys": g.truth.dictionary.len() - synonyms,
        "table": table,
        // 名は書かない (自由記述の属性の名は利用者の言葉なので、記録には件数と正解の照合だけを出す)。
        "candidates": candidates,
    })
}

/// entity の別名の正解と、学習が作った別名の記録の数。
fn entity_aliases(g: &Generated, r: &RunResult) -> Value {
    let learned = r
        .learned
        .iter()
        .filter(|(_, l)| l.stage == evorag_learn::STAGE_ENTITY_ALIAS)
        .count();
    let adopted = r
        .adoptions
        .iter()
        .filter(|(_, a)| a.stage == evorag_learn::STAGE_ENTITY_ALIAS && a.action == ACTION_ADOPT)
        .count();
    json!({
        "truth": g.truth.entity_aliases.len(),
        "learned_records": learned,
        "adopted": adopted,
    })
}
