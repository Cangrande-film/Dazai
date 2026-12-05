//! Grammar points spotted in running text (for the Reader). Each point is a regular expression
//! over the surface text, written to catch the common conjugated forms (〜てしまった counts as
//! 〜てしまう). Explanations are our own, short, learner-oriented.

use regex::Regex;
use std::sync::OnceLock;

pub struct Point {
    pub name: &'static str,
    pub level: &'static str,
    pub meaning: &'static str,
    pub form: &'static str,
    pub example: &'static str,
    pat: &'static str,
}

/// A grammar point found in a text: chars [start, end) of the text, and the point.
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    pub start: usize,
    pub end: usize,
    pub point: usize,
}

macro_rules! p {
    ($pat:expr, $name:expr, $level:expr, $meaning:expr, $form:expr, $ex:expr) => {
        Point { pat: $pat, name: $name, level: $level, meaning: $meaning, form: $form, example: $ex }
    };
}

/// Masu-stem endings: the kana a verb's ます-stem ends in.
const STEM: &str = "[いきぎしちにびみりえけげせぜてでねべめれ]";

pub fn points() -> &'static [Point] {
    static POINTS: OnceLock<Vec<Point>> = OnceLock::new();
    POINTS.get_or_init(|| {
        vec![
            // ---- N5
            p!("[てで]い(?:る|ます|ました|ません|た|ない|なかった|て)", "〜ている", "N5",
               "Ongoing action (is doing) or a resulting state (is married, has gone).",
               "verb て-form + いる", "雨が降っている。It's raining."),
            p!("[てで]ください", "〜てください", "N5", "Please do …", "verb て-form + ください", "ここに名前を書いてください。"),
            p!("ないでください", "〜ないでください", "N5", "Please don't …", "verb ない-form + でください", "写真を撮らないでください。"),
            p!("ましょう(?:か)?", "〜ましょう", "N5", "Let's …; with か: shall I/we …?", "ます-stem + ましょう", "一緒に行きましょう。"),
            p!("ませんか", "〜ませんか", "N5", "Won't you …? (an invitation)", "ます-stem + ませんか", "お茶を飲みませんか。"),
            p!("[てで]も(?:いい|良い|よい|かまわない|構わない|大丈夫)", "〜てもいい", "N5",
               "It's OK to …; may I …?", "verb て-form + もいい", "窓を開けてもいいですか。"),
            p!("[てで]は(?:いけない|いけません|だめ|ダメ|ならない|なりません)|(?:ちゃ|じゃ)(?:いけない|いけません|だめ|ダメ)",
               "〜てはいけない", "N5", "Must not …", "verb て-form + はいけない (casual: 〜ちゃだめ)", "ここで泳いではいけない。"),
            p!("た(?:こと|事)が(?:ある|あります|あった|ない|ありません)", "〜たことがある", "N5",
               "Have (ever) done … (experience)", "verb た-form + ことがある", "富士山に登ったことがある。"),
            p!("ながら", "〜ながら", "N5", "While doing … (two actions at once, same person)", "ます-stem + ながら", "音楽を聞きながら勉強する。"),
            p!("つもり", "〜つもり", "N5", "Intend to …; plan to …", "verb dictionary/ない-form + つもり", "来年日本に行くつもりだ。"),
            p!("[ただ]り[^。]{0,20}?[ただ]り(?:する|します|した|しました|して)", "〜たり〜たりする", "N5",
               "Do things like … and … (a non-exhaustive list of actions)", "verb た-form + り … た-form + り + する",
               "週末は本を読んだり映画を見たりする。"),
            p!("なければ(?:ならない|なりません|いけない|いけません)|なくては(?:ならない|いけない)|なきゃ|なくちゃ",
               "〜なければならない", "N5", "Must …; have to …", "verb ない-stem + なければならない (casual: なきゃ)", "もう帰らなければならない。"),
            p!("が(?:ほしい|欲しい)", "〜がほしい", "N5", "Want (a thing)", "noun + がほしい", "新しいパソコンが欲しい。"),
            p!("でしょう|だろう", "〜でしょう / だろう", "N5", "Probably …; … right?", "plain form + でしょう / だろう", "明日は晴れるでしょう。"),
            p!(r"(?:いきぎしちにびみりえけげせてねべめれ)たい(?:です|と|の|けど)?", "〜たい", "N5",
               "Want to (do)", "ます-stem + たい", "日本へ行きたい。"),
            // ---- N4
            p!("[てで]しま(?:う|った|います|いました|って)|ちゃ(?:う|った|います|って)|じゃ(?:う|った)", "〜てしまう", "N4",
               "Do completely; or (often) do by accident / regrettably", "verb て-form + しまう (casual: 〜ちゃう)", "財布を忘れてしまった。"),
            p!("[てで]お(?:く|いた|きます|きました|いて|こう)", "〜ておく", "N4", "Do in advance; leave as is", "verb て-form + おく",
               "旅行の前にホテルを予約しておく。"),
            p!("[てで]み(?:る|た|ます|ました|よう|たい|て)", "〜てみる", "N4", "Try doing (to see what it's like)", "verb て-form + みる",
               "この料理を食べてみた。"),
            p!("[てで]あ(?:る|った|ります|りました)", "〜てある", "N4", "Has been done (state left by someone's action)",
               "transitive verb て-form + ある", "壁に絵がかけてある。"),
            p!("ように(?:する|した|します|しました|して|なる|なった|なります|なりました)", "〜ようにする / なる", "N4",
               "する: make an effort to …; なる: come to (be able to) …", "verb dictionary/ない-form + ようにする / なる",
               "毎日運動するようにしている。"),
            p!("らしい", "〜らしい", "N4", "Apparently …; I hear …; or: typical of …", "plain form + らしい", "彼は来ないらしい。"),
            p!("みたい(?:だ|です|な|に)?", "〜みたい", "N4", "Seems like …; like … (casual)", "plain form / noun + みたい", "夢みたいだ。"),
            p!("はず", "〜はず", "N4", "Should be …; it's expected that …", "plain form + はず", "彼はもう着いているはずだ。"),
            p!("ばかり", "〜ばかり", "N4", "Nothing but …; or (た-form +) just did", "noun / verb + ばかり", "遊んでばかりいる。"),
            p!("ところ(?:だ|です|に|で|へ)", "〜ところ", "N4", "Just about to / in the middle of / just did (by verb form)",
               "verb + ところだ", "今出かけるところだ。"),
            p!("のに", "〜のに", "N4", "Even though …; despite … (often with frustration)", "plain form + のに", "雨なのに出かけた。"),
            p!("ので", "〜ので", "N4", "Because … (softer than から)", "plain form + ので (な after nouns/な-adj.)", "疲れたので早く寝た。"),
            p!("(?:った|んだ|いた|いだ|した|きた|えた|かった)ら", "〜たら", "N4", "If / when … (then)", "verb/adj. た-form + ら",
               "駅に着いたら電話してください。"),
            p!("[てで](?:あげ(?:る|た|ます|ました)|くれ(?:る|た|ます|ました|ない|ませんか)|もら(?:う|った|います|いました|えますか|えない)|いただ(?:く|いた|きます|けますか))",
               "〜てあげる / くれる / もらう", "N4", "Do for someone / someone does for me / get someone to do",
               "verb て-form + あげる / くれる / もらう", "友達が手伝ってくれた。"),
            p!("かもしれ(?:ない|ません)|かも", "〜かもしれない", "N4", "Might …; maybe …", "plain form + かもしれない", "明日は雨かもしれない。"),
            p!("(?:すぎ|過ぎ)(?:る|た|ます|ました|て)", "〜すぎる", "N4", "Too much; overly …", "ます-stem / adj. stem + すぎる",
               "食べすぎた。"),
            p!("(?:いきぎしちにびみりえけげせてねべめれ)(?:やすい|にくい)", "〜やすい / にくい", "N4", "Easy / hard to …",
               "ます-stem + やすい / にくい", "この本は読みやすい。"),
            p!("[おこごそとのぼもろよ]うと(?:思|おも)", "〜ようと思う", "N4", "I think I'll …; I'm planning to …",
               "volitional form + と思う", "来年、引っ越そうと思う。"),
            p!("ことに(?:する|した|します|しました|して|なる|なった|なります|なりました|なって)", "〜ことにする / なる", "N4",
               "する: decide to …; なる: it's been decided that …", "verb dictionary/ない-form + ことにする / なる",
               "毎朝走ることにした。"),
            p!("ことが(?:できる|できます|できない|できた|できません|できなかった)", "〜ことができる", "N4", "Can …; be able to …",
               "verb dictionary form + ことができる", "漢字を読むことができる。"),
            p!("なさい", "〜なさい", "N4", "Do …! (a firm instruction, parent to child)", "ます-stem + なさい", "早く寝なさい。"),
            p!("ずに", "〜ずに", "N4", "Without doing …", "ない-stem + ずに (する → せずに)", "朝ご飯を食べずに出かけた。"),
            p!("まま", "〜まま", "N4", "As it is; leaving … unchanged", "た-form / noun の + まま", "靴を履いたまま入った。"),
            p!("場合", "〜場合", "N4", "In case of …; when …", "plain form / noun の + 場合", "雨の場合は中止です。"),
            // ---- N3
            p!("わけ(?:だ|です|が|ではない|じゃない|ではありません|にはいかない|にはいきません)", "〜わけ", "N3",
               "That's why / it's not that … / can't very well … (by ending)", "plain form + わけだ / わけではない / わけにはいかない",
               "嫌いなわけではない。"),
            p!("によって|による|により", "〜によって", "N3", "By (means of) …; depending on …; due to …", "noun + によって",
               "国によって習慣が違う。"),
            p!("について|につき", "〜について", "N3", "About …; concerning …", "noun + について", "日本の歴史について話す。"),
            p!("に(?:対して|対する|たいして)", "〜に対して", "N3", "Toward …; in contrast to …", "noun + に対して",
               "先生に対して失礼だ。"),
            p!("として", "〜として", "N3", "As (a role or capacity)", "noun + として", "留学生として日本に来た。"),
            p!("にとって", "〜にとって", "N3", "For … (from someone's point of view)", "noun + にとって", "私にとって大切な本だ。"),
            p!("ため(?:に|の)", "〜ために", "N3", "In order to …; or: because of …", "verb dictionary form / noun の + ために",
               "家を買うために貯金している。"),
            p!("うちに", "〜うちに", "N3", "While …; before (something changes)", "verb / adj. / noun の + うちに",
               "熱いうちに食べてください。"),
            p!("よう(?:だ|です|な|に)", "〜ようだ", "N3", "Seems …; like …", "plain form / noun の + ようだ",
               "誰もいないようだ。"),
            p!("っぽい", "〜っぽい", "N3", "-ish; tends to …", "noun / ます-stem + っぽい", "子供っぽい。"),
            p!("ことは(?:ない|ありません)", "〜ことはない", "N3", "There's no need to …", "verb dictionary form + ことはない",
               "心配することはない。"),
            p!("ばよかった", "〜ばよかった", "N3", "I should have …; I wish I had …", "ば-form + よかった", "もっと勉強すればよかった。"),
            p!("たびに|度に", "〜たびに", "N3", "Every time …", "verb dictionary form / noun の + たびに", "この歌を聞くたびに泣く。"),
            p!("おかげで|おかげだ|せいで|せいだ", "〜おかげで / せいで", "N3", "Thanks to … / because of … (bad result)",
               "plain form / noun の + おかげで / せいで", "雨のせいで試合が中止になった。"),
            p!("くせに", "〜くせに", "N3", "Even though … (critical)", "plain form / noun の + くせに", "知っているくせに教えてくれない。"),
            p!("ほど", "〜ほど", "N3", "To the extent of …; the more …, the more", "plain form / noun + ほど", "死ぬほど疲れた。"),
            p!("さえ", "〜さえ", "N3", "Even …; (〜さえ〜ば) as long as …", "noun + さえ", "名前さえ書けない。"),
            p!("こそ", "〜こそ", "N3", "Precisely …; it's … that (emphasis)", "noun + こそ", "今年こそ合格したい。"),
            p!("としたら|とすれば|としても", "〜としたら / としても", "N3", "Supposing …; even if …", "plain form + としたら",
               "行くとしたら、いつがいい？"),
            p!("べき", "〜べき", "N3", "Should …; ought to …", "verb dictionary form + べき (する → すべき)", "約束は守るべきだ。"),
            p!("っけ", "〜っけ", "N3", "… was it? (trying to remember)", "plain past / だ + っけ", "会議は何時だっけ。"),
            p!("ずつ", "〜ずつ", "N3", "… each; … at a time", "quantity + ずつ", "少しずつ上手になる。"),
            // ---- N2
            p!("に(?:違|ちが)いない", "〜に違いない", "N2", "Must be …; surely …", "plain form + に違いない", "彼が犯人に違いない。"),
            p!("に(?:すぎ|過ぎ)ない", "〜に過ぎない", "N2", "Nothing more than …; merely …", "plain form / noun + に過ぎない",
               "それは噂に過ぎない。"),
            p!("ものだ|ものです|もんだ", "〜ものだ", "N2", "Should (by nature); used to …; how …! (by context)",
               "plain form + ものだ", "子供の頃はよく遊んだものだ。"),
            p!("つつ", "〜つつ", "N2", "While …; (つつも) although …", "ます-stem + つつ", "悪いと知りつつ、やってしまった。"),
            p!("を(?:通じて|通して)", "〜を通じて", "N2", "Through …; throughout …", "noun + を通じて", "友人を通じて知り合った。"),
            p!("にかけて", "〜にかけて", "N2", "From … through … (a span)", "noun から noun + にかけて", "夏から秋にかけて忙しい。"),
            p!("をはじめ|を始め", "〜をはじめ", "N2", "Starting with …; including …", "noun + をはじめ", "東京をはじめ、大都市は物価が高い。"),
            p!("をめぐ(?:って|る)", "〜をめぐって", "N2", "Concerning … (a dispute or debate)", "noun + をめぐって",
               "遺産をめぐって争う。"),
            p!("に関し(?:て|ては)|に関する", "〜に関して", "N2", "Regarding … (formal について)", "noun + に関して",
               "この件に関して質問がある。"),
            p!("わりに|割に", "〜わりに", "N2", "Considering …; for (someone/something) …", "plain form / noun の + わりに",
               "値段のわりにおいしい。"),
            p!("に沿(?:って|う|った)", "〜に沿って", "N2", "Along …; in line with …", "noun + に沿って", "川に沿って歩く。"),
            p!("次第", "〜次第", "N2", "As soon as …; depending on …", "ます-stem / noun + 次第", "着き次第、連絡します。"),
            p!("かね(?:ない|ません|る|ます)", "〜かねない / かねる", "N2", "かねない: might well (bad); かねる: can't (politely)",
               "ます-stem + かねない / かねる", "その言い方は誤解を招きかねない。"),
            p!("ざるを(?:得|え)ない", "〜ざるを得ない", "N2", "Have no choice but to …", "ない-stem + ざるを得ない (する → せざるを得ない)",
               "行かざるを得ない。"),
            p!("ものの", "〜ものの", "N2", "Although …", "plain form + ものの", "買ったものの、一度も使っていない。"),
            p!("あげく|挙げ句", "〜あげく", "N2", "After (a lot of) …, in the end", "た-form / noun の + あげく",
               "迷ったあげく、やめた。"),
            p!("(?:恐|おそ)れがある", "〜おそれがある", "N2", "There's a risk that …", "verb dictionary form / noun の + おそれがある",
               "台風が来るおそれがある。"),
            p!("にしては", "〜にしては", "N2", "For … (contrary to expectation)", "plain form / noun + にしては",
               "初めてにしては上手だ。"),
            p!("からといって", "〜からといって", "N2", "Just because … (doesn't mean)", "plain form + からといって",
               "高いからといって、いいとは限らない。"),
            p!("(?:ばかり|だけ)でなく", "〜ばかりでなく", "N2", "Not only … but also", "plain form / noun + ばかりでなく",
               "英語だけでなく中国語も話せる。"),
            p!("に加え(?:て)?", "〜に加えて", "N2", "In addition to …", "noun + に加えて", "雨に加えて風も強い。"),
            p!("と(?:共|とも)に", "〜とともに", "N2", "Together with …; as …, (also)", "noun / verb + とともに",
               "年をとるとともに体が弱くなる。"),
        ]
    })
}

fn regexes() -> &'static [Option<Regex>] {
    static RES: OnceLock<Vec<Option<Regex>>> = OnceLock::new();
    RES.get_or_init(|| {
        points()
            .iter()
            .map(|p| Regex::new(&p.pat.replace("(?:いきぎしちにびみりえけげせてねべめれ)", STEM)).ok())
            .collect()
    })
}

/// Grammar points in `text`, as char ranges; where two overlap, the longer one wins.
pub fn find(text: &str) -> Vec<Mark> {
    // Byte offset → char index.
    let char_at: Vec<usize> = {
        let mut v = vec![0; text.len() + 1];
        let mut n = 0;
        for (b, _) in text.char_indices() {
            v[b] = n;
            n += 1;
        }
        v[text.len()] = n;
        v
    };
    let mut all: Vec<Mark> = Vec::new();
    for (i, re) in regexes().iter().enumerate() {
        let Some(re) = re else { continue };
        for m in re.find_iter(text) {
            all.push(Mark { start: char_at[m.start()], end: char_at[m.end()], point: i });
        }
    }
    all.sort_by_key(|m| (m.start, std::cmp::Reverse(m.end - m.start)));
    let mut out: Vec<Mark> = Vec::new();
    for m in all {
        if out.last().is_none_or(|l| m.start >= l.end) {
            out.push(m);
        } else if let Some(l) = out.last_mut() {
            if m.end - m.start > l.end - l.start && m.start == l.start {
                *l = m;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(t: &str) -> Vec<&'static str> {
        find(t).iter().map(|m| points()[m.point].name).collect()
    }

    #[test]
    fn spots_patterns() {
        assert!(regexes().iter().all(|r| r.is_some()), "a pattern doesn't compile");
        assert_eq!(names("財布を忘れてしまった。"), vec!["〜てしまう"]);
        assert_eq!(names("日本へ行きたい。"), vec!["〜たい"]);
        assert!(names("冷たい水").is_empty());
        assert_eq!(names("もう帰らなければならない。"), vec!["〜なければならない"]);
        assert_eq!(names("嫌いなわけではない。"), vec!["〜わけ"]);
        let m = find("雨が降っている。");
        assert_eq!((m[0].start, m[0].end), (4, 7));
    }
}
