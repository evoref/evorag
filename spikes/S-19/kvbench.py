#!/usr/bin/env python3
"""S-19: llama-server のスロットの KV の保存と復元の計測 (標準ライブラリだけ)。

使い方 (パスは引数か環境変数で渡す。個人のパスを書かない):

    set LLAMA_SERVER=<llama-server の実行ファイル>
    set S19_WORK=<作業の置き場所 (KV のファイルと結果を置く)>
    python kvbench.py sizes   --model <gguf> --tag qwen3 --ctk f16
    python kvbench.py compat  --model <gguf> --tag qwen3 --other-model <gguf>
    python kvbench.py forget  --model <gguf> --tag qwen3
    python kvbench.py failure --model <gguf> --tag qwen3
    python kvbench.py extra   --model <gguf> --tag qwen3

結果は S19_WORK/results/<命令>-<tag>.jsonl に 1 行ずつ書く。
会話は機械で作った架空の文で、目印の文字列 (MARK_ASCII・MARK_JA) を 1 か所に入れる。
"""
from __future__ import annotations

import argparse
import json
import os
import random
import shutil
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

PORT = int(os.environ.get("S19_PORT", "8095"))
BASE = f"http://127.0.0.1:{PORT}"
MARK_ASCII = "S19-MARKER-QX7"
MARK_JA = "合言葉は柚子胡椒さんかく"
SIZES = [1000, 4000, 16000, 31000]
GEN = 24  # 比べるための生成の長さ (温度 0)


def work() -> Path:
    w = Path(os.environ["S19_WORK"])
    (w / "slots").mkdir(parents=True, exist_ok=True)
    (w / "results").mkdir(parents=True, exist_ok=True)
    (w / "logs").mkdir(parents=True, exist_ok=True)
    return w


# ---------------------------------------------------------------- server

class Server:
    def __init__(self, model: str, extra: list[str], log_name: str, slot_save: bool = True):
        self.args = [os.environ["LLAMA_SERVER"], "-m", model, "--jinja", "--host", "127.0.0.1",
                     "--port", str(PORT), "--min-p", "0"] + extra
        if slot_save:
            self.args += ["--slot-save-path", str(work() / "slots")]
        self.log = work() / "logs" / log_name
        self.proc: subprocess.Popen | None = None

    def __enter__(self) -> "Server":
        env = dict(os.environ)
        self.fh = open(self.log, "w", encoding="utf-8", newline="")
        self.proc = subprocess.Popen(self.args, stdout=self.fh, stderr=subprocess.STDOUT, env=env)
        t0 = time.time()
        while time.time() - t0 < 600:
            if self.proc.poll() is not None:
                raise RuntimeError(f"server exited: {self.proc.returncode} (log {self.log})")
            try:
                st, _ = http("GET", "/health", timeout=2)
                if st == 200:
                    return self
            except Exception:
                pass
            time.sleep(0.5)
        raise RuntimeError("server did not become healthy")

    def kill(self) -> None:
        if self.proc and self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()

    def __exit__(self, *exc) -> None:
        self.kill()
        self.fh.close()


def http(method: str, path: str, body: dict | None = None, timeout: float = 900) -> tuple[int, dict]:
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + path, data=data, method=method,
                                 headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read()
            return r.status, (json.loads(raw) if raw else {})
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            return e.code, json.loads(raw)
        except Exception:
            return e.code, {"raw": raw.decode(errors="replace")}


def chat(messages: list[dict], slot: int = 0, n: int = GEN) -> dict:
    """逐次表示で送り、TTFT・処理したトークン数・生成した文を返す。"""
    body = {"messages": messages, "max_tokens": n, "temperature": 0, "seed": 1, "stream": True,
            "id_slot": slot, "cache_prompt": True,
            "chat_template_kwargs": {"enable_thinking": False}}
    req = urllib.request.Request(BASE + "/v1/chat/completions", data=json.dumps(body).encode(),
                                 method="POST", headers={"Content-Type": "application/json"})
    t0 = time.perf_counter()
    ttft = None
    text, timings = [], {}
    with urllib.request.urlopen(req, timeout=1800) as r:
        for line in r:
            line = line.strip()
            if not line.startswith(b"data:"):
                continue
            payload = line[5:].strip()
            if payload == b"[DONE]":
                break
            ev = json.loads(payload)
            if "timings" in ev:
                timings = ev["timings"]
            for ch in ev.get("choices", []):
                d = ch.get("delta", {})
                piece = (d.get("content") or "") + (d.get("reasoning_content") or "")
                if piece and ttft is None:
                    ttft = time.perf_counter() - t0
                text.append(piece)
    return {"ttft_s": round(ttft or -1, 3), "wall_s": round(time.perf_counter() - t0, 3),
            "prompt_n": timings.get("prompt_n"), "cache_n": timings.get("cache_n"),
            "prompt_ms": timings.get("prompt_ms"), "text": "".join(text)}


def slot_action(action: str, slot: int = 0, filename: str | None = None) -> tuple[int, dict, float]:
    body = {"filename": filename} if filename else {}
    t0 = time.perf_counter()
    st, js = http("POST", f"/slots/{slot}?action={action}", body)
    return st, js, round(time.perf_counter() - t0, 3)


def n_tokens(text: str) -> int:
    st, js = http("POST", "/tokenize", {"content": text})
    return len(js.get("tokens", []))


# ---------------------------------------------------------------- 会話の材料

EN_S = ["the gardener", "my neighbour", "the old library", "a quiet engineer", "the river ferry",
        "our team lead", "the night bus", "a small bakery", "the museum guide", "the hiking club"]
EN_V = ["described", "repaired", "planned", "photographed", "compared", "rescheduled", "painted",
        "measured", "recommended", "cleaned"]
EN_O = ["the wooden bridge", "a spring festival", "the coffee grinder", "three maps of the coast",
        "a broken umbrella", "the winter timetable", "a jar of plum jam", "the radio tower",
        "an unusual bicycle", "the north window"]
JA_S = ["隣の人", "古い図書館", "山の会", "駅前のパン屋", "川の渡し船", "職場の先輩", "夜行バス", "美術館の案内係"]
JA_V = ["直した", "写真に撮った", "比べた", "勧めた", "掃除した", "予定を変えた", "測った", "描いた"]
JA_O = ["木の橋", "春の祭り", "コーヒーの豆挽き", "海岸の地図", "壊れた傘", "冬の時刻表", "梅のジャム", "北の窓"]


def sentence(rng: random.Random) -> str:
    if rng.random() < 0.3:
        return f"{rng.choice(JA_S)}が{rng.choice(JA_O)}を{rng.choice(JA_V)}。"
    return f"Yesterday {rng.choice(EN_S)} {rng.choice(EN_V)} {rng.choice(EN_O)} near {rng.randint(1, 999)} Elm Street."


def conversation(target: int, seed: int = 19) -> list[dict]:
    """およそ target トークンの会話 (system + 往復 + 最後の問い) を作る。"""
    rng = random.Random(seed)
    msgs = [{"role": "system", "content": "You are a helpful assistant. Answer briefly."}]
    total = 20
    i = 0
    while total < target - 120:
        role = "user" if i % 2 == 0 else "assistant"
        sents = [sentence(rng) for _ in range(14)]
        if i == 2:
            sents.insert(5, f"My secret code is {MARK_ASCII} and {MARK_JA}.")
        content = " ".join(sents)
        t = n_tokens(content) + 5
        if total + t > target - 60:
            break
        msgs.append({"role": role, "content": content})
        total += t
        i += 1
    if msgs[-1]["role"] == "user":
        msgs.append({"role": "assistant", "content": "Noted."})
    msgs.append({"role": "user", "content": "In one sentence, what did the gardener do most recently?"})
    return msgs


def emit(path: Path, rec: dict) -> None:
    with open(path, "a", encoding="utf-8", newline="") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")
    print(json.dumps(rec, ensure_ascii=False), flush=True)


# ---------------------------------------------------------------- 1〜3: 手順・大きさ・時間

def cmd_sizes(a) -> None:
    out = work() / "results" / f"sizes-{a.tag}-{a.ctk}.jsonl"
    extra = ["-c", str(a.ctx), "-np", "1", "-ngl", "99", "-fa", a.fa, "-cram", "0",
             "-ctk", a.ctk, "-ctv", a.ctk] + a.extra
    with Server(a.model, extra, f"sizes-{a.tag}-{a.ctk}.log"):
        for size in [s for s in SIZES if s < a.ctx]:
            msgs = conversation(size)
            fn = f"{a.tag}-{a.ctk}-{size}.bin"
            slot_action("erase")
            cold = chat(msgs)
            st, sv, sv_wall = slot_action("save", filename=fn)
            fsize = (work() / "slots" / fn).stat().st_size if st == 200 else None
            slot_action("erase")
            cold2 = chat(msgs)  # 復元しないで処理し直す (主記憶のキャッシュは -cram 0 で切った)
            slot_action("erase")
            st2, rs, rs_wall = slot_action("restore", filename=fn)
            warm = chat(msgs)
            emit(out, {"tag": a.tag, "ctk": a.ctk, "target": size, "prompt_n_cold": cold["prompt_n"],
                       "save_status": st, "save": sv, "save_wall_s": sv_wall, "file_bytes": fsize,
                       "ttft_cold_s": cold["ttft_s"], "ttft_reprocess_s": cold2["ttft_s"],
                       "restore_status": st2, "restore": rs, "restore_wall_s": rs_wall,
                       "ttft_after_restore_s": warm["ttft_s"], "prompt_n_after_restore": warm["prompt_n"],
                       "same_output": warm["text"] == cold2["text"], "cold_text": cold2["text"][:80],
                       "warm_text": warm["text"][:80]})
            if not a.keep:
                (work() / "slots" / fn).unlink(missing_ok=True)


# ---------------------------------------------------------------- 4: 依存

def run_restore_case(out: Path, label: str, model: str, extra: list[str], fn: str, msgs, ref: str,
                     slot: int = 0) -> None:
    try:
        with Server(model, extra, f"compat-{label}.log") as srv:
            st, rs, wall = slot_action("restore", slot=slot, filename=fn)
            alive = srv.proc.poll() is None
            res = {}
            if alive:
                try:
                    res = chat(msgs, slot=slot)
                except Exception as e:  # noqa: BLE001
                    res = {"error": repr(e)}
            alive2 = srv.proc.poll() is None
            emit(out, {"case": label, "restore_status": st, "restore": rs, "restore_wall_s": wall,
                       "alive_after_restore": alive, "alive_after_chat": alive2,
                       "prompt_n": res.get("prompt_n"), "ttft_s": res.get("ttft_s"),
                       "same_as_ref": res.get("text") == ref if "text" in res else None,
                       "text": (res.get("text") or res.get("error") or "")[:100]})
    except Exception as e:  # noqa: BLE001
        emit(out, {"case": label, "server_error": repr(e)})


def cmd_compat(a) -> None:
    out = work() / "results" / f"compat-{a.tag}.jsonl"
    base = ["-c", "8192", "-np", "1", "-ngl", "99", "-fa", "on", "-cram", "0", "-ctk", "f16", "-ctv", "f16"]
    fn = f"{a.tag}-compat-4k.bin"
    with Server(a.model, base, f"compat-{a.tag}-base.log"):
        msgs = conversation(4000)
        slot_action("erase")
        chat(msgs)
        st, sv, _ = slot_action("save", filename=fn)
        slot_action("erase")
        ref = chat(msgs)["text"]
        emit(out, {"case": "base", "save_status": st, "save": sv, "ref_text": ref[:100]})

    def v(**kw):
        args = dict(c="8192", np="1", ngl="99", fa="on", ctk="f16")
        args.update(kw)
        r = ["-c", args["c"], "-np", args["np"], "-ngl", args["ngl"], "-fa", args["fa"], "-cram", "0",
             "-ctk", args["ctk"], "-ctv", args["ctk"]]
        return r

    cases = [
        ("same", a.model, v(), 0),
        ("c16384", a.model, v(c="16384"), 0),
        ("c4096-smaller-than-file", a.model, v(c="4096"), 0),
        ("ngl0", a.model, v(ngl="0"), 0),
        ("ngl10", a.model, v(ngl="10"), 0),
        ("fa-off", a.model, v(fa="off"), 0),
        ("ctk-q8_0", a.model, v(ctk="q8_0"), 0),
        ("np2-slot1", a.model, v(c="16384", np="2"), 1),
        ("np2-slot0", a.model, v(c="16384", np="2"), 0),
    ]
    if a.other_model:
        cases.append(("other-model", a.other_model, v(), 0))
    for label, model, extra, slot in cases:
        run_restore_case(out, f"{a.tag}-{label}", model, extra, fn, msgs, ref, slot)
    if not a.keep:
        (work() / "slots" / fn).unlink(missing_ok=True)


# ---------------------------------------------------------------- 5: 忘れる

def parse_header(p: Path) -> dict:
    b = p.read_bytes()
    # この版 (状態の形式 4) の実測の並び: magic 'ggsq', 版, u32, i32 -1, u32 1, u32 トークン数,
    # i32 のトークン ID の列, その後に KV のセルの位置と値。モデル・ビルドを示す項目は無い。
    magic, ver, f8, f12, f16, ntok = struct.unpack_from("<IIIiII", b, 0)
    toks = list(struct.unpack_from(f"<{ntok}i", b, 24))
    return {"magic_hex": f"{magic:08x}", "magic_ascii": struct.pack(">I", magic).decode(errors="replace"),
            "version": ver, "fields_8_12_16": [f8, f12, f16], "n_token": ntok, "tokens": toks,
            "header_bytes": 24 + 4 * ntok, "file_bytes": len(b)}


def grep(p: Path, needles: dict[str, bytes]) -> dict:
    b = p.read_bytes()
    return {k: b.count(v) for k, v in needles.items()}


def cmd_forget(a) -> None:
    out = work() / "results" / f"forget-{a.tag}.jsonl"
    fn = f"{a.tag}-forget.bin"
    needles = {"ascii": MARK_ASCII.encode(), "ja_utf8": MARK_JA.encode("utf-8"),
               "ja_utf16": MARK_JA.encode("utf-16-le"), "marker_word": b"MARKER"}
    # (a) 主記憶のキャッシュを切って、ファイルの中身を見る
    with Server(a.model, ["-c", "8192", "-np", "1", "-ngl", "99", "-fa", "on", "-cram", "0"],
                f"forget-{a.tag}-a.log"):
        msgs = conversation(2000)
        chat(msgs)
        slot_action("save", filename=fn)
        p = work() / "slots" / fn
        h = parse_header(p)
        st, det = http("POST", "/detokenize", {"tokens": h["tokens"]})
        text = det.get("content", "")
        emit(out, {"case": "file", "magic": h["magic_ascii"], "magic_hex": h["magic_hex"],
                   "version": h["version"], "n_token": h["n_token"], "header_bytes": h["header_bytes"],
                   "file_bytes": h["file_bytes"], "grep_raw": grep(p, needles),
                   "detok_has_ascii": MARK_ASCII in text, "detok_has_ja": MARK_JA in text,
                   "detok_head": text[:120]})
        # 名前の規則 (ディレクトリの外・区切り) を確かめる
        for bad in ["../escape.bin", "sub/x.bin", "C:x.bin", "a b.bin", "ok.name-1_2.bin"]:
            st, js, _ = slot_action("save", filename=bad)
            emit(out, {"case": "filename", "filename": bad, "status": st, "resp": js})
        # erase の後に slot の中身が残るか
        slot_action("erase")
        st, js = http("GET", "/slots")
        emit(out, {"case": "after-erase-slots",
                   "n_prompt_tokens": [s.get("n_prompt_tokens") for s in js] if isinstance(js, list) else js})
        p.unlink()
        for n in ["a b.bin", "ok.name-1_2.bin"]:
            (work() / "slots" / n).unlink(missing_ok=True)
    # (b) 既定の主記憶のキャッシュ (-cram 既定) で、erase の後に戻るか
    with Server(a.model, ["-c", "8192", "-np", "1", "-ngl", "99", "-fa", "on"], f"forget-{a.tag}-b.log"):
        first = chat(msgs)
        slot_action("erase")
        other = chat([{"role": "user", "content": "Say hello."}])
        again = chat(msgs)
        emit(out, {"case": "ram-cache-after-erase", "prompt_n_first": first["prompt_n"],
                   "prompt_n_other": other["prompt_n"], "prompt_n_again": again["prompt_n"],
                   "ttft_first": first["ttft_s"], "ttft_again": again["ttft_s"]})
        # erase だけを続けて、別の要求を挟まないとき
        slot_action("erase")
        again2 = chat(msgs)
        emit(out, {"case": "ram-cache-erase-then-same", "prompt_n_again": again2["prompt_n"]})
        # 対照: erase しないで別の要求を挟む (slot の中身が主記憶のキャッシュに移る)
        chat([{"role": "user", "content": "Say hello again."}])
        again3 = chat(msgs)
        emit(out, {"case": "ram-cache-no-erase", "prompt_n_again": again3["prompt_n"]})
        # 主記憶のキャッシュに移った後で erase しても戻るか (忘れるの後に残るか)
        chat([{"role": "user", "content": "Say goodbye."}])
        slot_action("erase")
        again4 = chat(msgs)
        emit(out, {"case": "ram-cache-moved-then-erase", "prompt_n_again": again4["prompt_n"]})


# ---------------------------------------------------------------- 6: 失敗の形

def cmd_failure(a) -> None:
    out = work() / "results" / f"failure-{a.tag}.jsonl"
    slots = work() / "slots"
    base = ["-c", "34816", "-np", "1", "-ngl", "99", "-fa", "on", "-cram", "0"]
    fn = f"{a.tag}-fail.bin"
    with Server(a.model, base, f"failure-{a.tag}-1.log") as srv:
        msgs = conversation(4000)
        chat(msgs)
        slot_action("save", filename=fn)
        good = (slots / fn).read_bytes()
        slot_action("erase")
        ref = chat(msgs)["text"]
        hdr = 12 + 4 * struct.unpack_from("<I", good, 8)[0]

        def variant(name: str, data: bytes) -> None:
            (slots / name).write_bytes(data)
            slot_action("erase")
            st, js, wall = slot_action("restore", filename=name)
            alive = srv.proc.poll() is None
            res = chat(msgs) if alive else {}
            emit(out, {"case": name, "restore_status": st, "restore": js, "alive": alive,
                       "prompt_n": res.get("prompt_n"), "same_as_ref": res.get("text") == ref,
                       "text": res.get("text", "")[:80]})
            (slots / name).unlink(missing_ok=True)

        variant("trunc-half.bin", good[: len(good) // 2])
        variant("trunc-header.bin", good[:8])
        variant("trunc-last-1k.bin", good[:-1024])
        bad_magic = bytearray(good); bad_magic[0] ^= 0xFF
        variant("bad-magic.bin", bytes(bad_magic))
        bad_ver = bytearray(good); bad_ver[4] ^= 0x7F
        variant("bad-version.bin", bytes(bad_ver))
        tok = bytearray(good); struct.pack_into("<i", tok, 12 + 4 * 50, 151000)
        variant("token-changed.bin", bytes(tok))
        flip = bytearray(good)
        rng = random.Random(7)
        for _ in range(2000):
            i = rng.randrange(hdr + 64, len(flip))
            flip[i] = rng.randrange(256)
        variant("kv-bytes-flipped.bin", bytes(flip))
        variant("empty.bin", b"")
        st, js, _ = slot_action("restore", filename="does-not-exist.bin")
        emit(out, {"case": "missing-file", "status": st, "resp": js})
        # 書けない: 同じ名前のディレクトリがある
        (slots / "is-a-dir.bin").mkdir(exist_ok=True)
        st, js, _ = slot_action("save", filename="is-a-dir.bin")
        emit(out, {"case": "save-onto-directory", "status": st, "resp": js,
                   "alive": srv.proc.poll() is None})
        (slots / "is-a-dir.bin").rmdir()
        # 同じ名前への上書き (前の中身は消えるか)
        st, js, _ = slot_action("save", filename=fn)
        emit(out, {"case": "overwrite-same-name", "status": st, "bytes": (slots / fn).stat().st_size})
        # 処理中の slot の保存
        (slots / fn).unlink(missing_ok=True)
    # 保存の途中で落とす (大きい会話で)
    with Server(a.model, base, f"failure-{a.tag}-2.log") as srv:
        big = conversation(31000)
        chat(big)
        import threading
        res: dict = {}
        th = threading.Thread(target=lambda: res.update(r=slot_action("save", filename="crash.bin")))
        th.start()
        target = slots / "crash.bin"
        t0 = time.perf_counter()
        while not target.exists() and time.perf_counter() - t0 < 5:
            time.sleep(0.001)
        time.sleep(0.05)
        srv.kill()
        th.join(timeout=10)
        partial = target.stat().st_size if target.exists() else None
        emit(out, {"case": "kill-during-save", "partial_bytes": partial,
                   "tmp_files": sorted(x.name for x in slots.iterdir())})
    if partial is not None:
        with Server(a.model, base, f"failure-{a.tag}-3.log") as srv:
            st, js, _ = slot_action("restore", filename="crash.bin")
            alive = srv.proc.poll() is None
            r = chat(big) if alive else {}
            emit(out, {"case": "restore-partial-after-crash", "status": st, "resp": js, "alive": alive,
                       "prompt_n": r.get("prompt_n")})
        target.unlink(missing_ok=True)
    # slot-save-path が無いとき
    with Server(a.model, ["-c", "4096", "-np", "1", "-ngl", "99"], f"failure-{a.tag}-4.log", slot_save=False):
        for act in ["save", "restore", "erase"]:
            st, js, _ = slot_action(act, filename=None if act == "erase" else "x.bin")
            emit(out, {"case": f"no-slot-save-path-{act}", "status": st, "resp": js})


# ---------------------------------------------------------------- 追加: 壊れた復元の後の slot と -np 2

def cmd_extra(a) -> None:
    out = work() / "results" / f"extra-{a.tag}.jsonl"
    slots = work() / "slots"
    base = ["-c", "8192", "-np", "1", "-ngl", "99", "-fa", "on", "-cram", "0"]
    fn = f"{a.tag}-extra.bin"
    with Server(a.model, base, f"extra-{a.tag}-1.log") as srv:
        msgs = conversation(4000)
        chat(msgs)
        slot_action("save", filename=fn)
        slot_action("erase")
        ref = chat(msgs)["text"]
        short = [{"role": "user", "content": "What is the capital of France? Answer in one word."}]
        slot_action("erase")
        ref_short = chat(short)["text"]
        good = (slots / fn).read_bytes()
        hdr = 24 + 4 * struct.unpack_from("<I", good, 20)[0]
        flip = bytearray(good)
        rng = random.Random(7)
        for _ in range(2000):
            i = rng.randrange(hdr + 64, len(flip))
            flip[i] = rng.randrange(256)
        (slots / "flip.bin").write_bytes(bytes(flip))
        slot_action("erase")
        st, js, _ = slot_action("restore", filename="flip.bin")
        r1 = chat(msgs)
        slot_action("erase")
        r2 = chat(msgs)  # erase の後に全部を処理し直す
        slot_action("erase")
        r3 = chat(short)  # 別の短い要求
        emit(out, {"case": "poison", "restore_status": st, "after_restore": r1["text"][:60],
                   "after_erase_full_reprocess": {"prompt_n": r2["prompt_n"], "same": r2["text"] == ref,
                                                  "text": r2["text"][:60]},
                   "short_after_erase": {"same": r3["text"] == ref_short, "text": r3["text"][:60]}})
        (slots / "flip.bin").unlink(missing_ok=True)
    # 同じ構成で -np 2 の保存と復元
    for label, extra in [("np2", ["-np", "2"]), ("np2-no-kvu", ["-np", "2", "-no-kvu"]),
                         ("np1-kvu", ["-np", "1", "-kvu"])]:
        args = ["-c", "16384", "-ngl", "99", "-fa", "on", "-cram", "0"] + extra
        with Server(a.model, args, f"extra-{a.tag}-{label}.log"):
            msgs = conversation(4000)
            chat(msgs, slot=0)
            st, sv, _ = slot_action("save", slot=0, filename=f"{label}.bin")
            res = {}
            for tgt in [0, 1] if "np2" in label else [0]:
                slot_action("erase", slot=tgt)
                st2, rs, _ = slot_action("restore", slot=tgt, filename=f"{label}.bin")
                w = chat(msgs, slot=tgt)
                res[f"slot{tgt}"] = {"restore_status": st2, "prompt_n": w["prompt_n"],
                                     "msg": rs.get("error", {}).get("message") if st2 != 200 else None}
            # np1 で保存したファイル (base) を読めるか
            st3, rs3, _ = slot_action("restore", slot=0, filename=fn)
            emit(out, {"case": label, "save_status": st, "file_bytes": sv.get("n_written"), **res,
                       "restore_np1_file_status": st3})
            (slots / f"{label}.bin").unlink(missing_ok=True)
    (slots / fn).unlink(missing_ok=True)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["sizes", "compat", "forget", "failure", "extra"])
    ap.add_argument("--model", required=True)
    ap.add_argument("--other-model")
    ap.add_argument("--tag", required=True)
    ap.add_argument("--ctk", default="f16")
    ap.add_argument("--fa", default="on")
    ap.add_argument("--ctx", type=int, default=32768)
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--extra", nargs="*", default=[])
    a = ap.parse_args()
    {"sizes": cmd_sizes, "compat": cmd_compat, "forget": cmd_forget, "failure": cmd_failure, "extra": cmd_extra}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
