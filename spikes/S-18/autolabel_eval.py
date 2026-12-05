"""S-18 の 1 の集計: autolabel.py の結果から、自動のラベルの定義ごとに正解との一致を数える。

使い方: python autolabel_eval.py OUT.json RESULT.json...
"""

import json
import math
import sys


def metrics(pairs):
    tp = sum(1 for p, g in pairs if p and g)
    fp = sum(1 for p, g in pairs if p and not g)
    fn = sum(1 for p, g in pairs if not p and g)
    tn = sum(1 for p, g in pairs if not p and not g)
    n = len(pairs)
    return {"n": n, "agree": round((tp + tn) / n, 3) if n else None,
            "precision": round(tp / (tp + fp), 3) if tp + fp else None,
            "recall": round(tp / (tp + fn), 3) if tp + fn else None,
            "fp": fp, "fn": fn,
            "kappa": kappa(tp, fp, fn, tn)}


def kappa(tp, fp, fn, tn):
    n = tp + fp + fn + tn
    if not n:
        return None
    po = (tp + tn) / n
    pe = ((tp + fp) * (tp + fn) + (fn + tn) * (fp + tn)) / n / n
    return round((po - pe) / (1 - pe), 3) if pe < 1 else None


def rules():
    out = {}
    for th in (0.1, 0.2, 0.3, 0.4):
        out[f"used>={th}"] = lambda r, k, th=th: r["used"][k] >= th
    out["cited"] = lambda r, k: (k + 1) in r["cited"]
    for th in (0.05, 0.1, 0.2):
        out[f"cited&used>={th}"] = lambda r, k, th=th: (k + 1) in r["cited"] and r["used"][k] >= th
    out["cited|used>=0.3"] = lambda r, k: (k + 1) in r["cited"] or r["used"][k] >= 0.3
    for c in (2, 3, 4):
        out[f"overlap>={c}"] = lambda r, k, c=c: r["overlap"][k] >= c
    out["cited&log(1+overlap)>=1.1"] = lambda r, k: (k + 1) in r["cited"] and math.log1p(r["overlap"][k]) >= 1.1
    return out


def main(out, paths):
    res = {}
    for p in paths:
        with open(p, encoding="utf-8") as f:
            d = json.load(f)
        rows = d["rows"]
        model = d["model"]
        m = {"questions": len(rows),
             "correct_AB": sum(1 for r in rows if r["correct"]) ,
             "AB": sum(1 for r in rows if r["kind"] in "AB"),
             "cited_any_on_CDE": sum(1 for r in rows if r["kind"] in "CDE" and r["cited"]),
             "CDE": sum(1 for r in rows if r["kind"] in "CDE"),
             "mean_seconds": round(sum(r["seconds"] for r in rows) / len(rows), 2),
             "rules": {}}
        pps = [r["prompt_per_second"] for r in rows if r.get("prompt_per_second")]
        m["prompt_per_second_median"] = round(sorted(pps)[len(pps) // 2], 1) if pps else None
        for name, f in rules().items():
            pairs, neg_d = [], []
            for r in rows:
                for k, g in enumerate(r["gold"]):
                    pred = f(r, k)
                    pairs.append((pred, g))
                    if r["kind"] in "CDE":
                        neg_d.append(pred)
            mm = metrics(pairs)
            mm["false_pos_on_CDE"] = round(sum(neg_d) / len(neg_d), 3) if neg_d else None
            m["rules"][name] = mm
        res[model] = m
        print(f"== {model}: 正答 {m['correct_AB']}/{m['AB']}、CDE で引用の番号を出した {m['cited_any_on_CDE']}/{m['CDE']}、"
              f"平均 {m['mean_seconds']}s、プロンプト処理 {m['prompt_per_second_median']} tok/s")
        print("規則                         一致   適合   再現   κ     FP FN  CDEの誤陽性")
        for name, mm in m["rules"].items():
            print(f"{name:<28} {mm['agree']}  {mm['precision']}  {mm['recall']}  {mm['kappa']}  {mm['fp']:>2} {mm['fn']:>2}  {mm['false_pos_on_CDE']}")
    with open(out, "w", encoding="utf-8", newline="") as f:
        json.dump(res, f, ensure_ascii=False, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2:])
