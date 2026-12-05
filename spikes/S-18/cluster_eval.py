"""S-18 の 2: 話題の群の質 (群のしきい値を動かす) と見出しの量。

s18_live.rs の書き出し (dump.json) から、04 §5.7 の点 (区切りの鍵の埋め込みと単位の索引の埋め込みを ID の順に
足して長さ 1) と辺 (丸めた余弦 >= しきい値 かつ相互の近い 5 点、または同じ entity) と群 (2 つ以上のセッション) を
写して作り直し、合成の会話の話題の正解 (corpus.py) と比べる。しきい値 0.80 の結果は、製品が書いた群と
突き合わせる (写しの確かめ)。見出しの台帳から、件数・トークン・見出しを数える。

使い方: python cluster_eval.py DUMP.json CORPUS.json OUT.json
"""

import json
import math
import sys
from collections import defaultdict
from itertools import combinations

NEIGH = 5


def load(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def norm(v):
    n = math.sqrt(sum(x * x for x in v))
    return [x / n for x in v] if n else None


def rcos(a, b):
    return round(sum(x * y for x, y in zip(a, b)) * 10000)


def build(points, threshold, use_entities=True):
    """points: [(segment, session, units, entities, vector)] → 群の区切りの集合の並び。"""
    pts = sorted(points, key=lambda p: p[0])
    n = len(pts)
    cos = [[0] * n for _ in range(n)]
    for i in range(n):
        for j in range(i + 1, n):
            c = rcos(pts[i][4], pts[j][4])
            cos[i][j] = cos[j][i] = c
    near = []
    for i in range(n):
        others = sorted((j for j in range(n) if j != i), key=lambda j: (-cos[i][j], j))
        near.append(set(others[:NEIGH]))
    parent = list(range(n))

    def find(x):
        while parent[x] != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x

    for i in range(n):
        for j in range(i + 1, n):
            sim = cos[i][j] >= threshold and j in near[i] and i in near[j]
            shared = use_entities and not sim and bool(pts[i][3] & pts[j][3])
            if sim or shared:
                a, b = find(i), find(j)
                if a != b:
                    parent[max(a, b)] = min(a, b)
    groups = defaultdict(list)
    for i in range(n):
        groups[find(i)].append(i)
    out = []
    for members in groups.values():
        if len({pts[m][1] for m in members}) < 2:
            continue
        out.append(sorted(pts[m][0] for m in members))
    return out, cos, pts


def quality(clusters, seg_topics, all_segs):
    """話題の正解と比べる。区切りの対の適合率・再現率、群ごとの純度、覆う割合、正解の話題の割れ方。"""
    in_cluster = {}
    for k, c in enumerate(clusters):
        for s in c:
            in_cluster[s] = k
    same_pred = same_gold = both = 0
    for a, b in combinations(sorted(all_segs), 2):
        g = bool(seg_topics[a] & seg_topics[b])
        p = a in in_cluster and in_cluster.get(a) == in_cluster.get(b)
        same_gold += g
        same_pred += p
        both += g and p
    purity = []
    for c in clusters:
        counts = defaultdict(int)
        for s in c:
            for t in seg_topics[s]:
                counts[t] += 1
        top = max(counts.values())
        purity.append(top / len(c))
    covered = sum(1 for s in all_segs if s in in_cluster) / len(all_segs)
    # 正解の話題ごとに、いくつの群に割れたか (群に入った区切りだけ)。
    split = {}
    for t in sorted({t for ts in seg_topics.values() for t in ts}):
        ks = {in_cluster[s] for s in all_segs if t in seg_topics[s] and s in in_cluster}
        split[t] = len(ks)
    return {
        "clusters": len(clusters),
        "sizes": sorted((len(c) for c in clusters), reverse=True),
        "pair_precision": round(both / same_pred, 3) if same_pred else None,
        "pair_recall": round(both / same_gold, 3) if same_gold else None,
        "mean_purity": round(sum(purity) / len(purity), 3) if purity else None,
        "covered": round(covered, 3),
        "split": split,
    }


def prepare(d, corpus):
    """書き出しから点 (区切り, セッション, 単位, entity, ベクトル) と区切りの話題の正解を作る。"""
    gold_by_title = {s["title"]: set(s["topics"]) for s in corpus["sessions"]}
    sessions = {r["id"]: r["body"] for r in d["session"]}
    turns = {r["id"]: r["body"] for r in d["turn"]}
    segs = {r["id"]: r["body"] for r in d["segment"]}
    units = {r["id"]: r["body"] for r in d["unit"] if not r["body"].get("private")}
    ledgers = {r["id"]: r["body"] for r in d["proposal"]}
    seg_of_turn = {}
    for sid, b in segs.items():
        for p in b["pairs"]:
            seg_of_turn[p] = sid
    # 発話のターン → 応答のターンも同じ区切りに (根拠が応答のターンのとき)。
    by_session_turns = defaultdict(list)
    for tid, t in turns.items():
        by_session_turns[t["session"]].append((tid, t))
    for sess, lst in by_session_turns.items():
        lst.sort(key=lambda x: x[0])
        cur = None
        for tid, t in lst:
            if tid in seg_of_turn:
                cur = seg_of_turn[tid]
            elif cur is not None:
                seg_of_turn[tid] = cur
    by_seg = defaultdict(set)
    for uid, u in units.items():
        for a in u.get("anchors", []):
            s = seg_of_turn.get(a["turn"])
            if s:
                by_seg[s].add(uid)
    # 埋め込み。
    unit_emb = {}
    key_emb = defaultdict(list)
    seg_ledgers = defaultdict(list)
    for lid, lb in ledgers.items():
        if lb.get("segment") and lb.get("call") != "topic_title":
            seg_ledgers[lb["segment"]].append(lid)
    for e in d["embedding"]:
        if e["vector"] is None:
            continue
        if e["unit"] == "unit_index":
            old = unit_emb.get(e["target"])
            if old is None or old[0] < e["id"]:
                unit_emb[e["target"]] = (e["id"], e["vector"])
        else:
            key_emb[e["target"]].append((e["id"], e["vector"]))
    points = []
    skipped = 0
    for sid, members in by_seg.items():
        parts = []
        lids = sorted(seg_ledgers.get(sid, []))
        if lids:
            parts.extend(key_emb.get(lids[-1], []))
        missing = False
        for u in members:
            if u in unit_emb:
                parts.append(unit_emb[u])
            else:
                missing = True
        if missing or not parts:
            skipped += 1
            continue
        parts.sort(key=lambda x: x[0])
        dim = len(parts[0][1])
        acc = [0.0] * dim
        for _, v in parts:
            for i, x in enumerate(v):
                acc[i] += x
        vec = norm(acc)
        ents = {units[u]["entity"] for u in members if units[u]["entity"] != "self"}
        points.append((sid, segs[sid]["session"], sorted(members), ents, vec))
    seg_topics = {}
    for sid, _sess, _u, _e, _v in points:
        title = sessions[segs[sid]["session"]]["title"]
        seg_topics[sid] = gold_by_title[title]
    return points, seg_topics, skipped, segs, units, sessions, ledgers


def main(dump_path, corpus_path, out_path):
    d = load(dump_path)
    corpus = load(corpus_path)
    points, seg_topics, skipped, segs, units, sessions, ledgers = prepare(d, corpus)
    all_segs = [p[0] for p in points]
    res = {"points": len(points), "skipped": skipped, "segments": len(segs), "units": len(units),
           "sessions": len(sessions)}
    # 製品が書いた群。
    stored = [sorted(r["body"]["segments"]) for r in d["topic"]]
    res["stored"] = quality(stored, seg_topics, all_segs)
    print("製品の群 (0.80):", json.dumps(res["stored"], ensure_ascii=False))
    sweep = []
    for th in (7000, 8000, 8500, 8600, 8700, 8800, 8900, 9000, 9100, 9200, 9300):
        for ent in (True, False):
            cl, cos, pts = build(points, th, ent)
            q = quality(cl, seg_topics, all_segs)
            q.update({"threshold": th / 10000, "entities": ent})
            if th == 8000 and ent:
                q["matches_stored"] = sorted(map(tuple, cl)) == sorted(map(tuple, stored))
            sweep.append(q)
            print(json.dumps(q, ensure_ascii=False))
    res["sweep"] = sweep
    # 余弦の分布 (同じ話題の対と違う話題の対)。
    cl, cos, pts = build(points, 8000)
    same, diff = [], []
    for i, j in combinations(range(len(pts)), 2):
        (same if seg_topics[pts[i][0]] & seg_topics[pts[j][0]] else diff).append(cos[i][j] / 10000)

    def q(xs, p):
        xs = sorted(xs)
        return round(xs[min(len(xs) - 1, int(p * len(xs)))], 3)

    res["cos_same_topic"] = {p: q(same, p) for p in (0.1, 0.25, 0.5, 0.75, 0.9)}
    res["cos_diff_topic"] = {p: q(diff, p) for p in (0.1, 0.25, 0.5, 0.75, 0.9, 0.99)}
    print("同じ話題の対の余弦:", res["cos_same_topic"])
    print("違う話題の対の余弦:", res["cos_diff_topic"])
    # 見出しの台帳。
    titles = []
    for lid, lb in ledgers.items():
        if lb.get("call") != "topic_title":
            continue
        topic_segs = None
        for r in d["topic"]:
            if r["id"] == lb.get("topic"):
                topic_segs = r["body"]["segments"]
        gold = defaultdict(int)
        for s in topic_segs or []:
            for t in seg_topics.get(s, ()):
                gold[t] += 1
        titles.append({
            "status": lb.get("status"),
            "title": (lb.get("output") or {}).get("title"),
            "picks": len((lb.get("output") or {}).get("picks") or []),
            "lines": len((lb.get("inputs") or {}).get("lines") or []),
            "tokens": lb.get("tokens"),
            "invalid": (lb.get("output") or {}).get("invalid"),
            "gold": dict(gold),
        })
    res["titles"] = titles
    for t in titles:
        print("見出し:", json.dumps(t, ensure_ascii=False))
    # B2 の台帳の量 (段 2 の評価の時間の見積もりの材料)。
    b2 = [lb for lb in ledgers.values() if lb.get("call") not in ("topic_title",) and lb.get("segment")]
    res["b2_ledgers"] = len(b2)
    res["b2_tokens"] = [lb.get("tokens") for lb in b2][:3]
    res["timing"] = d.get("timing")
    with open(out_path, "w", encoding="utf-8", newline="") as f:
        json.dump(res, f, ensure_ascii=False, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main(*sys.argv[1:4])
