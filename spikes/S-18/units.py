"""`evorag-retrieval` の normalize.rs (05 §2.1、規則の版 1) の Python への写し。S-18 の計測にだけ使う。"""

import unicodedata


def _is_hiragana(c):
    return "ぁ" <= c <= "ゟ"


def _is_kanji(c):
    return "一" <= c <= "鿿" or "㐀" <= c <= "䶿"


def _is_separator(c):
    if c.isspace():
        return True
    cat = unicodedata.category(c)
    return cat[0] in ("Z", "P", "S")


def _folded(text):
    nfkc = [ch for c in unicodedata.normalize("NFKC", text) for ch in c.lower()]
    out = []
    for i, c in enumerate(nfkc):
        if (c == "," and i > 0 and nfkc[i - 1].isascii() and nfkc[i - 1].isdigit()
                and len(nfkc[i + 1:i + 4]) == 3 and all(d.isascii() and d.isdigit() for d in nfkc[i + 1:i + 4])):
            continue
        if _is_separator(c):
            if out and out[-1] != " ":
                out.append(" ")
        else:
            out.append(c)
    while out and out[-1] == " ":
        out.pop()
    return out


def _unify(c):
    if "ァ" <= c <= "ヶ":
        return chr(ord(c) - 0x60)
    return c


def units(text):
    """(term, content) の並び (重複を含む)。"""
    raw = _folded(text)
    out = []
    segs = "".join(raw).split(" ")
    for seg in segs:
        if not seg:
            continue
        norm = [_unify(c) for c in seg]
        if len(norm) == 1:
            out.append(("u:" + norm[0], not _is_hiragana(seg[0])))
        else:
            for i in range(len(norm) - 1):
                out.append(("".join(norm[i:i + 2]), not (_is_hiragana(seg[i]) and _is_hiragana(seg[i + 1]))))
        for c in norm:
            if _is_kanji(c):
                out.append(("u:" + c, True))
        word = ""
        for c in norm + [" "]:
            if (c.isascii() and c.islower()) or (c.isascii() and c.isdigit()):
                word += c
            elif word:
                out.append(("w:" + word, True))
                word = ""
    return out


def content_set(text):
    return {t for t, c in units(text) if c}


def content_list(text):
    """内容の単位を本文の順に重複を除いて並べる。"""
    seen, out = set(), []
    for t, c in units(text):
        if c and t not in seen:
            seen.add(t)
            out.append(t)
    return out
