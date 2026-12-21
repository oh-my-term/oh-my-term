// 双拼键位参照 Rime 的 double_pinyin / double_pinyin_flypy 和雾凇拼音的
// double_pinyin_sogou / double_pinyin_ziguang。AOSP 词库用 v 和 ue 表示 ü 和 üe。
const COMMON_INITIALS = { zh: 'v', ch: 'i', sh: 'u' };
const ZIRANMA_FINALS = {
    ai: 'l', ei: 'z', ao: 'k', ou: 'b', an: 'j', en: 'f', ang: 'h', eng: 'g',
    ia: 'w', ie: 'x', iao: 'c', iu: 'q', ian: 'm', in: 'n', iang: 'd', ing: 'y',
    ua: 'w', uo: 'o', uai: 'y', ui: 'v', uan: 'r', un: 'p', uang: 'd',
    ue: 't', ve: 't', ong: 's', iong: 's',
};
const SHUANGPIN = {
    flypy: {
        initials: COMMON_INITIALS,
        zero: 'vowel',
        finals: {
            ...ZIRANMA_FINALS, ai: 'd', ei: 'w', ao: 'c', ou: 'z',
            ia: 'x', ie: 'p', iao: 'n', in: 'b', iang: 'l', ing: 'k',
            ua: 'x', uai: 'k', un: 'y', uang: 'l',
        },
    },
    ziranma: { initials: COMMON_INITIALS, zero: 'both', finals: ZIRANMA_FINALS },
    sogou: {
        initials: COMMON_INITIALS,
        zero: 'both',
        finals: { ...ZIRANMA_FINALS, v: 'y', er: 'r', ing: ';' },
    },
    ziguang: {
        initials: { zh: 'u', ch: 'a', sh: 'i' },
        zero: 'o',
        finals: {
            ai: 'p', ei: 'k', ao: 'q', ou: 'z', an: 'r', en: 'w', ang: 's', eng: 't', er: 'j',
            ia: 'x', ie: 'd', iao: 'b', iu: 'j', ian: 'f', in: 'y', iang: 'g', ing: ';',
            ua: 'x', uo: 'o', uai: 'y', ui: 'n', uan: 'l', un: 'm', uang: 'g',
            ue: 'n', ve: 'n', ong: 'h', iong: 'h',
        },
    },
};

// Modern high-frequency Chinese characters ordered roughly by corpus frequency.
// Used to rank cross-syllable prefix guesses (e.g. "z" → 在/这/中, "n" → 你/那/能)
// and break equal-split ties in whole-sentence composition.
const COMMON_CHARS =
    '的一是在不了有和人这中大为上个国我以要他时来用们生到作地于出就分对成会可主发年动同工也能下过子说产种面而方后多定行学法所民得经十三之进着等部度家电力里如水化高自二理起小物现实加量都两体制机当使点从业本去把性好应开它合还因由其些然前外天政四日那社义事平形相全表间样与关各重新线内数正心反你明看原又么利比或但质气第向道命此变条只没结解问意建月公无系军很情者最立代想已通并提直题党程展五果料象员革位入常文总次品式活设及管特件长求老头基资边流路级少图山统接知较将组见计别她手角期根论运农指几九区强放决西被干做必战先回则任取据处队南给色光门即保治北造百规热领七海口东导器压志世金增争济阶油思术极交受联什认六共权收证改清己美再采转更单风切打白教速花带安场身车例真务具万每目至达走积示议声报斗完类八离华名确才科张信马节话米整空元况今集温传土许步群广石记需段研界拉林律叫且究观越织装影算低持音众书布复容儿须际商非验连断深难近矿千周委素技备半办青省列习响约支般史感劳便团往酸历市克何除消构府称太准精值号率族维划选标写存候毛亲快效斯院查江型眼王按格养易置派层片始却专状育厂京识适属圆包火住调满县局照参红细引听该铁价严龙飞';
const CHAR_SCORE = new Map(Array.from(COMMON_CHARS, (ch, i) => [ch, COMMON_CHARS.length - i]));

// Rare single-letter interjections in AOSP dict ("m 呒", "n 嗯") that would
// otherwise hijack partial multi-syllable input like "wom" (我们) or "nh" (你好).
const RARE_SINGLE_LETTER_SYLLABLES = new Set(['m', 'n', 'ng', 'hm', 'hng']);

function wordScore(word, posInRow = 0, isPhrase = false, corpusBonus = 0) {
    let score = isPhrase ? (2000 + corpusBonus) : 0;
    if (word.length === 1) {
        score += (CHAR_SCORE.get(word) || 0) * 2;
    } else {
        let sum = 0;
        for (const ch of word) sum += CHAR_SCORE.get(ch) || 0;
        score += Math.round(sum / word.length);
        score += Math.min(word.length, 4) * 30;
    }
    return score - posInRow * 60;
}

function shuangpinSyllable(syllable, { initials, finals, zero }, mode) {
    if (/^[aoe]/.test(syllable)) {
        const final = finals[syllable] || (syllable.length === 1 ? syllable : null);
        const codes = [];
        if (zero !== 'vowel' && final) codes.push('o' + final);
        if (zero !== 'o') {
            if (final) codes.push(syllable[0] + final);
            if (syllable.length === 2 && (mode !== 'sogou' || syllable === 'ou')) codes.push(syllable);
        }
        return [...new Set(codes)];
    }
    const [, initial, final] = /^(zh|ch|sh|.)(.*)$/.exec(syllable);
    const first = initials[initial] || initial;
    if (/^[jqxy]$/.test(initial) && final === 'u') return [first + 'u', first + (finals.v || 'v')];
    const second = finals[final] || final;
    return second.length === 1 ? [first + second] : [];
}

function shuangpinCodes(syllables, syllableCodes, mode) {
    return syllables.map(syllable => {
        if (!syllableCodes.has(syllable)) {
            syllableCodes.set(syllable, shuangpinSyllable(syllable, SHUANGPIN[mode], mode));
        }
        return syllableCodes.get(syllable);
    });
}

function matchesSeparators(spelling, input) {
    let offset = 0;
    for (const char of spelling) {
        if (char === "'" && input[offset] !== "'") continue;
        if (char !== input[offset++]) return false;
    }
    return offset === input.length;
}

function insertBounded(map, key, item, limit) {
    let list = map.get(key);
    if (!list) {
        map.set(key, [item]);
        return;
    }
    for (let i = 0; i < list.length; i++) {
        if (list[i].text === item.text) {
            if (item.score > list[i].score) list[i] = item;
            return;
        }
    }
    if (list.length < limit) {
        list.push(item);
        list.sort((a, b) => b.score - a.score);
        return;
    }
    if (item.score > list[list.length - 1].score) {
        list[list.length - 1] = item;
        list.sort((a, b) => b.score - a.score);
    }
}

function segmentTailPinyin(tail, validSyllables, validPrefixes) {
    if (!tail) return [];
    const parts = [];
    for (const chunk of tail.split("'")) {
        if (!chunk) continue;
        let i = 0;
        while (i < chunk.length) {
            let matched = '';
            const maxLen = Math.min(6, chunk.length - i);
            for (let len = maxLen; len >= 1; len--) {
                const sub = chunk.slice(i, i + len);
                if (!validSyllables.has(sub)) continue;
                if (RARE_SINGLE_LETTER_SYLLABLES.has(sub) && len < chunk.length - i) continue;
                const rem = chunk.slice(i + len);
                // Avoid splitting a valid prefix like "zho" into "z" + "ho" or "shuang" into "shu" + "ang".
                if (rem && !validPrefixes.has(rem[0]) && !validSyllables.has(rem)) continue;
                if (len < chunk.length - i && validPrefixes.has(chunk.slice(i, i + len + 1))) {
                    // Check if extending produces a valid syllable or better split (e.g. "xian" vs "xi" + "an", "zhongg" vs "zhon" + "gg").
                    const ext = chunk.slice(i, i + len + 1);
                    if (validSyllables.has(ext) || (i + len + 1 === chunk.length && !validPrefixes.has(rem))) {
                        continue;
                    }
                }
                matched = sub;
                break;
            }
            if (matched) {
                parts.push(matched);
                i += matched.length;
            } else {
                // Consume the longest valid syllable prefix as a partial syllable.
                let pref = chunk[i];
                for (let len = Math.min(5, chunk.length - i); len >= 2; len--) {
                    const sub = chunk.slice(i, i + len);
                    if (validPrefixes.has(sub)) {
                        pref = sub;
                        break;
                    }
                }
                parts.push(pref);
                i += pref.length;
            }
        }
    }
    return parts;
}

export function formatPinyinPreedit(mode, input, topCandidate, validSyllables = null, validPrefixes = null) {
    if (!input) return '';
    if (mode !== 'pinyin') {
        const groups = [];
        for (const chunk of input.split("'")) {
            if (!chunk) continue;
            for (let i = 0; i < chunk.length; i += 2) {
                groups.push(chunk.slice(i, i + 2));
            }
        }
        return groups.join(' ');
    }
    // Full pinyin: if the top exact match covers the whole input, use its exact syllable boundaries.
    if (topCandidate?.spelling && !topCandidate.partial && (topCandidate.end || 0) >= input.length) {
        return topCandidate.spelling.replaceAll("'", ' ');
    }
    // Otherwise segment each apostrophe-separated chunk cleanly into recognized syllables + trailing partial.
    if (validSyllables && validPrefixes) {
        const segs = segmentTailPinyin(input, validSyllables, validPrefixes);
        if (segs.length) return segs.join(' ');
    }
    return input.replaceAll("'", ' ');
}

// 候选只在浏览器内计算，选中词后按其覆盖的字母数消费输入。
// 每套索引在第一次使用时建立，英文键盘不用解析词库。
export function createPinyinLookup(dictionary) {
    let indexedMode;
    let index;
    let indexedPhrases;
    let userIndex;
    const emptyPhrases = [];

    function* dictionaryRows() {
        for (const row of dictionary.split('\n')) {
            if (row && !row.startsWith('#')) yield row.split(' ');
        }
    }

    function buildIndex(mode, rows, learned = false) {
        const wordsByCode = new Map();
        const syllableCodes = new Map();
        const validSyllables = new Set();
        const validPrefixes = new Set();
        const singlePrefix = new Map();
        const phrasePrefix = new Map();
        const initialsMap = new Map();
        let longest = 0;
        let phraseOrder = 0;

        for (const [spelling, ...words] of rows) {
            const syllables = spelling.split("'");
            const isSingle = syllables.length === 1;
            // Multi-syllable rows are ordered by corpus frequency (highest first),
            // giving an O(1) global frequency rank with zero extra file bytes.
            const corpusBonus = isSingle ? 0 : Math.max(0, 4000 - Math.floor(phraseOrder++ / 8));
            const add = (code, reading, codes = null) => {
                if (!wordsByCode.has(code)) wordsByCode.set(code, []);
                wordsByCode.get(code).push({ spelling, reading, words, learned, codes, corpusBonus });
            };

            if (isSingle) {
                const syl = syllables[0];
                validSyllables.add(syl);
                for (let k = 1; k <= syl.length; k++) validPrefixes.add(syl.slice(0, k));
            }

            if (mode === 'pinyin') {
                const joined = syllables.join('');
                add(joined, spelling);
                const alternate = spelling.replace(/(^|')([ln])ue(?='|$)/g, '$1$2ve');
                if (alternate !== spelling) add(alternate.replaceAll("'", ''), alternate);

                if (isSingle && !RARE_SINGLE_LETTER_SYLLABLES.has(joined)) {
                    const topWords = words.slice(0, 4);
                    for (let k = 1; k < joined.length; k++) {
                        const pref = joined.slice(0, k);
                        for (let wi = 0; wi < topWords.length; wi++) {
                            insertBounded(singlePrefix, pref, {
                                text: topWords[wi],
                                spelling,
                                score: wordScore(topWords[wi], wi, false),
                                learned,
                            }, 10);
                        }
                    }
                } else if (!isSingle && !learned) {
                    // Multi-syllable rows are ordered by corpus frequency (highest first).
                    // Cap prefix/initials indexing to the top 10,000 phrases and skip full
                    // buckets to keep cold-start latency and memory compact while preserving
                    // full 26k+ exact-match coverage in wordsByCode.
                    if (phraseOrder <= 10_000) {
                        const topWord = words[0];
                        const score = wordScore(topWord, 0, true, corpusBonus);
                        const head = syllables.slice(0, -1).join('');
                        const last = syllables[syllables.length - 1];
                        for (let k = 1; k < last.length; k++) {
                            const key = head + last.slice(0, k);
                            const existing = phrasePrefix.get(key);
                            if (existing && existing.length >= 8) continue;
                            insertBounded(phrasePrefix, key, {
                                text: topWord,
                                spelling,
                                score,
                                learned: false,
                            }, 8);
                        }
                        // 简拼 (initials): e.g. nh → 你好, wm → 我们, zg → 中国, sp → 双拼.
                        if (syllables.length >= 2 && syllables.length <= 4) {
                            let init = '';
                            for (let si = 0; si < syllables.length; si++) init += syllables[si][0];
                            const existing = initialsMap.get(init);
                            if (!existing || existing.length < 8) {
                                insertBounded(initialsMap, init, {
                                    text: topWord,
                                    spelling,
                                    score,
                                    learned: false,
                                }, 8);
                            }
                        }
                    }
                } else if (!isSingle && learned) {
                    const topWord = words[0];
                    const head = syllables.slice(0, -1).join('');
                    const last = syllables[syllables.length - 1];
                    for (let k = 1; k < last.length; k++) {
                        insertBounded(phrasePrefix, head + last.slice(0, k), {
                            text: topWord,
                            spelling,
                            score: 10_000,
                            learned: true,
                        }, 8);
                    }
                    if (syllables.length >= 2 && syllables.length <= 4) {
                        const init = syllables.map(s => s[0]).join('');
                        insertBounded(initialsMap, init, {
                            text: topWord,
                            spelling,
                            score: 10_000,
                            learned: true,
                        }, 8);
                    }
                }
            } else {
                const codes = shuangpinCodes(syllables, syllableCodes, mode);
                if (learned) {
                    // Long user phrases can have many alternate codes. Index the first syllable only.
                    for (const code of codes[0]) add(code, spelling, codes);
                    if (!isSingle && codes.length <= 4) {
                        const firstSpelling = codes.map(c => c[0]).join('');
                        if (firstSpelling.length >= 4) {
                            insertBounded(phrasePrefix, firstSpelling.slice(0, -1), {
                                text: words[0],
                                spelling,
                                score: 10_000,
                                learned: true,
                            }, 8);
                        }
                    }
                } else {
                    const spellings = codes.reduce((prefixes, choices) =>
                        prefixes.flatMap(prefix => choices.map(code => prefix + code)), ['']);
                    for (const code of spellings) add(code, spelling);

                    if (isSingle) {
                        const topWords = words.slice(0, 4);
                        for (const code of spellings) {
                            if (code.length === 2) {
                                const firstKey = code[0];
                                for (let wi = 0; wi < topWords.length; wi++) {
                                    insertBounded(singlePrefix, firstKey, {
                                        text: topWords[wi],
                                        spelling,
                                        score: wordScore(topWords[wi], wi, false),
                                        learned: false,
                                    }, 12);
                                }
                            }
                        }
                    } else if (phraseOrder <= 10_000) {
                        const topWord = words[0];
                        const score = wordScore(topWord, 0, true, corpusBonus);
                        for (const code of spellings) {
                            if (code.length >= 4) {
                                const key = code.slice(0, -1);
                                const existing = phrasePrefix.get(key);
                                if (existing && existing.length >= 8) continue;
                                // Odd-length partial last syllable: e.g. nih → 你好 (nihc), nihcm → 你好吗 (nihcma).
                                insertBounded(phrasePrefix, key, {
                                    text: topWord,
                                    spelling,
                                    score,
                                    learned: false,
                                }, 8);
                            }
                        }
                    }
                }
            }
            longest = Math.max(longest, mode === 'pinyin' ? spelling.length : syllables.length * 3 - 1);
        }
        return { wordsByCode, longest, validSyllables, validPrefixes, singlePrefix, phrasePrefix, initialsMap };
    }

    const lookup = (mode, input, userPhrases = emptyPhrases, userFreq = null) => {
        if (!input) {
            const empty = [];
            empty.preedit = '';
            return empty;
        }
        if (mode !== indexedMode) {
            index = buildIndex(mode, dictionaryRows());
            indexedMode = mode;
            indexedPhrases = null;
        }
        if (userPhrases !== indexedPhrases) {
            userIndex = buildIndex(mode, userPhrases.map(({ spelling, text }) => [spelling, text]), true);
            indexedPhrases = userPhrases;
        }
        const freqBoost = (text) => {
            if (!userFreq) return 0;
            const v = userFreq instanceof Map ? userFreq.get(text) : userFreq[text];
            return typeof v === 'number' && v > 0 ? v : 0;
        };
        const longest = Math.max(index.longest, userIndex.longest);
        const candidates = [];
        const seen = new Set();
        const add = (text, end, spelling, learned = false, composed = false, partial = false) => {
            const key = `${end}:${text}`;
            if (seen.has(key)) return;
            seen.add(key);
            candidates.push({ text, end, spelling, learned, composed, partial });
        };

        const cleanInput = input.replaceAll("'", '');

        // Find a whole-input reading by preferring fewer splits and higher-frequency words.
        const best = Array(input.length + 1);
        best[input.length] = { text: '', parts: 0, spelling: '', score: 0, rare: 0 };
        const prefixes = [];
        for (let start = input.length - 1; start >= 0; start--) {
            if (input[start] === "'") continue;
            for (let end = Math.min(start + longest, input.length); end > start; end--) {
                if (input[end - 1] === "'") continue;
                const raw = input.slice(start, end);
                const code = raw.replaceAll("'", '');
                const builtin = index.wordsByCode.get(code);
                const custom = mode === 'pinyin' ? userIndex.wordsByCode.get(code)
                    : userIndex.wordsByCode.get(code.slice(0, 2))?.filter(({ codes }) =>
                        code.length === codes.length * 2 && codes.every((choices, position) =>
                            choices.includes(code.slice(position * 2, position * 2 + 2))));
                if (!builtin && !custom?.length) continue;
                let matches = custom?.length ? custom.concat(builtin || []) : builtin;
                if (mode === 'pinyin' && raw.includes("'")) {
                    matches = matches.filter(({ reading }) => matchesSeparators(reading, raw));
                } else if (mode !== 'pinyin' && raw.includes("'") && raw.split("'").some(part => part.length % 2)) continue;
                if (!matches.length) continue;
                const isRareInterjection = mode === 'pinyin' && RARE_SINGLE_LETTER_SYLLABLES.has(code);
                const next = input[end] === "'" ? end + 1 : end;
                const tail = best[next];
                if (tail) {
                    const { words, spelling, learned, corpusBonus } = matches[0];
                    const candParts = tail.parts + 1;
                    const candRare = tail.rare + (isRareInterjection ? 1 : 0);
                    const candScore = tail.score + (learned ? 12000 : wordScore(words[0], 0, spelling.includes("'"), corpusBonus || 0)) + freqBoost(words[0]) * 50;
                    const cur = best[start];
                    const better = !cur
                        || candRare < cur.rare
                        || (candRare === cur.rare && candParts < cur.parts)
                        || (candRare === cur.rare && candParts === cur.parts && candScore > cur.score);
                    if (better) {
                        best[start] = {
                            text: words[0] + tail.text,
                            spelling: tail.spelling ? `${spelling}'${tail.spelling}` : spelling,
                            parts: candParts,
                            score: candScore,
                            rare: candRare,
                        };
                    }
                }
                if (start === 0) prefixes.push({ matches, next, isRareInterjection });
            }
        }

        // Helper: collect half-syllable / prefix completion guesses covering the whole input.
        const collectCompletions = () => {
            const out = [];
            const pushList = (list, tierBonus = 0) => {
                if (!list) return;
                for (const item of list) {
                    out.push({
                        ...item,
                        rankScore: item.score + tierBonus + (item.learned ? 8000 : 0) + freqBoost(item.text) * 100,
                    });
                }
            };
            // Real dictionary phrase prefix matches (e.g. nih → 你好, zhongg → 中国, shuangp → 双拼) rank highest.
            pushList(userIndex.phrasePrefix.get(cleanInput), 5000);
            pushList(index.phrasePrefix.get(cleanInput), 4000);
            const isSingleSyllablePrefix = mode === 'pinyin'
                ? index.validPrefixes.has(cleanInput)
                : cleanInput.length === 1;
            if (isSingleSyllablePrefix) {
                // e.g. "zh" or flypy "v": prefer single-syllable guesses (这/中/只) ahead of 2-letter 简拼 (之后).
                pushList(index.singlePrefix.get(cleanInput), 6500);
            }
            if (mode === 'pinyin') {
                pushList(userIndex.initialsMap.get(cleanInput), isSingleSyllablePrefix ? 1000 : 3500);
                pushList(index.initialsMap.get(cleanInput), isSingleSyllablePrefix ? 0 : 2500);
            }
            if (!isSingleSyllablePrefix) {
                pushList(index.singlePrefix.get(cleanInput), 1000);
            }

            // Multi-word sentence completion fallback: exact head + trailing half-syllable guess
            // (lower tier than real dictionary phrases so "中国"/"双拼"/"你好" always win first).
            if (out.length < 6 && cleanInput.length >= 3) {
                const maxTail = mode === 'pinyin' ? Math.min(5, cleanInput.length - 1) : 1;
                for (let tailLen = 1; tailLen <= maxTail; tailLen++) {
                    const splitAt = input.length - tailLen;
                    if (splitAt <= 0 || input[splitAt] === "'") continue;
                    const tailStr = input.slice(splitAt);
                    if (tailStr.includes("'")) continue;
                    const tailGuess = index.singlePrefix.get(tailStr);
                    if (!tailGuess?.length) continue;
                    const headRaw = input.slice(0, splitAt).replace(/'+$/, '');
                    if (!headRaw) continue;
                    const headCode = headRaw.replaceAll("'", '');
                    const headMatches = (mode === 'pinyin' ? userIndex.wordsByCode.get(headCode) : null)
                        || index.wordsByCode.get(headCode);
                    if (headMatches?.length) {
                        const head = headMatches[0];
                        for (const tg of tailGuess.slice(0, 3)) {
                            out.push({
                                text: head.words[0] + tg.text,
                                spelling: `${head.spelling}'${tg.spelling}`,
                                score: tg.score,
                                rankScore: tg.score + 500 + freqBoost(head.words[0] + tg.text) * 80,
                                learned: false,
                                composed: true,
                            });
                        }
                        break;
                    }
                }
            }
            out.sort((a, b) => b.rankScore - a.rankScore);
            return out;
        };

        const hasFullExactNonRare = prefixes.some(p => p.next === input.length && !p.isRareInterjection);
        const hasFullDpNonRare = best[0] && best[0].parts > 1 && best[0].rare === 0;
        const completions = (!hasFullExactNonRare && !hasFullDpNonRare) ? collectCompletions() : [];

        // 1. User-learned exact full matches first, then DP whole-input non-rare composition.
        if (hasFullDpNonRare) {
            add(best[0].text, input.length, best[0].spelling, false, true, false);
        }

        // 2. Exact full matches (sorted by learned + user frequency boost).
        const fullPrefixes = prefixes.filter(p => p.next === input.length && !p.isRareInterjection);
        const partialPrefixes = prefixes.filter(p => p.next < input.length && !p.isRareInterjection);
        const rarePrefixes = prefixes.filter(p => p.isRareInterjection);

        for (const { matches, next } of fullPrefixes) {
            const expanded = [];
            for (const { words, spelling, learned } of matches) {
                for (let wi = 0; wi < words.length; wi++) {
                    const word = words[wi];
                    expanded.push({
                        word,
                        spelling,
                        learned,
                        boost: (learned ? 1_000_000 : 0) + freqBoost(word) * 100 - wi,
                    });
                }
            }
            expanded.sort((a, b) => b.boost - a.boost);
            for (const item of expanded) add(item.word, next, item.spelling, item.learned, false, false);
        }

        // 3. Half-syllable / prefix / 简拼 guesses covering the full input!
        for (const item of completions.slice(0, 12)) {
            add(item.text, input.length, item.spelling, item.learned, !!item.composed, true);
        }

        // 4. Shorter exact prefix matches so the user can always pick the first syllable/word.
        for (const { matches, next } of partialPrefixes) {
            let remaining = 12;
            for (const { words, spelling, learned } of matches) {
                const ordered = userFreq
                    ? [...words.slice(0, remaining)].sort((a, b) => freqBoost(b) - freqBoost(a))
                    : words.slice(0, remaining);
                for (const word of ordered) add(word, next, spelling, learned, false, false);
                remaining -= words.length;
                if (remaining <= 0) break;
            }
        }

        // 5. Fallback rare interjections (e.g. standalone "n" → 嗯) at the very end.
        if (best[0]?.parts > 1 && best[0].rare > 0) {
            add(best[0].text, input.length, best[0].spelling, false, true, false);
        }
        for (const { matches, next } of rarePrefixes) {
            for (const { words, spelling, learned } of matches) {
                for (const word of words.slice(0, 4)) add(word, next, spelling, learned, false, false);
            }
        }

        const topExact = candidates.find(c => !c.partial && c.spelling) || null;
        candidates.preedit = formatPinyinPreedit(
            mode,
            input,
            topExact,
            index.validSyllables,
            index.validPrefixes,
        );
        return candidates;
    };
    lookup.warm = (mode) => {
        if (mode && mode !== indexedMode) {
            index = buildIndex(mode, dictionaryRows());
            indexedMode = mode;
            indexedPhrases = null;
        }
    };
    return lookup;
}
