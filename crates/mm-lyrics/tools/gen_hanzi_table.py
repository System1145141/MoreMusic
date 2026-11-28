# -*- coding: utf-8 -*-
"""Generate src/hanzi_table.rs from zhconv (Simplified <-> Traditional pairs).

Usage (from crates/mm-lyrics):
    pip install zhconv
    python tools/gen_hanzi_table.py
"""
import io
import os
import zhconv


def pairs(dst):
    out = []
    for cp in range(0x4E00, 0xA000):
        ch = chr(cp)
        conv = zhconv.convert(ch, dst)
        if len(conv) == 1 and conv != ch:
            out.append((ch, conv))
    out.sort(key=lambda p: ord(p[0]))
    return out


S2T = pairs("zh-tw")
T2S = pairs("zh-cn")

# Stability check: converting twice must be a no-op, so no output may be an input.
s2t_in = {a for a, _ in S2T}
s2t_out = {b for _, b in S2T}
t2s_in = {a for a, _ in T2S}
t2s_out = {b for _, b in T2S}
s2t_conflicts = sorted(s2t_in & s2t_out)
t2s_conflicts = sorted(t2s_in & t2s_out)

# Drop the offending entries so a second pass is always stable. A one-way mapping
# (a -> b where b is itself a source) would bounce between scripts forever.
S2T = [(a, b) for a, b in S2T if b not in s2t_in]
T2S = [(a, b) for a, b in T2S if b not in t2s_in]

HEADER = '''//! Simplified <-> Traditional Chinese character table.
//!
//! GENERATED -- do not edit by hand. Regenerate with
//! python tools/gen_hanzi_table.py (needs: pip install zhconv, Python 3.12).
//!
//! Provenance: for every code point in U+4E00..=U+9FFF the generator converted the
//! isolated character with zhconv 1.4.3 to zh-tw / zh-cn and kept the pairs whose
//! result differs, is exactly one character long and is not itself a source of
//! another pair (that last filter keeps a second conversion pass a no-op).
//! Both tables are sorted by the source scalar value, so lookups binary-search.
//!
//! Limits: conversion is context-insensitive. Characters that only differ inside a
//! phrase (干 -> 乾/幹, 发 -> 發/髮, 里 -> 裡/裏) get the single mapping zhconv picks
//! for an isolated character. Phrase-level substitution, regional vocabulary
//! (软件/軟體) and the extra variant tiers (异体繁体 / 台湾正体 / 香港繁体) that
//! EchoMusic exposes are not handled here.
'''


def render(name, rows):
    out = ["", "/// Pairs written as (from, to), sorted by `from`."]
    out.append("pub(super) static %s: &[(char, char)] = &[" % name)
    for a, b in rows:
        out.append("    ('\\u{%X}', '\\u{%X}')," % (ord(a), ord(b)))
    out.append("];")
    out.append("")
    return "\n".join(out)


target = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src", "hanzi_table.rs")
with io.open(target, "w", encoding="utf-8", newline="\n") as fh:
    fh.write(HEADER)
    fh.write(render("SIMPLIFIED_TO_TRADITIONAL", S2T))
    fh.write(render("TRADITIONAL_TO_SIMPLIFIED", T2S))

print("s2t=%d t2s=%d dropped_s2t=%d dropped_t2s=%d" % (
    len(S2T), len(T2S), len(s2t_conflicts), len(t2s_conflicts)))
for ch in "国后说":
    print("s2t", hex(ord(ch)), hex(ord(zhconv.convert(ch, "zh-tw"))))
