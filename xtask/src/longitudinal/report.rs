//! 縦断の台の判定と記録 (09 §5.4 の「問いと判定」「記録」、13 §11.1)。`EVAL-longitudinal.json` の中身を作る。
//!
//! 値を決めるための出力 (13 §11.2 の表で「縦断の台で決める」とした値):
//! - 段 1 の幅 (`stage1_width`): 段 1 の評価ごとに、材料の事例で候補の値を幅の上限を変えて探し直し、保留の切片の結果を
//!   並べる。幅の上限を外した最良の点が、較正の差 (しきい値 − 帯の下限) の何倍の位置にあったかも出す。
//! - 段 3 の頻度 (`stage3_frequency`): 同じ値が自由記述の属性と辞書の属性の両方に出た区切りの数 (1〜5) ごとに、
//!   その対応付けの適合率と拾える割合を、筋書きの正解で数える。数えるのは学習を切った構成の単位 (段 3 の採用の写しが
//!   当たらず、自由記述の属性が自由記述のまま残るため)。切った構成を流さなかったときは、学習を入れた構成の単位で
//!   数え、`after_adoption` に段 3 の採用があったかを書く。
//!
//! 自動の巻き戻し (`rollback`、09 §5.4 の「自動の巻き戻し」): 悪化の初日より前に承認され、悪化の日に見張りの途中
//! だった段 1 の採用が、自動で理由 `irrelevant` で戻されたときだけ働いたとする。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use evorag_learn::ledger::Ledger;
use evorag_learn::recall::{self, Calibrated, Delta, RecallCase};
use evorag_learn::{ALPHA, MIN_DELTA, STEP_WIDTH, TOTAL_WIDTH, stats, watch};
use evorag_memory::{ACTION_ADOPT, ACTION_EVALUATE, ACTION_ROLLBACK, AdoptionBody, EvalSummary};
use evorag_types::{Id, Timestamp};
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
        if let Some(p) = paired(g, runs, a, b) {
            pairs.push(compare(a, b, &p));
        }
    }
    let learning = runs.iter().find(|r| r.config == ConfigKind::Learning);
    let off = runs.iter().find(|r| r.config == ConfigKind::Off);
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
        "stage3_frequency": off.or(learning).map(|r| stage3_frequency(g, r)),
        "entity_aliases": learning.map(|r| entity_aliases(g, r)),
    })
}

/// 全体の文書。`pooled` は、流したすべての筋書きの学習を入れた構成と切った構成の最後の 10 日の問いを合わせた組
/// (09 §5.4 の「判定に使う筋書き」の判定は、`ja-gate`・`en-gate` を合わせて 1 回の対の検定で行う)。
pub fn document(scenarios: &[Value], pooled: &[Pair], live: bool) -> Value {
    let ids: Vec<&Value> = scenarios.iter().map(|s| &s["scenario"]).collect();
    json!({
        "id": "EVAL-longitudinal",
        "version": env!("CARGO_PKG_VERSION"),
        "spec": "09 §5.4, 13 §11.1",
        "b2": if live { "live" } else { "toy" },
        "chat": "toy (fixed reply; the watch does not judge by the TTFT)",
        "reranker": "toy (shared terms x 2 - 3; kanji as runs of two characters; threshold 3, band_low -1)",
        "test": "McNemar exact (binomial) on per-question pairs",
        "pooled": (!pooled.is_empty()).then(|| json!({
            "scenarios": ids,
            "comparison": compare(ConfigKind::Learning, ConfigKind::Off, pooled),
        })),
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

/// 2 つの構成の、同じ問い 1 つの結果の組 (a, b)。
#[derive(Debug, Clone, Copy)]
pub struct Pair {
    pub correct: (bool, bool),
    pub false_attach: (bool, bool),
}

/// 構成 `a` と `b` の最後の日の問いを、問いごとに組にする。どちらかを流さなかったときは `None`。
pub fn paired(
    g: &Generated,
    runs: &[RunResult],
    a: ConfigKind,
    b: ConfigKind,
) -> Option<Vec<Pair>> {
    let from_day = g.days.saturating_sub(g.last_days);
    let x = runs.iter().find(|r| r.config == a)?;
    let y = runs.iter().find(|r| r.config == b)?;
    let ys: HashMap<&str, &QuestionResult> = y
        .questions
        .iter()
        .filter(|q| q.day >= from_day)
        .map(|q| (q.key.as_str(), q))
        .collect();
    Some(
        x.questions
            .iter()
            .filter(|q| q.day >= from_day)
            .filter_map(|q| {
                let o = ys.get(q.key.as_str())?;
                Some(Pair {
                    correct: (q.correct, o.correct),
                    false_attach: (q.false_attach, o.false_attach),
                })
            })
            .collect(),
    )
}

/// 組にした問いの対の検定 (09 §5.2)。
fn compare(a: ConfigKind, b: ConfigKind, pairs: &[Pair]) -> Value {
    let count = |f: fn(&Pair) -> bool| {
        u32::try_from(pairs.iter().filter(|p| f(p)).count()).unwrap_or(u32::MAX)
    };
    let n = u32::try_from(pairs.len()).unwrap_or(u32::MAX);
    let only_a = count(|p| p.correct.0 && !p.correct.1);
    let only_b = count(|p| !p.correct.0 && p.correct.1);
    let fa_only_a = count(|p| p.false_attach.0 && !p.false_attach.1);
    let fa_only_b = count(|p| !p.false_attach.0 && p.false_attach.1);
    json!({
        "a": a.name(),
        "b": b.name(),
        "questions": n,
        "correct_a": count(|p| p.correct.0),
        "correct_b": count(|p| p.correct.1),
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

/// 悪化を注入した日に、自動の巻き戻しが働いたか (09 §5.4 の「自動の巻き戻し」、09 §5.5 の (9) の記録)。
///
/// 働いたとするのは、悪化の初日より前に承認され、悪化の日 (の初め) に見張りの途中だった段 1 の採用が、その悪化の日
/// 以後に自動で理由 `irrelevant` で戻されたときだけ。そういう採用が無ければ確かめられない (`null`)。
fn rollback(g: &Generated, r: &RunResult) -> Value {
    let days = &g.truth.degrade_days;
    let ledger = Ledger::new(r.adoptions.clone());
    let day_start = |d: u32| Timestamp::from_millis(g.start_ms + i64::from(d) * DAY_MS_I64);
    let hits = |x: &evorag_learn::ledger::Rollback<'_>, id: Id| {
        x.target == Some(id) || x.also.contains(&id)
    };
    let auto: Vec<Value> = ledger
        .rollbacks()
        .iter()
        .filter(|x| x.auto)
        .map(|x| {
            json!({
                "id": x.id.to_string(), "day": day_of(g, x.id), "stage": x.stage.name(),
                "target": x.target.map(|t| t.to_string()),
                "reason": x.reason.map(|c| c.code.as_str()),
            })
        })
        .collect();
    let first = days.first().map(|d| day_start(*d));
    // 悪化の初日より前に承認した段 1 の採用と、見張りの途中だった最初の悪化の日。
    let watched: Vec<(Id, u32)> = ledger
        .adoptions()
        .iter()
        .filter(|a| {
            a.stage.name() == evorag_learn::STAGE_RECALL
                && first.is_some_and(|f| a.id.timestamp() < f)
        })
        .filter_map(|a| {
            let d = days
                .iter()
                .copied()
                .find(|d| watching(&ledger, a.id, day_start(*d), &r.fires))?;
            Some((a.id, d))
        })
        .collect();
    let worked = watched.iter().any(|(id, d)| {
        ledger.rollbacks().iter().any(|x| {
            x.auto
                && hits(x, *id)
                && x.id.timestamp() >= day_start(*d)
                && x.reason.is_some_and(|c| c.code == watch::REASON_IRRELEVANT)
        })
    });
    json!({
        "degrade_days": days,
        "watched_on_degrade": watched.iter().map(|(id, d)| json!({
            "adoption": id.to_string(), "adopted_day": day_of(g, *id), "degrade_day": d,
        })).collect::<Vec<_>>(),
        "auto_rollbacks": auto,
        "ttft": "recorded only (the toy reply time is wall-clock)",
        // 見張りの途中の段 1 の採用が無いまま悪化の日を迎えたときは、確かめられない (null)。
        "worked": if watched.is_empty() { Value::Null } else { Value::Bool(worked) },
    })
}

/// 採用 `adoption` が、時刻 `at` に見張りの途中だったか (13 §5.5: 採用か、その前に通った確かめ直しから、Fire した
/// 応答 300 件か 28 日の早い方。`at` より前に戻していない)。
fn watching(ledger: &Ledger, adoption: Id, at: Timestamp, fires: &[Timestamp]) -> bool {
    let rolled = ledger.rollbacks().iter().any(|x| {
        (x.target == Some(adoption) || x.also.contains(&adoption)) && x.id.timestamp() < at
    });
    if rolled {
        return false;
    }
    let start = ledger
        .rechecks_of(adoption)
        .into_iter()
        .filter(|(id, b)| {
            id.timestamp() < at && b.eval.as_ref().and_then(|e| e.passed) == Some(true)
        })
        .map(|(id, _)| id)
        .next_back()
        .map_or(adoption, |id| id.max(adoption))
        .timestamp();
    let n = fires.iter().filter(|t| **t >= start && **t < at).count();
    !watch::progress(start, at, n).done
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
    let after_adoption = r.adoptions.iter().any(|(_, a)| {
        a.action == ACTION_ADOPT
            && (a.stage == evorag_learn::STAGE_DICTIONARY
                || a.stage == evorag_learn::STAGE_ENTITY_ALIAS)
    });
    json!({
        "config": r.config.name(),
        "after_adoption": after_adoption,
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
