# Dazai

A personal Japanese vocabulary SRS app (Rust + egui, Windows). The user sees a Japanese word and
types its **reading in hiragana** with the Windows Japanese IME; it is then graded Anki-style with
two buttons (Again / Good). The user is an N4-level learner: everything in JLPT N5–N4 and the
Kaishi 1.5k deck counts as already known.

## Build and run

```bash
cargo run --release          # normal use
cargo test                   # unit tests (scheduling, answer checking, pitch, text extraction)
cargo test -- --ignored      # also hits Tatoeba / Jisho / frequency list (needs network)
```

- `dist/Dazai.exe` is a standalone copy for the user (git-ignored): build with
  `cargo build --release --target-dir target/dist-build` and copy the exe. Fonts, the JLPT table
  and the decks are compiled in, so the exe works on its own.
- Installer: `installer/dazai.iss` (Inno Setup 6, at `%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe`)
  packs `dist/Dazai.exe` into `dist/DazaiSetup.exe`: per-user install to
  `%LOCALAPPDATA%\Programs\Dazai`, Start menu + optional desktop shortcut, no admin. It never
  touches `%APPDATA%\Dazai` (not even on uninstall) and copies `progress.json` to
  `progress.before-install.json` first. Bump `AppVersion` there with Cargo.toml.
- The user often has the app open, which locks `target/release/dazai.exe`. Build into another
  `--target-dir` (or `cargo check`) instead of killing their window.
- Git: the repo is on an exFAT drive, so run git as `git -c safe.directory=G:/Japanapp …`
  (don't change the global config).

## Layout

| File | What it does |
|---|---|
| `src/main.rs` | Window setup, fonts (EB Garamond for Latin, Klee One for Japanese, Yu Gothic fallback; `KLEE_Y_OFFSET` aligns baselines), dark style. `max_passes = 1` is required: egui multipass replayed key input and one Enter answered many cards. |
| `src/app.rs` | All UI and app state (big file). Screens: Study (session menu → asking → revealed), Browse, Add (single word / from text), Reader, Conjugate, Pitch, Stats, Settings, plus the word-graph overlay window. |
| `src/srs.rs` | Settings and scheduling. Default is Bunpro-style: SRS stages with fixed hour intervals (`DEFAULT_STAGE_HOURS`: 4h…1y), due times rounded up to the hour (`ceil_hour`), +1 stage when right, -1 when wrong (-2 from stage 7). Anki-style SM-2 is the alternative (`Scheduler::Anki`). Cards from the Anki scheduler get a stage derived from their interval (`stage_of`). |
| `src/check.rs` | Answer checking with a `Leniency` (srs.rs): `Exact`, `SoundAlike` (compares how readings sound, `sound`: voicing か/が, long vowels, っ, small kana ignored; any other sound difference is wrong) or `OneKana` (also one wrong/missing/extra kana, readings of 3+ kana). Settings: Strict (always exact) or Graduated (default; old "Relaxed" saves map to it): `Leniency::for_stage`: Beginner stages 0–3 OneKana, Adept/Seasoned 4–9 SoundAlike, Expert/Mastered 10+ Exact. A forgiven slip that is another JMdict word is wrong. |
| `src/storage.rs` | Deck loading (bundled decks + `decks/` folders), card ids (`word|first reading`), progress file, user cards. |
| `src/jmdict.rs` | Offline dictionary: JMdict bundled as `assets/jmdict.tsv.gz` (built from jmdict-simplified by a converter script; CC BY-SA 4.0, see `assets/JMdict-LICENSE.txt`). Loaded once (`preload` at startup, ~100 MB RAM); `search` (Japanese exact/prefix, `*学*` wildcards, English with first-meaning ranking, romaji→kana), `lookup`, `contains`, `words_with_kanji`. |
| `src/examples.rs` | Bundled example sentences: Tanaka Corpus (Tatoeba, CC BY 2.0 FR) as `assets/examples.tsv.gz`, up to 5 per word with the exact surface form to highlight; `for_word` also tries the word's other JMdict spellings. ~92% of the user's cards are covered; `dict::sentences` falls back to Tatoeba online, and is requested as soon as a card is shown. |
| `src/dict.rs` | Data sources: `search`/`words_with_kanji` wrap jmdict.rs; network (blocking, worker threads): kanjiapi.dev, JapanesePod101 audio, Kanjium pitch data, Tatoeba sentences, frequency list; `generate_session` (frequency order, JMdict headwords only). |
| `src/extract.rs` | Splits pasted text and example sentences into words: longest match (up to 12 chars) against every spelling and reading in the bundled JMdict (`jmdict::is_key`) plus a deinflection table; a trailing は/を glued on by a set phrase (今日は) is split off; also katakana words and reduplicated onomatopoeia. ~0.15 ms/sentence. |
| `src/conjugate.rs` | Verb/adjective conjugation on (surface, reading) pairs: `classify` (from card notes POS), `conjugate(word, Form)` → accepted answers (canonical first). Forms: plain/polite × negative × past, て, progressive, desire, volitional, potential, imperative, passive, causative. Test `whole_known_deck` conjugates every known word. |
| `src/reader.rs` | Reader tab data: fetch a page (`fetch`: syosetu / Aozora Bunko / NHK containers or a prose-line fallback, Shift_JIS/EUC-JP decoding, next-chapter link, page links for index pages), paste, EPUB (zip: container → opf → spine) / PDF (pdf-extract) / TXT; library in `%APPDATA%\Dazai\reader` (`library.json` + `<id>.txt`, one paragraph per line, position = paragraph index); `paginate`. NHK Easy can't be fetched (JS + consent page): the app says to paste instead. |
| `src/grammar.rs` | Grammar pattern spotting: ~85 N5–N2 points (name, level, meaning, form, example, regex); `find(text)` returns char ranges, longest match wins. Our own short explanations. |
| `src/pitch.rs` | Draws readings with their pitch-accent line. |
| `src/graph.rs` | Force-directed word graph (spatial-grid repulsion) used by the per-word graph overlay. |
| `src/levels.rs` | JLPT word/kanji level table compiled in from `data/jlpt.json`. |
| `src/audio.rs` | rodio MP3 playback at `settings.volume` (top-bar slider; 0 = silent, no autoplay). |
| `build.rs` | Embeds `assets/dazai.ico` (portrait of Osamu Dazai) as the exe icon via winresource (needs the Windows SDK's rc.exe; failure is only a warning). The window icon is `assets/icon.png`. |

## Data

- `decks/known.json` (`"known": true`): 2,095 cards = JLPT N5+N4 (Jisho's JLPT tags, kana words
  included) + Kaishi 1.5k (meanings from Jisho at build time). Cards from a known deck with no saved state start
  as passed reviews spread over 2–6 months (`init_known_cards`). Bunpro's N5/N4 lists aren't
  public, so the standard JLPT lists stand in for them.
- `decks/starter.json`: small word bank.
- Deck format: `{name, known?, cards: [{word, readings: [hiragana], meaning, notes, priority?}]}`.
  `notes` starts with level tags like `N5 · noun` or `Kaishi · N4 · verb (godan)`.
- `data/jlpt.json`: word lists N5–N1 (kanji words only) and kanji per level (kanji-data).
- User data lives in `%APPDATA%\Dazai`:
  - `progress.json`: settings and card states (compact JSON, written atomically; a daily copy
    goes to `progress.json.bak`). If it exists but can't be parsed, it's copied to
    `progress.bad-<time>.json` and saving is blocked (`save_blocked`) so it's never overwritten.
  - `reviews.jsonl`: append-only answer history (old `log` arrays in progress.json are migrated).
  - `decks\my_words.json`: cards the user added.
  - Caches: `accents.txt`, `frequency.txt`, `kanji.json`, `audio\`, `sentences\`.
  - Close the app before editing `progress.json`, or it writes its in-memory state back over your change.

## Behaviour worth knowing

- **Study menu** (two columns; window 1040×740 by default): (1) "Learning session": choose how many due reviews to do (all by default,
  ghosts included; `Session::Srs.reviews_left`), plus optional new words from the word bank (as
  added or random; priority first) or generated (N words from the frequency list, K sharing a
  known kanji, confirmed on Jisho). (2) "Drilling session" (random study) of passed cards, filterable by JLPT level /
  "other": a set number of words, or timed (1–60 min, `Session::Casual.deadline`; misses don't come back
  during the run, the end screen offers to review them untimed). Casual sessions never change
  stages but do feed ghosts, and end with a stats summary. (3) Leeches.
- **Bunpro-style sessions**: reviews due now (hourly batches), then new words; a missed word
  goes into the session's `retry` queue and comes back until answered right, and only its first
  answer changes the stage. Menu shows the next batch; Stats has an hourly 24h forecast and
  Bunpro's stage groups (Beginner/Adept/Seasoned/Expert/Mastered).
- **Custom decks** (Study menu, 4th box): `decks/custom/names.json` (400: given names with
  male/female/unisex + surnames, ordered by frequency: surnames by national ranking interleaved 1:4
  with given names in judgement bands, since no open given-name frequency list exists),
  `history.json` (100 figures, `description` + `image` = Commons file), `geography.json` (200:
  prefectures, regions, cities, districts, islands, mountains, rivers, lakes, seas, landmarks).
  Bundled via `storage::CUSTOM_DECKS`; card ids `custom<n>|word|reading`, `Card.deck = Some(n)`.
  Own sessions (`Session::Srs.custom`, `scope()`/`in_scope()`), same stages but scheduled by day
  (`round_to_day` in `grade`: due → start of its study day, never before tomorrow); never in vocab
  counts, stats, drilling, leeches, graphs, word underlining; no English → Japanese; new custom
  cards don't use the daily new-word count. Answer screen shows description + portrait and the kanji block,
  no example sentences. Portraits: `assets/portraits.zip` (`<word>.jpg`, 300 px), credits in
  `assets/PORTRAITS-CREDITS.txt`; 卑弥呼 and 世阿弥 have none.
  Places have a locator map (`japan_map_ui`): `map: {lat, lon, prefs}` per card (coordinates from
  ja.wikipedia + hand fixes, prefecture by point-in-polygon; regions/rivers list their prefectures),
  outlines `assets/japan_map.json` = Natural Earth admin-1 (public domain), simplified to 0.015° and
  ear-clip triangulated at build time (scratch scripts, not in the repo).
  **The user may ask for more names later**: append to names.json keeping the frequency order
  (check readings; notes one of male/female/unisex/surname).
- **Ghost reviews** (Bunpro): a miss in a normal review leaves `CardState.ghost`; ghosts come
  due 1d, 3d, 1w later (`GHOST_HOURS`), are picked after due reviews (`Slot::Ghost`) and only move
  the ghost, never the stage. A wrong ghost restarts it. Random study and leech practice
  (casual sessions) feed ghosts too: a miss starts one, a right answer clears a due ghost step.
- **Leeches**: words with `lapses >= leech_threshold` (default 4). Tagged while studying, listed
  on the menu (with a casual "Practise N leeches" session of the `leech_count` most-missed, default
  10) and in Stats ("forgive" resets lapses).
  Redemption (`redeem_leech`): each first-try right answer (not a session retry; in casual
  sessions, the word's first answer that session) takes one off `lapses`; `CardState.leech` keeps
  it a leech below the threshold until lapses reach 0. Clearing one shows a green "Leech cleared!" banner for 4 s
  (`leech_cleared`).
- **Stats › JLPT**: per-level word bars coloured by stage group, kanji bars amber, a Total row,
  and an "Other" row counting known words outside the JLPT lists (`card_level == 5`).
- **Conjugate tab**: drill like wkdonc.github.io/conjugation/drill.html, built only from passed
  words: given form → target form, typed in kanji or kana, no effect on scheduling.
- **Pitch tab** (`pitch_ui`, like kotu.io's minimal-pairs test): a passed word's JapanesePod101
  recording plays, you pick its accent from the reading drawn with each pitch line (number keys, Space replays,
  Enter next). "All words" offers every position; "Minimal pairs" only words whose reading has other
  accents in Kanjium (`by_reading`), offering just those. Heiban/odaka confusion counts as right
  (they sound the same in isolation). Words without a recording are skipped. Tally per pattern; no
  scheduling. After answering, Play/Next, the verdict and the word (kanji, pitch, meaning, stage) sit
  above the options, which scroll.
- **English → Japanese**: `choose_reverse` asks a review the other way (meaning shown, type the
  word in kana or kanji) for `reverse_percent` (learning) / `drill_reverse_percent` (drilling),
  sliders on the Study page (default 30%), of words at `reverse_min_stage`
  (default 5) or higher. Decided once per card per session (`directions`), replacing the normal
  question, so no extra reviews. A wrong answer that's a JMdict word sharing a gloss
  (`shares_gloss`) gets a "different word, try again" hint instead of a miss. Words with kanji must be
  answered with kanji (any kanji spelling from JMdict counts); the right reading typed in kana
  only gets a "now write it with kanji" hint, never a miss.
- **Session progress**: while asking, a thin bar and a percentage show how far the session is
  (`session_progress`: words finished / finished + still to do; a missed word stays "to do" until
  answered right; timed drilling shows elapsed time).
- **Answering**: Enter submits. The IME uses Enter to commit, so an Enter that ends a composition
  is ignored. Esc = "don't know" (reveals, counts as wrong); a 2+ kana composition wiped without a
  commit is also treated as Esc. Kana-only words have no typing step: reveal, then self-grade.
- **Type it out** (`retype_misses`, Settings, off by default): after a miss the answer screen
  asks you to type the shown reading (or the word) before continuing; Space doesn't skip it. Not in timed drilling.
- **Answer screen**: reading with pitch and audio, meaning, Tatoeba examples, per-kanji block
  ("You've studied" with hover summaries, "More words" from Jisho with Add). Clicking the word
  opens its graph, with a Distance slider for how many shared-kanji steps to show.
- **Examples on the answer screen**: split into words once per card (`extract::tokenize_with`, ~0.3 ms/sentence, cached in `example_tokens`); words the user has studied are underlined with a hover summary and click-for-graph; the tested word is amber.
- **Add › From text**: pasted text is shown with words in red (can add) or yellow (in deck);
  hover for a summary, click red to add, click yellow for its graph.
- **Reader tab**: library (fetch URL, open EPUB/PDF/TXT or drop a file, paste), then pages sized to
  the window (`reader_font` A−/A+, ←/→/PageUp/PageDown, page number box, "Next chapter ›" on
  syosetu). Same word view as From text (`word_text_ui`, shared), plus grammar patterns in blue
  with a hover card and a "Grammar:" chip row per page. Tokens/words/marks cached per page.
- **The Claude desktop app is sandboxed (MSIX):** files the agent writes under `%APPDATA%\Dazai` go to
  `%LOCALAPPDATA%\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Roaming\Dazai`, and from then on the
  agent sees that stale private copy instead of the real file (a 2026-12-04 progress.json shadows the
  real one). Don't trust the agent's view of the user's data files or write them; ask the user, or
  use Settings › "Copy my data files to the clipboard".
- `DAZAI_DATA` env var overrides the data folder (testing a build without touching real progress).
- **Networking** uses native-tls (schannel): rustls failed because antivirus HTTPS scanning
  re-signs certificates.

## User preferences

- Minimalist dark design, Garamond for Latin text, Klee One for Japanese.
- Prefers open data sources with attribution (JMdict, bundled offline; Tatoeba CC BY 2.0 FR, Kanjium CC BY-SA,
  JapanesePod101 audio, kanji-data, Leeds frequency list, Kaishi).
- Testing: the agent can't see or hear everything. Audio playback and real IME typing must be
  checked by the user, and posted mouse clicks don't reach the app unless its window is in front.
