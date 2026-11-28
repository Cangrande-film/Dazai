//! Finds dictionary words in a pasted Japanese text: longest match against every spelling and
//! reading in the bundled JMdict, with a small deinflection table so conjugated verbs and
//! adjectives map to their dictionary form.

use crate::dict::is_kanji;

/// A word found in the text.
#[derive(Clone, Debug)]
pub struct Found {
    /// Dictionary form.
    pub word: String,
    pub reading: String,
    pub count: usize,
}

/// (inflected ending, dictionary ending). Applied up to twice, so e.g. 食べませんでした → 食べます → 食べる.
const RULES: &[(&str, &str)] = &[
    // polite
    ("ませんでした", "ます"), ("ました", "ます"), ("ません", "ます"), ("ましょう", "ます"), ("まして", "ます"),
    ("ます", "る"), ("います", "う"), ("きます", "く"), ("ぎます", "ぐ"), ("します", "す"), ("ちます", "つ"),
    ("にます", "ぬ"), ("びます", "ぶ"), ("みます", "む"), ("ります", "る"),
    // desire / while
    ("たい", "る"), ("いたい", "う"), ("きたい", "く"), ("ぎたい", "ぐ"), ("したい", "す"), ("ちたい", "つ"),
    ("びたい", "ぶ"), ("みたい", "む"), ("りたい", "る"), ("たかった", "たい"), ("たくない", "たい"),
    ("ながら", "る"), ("いながら", "う"), ("きながら", "く"), ("しながら", "す"), ("みながら", "む"), ("りながら", "る"),
    // te / ta
    ("て", "る"), ("た", "る"), ("って", "う"), ("って", "つ"), ("って", "る"), ("った", "う"), ("った", "つ"), ("った", "る"),
    ("んで", "ぬ"), ("んで", "ぶ"), ("んで", "む"), ("んだ", "ぬ"), ("んだ", "ぶ"), ("んだ", "む"),
    ("いて", "く"), ("いた", "く"), ("いで", "ぐ"), ("いだ", "ぐ"), ("して", "す"), ("した", "す"),
    ("って", "く"), ("った", "く"), // 行く
    ("ている", "て"), ("ていた", "て"), ("てる", "て"), ("ていない", "て"), ("てしまう", "て"), ("ちゃう", "る"),
    ("ています", "て"), ("ていました", "て"), ("てください", "て"), ("てある", "て"), ("ておく", "て"),
    ("でいる", "で"), ("でいた", "で"), ("でください", "で"),
    // negative
    ("ない", "る"), ("わない", "う"), ("かない", "く"), ("がない", "ぐ"), ("さない", "す"), ("たない", "つ"),
    ("なない", "ぬ"), ("ばない", "ぶ"), ("まない", "む"), ("らない", "る"), ("なかった", "ない"), ("なくて", "ない"),
    ("ず", "る"), ("わず", "う"), ("かず", "く"), ("さず", "す"), ("まず", "む"), ("らず", "る"),
    // conditional / volitional / potential / passive / causative
    ("れば", "る"), ("えば", "う"), ("けば", "く"), ("げば", "ぐ"), ("せば", "す"), ("てば", "つ"), ("べば", "ぶ"), ("めば", "む"),
    ("たら", "た"), ("だら", "だ"),
    ("よう", "る"), ("おう", "う"), ("こう", "く"), ("ごう", "ぐ"), ("そう", "す"), ("とう", "つ"), ("ぼう", "ぶ"), ("もう", "む"), ("ろう", "る"),
    ("られる", "る"), ("させる", "る"), ("れる", "る"), ("える", "う"), ("ける", "く"), ("げる", "ぐ"), ("せる", "す"),
    ("てる", "つ"), ("べる", "ぶ"), ("める", "む"), ("われる", "う"), ("かれる", "く"), ("される", "す"), ("まれる", "む"), ("られる", "る"),
    // i-adjectives
    ("く", "い"), ("かった", "い"), ("くない", "い"), ("くて", "い"), ("ければ", "い"), ("さ", "い"), ("そう", "い"),
    ("くなかった", "い"), ("かったら", "い"),
    // suru nouns: 勉強する → 勉強
    ("する", ""), ("します", ""), ("した", ""), ("して", ""), ("しない", ""), ("しました", ""), ("している", ""), ("される", ""),
    ("できる", ""),
];

fn deinflect(s: &str) -> Vec<String> {
    let mut out = vec![s.to_string()];
    let mut frontier = vec![s.to_string()];
    for _ in 0..3 {
        let mut next = Vec::new();
        for f in &frontier {
            for (from, to) in RULES {
                if let Some(stem) = f.strip_suffix(from) {
                    if stem.is_empty() {
                        continue;
                    }
                    let cand = format!("{stem}{to}");
                    if !out.contains(&cand) {
                        out.push(cand.clone());
                        next.push(cand);
                    }
                }
            }
        }
        frontier = next;
    }
    out
}

const MAX_LEN: usize = 12;

/// A piece of the text: either a dictionary word with kanji (`base` = its dictionary form)
/// or plain text.
#[derive(Clone, Debug)]
pub struct Token {
    pub text: String,
    pub base: Option<String>,
}

/// Splits `text` into tokens, longest dictionary match first; words worth a card get a `base`.
pub fn tokenize(text: &str) -> Vec<Token> {
    tokenize_with(text, &worth_learning)
}

/// Like `tokenize`, but `keep` decides which dictionary words get a `base`.
pub fn tokenize_with(text: &str, keep: &dyn Fn(&str) -> bool) -> Vec<Token> {
    tokenize_in(text, &crate::jmdict::is_key, keep)
}

/// Particles that JMdict sometimes glues onto a word as a set phrase (今日は = こんにちは);
/// in running text the word without them is meant.
const TRAILING_PARTICLES: [char; 2] = ['は', 'を'];

/// The tokenizer, with the dictionary passed in (`is_word`) so tests can use a small one.
fn tokenize_in(text: &str, is_word: &dyn Fn(&str) -> bool, keep: &dyn Fn(&str) -> bool) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<Token> = Vec::new();
    let mut plain = String::new();
    let mut i = 0;
    while i < chars.len() {
        let mut best: Option<(usize, String)> = None;
        if is_japanese(chars[i]) {
            let max = MAX_LEN.min(chars.len() - i);
            for len in (1..=max).rev() {
                let sub: String = chars[i..i + len].iter().collect();
                if !sub.chars().all(is_japanese) {
                    continue;
                }
                if let Some(base) = deinflect(&sub).into_iter().find(|c| is_word(c)) {
                    best = Some((len, base));
                    break;
                }
            }
            // 今日は → 今日 + は, when the shorter one is a word with kanji too.
            if let Some((len, base)) = &best {
                let len = *len;
                if len >= 2 && base.chars().any(is_kanji) && TRAILING_PARTICLES.contains(&chars[i + len - 1]) {
                    let shorter: String = chars[i..i + len - 1].iter().collect();
                    if shorter.chars().any(is_kanji) && is_word(&shorter) {
                        best = Some((len - 1, shorter));
                    }
                }
            }
        }
        // Unknown katakana runs (loanwords) count as words too.
        if best.is_none() && is_katakana(chars[i]) {
            let len = chars[i..].iter().take_while(|c| is_katakana(**c)).count();
            let run: String = chars[i..i + len].iter().collect();
            best = Some((len, run));
        }
        match best {
            Some((len, base)) if keep(&base) => {
                if !plain.is_empty() {
                    out.push(Token { text: std::mem::take(&mut plain), base: None });
                }
                out.push(Token { text: chars[i..i + len].iter().collect(), base: Some(base) });
                i += len;
            }
            Some((len, _)) => {
                plain.extend(&chars[i..i + len]);
                i += len;
            }
            None => {
                plain.push(chars[i]);
                i += 1;
            }
        }
    }
    if !plain.is_empty() {
        out.push(Token { text: plain, base: None });
    }
    out
}

/// The distinct words among `tokens`, in order of first appearance.
pub fn words_of(tokens: &[Token]) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    for t in tokens {
        let Some(base) = &t.base else { continue };
        match found.iter_mut().find(|f| &f.word == base) {
            Some(f) => f.count += 1,
            None => {
                let reading = crate::jmdict::lookup(base, None).map(|e| e.reading).unwrap_or_default();
                found.push(Found { word: base.clone(), reading, count: 1 });
            }
        }
    }
    found
}

fn is_katakana(c: char) -> bool {
    matches!(c, '\u{30A1}'..='\u{30FA}' | 'ー')
}

/// Words worth offering as cards: anything with kanji, katakana words, and repeated-sound
/// onomatopoeia like どきどき (plain hiragana is mostly grammar).
pub fn worth_learning(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    if chars.iter().any(|c| is_kanji(*c)) {
        return true;
    }
    if chars.len() >= 2 && chars.iter().all(|c| is_katakana(*c)) && chars.iter().any(|c| *c != 'ー') {
        return true;
    }
    let n = chars.len();
    n >= 4 && n % 2 == 0 && chars[..n / 2] == chars[n / 2..]
}

fn is_japanese(c: char) -> bool {
    is_kanji(c) || matches!(c, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}' | 'ー' | '々')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deinflects_common_forms() {
        assert!(deinflect("食べました").contains(&"食べる".to_string()));
        assert!(deinflect("書いて").contains(&"書く".to_string()));
        assert!(deinflect("読んでいる").contains(&"読む".to_string()));
        assert!(deinflect("高くない").contains(&"高い".to_string()));
        assert!(deinflect("勉強します").contains(&"勉強".to_string()));
    }

    /// How long splitting real example sentences takes, and how it splits a few texts.
    /// Run: cargo test --release timing -- --ignored --nocapture
    #[test]
    #[ignore]
    fn timing() {
        crate::jmdict::preload();
        let words = ["食べる", "学校", "勉強", "行く", "見る", "大きい", "新しい", "電車", "友達", "仕事"];
        let mut sentences: Vec<String> =
            words.iter().flat_map(|w| crate::examples::for_word(w, 5)).map(|s| s.jp).collect();
        let keep = |w: &str| w.chars().count() >= 2 || w.chars().any(is_kanji);
        let start = std::time::Instant::now();
        let rounds = 20;
        let mut n = 0;
        for _ in 0..rounds {
            for s in &sentences {
                n += tokenize_with(s, &keep).len();
            }
        }
        let per = start.elapsed().as_secs_f64() * 1000.0 / (rounds * sentences.len()) as f64;
        println!("{} sentences, {n} tokens; {per:.3} ms per sentence", sentences.len());
        sentences.truncate(4);
        sentences.extend(SAMPLES.iter().map(|s| s.to_string()));
        for s in &sentences {
            let t: Vec<String> = tokenize(s)
                .iter()
                .map(|t| match &t.base {
                    Some(b) if *b == t.text => format!("[{b}]"),
                    Some(b) => format!("[{}→{b}]", t.text),
                    None => t.text.clone(),
                })
                .collect();
            println!("{}", t.join(""));
        }
    }

    const SAMPLES: [&str; 4] = [
        "政府は来年度の予算案を閣議決定した。経済成長率の見通しを引き下げ、消費者物価指数も上昇している。",
        "今日は図書館で日本語の勉強をしていました。",
        "彼は気を付けて、静かに部屋に入った。窓の外では雨が降り続いていた。",
        "人工知能の研究者たちは、自然言語処理の新しい手法を発表した。",
    ];

    /// Compounds come out whole, conjugated words map to their dictionary form, and a set
    /// phrase like 今日は is split back into word + particle (uses the bundled JMdict).
    #[test]
    fn real_dictionary() {
        let words = |t: &str| -> Vec<String> { words_of(&tokenize(t)).into_iter().map(|f| f.word).collect() };
        let w = words(SAMPLES[0]);
        for x in ["政府", "来年度", "予算案", "閣議決定", "見通し", "上昇"] {
            assert!(w.iter().any(|y| y == x), "{x} missing from {w:?}");
        }
        let w = words(SAMPLES[1]);
        assert_eq!(w[0], "今日", "{w:?}");
        for x in ["図書館", "日本語", "勉強"] {
            assert!(w.iter().any(|y| y == x), "{x} missing from {w:?}");
        }
        let w = words(SAMPLES[3]);
        for x in ["人工知能", "研究者", "手法", "発表"] {
            assert!(w.iter().any(|y| y == x), "{x} missing from {w:?}");
        }
    }

    #[test]
    fn finds_words() {
        let dict = ["昨日", "図書館", "本", "読む", "で", "を"];
        let is_word = |s: &str| dict.contains(&s);
        let find = |t: &str| -> Vec<String> {
            tokenize_in(t, &is_word, &worth_learning).into_iter().filter_map(|t| t.base).collect()
        };
        assert_eq!(find("昨日、図書館で本を読みました。"), vec!["昨日", "図書館", "本", "読む"]);
        assert_eq!(find("ドキドキして、わくわくするコーヒー。"), vec!["ドキドキ", "コーヒー"]);
    }
}
