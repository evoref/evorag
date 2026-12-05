"""S-18 の 5: 既定の切り替えの提案 (13 §14.1、v0.7 の条件付きの機能) が意図と合う率の見積もり。

機能はまだ無い (v0.7 の M7.0 で書く)。ここでは 13 §14.1 の形 (`/bad` の理由の語の型で決定論に判定し、同じ向きの
信号が 3 件以上たまったときだけ提案する) を、仮の語の型で作り、合成の筋書きで当てる。
筋書きは、利用者の意図 (切り替えたい既定、または意図なし) と、`/bad` の理由・`/retry` の並び。理由の文は
語の型と別に書いた (型に合わせて書いていない言い回しを含む)。

使い方: python default_switch.py OUT.json
"""

import json
import random
import sys
import unicodedata

# 仮の語の型 (向き → 語)。NFKC と小文字にして部分一致で見る。打ち消し (「短すぎ」は長くしたい) を先に見る。
RULES = [
    ("length:long", ["短すぎ", "短い", "もっと詳しく", "詳しく", "説明が足りない", "物足りない", "too short", "more detail"]),
    ("length:short", ["長すぎ", "長い", "短く", "簡潔", "要点だけ", "冗長", "くどい", "too long", "shorter", "verbose"]),
    ("format:plain", ["箇条書きをやめ", "箇条書きはいらない", "見出しはいらない", "文章で", "表はいらない", "no bullet"]),
    ("format:structured", ["箇条書きで", "見出しを付け", "整理して", "読みにくい", "表にして", "bullet"]),
    ("language:ja", ["日本語で", "英語で返さないで", "英語はやめ", "in japanese"]),
    ("language:en", ["英語で", "in english"]),
]


def direction(reason):
    t = unicodedata.normalize("NFKC", reason).lower()
    for d, words in RULES:
        if any(w in t for w in words):
            # 「英語で返さないで」は language:ja を先に当てる。
            return d
    return None


# 意図ごとの、理由の言い回し (型と別に書いた)。
PHRASES = {
    "length:short": ["長すぎる", "長い。要点だけでいい", "もう少し短くまとめて", "だらだらしてる", "読むのが大変",
                     "結論だけ教えて", "くどい", "長文はいらない", "一言で", "冗長"],
    "length:long": ["短すぎる", "説明が足りない", "もっと詳しく", "理由も知りたい", "あっさりしすぎ",
                    "物足りない", "例もほしい", "雑"],
    "format:plain": ["箇条書きはいらない", "普通の文章で書いて", "見出しが多すぎ", "箇条書きをやめて", "表はいらない",
                     "メモみたいで読みにくい"],
    "format:structured": ["箇条書きで整理して", "読みにくい", "見出しを付けて", "表にして", "ごちゃごちゃしてる",
                          "ポイントを分けて"],
    "language:ja": ["日本語で", "英語で返さないで", "日本語でお願い", "英語はやめて"],
    "language:en": ["英語で答えて", "in English please", "英語の練習なので英語で"],
}
NOISE = ["間違ってる", "古い情報", "質問と違う", "計算が違う", "その店はもう無い", "名前が違う", "", "", ""]


def run(trials, seed):
    rng = random.Random(seed)
    intents = list(PHRASES) + [None] * 3
    suggested = matched = missed = intended = 0
    false_on_none = none_runs = 0
    for _ in range(trials):
        intent = rng.choice(intents)
        counts = {}
        suggestion = None
        # 1 つの筋書きは、30 日ぶんの /bad (1 日 0〜1 件) と /retry。
        for _day in range(30):
            if rng.random() < 0.35:
                if intent and rng.random() < 0.5:
                    reason = rng.choice(PHRASES[intent])
                else:
                    reason = rng.choice(NOISE)
                d = direction(reason)
                if d:
                    counts[d] = counts.get(d, 0) + 1
                    if counts[d] >= 3 and suggestion is None:
                        suggestion = d
        if intent:
            intended += 1
        else:
            none_runs += 1
        if suggestion:
            suggested += 1
            if suggestion == intent:
                matched += 1
            if intent is None:
                false_on_none += 1
        elif intent:
            missed += 1
    return {
        "trials": trials,
        "suggested": suggested,
        "match_rate": round(matched / suggested, 3) if suggested else None,
        "missed_rate": round(missed / intended, 3) if intended else None,
        "false_on_no_intent": round(false_on_none / none_runs, 3) if none_runs else None,
    }


def main(out):
    per_phrase = {}
    for intent, phrases in PHRASES.items():
        got = [direction(p) for p in phrases]
        per_phrase[intent] = {"n": len(phrases), "right": sum(1 for g in got if g == intent),
                              "wrong": sum(1 for g in got if g and g != intent),
                              "none": sum(1 for g in got if g is None)}
    noise = [direction(p) for p in NOISE if p]
    res = {"per_phrase": per_phrase, "noise_hits": sum(1 for n in noise if n), "noise": len(noise),
           "simulation": run(5000, 5)}
    print(json.dumps(res, ensure_ascii=False, indent=1))
    with open(out, "w", encoding="utf-8", newline="") as f:
        json.dump(res, f, ensure_ascii=False, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main(sys.argv[1])
