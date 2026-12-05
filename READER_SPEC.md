# Reader tab: plan

**Status (2026-12-05): built (v0.3.0).** Not done yet: furigana for unknown words, a "words on this page"
side list, line-spacing control, ruby kept as furigana. NHK Easy needs JavaScript and a consent page, so
it's paste-only.

The user's idea (2026-12-04): turn Add › From text into a full **Reader** tab. Add › From text is
already good for reading: words coloured red (new) / yellow (in deck), hover summaries, related
kanji, click to add.

## Sources
- **Paste** text (as now).
- **Web fetch**: syosetu (yomou.syosetu.com; use the official Narou API / ncode pages, chapter by
  chapter), NHK News Web Easy (news.web.nhk/news/easy/), and other open newspapers. Strip to the
  article text; keep ruby as furigana if present. Respect site terms; fetch for personal reading
  only, on worker threads, with a cache.
- **EPUB** (e.g. the `epub` crate: spine order, XHTML → text, keep ruby).
- **PDF** (e.g. `pdf-extract`; Japanese vertical text may extract poorly, so warn).

## Reader features
- Real pagination sized to the window (not one long scroll); page x / y; ←/→ keys; jump to page.
- Remember position per document; a library list of opened texts.
- Font size, line spacing, optional furigana for unknown words.
- Same word tokenisation and hover as From text (extract.rs + JMdict), cached per page.
- Click to add, plus a "words on this page" side list.

## Grammar dictionary
The user wants a grammar-point reference while reading. Bunpro and DOJG aren't open. Check
licences before bundling: Tae Kim's guide (CC BY-NC-SA, personal use OK), Wiktionary grammar
entries (CC BY-SA), JMdict expressions (`exp` entries). Ideal: detect grammar patterns in the
sentence (〜てしまう, 〜わけではない…) and link to an entry.

**Decided (2026-12-04): the user wants pattern spotting.** While reading, grammar patterns in
the text are detected and marked (e.g. a subtle underline or margin marker); hovering or clicking
shows the grammar point: meaning, formation, JLPT level, an example. Build a pattern table
(surface regex over the tokenised text, conjugation-aware like extract.rs's deinflection) for
N5–N2 points first; write the explanations ourselves or from an openly licensed source.
