#!/usr/bin/env python3
"""Regenerate web/src/kb-pinyin-dict.txt from pinned AOSP and Wanxiang dictionaries."""

import hashlib
import heapq
import io
import re
import sys
import unicodedata
from functools import cache
from pathlib import Path

AOSP_SOURCE = ('https://android.googlesource.com/platform/packages/inputmethods/PinyinIME/+/'
               '49aebad1c1cfbbcaa9288ffed5161e79e57c3679/jni/data/rawdict_utf16_65105_freq.txt')
AOSP_SHA256 = '408700f28a56091fa07f3b849a0f134fbfc71e6b2ae9b3f52973a5b076f599ff'
WANXIANG_SOURCE = ('https://github.com/amzxyz/rime-wanxiang-data/blob/'
                   'ead3c33154ca3329771cd6f4618d84ed5ae0ea0a/dicts/jichu.dict.yaml')
WANXIANG_SHA256 = '8421e208b0da095b7b85812f25c91617bb66567d2312d991204a2296caac9c40'
AOSP_PHRASE_LIMIT = 12_000
WANXIANG_PHRASE_LIMIT = 28_000
HAN_PHRASE = re.compile(r'[\u3400-\u9fff]{2,4}')
# Names used in the keyboard UI, common developer/terminal terms, and everyday phrases.
EXTRA_PHRASES = {
    "xiao'he": '小鹤',
    "zi'ran'ma": '自然码',
    "shuang'pin": '双拼',
    "quan'pin": '全拼',
    "diao'shi": '调试',
    "chong'ming'ming": '重命名',
    "zhi'lian": '直连',
    "guang'biao": '光标',
    "jian'tie'ban": '剪贴板',
    "duan'kai": '断开',
    "chong'lian": '重连',
    "tan'chuang": '弹窗',
    "mi'yao": '密钥',
    "fei'shu": '飞书',
    "ding'ding": '钉钉',
    "pai'cha": '排查',
    "hui'gun": '回滚',
    "hui'du": '灰度',
    "yi'bu": '异步',
    "zu'se": '阻塞',
    "si'suo": '死锁',
    "chu'kong'ban": '触控板',
    "lu'ping": '录屏',
    "xin'ku'le": '辛苦了',
    "ke'yi'le": '可以了',
}


@cache
def normalize_syllable(syllable):
    expanded = unicodedata.normalize('NFD', syllable).replace('u\u0308', 'v')
    plain = ''.join(char for char in expanded if not unicodedata.combining(char))
    if plain in ('lve', 'nve'):
        return plain[0] + 'ue'
    if len(plain) >= 2 and plain[0] in 'jqxy' and plain[1] == 'v':
        return plain[0] + 'u' + plain[2:]
    return plain


def wanxiang_phrases(data, syllables):
    for line in io.StringIO(data.decode('utf-8-sig')):
        fields = line.rstrip('\r\n').split('\t')
        if len(fields) != 3 or not HAN_PHRASE.fullmatch(fields[0]) or not fields[2].isascii() or not fields[2].isdigit():
            continue
        word, pronunciation, weight = fields
        reading = [normalize_syllable(syllable) for syllable in pronunciation.split()]
        if len(reading) == len(word) and all(syllable in syllables for syllable in reading):
            yield "'".join(reading), word, int(weight)


def build(aosp_data, wanxiang_data):
    characters, phrases = [], []
    syllable_set = set()
    for line in aosp_data.decode('utf-16').splitlines():
        word, frequency, excluded, *syllables = line.split()
        if excluded != '0':
            continue
        syllable_set.update(syllables)
        entry = ("'".join(syllables), word, float(frequency))
        (characters if len(syllables) == 1 else phrases).append(entry)

    base_phrases = {(spelling, word): frequency for spelling, word, frequency in
                    heapq.nlargest(AOSP_PHRASE_LIMIT, phrases, key=lambda entry: entry[2])}
    wanxiang_weights = {}

    def collect_priorities():
        for spelling, word, weight in wanxiang_phrases(wanxiang_data, syllable_set):
            key = spelling, word
            if key in base_phrases:
                wanxiang_weights[key] = max(weight, wanxiang_weights.get(key, 0))
            yield spelling, word, weight

    for spelling, word, weight in heapq.nlargest(WANXIANG_PHRASE_LIMIT, collect_priorities(), key=lambda entry: entry[2]):
        key = spelling, word
        wanxiang_weights[key] = max(weight, wanxiang_weights.get(key, 0))

    groups = {}
    for spelling, word, _ in sorted(characters, key=lambda entry: (entry[0], -entry[2])):
        groups.setdefault(spelling, []).append(word)
    # Frequencies in the two corpora use different scales; prefer the Wanxiang ranking for shared phrases.
    ranked_phrases = sorted(base_phrases.keys() | wanxiang_weights.keys(), key=lambda key:
                            (key[0], -wanxiang_weights.get(key, 0), -base_phrases.get(key, 0), key[1]))
    for spelling, word in ranked_phrases:
        groups.setdefault(spelling, []).append(word)
    for spelling, word in EXTRA_PHRASES.items():
        groups[spelling] = [word, *(candidate for candidate in groups.get(spelling, []) if candidate != word)]

    header = [
        '# Copyright (c) 2009, The Android Open Source Project',
        '# AOSP entries: Apache-2.0. Source: ' + AOSP_SOURCE,
        '# Wanxiang Pinyin entries and weights: amzxyz and the Wanxiang Pinyin project, CC BY 4.0.',
        '# https://creativecommons.org/licenses/by/4.0/ — source: ' + WANXIANG_SOURCE,
        '# Adapted by choosing high-frequency phrases, stripping tones, merging and sorting candidates.',
    ]
    # Single-syllable readings come first (sorted alphabetically) so ambiguous
    # spellings resolve cleanly; multi-syllable rows follow sorted by descending
    # corpus weight so kb_pinyin.js derives global frequency rank from row order.
    spelling_weight = {}
    for (spelling, _word), weight in wanxiang_weights.items():
        if weight > spelling_weight.get(spelling, 0):
            spelling_weight[spelling] = weight
    for spelling in EXTRA_PHRASES:
        spelling_weight[spelling] = max(spelling_weight.get(spelling, 0), 10_000_000)
    singles = sorted(s for s in groups if "'" not in s)
    multis = sorted(
        (s for s in groups if "'" in s),
        key=lambda s: (-spelling_weight.get(s, 0), s),
    )
    rows = [' '.join([spelling, *groups[spelling]]) for spelling in singles + multis]
    return '\n'.join(header + rows) + '\n'


if __name__ == '__main__':
    if len(sys.argv) != 3:
        sys.exit(f'Usage: {sys.argv[0]} rawdict_utf16_65105_freq.txt jichu.dict.yaml\n'
                 f'AOSP: {AOSP_SOURCE}\nWanxiang: {WANXIANG_SOURCE}')
    aosp = Path(sys.argv[1]).read_bytes()
    wanxiang = Path(sys.argv[2]).read_bytes()
    if hashlib.sha256(aosp).hexdigest() != AOSP_SHA256 or hashlib.sha256(wanxiang).hexdigest() != WANXIANG_SHA256:
        sys.exit('Unexpected AOSP or Wanxiang dictionary SHA-256')
    print(build(aosp, wanxiang), end='')
