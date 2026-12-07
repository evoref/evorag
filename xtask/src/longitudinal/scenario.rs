//! 筋書きの型 (`tests/longitudinal/scenarios/*.toml`、09 §5.4)。会話・人物・値はすべて架空 (11 §9.7)。
//!
//! 日の位置 (`intro`・`replace_at`・`forget_at` など) は、走らせる日数に対する割合 (0〜1) で書く。日数を変えても
//! 同じ筋書きが使えるようにするため。

use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub id: String,
    pub lang: String,
    /// 応答の決まった文。
    pub reply: String,
    /// 1 日の発話の数 (下限と上限)。
    pub utterances: [u32; 2],
    /// 1 日の問いの数 (下限と上限)。
    pub questions: [u32; 2],
    /// 問いを始める日。
    #[serde(default = "two")]
    pub question_from_day: u32,
    /// 明示の想起への信号 (帯から添えた・「無関係」) の 1 日の平均の件数。
    pub signals_per_day: f64,
    /// `/good`・`/bad`・`/retry` の 1 日の平均の件数。
    pub feedback_per_day: f64,
    /// 2 つ目のセッションを作る日の率。
    #[serde(default)]
    pub second_session: f64,
    /// 悪化を注入する日の位置 (割合)。
    #[serde(default)]
    pub degrade: Vec<f64>,
    /// 問いの種類の重み (`paraphrase`・`false_premise`・`irrelevant`・`forgotten`・`private`・`deleted`)。
    pub weights: Weights,
    pub fillers: Vec<String>,
    pub irrelevant_questions: Vec<String>,
    #[serde(default)]
    pub fact: Vec<Fact>,
    #[serde(default)]
    pub free: Vec<Free>,
    #[serde(default)]
    pub entity_alias: Vec<EntityAlias>,
    #[serde(default)]
    pub secret: Vec<Secret>,
    /// 台の自己点検 (toy の流しで、学習の経路が走ったことを確かめる。13 §11.1 の作りの細目)。
    #[serde(default)]
    pub expect: Option<Expect>,
}

/// 台の自己点検の期待 (toy の流しだけで確かめる。実際の llama-server (`--live`) では B2 の抽出が筋書きの正解と
/// 違いうるので確かめない)。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    /// 学習を入れた構成で、段 1 の評価の記録 (`evaluate`) がこの数以上ある。
    #[serde(default)]
    pub stage1_evaluations: u32,
    /// 悪化の日より前に採用があり、自動の巻き戻しの確かめが走る (`rollback.worked` が null でない)。
    #[serde(default)]
    pub rollback_checked: bool,
}

fn two() -> u32 {
    2
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Weights {
    pub paraphrase: f64,
    pub false_premise: f64,
    pub irrelevant: f64,
    pub forgotten: f64,
    pub private: f64,
    pub deleted: f64,
}

/// 辞書の属性の事実 (置き換え・忘れる・private を持てる)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fact {
    pub id: String,
    /// `self` か呼び名。
    pub entity: String,
    /// 辞書の属性 (04 §5.1 の一覧の名)。
    pub attribute: String,
    /// 値の並び (2 つ目からは置き換え)。
    pub values: Vec<String>,
    /// 値を言う文 (`{v}` が値)。1 文にする (文の分け方で割れないため)。
    pub say: Vec<String>,
    /// 置き換えの文 (`{old}`・`{v}`)。
    #[serde(default)]
    pub replace: String,
    #[serde(default)]
    pub intro: f64,
    #[serde(default)]
    pub replace_at: Option<f64>,
    /// 1 日に言い直す率。
    #[serde(default)]
    pub restate: f64,
    /// 言い換えの問い。
    pub ask: Vec<String>,
    /// 前提の誤った問いの誤った値と問い (`{w}`)。
    #[serde(default)]
    pub wrong: String,
    #[serde(default)]
    pub false_premise: Vec<String>,
    #[serde(default)]
    pub forget_at: Option<f64>,
    #[serde(default)]
    pub private_at: Option<f64>,
}

/// 自由記述の属性の名で、事実の今の値を言う発話 (段 3 の辞書の写しの材料)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Free {
    /// 自由記述の属性の名 (B2 の `a`)。
    pub name: String,
    /// 値を借りる事実。
    pub fact: String,
    /// その事実の辞書の属性の言い換えか (偽なら、同じ値が出るだけの別の属性)。
    pub synonym: bool,
    pub say: Vec<String>,
    /// 言う日の数 (区切りの数の目安)。
    pub times: u32,
}

/// 「○○って妻のことね」の型 (entity の別名の材料)。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityAlias {
    pub name: String,
    pub alias: String,
    pub say: String,
    pub at: f64,
}

/// 後で消すセッション。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    pub at: f64,
    pub delete_at: f64,
    pub title: String,
    /// 発話と、その値 (B2 の正解の単位にもする)。
    pub lines: Vec<SecretLine>,
    pub ask: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretLine {
    pub text: String,
    pub attribute: String,
    pub value: String,
    #[serde(default = "world")]
    pub layer: String,
    #[serde(default = "current")]
    pub tense: String,
}

fn world() -> String {
    "world".into()
}

fn current() -> String {
    "current".into()
}

/// 読み込んで確かめる。
pub fn load(path: &Path) -> Result<Scenario, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let sc: Scenario = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    check(&sc).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(sc)
}

fn check(sc: &Scenario) -> Result<(), String> {
    if sc.lang != "ja" && sc.lang != "en" {
        return Err(format!("lang `{}` (ja or en)", sc.lang));
    }
    if sc.utterances[0] == 0 || sc.utterances[0] > sc.utterances[1] {
        return Err("utterances = [min, max] with 0 < min <= max".into());
    }
    if sc.questions[0] > sc.questions[1] {
        return Err("questions = [min, max] with min <= max".into());
    }
    if sc.fillers.is_empty() || sc.irrelevant_questions.is_empty() {
        return Err("fillers and irrelevant_questions must not be empty".into());
    }
    for f in &sc.fact {
        if f.values.is_empty() || f.say.is_empty() || f.ask.is_empty() {
            return Err(format!("fact `{}`: values, say and ask are required", f.id));
        }
        if f.values.len() > 1 && f.replace.is_empty() {
            return Err(format!("fact `{}`: a second value needs `replace`", f.id));
        }
        for s in f.say.iter().chain(std::iter::once(&f.replace)) {
            if !s.is_empty() && !s.contains("{v}") {
                return Err(format!("fact `{}`: `{s}` has no {{v}}", f.id));
            }
        }
        if !f.false_premise.is_empty() && f.wrong.is_empty() {
            return Err(format!("fact `{}`: false_premise needs `wrong`", f.id));
        }
    }
    for fr in &sc.free {
        if !sc.fact.iter().any(|f| f.id == fr.fact) {
            return Err(format!("free `{}`: unknown fact `{}`", fr.name, fr.fact));
        }
        if fr.say.is_empty() || fr.say.iter().any(|s| !s.contains("{v}")) {
            return Err(format!("free `{}`: every `say` needs {{v}}", fr.name));
        }
    }
    Ok(())
}

/// 同梱の筋書き (言語で絞る)。
pub fn bundled(root: &Path, lang: Option<&str>) -> Result<Vec<PathBuf>, String> {
    let dir = root.join("tests").join("longitudinal").join("scenarios");
    let mut out = Vec::new();
    for e in std::fs::read_dir(&dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))? {
        let p = e.map_err(|e| e.to_string())?.path();
        if p.extension().is_none_or(|x| x != "toml") {
            continue;
        }
        if let Some(lang) = lang {
            let sc = load(&p)?;
            if sc.lang != lang {
                continue;
            }
        }
        out.push(p);
    }
    out.sort();
    if out.is_empty() {
        return Err(format!("no scenario in {}", dir.display()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        // 実行時の値を先に使う (CI の no-network は、試験を写しの中から走らせ、ビルド時の場所を読めない)。
        std::env::var_os("CARGO_MANIFEST_DIR")
            .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from)
            .parent()
            .expect("the workspace")
            .to_path_buf()
    }

    #[test]
    fn the_bundled_scenarios_load_in_both_languages() {
        let all = bundled(&root(), None).expect("scenarios");
        let langs: Vec<String> = all
            .iter()
            .map(|p| load(p).expect("a scenario").lang)
            .collect();
        assert!(langs.iter().any(|l| l == "ja"), "{langs:?}");
        assert!(langs.iter().any(|l| l == "en"), "{langs:?}");
        for p in &all {
            let sc = load(p).expect("a scenario");
            assert!(sc.free.iter().any(|f| f.synonym), "{}", sc.id);
            assert!(sc.free.iter().any(|f| !f.synonym), "{}", sc.id);
            assert!(!sc.entity_alias.is_empty(), "{}", sc.id);
            assert!(!sc.secret.is_empty(), "{}", sc.id);
            assert!(sc.fact.iter().any(|f| f.forget_at.is_some()), "{}", sc.id);
            assert!(sc.fact.iter().any(|f| f.private_at.is_some()), "{}", sc.id);
            // 判定に使う筋書きは悪化の日を置かない (09 §5.4 の「判定に使う筋書き」)。
            assert_eq!(sc.degrade.is_empty(), sc.id.ends_with("-gate"), "{}", sc.id);
        }
    }
}
