"""S-18 の 1 の付け足し: 別名の鍵の当たり方のしきい値 (04 §5.9 の「今の問いにある鍵の割合 0.6 以上で 2 個以上」)。

LLM を使わない。04 §5.9 の「足す語の取り方」を、05 §2.1 の単位 (units.py) で写し、
意図ごとに (きっかけの問い, 目当ての往復の本文) から別名の語を取り、後の問い (同じ意図の言い直し = 当たるべき、
ほかの意図の問いと、語を共有する紛らわしい問い = 当たるべきでない) に当てて、しきい値ごとの適合率と再現率を出す。
同梱のありふれた語の一覧 (`rules/ja.toml` の `[alias]`) はまだ無い (M6.6) ので、ここでは小さな仮の一覧を使う。

使い方: python alias_sweep.py OUT.json
"""

import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from units import content_list, content_set  # noqa: E402

# 仮のありふれた語と追い質問の指示語 (内容の単位の形で)。
COMMON_TEXT = "何 いつ どこ 誰 前 以前 話 教 言 今 今日 最近 それ あれ さっき 私 自分 件 方 時 感じ ください 覚 確認 聞"
COMMON = content_set(COMMON_TEXT)

# (目当ての往復の本文, きっかけの問い, [同じ意図の後の問い], [語を共有する別の意図の問い])
INTENTS = [
    ("うちの猫のモカを来週の火曜日に動物病院へ連れて行きます。年に一度の健康診断です。",
     "うちの子の年1回のチェックっていつだっけ",
     ["うちの子の年1回のチェックっていつ？", "年1回のチェックの日を教えて", "うちの子の検診はいつだっけ"],
     ["うちの子のごはんの量は？", "年1回の更新はいつだっけ"]),
    ("12月14日のTOEICを申し込みました。目標は800点です。前回は685点でした。",
     "英語の試験の本番の日付は",
     ["英語の試験の本番の日付", "英語の試験の本番はいつ", "英語のテストはいつ受けるんだっけ"],
     ["英語の勉強のコツは？", "試験の結果の見方は"]),
    ("家賃の予算は管理費込みで月9万円までにしたいです。間取りは1LDKが希望です。",
     "新しい部屋の毎月の上限の金額",
     ["新しい部屋の毎月の上限の金額は？", "部屋の毎月の上限っていくら", "次の住まいの予算は"],
     ["毎月の電気代の平均", "新しい部屋の家具"]),
    ("11月23日の多摩川の10kmのレースに出ることにしました。目標タイムは55分です。",
     "大会でのゴールの狙いの時間",
     ["大会でのゴールの狙いの時間は", "ゴールの狙いの時間って何分", "大会の目標は"],
     ["大会の会場への行き方", "ゴールの後のストレッチ"]),
    ("山小屋は赤岳天望荘を予約しました。森さんも一緒です。",
     "連休に泊まる宿の名前",
     ["連休に泊まる宿の名前は", "連休の宿はどこ", "山で泊まるところの名前"],
     ["連休の天気", "宿の名前の由来"]),
    ("商品マスタの試験移行をしたら、文字化けが300件ほど出ました。古いシステムが Shift_JIS だったのが原因です。",
     "化けた文字の理由",
     ["化けた文字の理由は何", "文字が化けた理由", "変な文字になった原因"],
     ["文字の大きさを変える方法", "理由の書き方"]),
    ("週末にカレーを作りました。隠し味にりんごとはちみつを入れるのが私の作り方です。",
     "うちの定番の煮込み料理のこっそり足すもの",
     ["定番の煮込み料理にこっそり足すもの", "煮込み料理のこっそり足すものって", "カレーの秘密の材料"],
     ["定番の朝ごはん", "煮込み料理の時間"]),
    ("先生はフィリピンのマリア先生で、発音をよく直してくれます。",
     "ネットのレッスンの講師の名前",
     ["ネットのレッスンの講師の名前は", "レッスンの講師って誰", "英会話の先生は誰"],
     ["ネットの回線の速さ", "講師の資格"]),
    ("16インチのノートPCを買いました。結局セールで13万9千円になりました。",
     "新しいパソコンの支払った金額",
     ["新しいパソコンの支払った金額は", "パソコンに支払った金額", "PCはいくらだった"],
     ["新しいパソコンの設定", "支払いの方法"]),
    ("近所の整骨院に行ったら、2週間は走らずにストレッチをするように言われました。",
     "ひざで通ったところの先生の指示",
     ["ひざで通ったところの先生の指示は", "ひざの先生の指示", "整骨院で言われたこと"],
     ["ひざの筋トレ", "先生の指示に従う方法"]),
    ("1回に流す件数を10万件から2万件に減らしたら、最後まで流れました。",
     "夜の一括処理で分けた単位の数",
     ["夜の一括処理で分けた単位の数", "一括処理で分けた数は", "移行の分割の件数"],
     ["夜の散歩の時間", "単位の換算"]),
    ("机は幅120センチのものを買う予定です。",
     "引っ越し先の作業台の横の長さ",
     ["引っ越し先の作業台の横の長さ", "作業台の横の長さは", "新居の机の幅"],
     ["引っ越し先の駅", "作業台の高さの選び方"]),
]


def alias_terms(trigger, target):
    tgt = content_set(target)
    terms = [t for t in content_list(trigger) if t not in COMMON and t not in tgt]
    return terms[:16]


def ratio(terms, query):
    q = content_set(query)
    hit = sum(1 for t in terms if t in q)
    return hit / len(terms), hit


def main(out):
    aliases = []
    for target, trig, pos, conf in INTENTS:
        aliases.append(alias_terms(trig, target))
    print("別名の語の数:", [len(a) for a in aliases])
    pairs = []  # (ratio, hits, should_match, kind)
    for i, terms in enumerate(aliases):
        if len(terms) < 2:
            continue
        for j, (_t, _tr, pos, conf) in enumerate(INTENTS):
            for k, q in enumerate(pos):
                r, h = ratio(terms, q)
                kind = ("same-wording" if k < 2 else "reworded") if i == j else "other-intent"
                pairs.append((r, h, i == j, kind))
            for q in conf:
                r, h = ratio(terms, q)
                pairs.append((r, h, False, "confuser" if i == j else "other-intent"))
    res = {"aliases": [len(a) for a in aliases], "sweep": []}
    print("しきい値  当たり  正しい  適合率  再現率(同じ語)  再現率(言い換え)  紛らわしい問いに当たった")
    for th in (0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0):
        hits = [p for p in pairs if p[0] >= th and p[1] >= 2]
        tp = sum(1 for p in hits if p[2])
        same = [p for p in pairs if p[3] == "same-wording"]
        rew = [p for p in pairs if p[3] == "reworded"]
        conf = [p for p in pairs if p[3] == "confuser"]
        r_same = sum(1 for p in same if p[0] >= th and p[1] >= 2) / len(same)
        r_rew = sum(1 for p in rew if p[0] >= th and p[1] >= 2) / len(rew)
        c_hit = sum(1 for p in conf if p[0] >= th and p[1] >= 2)
        prec = tp / len(hits) if hits else 1.0
        res["sweep"].append({"threshold": th, "matched": len(hits), "true": tp, "precision": round(prec, 3),
                             "recall_same_wording": round(r_same, 3), "recall_reworded": round(r_rew, 3),
                             "confusers_matched": c_hit, "confusers": len(conf)})
        print(f"{th:>6.1f}  {len(hits):>5}  {tp:>5}  {prec:6.3f}  {r_same:12.3f}  {r_rew:14.3f}  {c_hit}/{len(conf)}")
    # 紛らわしい問いの比の分布。
    res["confuser_ratios"] = sorted(round(p[0], 3) for p in pairs if p[3] == "confuser")
    res["same_ratios"] = sorted(round(p[0], 3) for p in pairs if p[3] == "same-wording")
    res["reworded_ratios"] = sorted(round(p[0], 3) for p in pairs if p[3] == "reworded")
    print("紛らわしい問いの比:", res["confuser_ratios"])
    print("同じ語の言い直しの比:", res["same_ratios"])
    print("言い換えの比:", res["reworded_ratios"])
    with open(out, "w", encoding="utf-8", newline="") as f:
        json.dump(res, f, ensure_ascii=False, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main(sys.argv[1])
