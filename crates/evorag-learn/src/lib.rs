//! 学習の輪の LLM と I/O を持たない純粋な部分 (ADR-0021、13。02 §4.1)。
//!
//! - [`cases`]: 想起への操作と応答の観測値から、学習の事例 (`case`) を決定論で導く (13 §3.3)。
//! - [`slices`]: 事例を材料と保留の切片に分ける (13 §4.2)。
//! - [`recall`]: 段 1 (往復のしきい値と 2 件目の下限、13 §7.1) の反実仮想の評価・候補の作り方・採否 (13 §4.3)。
//! - [`stats`]: 対の検定と誤った採用の率 (13 §4.3・§5.1。二項分布を厳密に数える)。
//! - [`ledger`]: 採用の記録 (`adoption`) を ID の順に当て、承認待ち・使っている採用・巻き戻し・評価の回数・切片を
//!   使った回数を決める (13 §5.2・§5.4・§6.2)。
//! - [`watch`]: 採用の後の見張りと自動の巻き戻しの判定 (13 §5.5)。
//! - [`dictionary`]: 段 3 の辞書の写しの候補を、単位の区切りの数から決定論で作る (13 §7.3)。
//! - [`variant`]: 段 2 の採点と採否 (13 §4.4・§7.2)。変種を流す口 ([`variant::VariantRunner`]) を持つ。
//! - [`purge`]: 段 3 の候補への忘れる・削除の波及 (13 §12)。
//!
//! 種類の型と置き場所の形は `evorag-memory` (04 §5.10)、呼び出しと裏の段取りと書き込みは `evorag-core`。

pub mod cases;
pub mod dictionary;
pub mod ledger;
pub mod purge;
pub mod recall;
pub mod slices;
pub mod stats;
pub mod table;
pub mod variant;
pub mod watch;

/// 段の名前 (`case`・`learned`・`adoption` の `stage`、04 §5.10。足すだけの文字列)。段 1: 想起の数値。
pub const STAGE_RECALL: &str = "recall";
/// 段 2: 表に無いモデルの B2 の変種 (M6.8 の後半)。
pub const STAGE_VARIANT: &str = "variant";
/// 段 3: 辞書の写し (M6.8 の後半)。
pub const STAGE_DICTIONARY: &str = "dictionary";
/// 段 3: entity の別名 (04 §5.10、M6.8 の後半)。
pub const STAGE_ENTITY_ALIAS: &str = "entity_alias";
/// 段 3: 問いの分析の語 (M6.8 の後半)。
pub const STAGE_QUERY_WORDS: &str = "analysis";

/// 事例の作り方の版 (`case` の `rules`)。導き方を変えたら上げる。
pub const CASE_RULES: u32 = 1;
/// 候補の作り方と評価の版 (`learned` の `rules`、`adoption` の `versions` の `learn`)。
pub const LEARN_RULES: u32 = 1;

// ---- S-18 で決めた数値 (13 §11.2、2026-12-06) と、暫定のまま残した数値 ----

/// 切片の最小の件数 (13 §4.2。S-18 で 20 から 30 に上げた)。
pub const MIN_SLICE: usize = 30;
/// 1 つの切片を採否の判定に使える回数 (13 §4.2)。
pub const SLICE_USES: u32 = 2;
/// 改善の片側の p の上限 (13 §4.3 の 1)。
pub const ALPHA: f64 = 0.05;
/// 改善の最小の差 (13 §4.3 の 1。S-18 で 3 から 5 にした)。
pub const MIN_DELTA: i64 = 5;
/// 添えるトークン数の平均の増えの上限 (13 §4.3 の 3)。
pub const MAX_TOKEN_GROWTH: f64 = 0.10;
/// 誤った採用の率の上限 (13 §5.1)。
pub const MAX_FALSE_RATE: f64 = 0.05;
/// 1 日 (直前の 24 時間) に評価する候補の数の上限 (全段で合わせて、13 §5.2)。
pub const DAILY_EVALUATIONS: usize = 3;
/// 段 1 の 1 回の変化の幅 (較正のしきい値と帯の下限の差の倍数、13 §5.3。暫定、縦断の台で決める)。
pub const STEP_WIDTH: f64 = 0.25;
/// 段 1 の較正の値からの累積の幅 (同じ倍数、13 §5.3。暫定。05 §3.10 の読むときの守りと同じ)。
pub const TOTAL_WIDTH: f64 = 0.5;
/// 段 1 の材料の最小の件数: 「無関係」の対 (13 §7.1)。
pub const MIN_NEGATIVE: usize = 20;
/// 段 1 の材料の最小の件数: 正の対 (13 §7.1)。
pub const MIN_POSITIVE: usize = 10;
/// 見張りの期間: Fire した応答の数 (13 §5.5。S-18 で 100 ターンから延ばした)。
pub const WATCH_FIRES: usize = 300;
/// 見張りの期間: 日数 (13 §5.5。S-18 で 14 日から延ばした)。
pub const WATCH_DAYS: i64 = 28;
/// 見張りの悪化の線: TTFT の中央値と添えたトークン数の平均の増え (13 §5.5)。
pub const WATCH_GROWTH: f64 = 0.20;

/// 1 日のミリ秒。
pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// 段 (上流・下流の関係と、巻き戻しの範囲、13 §5.4)。知らない名前は [`Stage::Other`]。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    Recall,
    Variant,
    Dictionary,
    EntityAlias,
    QueryWords,
    Other(String),
}

impl Stage {
    /// 名前から。
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s {
            STAGE_RECALL => Self::Recall,
            STAGE_VARIANT => Self::Variant,
            STAGE_DICTIONARY => Self::Dictionary,
            STAGE_ENTITY_ALIAS => Self::EntityAlias,
            STAGE_QUERY_WORDS => Self::QueryWords,
            other => Self::Other(other.to_owned()),
        }
    }

    /// 名前。
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Recall => STAGE_RECALL,
            Self::Variant => STAGE_VARIANT,
            Self::Dictionary => STAGE_DICTIONARY,
            Self::EntityAlias => STAGE_ENTITY_ALIAS,
            Self::QueryWords => STAGE_QUERY_WORDS,
            Self::Other(s) => s,
        }
    }

    /// 単位と想起の候補を変える上流の段か (段 2 と段 3 の辞書の写し・entity の別名、13 §5.4 の作りの細目)。段 1・問いの
    /// 分析の語と知らない段は下流として扱う (知らない段を上流とみなすと、その巻き戻しで段 1 まで戻すことになるため。
    /// 下流とみなせば、上流の巻き戻しで一緒に戻る側に倒れる)。
    #[must_use]
    pub fn is_upstream(&self) -> bool {
        matches!(self, Self::Variant | Self::Dictionary | Self::EntityAlias)
    }

    /// `self` を巻き戻すとき、後に採った `other` も一緒に戻すか (13 §5.4 の「上流を巻き戻すときは、その後に採用した
    /// 下流も一緒に巻き戻す」)。
    #[must_use]
    pub fn drags(&self, other: &Self) -> bool {
        self.is_upstream() && !other.is_upstream()
    }
}

/// 段 1 の効く範囲 (`scope`、04 §5.10、13 §8.1): リランカーの model_key と対象の種類 (`conversation`)。
#[must_use]
pub fn recall_scope(reranker_key: &str) -> String {
    format!(
        "rerank:{reranker_key}:{}",
        evorag_memory::TARGET_CONVERSATION
    )
}

/// 段 1 の範囲からリランカーの model_key を取り出す ([`recall_scope`] の逆)。
#[must_use]
pub fn reranker_of_scope(scope: &str) -> Option<&str> {
    scope
        .strip_prefix("rerank:")?
        .strip_suffix(evorag_memory::TARGET_CONVERSATION)?
        .strip_suffix(':')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_round_trip_and_order_the_rollback() {
        for s in [
            STAGE_RECALL,
            STAGE_VARIANT,
            STAGE_DICTIONARY,
            STAGE_ENTITY_ALIAS,
            STAGE_QUERY_WORDS,
            "future",
        ] {
            assert_eq!(Stage::parse(s).name(), s);
        }
        assert!(Stage::Dictionary.drags(&Stage::Recall));
        assert!(Stage::Variant.drags(&Stage::Other("future".into())));
        assert!(!Stage::Recall.drags(&Stage::Dictionary));
        assert!(!Stage::Dictionary.drags(&Stage::Variant));
    }

    #[test]
    fn the_recall_scope_names_the_reranker() {
        let s = recall_scope("abc");
        assert_eq!(s, "rerank:abc:conversation");
        assert_eq!(reranker_of_scope(&s), Some("abc"));
        assert_eq!(reranker_of_scope("root"), None);
    }
}
