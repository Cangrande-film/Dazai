use crate::audio::Player;
use crate::check::{self, Verdict};
use crate::conjugate::{self as conj, Class, Form, Kind, Pair, Word, KINDS};
use crate::dict::{self, Entry, KanjiInfo, PitchDb, Sentence};
use crate::extract::{self, Found, Token};
use crate::levels::{Jlpt, LEVELS};
use crate::graph::{self, Graph, GraphWord};
use crate::pitch;
use crate::srs::{self, CardState, CheckMode, Grade, Leniency, NewOrder, NewSource, Phase, Scheduler, Settings};
use crate::storage::{self, Card, ReviewLog, SaveData};
use crate::{grammar, reader};
use chrono::{Duration as ChronoDuration, Local, TimeZone};
use eframe::egui::{self, Color32, FontFamily, FontId, Key, RichText};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

const MUTED: Color32 = Color32::from_rgb(130, 126, 120);
const RED: Color32 = Color32::from_rgb(200, 90, 76);
const GREEN: Color32 = Color32::from_rgb(130, 170, 110);
const BLUE: Color32 = Color32::from_rgb(110, 150, 200);
const AMBER: Color32 = Color32::from_rgb(210, 170, 90);
const TEXT: Color32 = Color32::from_rgb(226, 222, 214);
const SOFT: Color32 = Color32::from_rgb(200, 196, 188);

/// A new study day starts at 4am local time, like Anki.
const DAY_START_HOUR: u32 = 4;

fn display_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("display".into()))
}

// ------------------------------------------------------------------ state types

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Study,
    Browse,
    Add,
    Reader,
    Conjugate,
    Pitch,
    Stats,
    Settings,
}

enum Study {
    /// Session start: choose what to study.
    Menu,
    /// Pick the next card on this frame.
    Pick,
    Asking { idx: usize, input: String, hint: Option<String> },
    Revealed { idx: usize, typed: String, verdict: Verdict },
    Done,
}

enum Remote<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// Results coming back from worker threads.
enum Msg {
    Pitch(Result<PitchDb, String>),
    Kanji(char, Result<KanjiInfo, String>),
    Related(char, Result<Vec<Entry>, String>),
    Audio(String, Result<Option<Vec<u8>>, String>),
    Browse(Result<Vec<Entry>, String>),
    Autofill(Result<Vec<Entry>, String>),
    Sentences(String, Result<Vec<Sentence>, String>),
    GenProgress(String),
    Generated(Result<Vec<Entry>, String>),
    TextMeaning(String, Result<Option<Entry>, String>),
    /// A fetched page or opened file for the Reader; `true` = it's the next chapter of the open one.
    Reader(Result<reader::Loaded, String>, bool),
}

/// Why the card on screen is being asked.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// A due review or a new word: answering it moves its SRS stage.
    Normal,
    /// A word missed earlier this session (doesn't reschedule).
    Retry,
    /// A ghost review after a recent miss (only moves the ghost).
    Ghost,
}

/// What the current study session draws from.
enum Session {
    /// Due reviews and learning cards, plus these new cards (indexes into `cards`).
    Srs {
        new_queue: VecDeque<usize>,
        /// Bunpro-style: missed words come back this session until answered right.
        retry: VecDeque<usize>,
        /// Where the card on screen came from.
        slot: Slot,
        /// Due reviews (and ghosts) still to do this session.
        reviews_left: usize,
        /// Words finished this session (for the completion percentage).
        done: usize,
        /// A custom deck's session (index into `CUSTOM_DECKS`); `None` = vocabulary.
        custom: Option<usize>,
    },
    /// Casual review of passed cards; nothing is scheduled.
    Casual {
        queue: VecDeque<usize>,
        right: usize,
        answered: usize,
        /// Every answer in order: (card, right?).
        results: Vec<(usize, bool)>,
        /// Unix seconds when the session started.
        started: i64,
        /// Timed random study: the session ends at this time, and misses don't come back.
        deadline: Option<i64>,
    },
}

#[derive(Default)]
struct GenState {
    running: bool,
    status: String,
    error: Option<String>,
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum AddMode {
    #[default]
    Single,
    Text,
}

/// Centre of the word-graph overlay.
#[derive(Clone, PartialEq)]
enum Root {
    /// Card id.
    Word(String),
    Kanji(char),
}

struct WordGraph {
    root: Root,
    /// How many steps (word → shared kanji → word) the graph reaches out.
    distance: usize,
    studied_only: bool,
    graph: Graph,
}

/// Conjugation drill (like Don's Japanese Conjugation Drill), on words you've learned.
struct Drill {
    count: u32,
    /// Enabled forms, in KINDS order.
    kinds: [bool; 9],
    polite: bool,
    negative: bool,
    past: bool,
    /// Enabled word groups, in DRILL_GROUPS order.
    groups: [bool; 7],
    trick: bool,
    furigana: bool,
    /// Show the word's meaning with the question.
    meaning: bool,
    run: Option<DrillRun>,
}

impl Default for Drill {
    fn default() -> Self {
        Drill {
            count: 10,
            kinds: [true, false, false, false, false, false, false, false, false],
            polite: true,
            negative: true,
            past: true,
            groups: [true, true, false, true, true, false, false],
            trick: false,
            furigana: true,
            meaning: true,
            run: None,
        }
    }
}

const DRILL_GROUPS: [&str; 7] =
    ["Godan verbs", "Ichidan verbs", "する verbs", "来る", "行く, ある, くださる…", "い adjectives (+ いい)", "な adjectives"];

fn drill_group(c: Class) -> usize {
    match c {
        Class::Godan => 0,
        Class::Ichidan => 1,
        Class::Suru => 2,
        Class::Kuru => 3,
        Class::Iku | Class::Aru | Class::Honorific => 4,
        Class::IAdj | Class::Ii => 5,
        Class::NaAdj => 6,
    }
}

#[derive(Clone)]
struct Question {
    word: Word,
    from: Form,
    shown: Pair,
    to: Form,
    answers: Vec<Pair>,
}

struct DrillRun {
    questions: Vec<Question>,
    pos: usize,
    input: String,
    /// Some(right?) once the current question is answered.
    result: Option<bool>,
    right: usize,
    mistakes: Vec<(Question, String)>,
}

/// Most words the overlay shows; nearest ones first.
const GRAPH_CAP: usize = 250;

#[derive(Default)]
struct BrowseState {
    query: String,
    searched: String,
    results: Option<Remote<Vec<Entry>>>,
    status: Option<(bool, String)>,
}

/// One question of the pitch drill: hear a word, pick its accent.
#[derive(Clone)]
struct PitchQ {
    idx: usize,
    reading: String,
    /// Kanjium accents of this word (any counts as right).
    accents: Vec<u8>,
    /// Accents offered as answers.
    options: Vec<u8>,
    picked: Option<u8>,
}

/// The Pitch tab (perception drill like kotu.io's minimal pairs), built from passed words.
#[derive(Default)]
struct PitchState {
    /// Only words whose reading has other accents in Kanjium (橋/箸/端), answers limited to those.
    pairs_only: bool,
    queue: Vec<usize>,
    q: Option<PitchQ>,
    /// reading → every accent Kanjium has for it (any word), built once.
    by_reading: Option<HashMap<String, Vec<u8>>>,
    /// Right / asked per pattern: heiban, atamadaka, nakadaka, odaka.
    tally: [(u32, u32); 4],
    streak: u32,
}

/// The Reader tab: library, the open document and its current page.
#[derive(Default)]
struct ReaderState {
    lib: Vec<reader::DocMeta>,
    lib_loaded: bool,
    /// Library index and paragraphs of the open document.
    open: Option<(usize, Vec<String>)>,
    url: String,
    paste: String,
    status: Option<(bool, String)>,
    loading: bool,
    /// Links from the last fetched page (for index pages like rankings or article lists).
    links: Vec<(String, String)>,
    /// (doc id, first paragraph, end paragraph) → tokens, words and grammar marks of that page.
    page: Option<((String, usize, usize), Vec<Token>, Vec<Found>, Vec<grammar::Mark>)>,
}

#[derive(Default)]
struct AddForm {
    word: String,
    readings: String,
    meaning: String,
    notes: String,
    matches: Option<Remote<Vec<Entry>>>,
    status: Option<(bool, String)>,
    mode: AddMode,
    text: String,
    found: Vec<Found>,
    tokens: Vec<Token>,
    meanings: HashMap<String, Remote<Option<Entry>>>,
}

impl AddForm {
    fn fill(&mut self, e: &Entry) {
        self.word = e.word.clone();
        self.readings = e.reading.clone();
        self.meaning = e.meaning.clone();
        self.notes = e.pos.clone();
    }
}

struct SettingsDraft {
    settings: Settings,
    learning_steps: String,
    relearning_steps: String,
    stage_hours: String,
    ease_pct: u32,
    modifier_pct: u32,
    lapse_pct: u32,
    error: Option<String>,
    confirm_reset: bool,
}

impl SettingsDraft {
    fn from(s: &Settings) -> Self {
        Self {
            settings: s.clone(),
            learning_steps: steps_to_string(&s.learning_steps),
            stage_hours: steps_to_string(&s.stage_hours),
            relearning_steps: steps_to_string(&s.relearning_steps),
            ease_pct: (s.starting_ease * 100.0).round() as u32,
            modifier_pct: (s.interval_modifier * 100.0).round() as u32,
            lapse_pct: (s.lapse_interval * 100.0).round() as u32,
            error: None,
            confirm_reset: false,
        }
    }

    fn build(&self) -> Result<Settings, String> {
        let mut s = self.settings.clone();
        s.stage_hours = parse_steps(&self.stage_hours)
            .map_err(|e| format!("Stage intervals: {}", e.replace("minutes", "hours")))?;
        if s.stage_hours.is_empty() {
            return Err("Stage intervals: give at least one interval.".into());
        }
        s.learning_steps = parse_steps(&self.learning_steps).map_err(|e| format!("Learning steps: {e}"))?;
        s.relearning_steps =
            parse_steps(&self.relearning_steps).map_err(|e| format!("Relearning steps: {e}"))?;
        s.starting_ease = self.ease_pct as f64 / 100.0;
        s.interval_modifier = self.modifier_pct as f64 / 100.0;
        s.lapse_interval = self.lapse_pct as f64 / 100.0;
        Ok(s)
    }
}

fn steps_to_string(steps: &[f64]) -> String {
    steps.iter().map(|m| format!("{m}")).collect::<Vec<_>>().join(" ")
}

fn parse_steps(text: &str) -> Result<Vec<f64>, String> {
    text.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .map(|t| match t.parse::<f64>() {
            Ok(m) if m > 0.0 => Ok(m),
            _ => Err(format!("\"{t}\" is not a positive number of minutes")),
        })
        .collect()
}

/// Whether two dictionary meanings share a gloss ("to study" in both, ignoring "to " and notes
/// in parentheses).
fn shares_gloss(a: &str, b: &str) -> bool {
    let glosses = |m: &str| -> Vec<String> {
        m.split(|c| c == ';' || c == ',')
            .map(|g| {
                let g = g.split('(').next().unwrap_or("").trim().to_lowercase();
                g.strip_prefix("to ").map(str::to_string).unwrap_or(g)
            })
            .filter(|g| !g.is_empty())
            .collect()
    };
    let gb = glosses(b);
    glosses(a).iter().any(|g| gb.contains(g))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synonyms_share_a_gloss() {
        assert!(shares_gloss("to learn, to study, to take lessons in", "study; diligence, working hard"));
        assert!(!shares_gloss("cat", "dog"));
        // Notes in brackets are ignored: "school (of thought)" counts as "school".
        assert!(shares_gloss("school (of thought)", "dog; school"));
        assert!(!shares_gloss("to eat", "to drink"));
    }
}

/// Colours of Bunpro's stage groups: Beginner, Adept, Seasoned, Expert, Mastered.
const STAGE_SHADES: [Color32; 5] = [
    Color32::from_rgb(200, 120, 90),
    Color32::from_rgb(210, 170, 90),
    Color32::from_rgb(160, 200, 130),
    Color32::from_rgb(110, 160, 90),
    Color32::from_rgb(110, 150, 200),
];

/// Index into STAGE_GROUPS for an SRS stage.
fn stage_group(stage: u32) -> usize {
    srs::STAGE_GROUPS.iter().position(|(_, lo, hi)| (*lo..=*hi).contains(&stage.max(1))).unwrap_or(0)
}

/// A completion bar split by stage group (Beginner … Mastered); the rest is unknown.
fn stage_progress(ui: &mut egui::Ui, groups: [usize; 5], total: usize, extra: &str) {
    let known: usize = groups.iter().sum();
    ui.horizontal(|ui| {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(150.0, 10.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, Color32::from_rgb(34, 34, 34));
        let mut x = rect.left();
        for (g, n) in groups.iter().enumerate() {
            if total == 0 || *n == 0 {
                continue;
            }
            let w = rect.width() * (*n as f32 / total as f32).min(1.0);
            painter.rect_filled(egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(w, rect.height())), 0.0, STAGE_SHADES[g]);
            x += w;
        }
        resp.on_hover_ui(|ui| {
            for (g, (name, ..)) in srs::STAGE_GROUPS.iter().enumerate() {
                ui.label(RichText::new(format!("{name}: {}", groups[g])).color(STAGE_SHADES[g]));
            }
            ui.label(RichText::new(format!("not known yet: {}", total.saturating_sub(known))).color(MUTED));
        });
        ui.label(RichText::new(format!("{known} / {total}")).size(14.0));
        if !extra.is_empty() {
            ui.label(RichText::new(extra).small().color(MUTED));
        }
    });
}

const WORD_TYPES: [&str; 5] = ["verbs", "adjectives", "nouns", "adverbs", "other"];

/// Rough word type from a card's notes ("N5 · verb (godan)"), as an index into WORD_TYPES.
fn word_type(notes: &str) -> usize {
    let pos = notes.to_lowercase();
    if pos.contains("verb (") || pos.contains("kuru verb") {
        0
    } else if pos.contains("adjective") && !pos.contains("no-adjective") || pos.contains("i-adjective") || pos.contains("na-adjective") {
        1
    } else if pos.contains("noun") || pos.contains("pronoun") {
        2
    } else if pos.contains("adverb") {
        3
    } else {
        4
    }
}

/// "15:00", or "Tue 15:00" when it isn't today.
fn clock(t: i64) -> String {
    let Some(dt) = Local.timestamp_opt(t, 0).single() else { return String::new() };
    if dt.date_naive() == Local::now().date_naive() {
        dt.format("%H:%M").to_string()
    } else {
        dt.format("%a %H:%M").to_string()
    }
}

/// Sentence with `word` (or, for conjugated words, its longest leading part) highlighted.
fn highlight(sentence: &str, word: &str, size: f32) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let font = FontId::new(size, FontFamily::Proportional);
    let plain = TextFormat { font_id: font.clone(), color: TEXT, ..Default::default() };
    let hi = TextFormat { font_id: font, color: AMBER, ..Default::default() };
    let chars: Vec<char> = word.chars().collect();
    let mut hit = None;
    for n in (1..=chars.len()).rev() {
        let part: String = chars[..n].iter().collect();
        if n < chars.len() && !part.chars().any(dict::is_kanji) {
            break;
        }
        if let Some(pos) = sentence.find(&part) {
            hit = Some((pos, part.len()));
            break;
        }
    }
    let mut job = LayoutJob::default();
    match hit {
        Some((pos, len)) => {
            job.append(&sentence[..pos], 0.0, plain.clone());
            job.append(&sentence[pos..pos + len], 0.0, hi);
            job.append(&sentence[pos + len..], 0.0, plain);
        }
        None => job.append(sentence, 0.0, plain),
    }
    job
}

fn is_kana(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}')
}

fn status_of(st: &CardState) -> graph::Status {
    match st.phase {
        Phase::New => graph::Status::New,
        Phase::Learning | Phase::Relearning => graph::Status::Learning,
        Phase::Review => graph::Status::Learned,
    }
}

// ------------------------------------------------------------------ app

pub struct DazaiApp {
    ctx: egui::Context,
    cards: Vec<Card>,
    data: SaveData,
    screen: Screen,
    study: Study,
    draft: Option<SettingsDraft>,
    ime_composing: bool,
    /// Length of the current IME composition, to notice when Esc cancels it.
    preedit_len: usize,
    messages: Vec<String>,

    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pitch_db: Remote<PitchDb>,
    kanji: HashMap<String, KanjiInfo>,
    kanji_pending: HashSet<char>,
    kanji_dirty: bool,
    related: HashMap<char, Remote<Vec<Entry>>>,
    audio: HashMap<String, Remote<Option<Vec<u8>>>>,
    play_when_ready: Option<String>,
    /// What happened to the last recording played (shown in the Pitch tab).
    last_audio: String,
    /// Decoded portraits (custom history deck), by word.
    portraits: HashMap<String, Option<egui::TextureHandle>>,
    /// New cards to add in the next custom-deck session.
    custom_new: usize,
    /// A leech just paid off (word, when), shown for a few seconds.
    leech_cleared: Option<(String, i64)>,
    player: Player,

    browse: BrowseState,
    add: AddForm,
    reader: ReaderState,
    pitch: PitchState,
    /// What's typed in the "type it out" box after a miss (`settings.retype_misses`).
    retype: String,
    word_graph: Option<WordGraph>,
    /// The progress file exists but couldn't be read: never save over it.
    save_blocked: bool,
    /// Which example sentence the answer screen shows: (card word, index).
    example_pos: (String, usize),
    /// Height both Study-page boxes are drawn at (the taller one's natural height).
    menu_card_h: f32,
    /// The card on screen is asked English → Japanese.
    reverse: bool,
    /// Direction chosen for each card this session (so a word is never asked both ways).
    directions: HashMap<usize, bool>,
    /// Example sentences split into words, per card word (computed once, then reused).
    example_tokens: HashMap<String, Vec<Vec<Token>>>,
    /// word → card index, rebuilt when the number of cards changes.
    card_index: (usize, HashMap<String, usize>),
    /// When the random-study stats screen appeared (Enter is ignored for a moment after).
    summary_since: Option<std::time::Instant>,
    /// Unix time the random-study session ended (the stats screen's clock stops here).
    summary_end: Option<i64>,
    drill: Drill,

    session: Option<Session>,
    session_label: String,
    bank_count: u32,
    /// Reviews to do in the next session; follows the due count until the user changes it.
    review_count: u32,
    review_count_auto: bool,
    /// Review limit for a session waiting on generated words.
    pending_reviews: usize,
    sentences: HashMap<String, Remote<Vec<Sentence>>>,
    gen: GenState,
    /// "Add as priority" toggle shared by Browse, Add and From-text.
    add_priority: bool,
    jlpt: Jlpt,
    rng: u64,
}

impl DazaiApp {
    pub fn new(ctx: &egui::Context) -> Self {
        let (cards, mut messages) = storage::load_decks();
        if cards.is_empty() {
            messages.push(format!(
                "No cards found. Put deck .json files in a \"decks\" folder here or in {}",
                storage::data_dir().join("decks").display()
            ));
        }
        let (tx, rx) = channel();
        let (data, progress_error) = storage::load_progress();
        let save_blocked = progress_error.is_some();
        messages.extend(progress_error);
        let mut app = Self {
            ctx: ctx.clone(),
            cards,
            data,
            screen: Screen::Study,
            study: Study::Menu,
            draft: None,
            ime_composing: false,
            preedit_len: 0,
            messages,
            tx,
            rx,
            pitch_db: Remote::Loading,
            kanji: dict::load_kanji_cache(),
            kanji_pending: HashSet::new(),
            kanji_dirty: false,
            related: HashMap::new(),
            audio: HashMap::new(),
            play_when_ready: None,
            last_audio: String::new(),
            leech_cleared: None,
            portraits: HashMap::new(),
            custom_new: 10,
            player: Player::default(),
            browse: BrowseState::default(),
            add: AddForm::default(),
            reader: ReaderState::default(),
            pitch: PitchState::default(),
            retype: String::new(),
            word_graph: None,
            save_blocked,
            summary_since: None,
            summary_end: None,
            example_tokens: HashMap::new(),
            reverse: false,
            directions: HashMap::new(),
            menu_card_h: 0.0,
            example_pos: (String::new(), 0),
            card_index: (0, HashMap::new()),
            drill: Drill::default(),
            session: None,
            session_label: String::new(),
            bank_count: 0,
            review_count: 0,
            review_count_auto: true,
            pending_reviews: 0,
            sentences: HashMap::new(),
            gen: GenState::default(),
            add_priority: false,
            jlpt: Jlpt::load(),
            rng: (Local::now().timestamp_nanos_opt().unwrap_or(1) as u64) | 1,
        };
        app.init_known_cards();
        // Bunpro-style reviews arrive on the hour; align due times saved by older versions.
        if app.bunpro() {
            let mut changed = false;
            for st in app.data.states.values_mut() {
                if st.phase != Phase::New && st.due % 3600 != 0 {
                    st.due = srs::ceil_hour(st.due);
                    changed = true;
                }
            }
            if changed {
                app.save();
            }
        }
        app.bank_count = app.new_left_today().min(app.bank_size() as u32);
        // Rewrites progress.json without the answer history (now in reviews.jsonl).
        app.save();
        app.spawn(|| Msg::Pitch(dict::load_pitch_db()));
        // Unpack the bundled dictionary in the background so the first search is instant.
        std::thread::spawn(|| {
            crate::jmdict::preload();
            crate::examples::preload();
        });
        app
    }

    /// Cards from a "known" deck (JLPT N5–N4) start as passed reviews, spread over the coming
    /// months so they don't all come due at once.
    fn init_known_cards(&mut self) {
        let now = Self::now();
        let mut added = false;
        for c in self.cards.iter().filter(|c| c.known) {
            if self.data.states.contains_key(&c.id) {
                continue;
            }
            let h = c.id.bytes().fold(1469598103934665603u64, |h, b| (h ^ b as u64).wrapping_mul(1099511628211));
            let interval = 60 + (h % 120) as i64;
            let due_days = 3 + ((h >> 20) as i64 % interval);
            let mut st = CardState::new(&self.data.settings);
            st.phase = Phase::Review;
            st.interval = interval as f64;
            st.reps = 3;
            st.due = srs::ceil_hour(now + due_days * 86_400);
            self.data.states.insert(c.id.clone(), st);
            added = true;
        }
        if added {
            self.save();
        }
    }

    fn rand(&mut self) -> u64 {
        // xorshift64
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = (self.rand() % (i as u64 + 1)) as usize;
            v.swap(i, j);
        }
    }

    // ---------------------------------------------------------- background work

    fn spawn(&self, job: impl FnOnce() -> Msg + Send + 'static) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }

    fn poll(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Pitch(r) => {
                    self.pitch_db = match r {
                        Ok(db) => Remote::Ready(db),
                        Err(e) => {
                            self.messages.push(format!("Pitch accent unavailable: {e}"));
                            Remote::Failed(e)
                        }
                    }
                }
                Msg::Kanji(k, r) => {
                    self.kanji_pending.remove(&k);
                    if let Ok(info) = r {
                        self.kanji.insert(k.to_string(), info);
                        self.kanji_dirty = true;
                    }
                }
                Msg::Related(k, r) => {
                    let v = match r {
                        Ok(v) => Remote::Ready(v),
                        Err(e) => Remote::Failed(e),
                    };
                    self.related.insert(k, v);
                }
                Msg::Audio(key, r) => {
                    let play = self.play_when_ready.as_deref() == Some(key.as_str());
                    match r {
                        Ok(bytes) => {
                            if play {
                                self.play_when_ready = None;
                                if let Some(b) = &bytes {
                                    self.play_bytes(b.clone());
                                }
                            }
                            self.audio.insert(key, Remote::Ready(bytes));
                        }
                        Err(e) => {
                            self.audio.insert(key, Remote::Failed(e));
                        }
                    }
                }
                Msg::Browse(r) => {
                    self.browse.results = Some(match r {
                        Ok(v) => Remote::Ready(v),
                        Err(e) => Remote::Failed(e),
                    })
                }
                Msg::Autofill(r) => match r {
                    Ok(v) => {
                        let key = self.add.word.trim().to_string();
                        let best = v
                            .iter()
                            .find(|e| e.word == key || e.reading == key)
                            .or_else(|| v.first())
                            .cloned();
                        match best {
                            Some(e) => {
                                self.add.fill(&e);
                                self.add.status = None;
                            }
                            None => self.add.status = Some((false, "No matches in the dictionary.".into())),
                        }
                        self.add.matches = Some(Remote::Ready(v));
                    }
                    Err(e) => self.add.matches = Some(Remote::Failed(e)),
                },
                Msg::Sentences(w, r) => {
                    self.sentences.insert(w, match r {
                        Ok(v) => Remote::Ready(v),
                        Err(e) => Remote::Failed(e),
                    });
                }
                Msg::GenProgress(t) => self.gen.status = t,
                Msg::Generated(r) => {
                    self.gen.running = false;
                    match r {
                        Ok(entries) => self.start_generated(entries),
                        Err(e) => self.gen.error = Some(e),
                    }
                }
                Msg::TextMeaning(w, r) => {
                    self.add.meanings.insert(w, match r {
                        Ok(e) => Remote::Ready(e),
                        Err(e) => Remote::Failed(e),
                    });
                }
                Msg::Reader(r, _next) => self.reader_loaded(r),
            }
        }
        if self.kanji_dirty && self.kanji_pending.is_empty() {
            dict::save_kanji_cache(&self.kanji);
            self.kanji_dirty = false;
        }
    }

    fn request_kanji(&mut self, list: Vec<char>) {
        let missing: Vec<char> = list
            .into_iter()
            .filter(|k| !self.kanji.contains_key(&k.to_string()) && !self.kanji_pending.contains(k))
            .collect();
        if missing.is_empty() {
            return;
        }
        self.kanji_pending.extend(missing.iter().copied());
        // One thread fetching sequentially, to be polite to the API.
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            for k in missing {
                let _ = tx.send(Msg::Kanji(k, dict::kanji_info(k)));
                ctx.request_repaint();
            }
        });
    }

    fn request_related(&mut self, k: char) {
        if !matches!(self.related.get(&k), Some(Remote::Ready(_) | Remote::Loading)) {
            self.related.insert(k, Remote::Loading);
            self.spawn(move || Msg::Related(k, dict::words_with_kanji(k)));
        }
    }

    fn audio_key(word: &str, reading: &str) -> String {
        format!("{word}|{reading}")
    }

    fn request_audio(&mut self, word: &str, reading: &str, play: bool) {
        let key = Self::audio_key(word, reading);
        match self.audio.get(&key) {
            Some(Remote::Ready(Some(bytes))) => {
                if play {
                    let b = bytes.clone();
                    self.play_bytes(b);
                }
            }
            Some(Remote::Ready(None)) => {}
            Some(Remote::Loading) => {
                if play {
                    self.play_when_ready = Some(key);
                }
            }
            None | Some(Remote::Failed(_)) => {
                self.audio.insert(key.clone(), Remote::Loading);
                if play {
                    self.play_when_ready = Some(key.clone());
                }
                let (w, r) = (word.to_string(), reading.to_string());
                self.spawn(move || Msg::Audio(key, dict::audio(&w, &r)));
            }
        }
    }

    fn play_bytes(&mut self, bytes: Vec<u8>) {
        let volume = self.data.settings.volume.min(100) as f32 / 100.0;
        if volume <= 0.0 {
            self.last_audio = "not played: the volume is at 0".into();
            return; // silent
        }
        let len = bytes.len();
        match self.player.play(bytes, volume) {
            Ok(()) => self.last_audio = format!("played a {:.1} KB recording at {}%", len as f32 / 1024.0, (volume * 100.0) as u32),
            Err(e) => {
                self.last_audio = format!("couldn't play: {e}");
                self.messages.push(format!("Audio: {e}"));
            }
        }
    }

    /// The bundled portrait of a history card, decoded once.
    fn portrait_texture(&mut self, ctx: &egui::Context, word: &str) -> Option<egui::TextureHandle> {
        if let Some(t) = self.portraits.get(word) {
            return t.clone();
        }
        let tex = storage::portrait(word).and_then(|bytes| {
            let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
            Some(ctx.load_texture(format!("portrait-{word}"), color, egui::TextureOptions::LINEAR))
        });
        self.portraits.insert(word.to_string(), tex.clone());
        tex
    }

    fn pitch_for(&self, word: &str, reading: &str) -> Option<Vec<u8>> {
        match &self.pitch_db {
            Remote::Ready(db) => dict::lookup_pitch(db, word, reading).map(|a| a.to_vec()),
            _ => None,
        }
    }

    // ---------------------------------------------------------- scheduling

    fn now() -> i64 {
        Local::now().timestamp()
    }

    /// Study-day key and the timestamp at which that day ends.
    fn study_day() -> (String, i64) {
        let now = Local::now();
        let shifted = now - ChronoDuration::hours(DAY_START_HOUR as i64);
        let day = shifted.date_naive();
        let end_naive = (day + ChronoDuration::days(1))
            .and_hms_opt(DAY_START_HOUR, 0, 0)
            .expect("valid time");
        let end = Local
            .from_local_datetime(&end_naive)
            .earliest()
            .map(|d| d.timestamp())
            .unwrap_or(now.timestamp() + 86_400);
        (day.to_string(), end)
    }

    fn roll_day(&mut self) {
        let (day, _) = Self::study_day();
        if self.data.new_day != day {
            self.data.new_day = day;
            self.data.new_count = 0;
        }
    }

    fn state(&self, idx: usize) -> CardState {
        self.data
            .states
            .get(&self.cards[idx].id)
            .cloned()
            .unwrap_or_else(|| CardState::new(&self.data.settings))
    }

    /// The custom deck the current session studies, if any (`None` = vocabulary).
    fn scope(&self) -> Option<usize> {
        match &self.session {
            Some(Session::Srs { custom, .. }) => *custom,
            _ => None,
        }
    }

    /// Whether card `i` belongs to what's being studied now (vocabulary or the session's custom deck).
    fn in_scope(&self, i: usize) -> bool {
        self.cards[i].deck == self.scope()
    }

    fn is_vocab(&self, i: usize) -> bool {
        self.cards[i].deck.is_none()
    }

    /// Start of the study day that contains `t` (days begin at `DAY_START_HOUR`).
    fn day_start(t: i64) -> i64 {
        let Some(dt) = Local.timestamp_opt(t, 0).single() else { return t };
        let day = (dt - ChronoDuration::hours(DAY_START_HOUR as i64)).date_naive();
        let start = day.and_hms_opt(DAY_START_HOUR, 0, 0).expect("valid time");
        Local.from_local_datetime(&start).earliest().map(|d| d.timestamp()).unwrap_or(t)
    }

    /// Custom decks are scheduled by day: a due time moves to the start of its day, and never
    /// earlier than tomorrow (so 4h/8h stages simply mean "tomorrow").
    fn round_to_day(t: i64) -> i64 {
        let today_end = Self::study_day().1;
        Self::day_start(t).max(today_end)
    }

    /// (due today, new, total) for a custom deck.
    fn custom_counts(&self, deck: usize) -> (usize, usize, usize) {
        let now = Self::now();
        let (mut due, mut new, mut total) = (0, 0, 0);
        for (i, c) in self.cards.iter().enumerate() {
            if c.deck != Some(deck) {
                continue;
            }
            total += 1;
            let st = self.state(i);
            if st.phase == Phase::New {
                new += 1;
            } else if st.due <= now || st.ghost.is_some_and(|g| g.due <= now) {
                due += 1;
            }
        }
        (due, new, total)
    }

    /// A custom deck's session: everything due today plus `new` unseen cards, in deck order.
    fn start_custom_session(&mut self, deck: usize, new: usize) {
        let mut fresh: Vec<usize> = (0..self.cards.len())
            .filter(|&i| self.cards[i].deck == Some(deck) && self.state(i).phase == Phase::New)
            .collect();
        fresh.truncate(new);
        let (due, ..) = self.custom_counts(deck);
        self.start_session(fresh, due, storage::CUSTOM_DECKS[deck].0.to_string());
        if let Some(Session::Srs { custom, .. }) = &mut self.session {
            *custom = Some(deck);
        }
    }

    fn new_left_today(&self) -> u32 {
        self.data.settings.new_per_day.saturating_sub(self.data.new_count)
    }

    /// New cards in the word bank (never studied), priority cards first.
    fn bank(&self) -> Vec<usize> {
        let mut v: Vec<usize> = (0..self.cards.len()).filter(|&i| self.is_vocab(i) && self.state(i).phase == Phase::New).collect();
        v.sort_by_key(|&i| !self.cards[i].priority);
        v
    }

    fn bank_size(&self) -> usize {
        self.bank().len()
    }

    /// Indexes of cards that have been passed at least once (in review).
    fn passed(&self) -> Vec<usize> {
        (0..self.cards.len()).filter(|&i| self.is_vocab(i) && self.state(i).phase == Phase::Review).collect()
    }

    fn bunpro(&self) -> bool {
        self.data.settings.scheduler == Scheduler::Bunpro
    }

    /// Reviews due at or before this time are shown now: the current moment for Bunpro-style
    /// hourly reviews, the end of the study day for Anki-style.
    fn due_cutoff(&self) -> i64 {
        if self.bunpro() {
            Self::now()
        } else {
            Self::study_day().1
        }
    }

    /// Bunpro-style: the next hourly batch after now, as (time, card count).
    fn next_batch(&self) -> Option<(i64, usize)> {
        let now = Self::now();
        let hours: Vec<i64> = (0..self.cards.len())
            .filter(|&i| self.in_scope(i))
            .map(|i| self.state(i))
            .filter(|s| s.phase != Phase::New && s.due > now)
            .map(|s| srs::ceil_hour(s.due))
            .collect();
        let first = *hours.iter().min()?;
        Some((first, hours.iter().filter(|h| **h == first).count()))
    }

    /// Reviews coming due within the next `secs` seconds.
    fn due_within(&self, secs: i64) -> usize {
        let now = Self::now();
        (0..self.cards.len())
            .filter(|&i| self.in_scope(i))
            .map(|i| self.state(i))
            .filter(|s| s.phase != Phase::New && s.due > now && s.due <= now + secs)
            .count()
    }

    /// (new, learning, review) counts for the top bar.
    fn counts(&self) -> (usize, usize, usize) {
        let now = Self::now();
        let day_end = self.due_cutoff();
        let ahead = now + self.data.settings.learn_ahead_minutes as i64 * 60;
        let (mut learn, mut review) = (0, 0);
        for idx in 0..self.cards.len() {
            if !self.in_scope(idx) {
                continue;
            }
            let st = self.state(idx);
            match st.phase {
                Phase::Learning | Phase::Relearning if st.due <= ahead => learn += 1,
                Phase::Review if st.due <= day_end => review += 1,
                _ => {}
            }
        }
        let new = match &self.session {
            Some(Session::Srs { new_queue, retry, .. }) => {
                new_queue.iter().filter(|&&i| self.state(i).phase == Phase::New).count() + retry.len()
            }
            _ => 0,
        };
        (new, learn, review)
    }

    fn pick_next(&mut self) -> Option<usize> {
        let ghosts_on = self.bunpro() && self.data.settings.ghosts;
        let now = Self::now();
        let day_end = self.due_cutoff();
        let ahead = now + self.data.settings.learn_ahead_minutes as i64 * 60;
        let states: Vec<CardState> = (0..self.cards.len())
            .map(|i| {
                let mut st = self.state(i);
                if !self.in_scope(i) {
                    st.phase = Phase::New;
                    st.ghost = None;
                }
                st
            })
            .collect();
        match &mut self.session {
            None => None,
            Some(Session::Casual { queue, deadline, .. }) => {
                if deadline.is_some_and(|d| now >= d) {
                    return None;
                }
                queue.pop_front()
            }
            Some(Session::Srs { new_queue, retry, slot, reviews_left, .. }) => {
                *slot = Slot::Normal;
                let more_reviews = *reviews_left > 0;
                let earliest = |pred: &dyn Fn(&CardState) -> bool| {
                    states
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| pred(s))
                        .min_by_key(|(_, s)| s.due)
                        .map(|(i, _)| i)
                };
                let learning = |s: &CardState| matches!(s.phase, Phase::Learning | Phase::Relearning);
                while new_queue.front().is_some_and(|&i| states[i].phase != Phase::New) {
                    new_queue.pop_front();
                }
                let next = earliest(&|s| learning(s) && s.due <= now)
                    .or_else(|| more_reviews.then(|| earliest(&|s| s.phase == Phase::Review && s.due <= day_end)).flatten());
                if next.is_some() {
                    return next;
                }
                // Ghost reviews of recently missed words (only once their main review isn't due).
                let ghost = states
                    .iter()
                    .enumerate()
                    .filter(|(i, s)| s.ghost.is_some_and(|g| g.due <= now) && !retry.contains(i))
                    .min_by_key(|(_, s)| s.ghost.map(|g| g.due))
                    .map(|(i, _)| i);
                if ghosts_on && more_reviews && ghost.is_some() {
                    *slot = Slot::Ghost;
                    return ghost;
                }
                if let Some(i) = new_queue.front().copied() {
                    return Some(i);
                }
                if let Some(i) = retry.pop_front() {
                    *slot = Slot::Retry;
                    return Some(i);
                }
                earliest(&|s| learning(s) && s.due <= ahead)
            }
        }
    }

    fn is_casual(&self) -> bool {
        matches!(self.session, Some(Session::Casual { .. }))
    }

    /// Starts an SRS session: up to `reviews` due reviews (ghosts included) plus these new words.
    fn start_session(&mut self, new_words: Vec<usize>, reviews: usize, label: String) {
        self.session_label = label;
        self.begin_session();
        self.session = Some(Session::Srs {
            new_queue: new_words.into(),
            retry: VecDeque::new(),
            slot: Slot::Normal,
            reviews_left: reviews,
            done: 0,
            custom: None,
        });
        self.review_count_auto = true;
        self.save();
        self.study = Study::Pick;
    }

    /// "12 reviews + 5 new", "12 reviews", "5 new".
    fn session_name(reviews: usize, new: usize, kind: &str) -> String {
        match (reviews, new) {
            (r, 0) => format!("{r} reviews"),
            (0, n) => format!("{n} {kind}"),
            (r, n) => format!("{r} reviews + {n} {kind}"),
        }
    }

    /// Starts an SRS session: due cards plus `new` cards from the word bank
    /// (priority cards first, then in the chosen order).
    fn start_bank_session(&mut self, new: usize, reviews: usize) {
        let bank = self.bank();
        let (mut prio, mut rest): (Vec<usize>, Vec<usize>) = bank.into_iter().partition(|&i| self.cards[i].priority);
        if self.data.settings.new_order == NewOrder::Random {
            self.shuffle(&mut prio);
            self.shuffle(&mut rest);
        }
        prio.extend(rest);
        prio.truncate(new);
        let label = Self::session_name(reviews, prio.len(), "new");
        self.start_session(prio, reviews, label);
    }

    /// JLPT level index (0 = N5 … 4 = N1), or 5 for words outside the JLPT lists.
    fn card_level(&self, i: usize) -> usize {
        let c = &self.cards[i];
        if let Some(&l) = self.jlpt.word_level.get(&c.word) {
            return l;
        }
        // Kana words aren't in the level table; the known deck tags them ("N5 · …").
        LEVELS.iter().position(|l| c.notes.split(" · ").any(|t| t == *l)).unwrap_or(5)
    }

    /// Passed cards in the levels ticked for random study.
    fn casual_pool(&self) -> Vec<usize> {
        let levels = self.data.settings.casual_levels;
        self.passed().into_iter().filter(|&i| levels[self.card_level(i)]).collect()
    }

    fn start_casual(&mut self, n: usize) {
        let mut passed = self.casual_pool();
        self.shuffle(&mut passed);
        passed.truncate(n);
        let total = passed.len();
        self.session_label = format!("Drilling · {total} words");
        self.begin_session();
        self.session = Some(Session::Casual {
            queue: passed.into(),
            right: 0,
            answered: 0,
            results: Vec::new(),
            started: Self::now(),
            deadline: None,
        });
        self.save();
        self.study = Study::Pick;
    }

    /// Timed random study: random passed words until `minutes` run out.
    fn start_timed(&mut self, minutes: u32) {
        let mut pool = self.casual_pool();
        self.shuffle(&mut pool);
        let minutes = minutes.clamp(1, 60);
        self.session_label = format!("Timed drilling · {minutes} min");
        self.begin_session();
        self.session = Some(Session::Casual {
            queue: pool.into(),
            right: 0,
            answered: 0,
            results: Vec::new(),
            started: Self::now(),
            deadline: Some(Self::now() + minutes as i64 * 60),
        });
        self.save();
        self.study = Study::Pick;
    }

    fn start_generation(&mut self) {
        let total = self.data.settings.gen_total as usize;
        let with_known = (self.data.settings.gen_known as usize).min(total);
        let known_kanji: HashSet<char> = (0..self.cards.len())
            .filter(|&i| self.state(i).phase != Phase::New)
            .flat_map(|i| dict::kanji_of(&self.cards[i].word))
            .collect();
        let existing: HashSet<String> = self.cards.iter().map(|c| c.word.clone()).collect();
        let dictionary: Option<HashSet<String>> = match &self.pitch_db {
            Remote::Ready(db) => Some(db.keys().cloned().collect()),
            _ => None,
        };
        self.gen = GenState { running: true, status: "Starting…".into(), error: None };
        self.save();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let progress = |t: String| {
                let _ = tx.send(Msg::GenProgress(t));
                ctx.request_repaint();
            };
            let r = dict::generate_session(with_known, total - with_known, &known_kanji, &existing, dictionary.as_ref(), &progress);
            let _ = tx.send(Msg::Generated(r));
            ctx.request_repaint();
        });
    }

    fn start_generated(&mut self, entries: Vec<Entry>) {
        // Another session started while the words were being found: don't replace it.
        if self.session.is_some() {
            let added = entries.iter().filter(|e| self.add_entry(e, true).is_ok()).count();
            self.gen.status.clear();
            self.messages.push(format!(
                "{added} generated words were added to your word bank as priority words, since a session was already running."
            ));
            return;
        }
        let mut idxs = Vec::new();
        for e in &entries {
            if self.add_entry(e, false).is_ok() {
                idxs.push(self.cards.len() - 1);
            }
        }
        self.shuffle(&mut idxs);
        let reviews = self.pending_reviews;
        let label = Self::session_name(reviews, idxs.len(), "generated");
        self.gen.status.clear();
        let screen = self.screen;
        self.start_session(idxs, reviews, label);
        if screen != Screen::Study {
            self.study = Study::Pick;
        }
    }

    /// Seconds until the next card becomes available, if any are scheduled.
    fn next_due_in(&self) -> Option<i64> {
        let now = Self::now();
        let ahead = self.data.settings.learn_ahead_minutes as i64 * 60;
        (0..self.cards.len())
            .filter(|&i| self.in_scope(i))
            .map(|i| self.state(i))
            .filter(|s| s.phase != Phase::New)
            .map(|s| match s.phase {
                Phase::Learning | Phase::Relearning => s.due - ahead,
                _ => s.due,
            })
            .min()
            .map(|t| (t - now).max(0))
    }

    fn answer(&mut self, idx: usize, grade: Grade) {
        let now = Self::now();
        let before = self.state(idx);
        if before.phase == Phase::New && self.is_vocab(idx) {
            self.roll_day();
            self.data.new_count += 1;
        }
        let after = srs::schedule(&before, grade, &self.data.settings, now);
        let entry = ReviewLog {
            t: now,
            id: self.cards[idx].id.clone(),
            good: grade == Grade::Good,
            phase: before.phase,
            ivl: before.interval,
        };
        if !self.save_blocked && storage::append_log(&entry).is_err() {
            // Couldn't write reviews.jsonl: keep it in progress.json until it can be.
            self.data.pending_log.push(entry.clone());
        }
        self.data.log.push(entry);
        self.data.states.insert(self.cards[idx].id.clone(), after);
        // Saved by `grade`, once per answer.
    }

    fn save(&mut self) {
        if self.save_blocked {
            return;
        }
        if let Err(e) = storage::save_progress(&self.data) {
            self.messages.push(format!("Could not save progress: {e}"));
        }
    }

    /// Resets what belongs to one session: card directions and the end-of-session stats clock.
    fn begin_session(&mut self) {
        self.directions.clear();
        self.summary_since = None;
        self.summary_end = None;
    }

    /// Whether to ask this card English → Japanese: only well-known words, a set share of the
    /// time, and decided once per session so the same word never comes both ways.
    fn choose_reverse(&mut self, idx: usize) -> bool {
        if let Some(&d) = self.directions.get(&idx) {
            return d;
        }
        if !self.is_vocab(idx) {
            return false;
        }
        let s = &self.data.settings;
        let st = self.state(idx);
        let share = if matches!(self.session, Some(Session::Casual { .. })) { s.drill_reverse_percent } else { s.reverse_percent };
        let eligible = share > 0
            && st.phase == Phase::Review
            && srs::stage_of(&st, s) >= s.reverse_min_stage
            && !self.cards[idx].meaning.trim().is_empty();
        let percent = share.min(100) as u64;
        let d = eligible && self.rand() % 100 < percent;
        self.directions.insert(idx, d);
        d
    }

    /// English → Japanese answer: the word (kanji or kana) or any of its readings.
    fn submit_reverse(&mut self) {
        let Study::Asking { idx, .. } = &self.study else { return };
        let leniency = self.leniency(*idx);
        let Study::Asking { idx, input, hint } = &mut self.study else { return };
        let idx = *idx;
        let typed = input.trim().to_string();
        if typed.is_empty() {
            return;
        }
        let card = &self.cards[idx];
        let n = check::normalize(&typed);
        // The word itself or one of its own spellings (子ども for 子供) is right, Latin letters
        // included (Tシャツ, CD), so check that before the romaji warning.
        let needs_kanji = card.word.chars().any(dict::is_kanji);
        let typed_kanji = typed.chars().any(dict::is_kanji);
        // A word written with kanji must be answered with kanji: its kanji spellings count
        // (子ども for 子供), its bare kana reading doesn't.
        let own_spelling = check::normalize(&card.word) == n
            || crate::jmdict::spellings(&card.word)
                .iter()
                .filter(|s| !needs_kanji || s.chars().any(dict::is_kanji))
                .any(|s| check::normalize(s) == n);
        if !own_spelling && check::looks_like_romaji(&typed) {
            *hint = Some("That's romaji. Switch the keyboard to hiragana (Alt + `).".into());
            return;
        }
        // The right reading in kana for a kanji word: not a mistake, just ask for the kanji.
        if needs_kanji && !typed_kanji && !own_spelling {
            let right_reading = check::check(&typed, &card.readings, leniency) != Verdict::Wrong;
            if right_reading {
                *hint = Some("That's the right reading. Now write it with kanji: type it again and convert it (Space).".into());
                input.clear();
                return;
            }
        }
        let mut verdict = if own_spelling {
            Verdict::Correct
        } else {
            check::check(&typed, &card.readings, leniency)
        };
        // Leniency forgives a slipped kana, but not when the answer is a different real word
        // (びよういん is 美容院, not 病院).
        if verdict == Verdict::Close {
            if crate::jmdict::lookup(&typed, None).is_some_and(|e| e.word != card.word) {
                verdict = Verdict::Wrong;
            }
        }
        if verdict == Verdict::Wrong {
            // Another word with the same meaning isn't wrong: say so and let them try again.
            if let Some(other) = crate::jmdict::lookup(&typed, None).filter(|e| shares_gloss(&e.meaning, &card.meaning)) {
                *hint = Some(format!(
                    "{} ({}) also means that, but we're looking for a different word. Try again.",
                    other.word, other.reading
                ));
                input.clear();
                return;
            }
            self.grade(idx, false);
        }
        self.retype.clear();
        self.study = Study::Revealed { idx, typed, verdict };
        self.on_reveal(idx);
    }

    /// How much slack this word's answer gets: by its stage in Graduated mode.
    fn leniency(&self, idx: usize) -> Leniency {
        let s = &self.data.settings;
        match s.check_mode {
            CheckMode::Strict => Leniency::Exact,
            CheckMode::Graduated => Leniency::for_stage(srs::stage_of(&self.state(idx), s)),
        }
    }

    fn submit(&mut self) {
        if self.reverse {
            self.submit_reverse();
            return;
        }
        let Study::Asking { idx, input, hint } = &mut self.study else { return };
        let idx = *idx;
        let typed = input.trim().to_string();
        if typed.is_empty() {
            return;
        }
        if check::looks_like_romaji(&typed) {
            *hint = Some("That's romaji. Switch the keyboard to hiragana (Alt + `).".into());
            return;
        }
        let mut verdict = check::check(&typed, &self.cards[idx].readings, self.leniency(idx));
        // A forgiven slip that spells another real word is a mistake (びよういん isn't 病院).
        if verdict == Verdict::Close && crate::jmdict::lookup(&typed, None).is_some_and(|e| e.word != self.cards[idx].word) {
            verdict = Verdict::Wrong;
        }
        if verdict == Verdict::Wrong {
            self.grade(idx, false);
        }
        self.retype.clear();
        self.study = Study::Revealed { idx, typed, verdict };
        self.on_reveal(idx);
    }

    fn slot(&self) -> Slot {
        match &self.session {
            Some(Session::Srs { slot, .. }) => *slot,
            _ => Slot::Normal,
        }
    }

    fn is_retry(&self) -> bool {
        self.slot() == Slot::Retry
    }

    fn is_leech(&self, idx: usize) -> bool {
        let st = self.state(idx);
        (st.leech && st.lapses > 0) || st.lapses >= self.data.settings.leech_threshold.max(1)
    }

    /// A leech answered right on the first try pays back one miss; at zero it's redeemed.
    fn redeem_leech(&mut self, idx: usize) {
        if !self.is_leech(idx) {
            return;
        }
        let mut st = self.state(idx);
        st.lapses = st.lapses.saturating_sub(1);
        st.leech = st.lapses > 0;
        if !st.leech {
            self.leech_cleared = Some((self.cards[idx].word.clone(), Self::now()));
        }
        self.data.states.insert(self.cards[idx].id.clone(), st);
    }

    fn leeches(&self) -> Vec<usize> {
        let mut v: Vec<usize> = (0..self.cards.len()).filter(|&i| self.is_vocab(i) && self.is_leech(i)).collect();
        v.sort_by_key(|&i| std::cmp::Reverse(self.state(i).lapses));
        v
    }

    /// Ghost reviews due now.
    /// How far the current session is, 0.0–1.0: words finished / (finished + still to do);
    /// timed random study counts elapsed time instead.
    fn session_progress(&self) -> Option<f32> {
        let on_screen = usize::from(matches!(self.study, Study::Asking { .. } | Study::Revealed { .. }));
        let (done, left) = match &self.session {
            None => return None,
            Some(Session::Casual { deadline: Some(d), started, .. }) => {
                let total = (d - started).max(1) as f32;
                return Some(((Self::now() - started) as f32 / total).clamp(0.0, 1.0));
            }
            Some(Session::Casual { queue, right, .. }) => (*right, queue.len() + on_screen),
            Some(Session::Srs { reviews_left, done, slot, .. }) => {
                let (new, learn, review) = self.counts();
                let reviews = (*reviews_left).min(review + self.ghosts_due());
                // A retry on screen was already taken off the retry queue.
                let retry_on_screen = if *slot == Slot::Retry { on_screen } else { 0 };
                (*done, reviews + new + learn + retry_on_screen)
            }
        };
        Some(if done + left == 0 { 1.0 } else { done as f32 / (done + left) as f32 })
    }

    fn ghosts_due(&self) -> usize {
        if !(self.bunpro() && self.data.settings.ghosts) {
            return 0;
        }
        let now = Self::now();
        (0..self.cards.len()).filter(|&i| self.in_scope(i) && self.state(i).ghost.is_some_and(|g| g.due <= now)).count()
    }

    /// Casual practice of the leeches (doesn't change scheduling).
    /// Casual practice of the `leech_count` most-missed leeches, in random order.
    fn start_leech_session(&mut self) {
        let mut v = self.leeches(); // most misses first
        v.truncate(self.data.settings.leech_count.max(1) as usize);
        self.shuffle(&mut v);
        let total = v.len();
        self.save();
        self.session_label = format!("Leech practice · {total} words");
        self.begin_session();
        self.session = Some(Session::Casual {
            queue: v.into(),
            right: 0,
            answered: 0,
            results: Vec::new(),
            started: Self::now(),
            deadline: None,
        });
        self.study = Study::Pick;
    }

    /// Moves a word's ghost on after a ghost answer, or starts one after a miss.
    fn update_ghost(&mut self, idx: usize, good: bool, fresh_miss: bool) {
        let now = Self::now();
        let id = self.cards[idx].id.clone();
        let mut st = self.state(idx);
        st.ghost = match (st.ghost, good, fresh_miss) {
            (_, false, _) => Some(srs::Ghost { due: srs::ceil_hour(now + (srs::GHOST_HOURS[0] * 3600.0) as i64), step: 0 }),
            (Some(g), true, false) => {
                let next = g.step as usize + 1;
                srs::GHOST_HOURS.get(next).map(|h| srs::Ghost { due: srs::ceil_hour(now + (h * 3600.0) as i64), step: next as u8 })
            }
            (g, true, _) => g,
        };
        self.data.states.insert(id, st);
    }

    /// Records an answer. Random study never schedules; Bunpro-style sessions bring missed words
    /// back until they're answered right, and only the first answer moves the SRS stage.
    fn grade(&mut self, idx: usize, good: bool) {
        self.grade_inner(idx, good);
        if !self.is_vocab(idx) {
            let id = self.cards[idx].id.clone();
            if let Some(st) = self.data.states.get_mut(&id) {
                if st.phase != Phase::New {
                    st.due = Self::round_to_day(st.due);
                }
                if let Some(g) = &mut st.ghost {
                    g.due = Self::round_to_day(g.due);
                }
            }
        }
        self.save();
    }

    fn grade_inner(&mut self, idx: usize, good: bool) {
        if self.is_casual() {
            let first_try = match &self.session {
                Some(Session::Casual { results, .. }) => !results.iter().any(|(i, _)| *i == idx),
                _ => false,
            };
            if good && first_try {
                self.redeem_leech(idx);
            }
            self.casual_answer(idx, good);
            // Casual practice leaves the word's stage alone but still feeds its ghost: a miss
            // starts one, and a right answer counts as the ghost review if one is due.
            if self.bunpro() && self.data.settings.ghosts {
                let ghost_due = self.state(idx).ghost.is_some_and(|g| g.due <= Self::now());
                if !good {
                    self.update_ghost(idx, false, true);
                } else if ghost_due {
                    self.update_ghost(idx, true, false);
                }
            }
            return;
        }
        let bunpro = self.bunpro();
        let slot = self.slot();
        let was_review = self.state(idx).phase == Phase::Review;
        // Retries aren't first tries; a ghost or a normal review is.
        if good && slot != Slot::Retry {
            self.redeem_leech(idx);
        }
        if let Some(Session::Srs { reviews_left, done, .. }) = &mut self.session {
            if slot == Slot::Ghost || (slot == Slot::Normal && was_review) {
                *reviews_left = reviews_left.saturating_sub(1);
            }
            // A right answer finishes the word for this session; so does a ghost (a miss
            // restarts it for another day). Other misses come back, so they still count as left.
            if good || slot == Slot::Ghost {
                *done += 1;
            }
        }
        match slot {
            Slot::Normal => self.answer(idx, if good { Grade::Good } else { Grade::Again }),
            Slot::Retry if !bunpro => self.answer(idx, if good { Grade::Good } else { Grade::Again }),
            Slot::Retry => {}
            Slot::Ghost => self.update_ghost(idx, good, false),
        }
        // A fresh miss of a word you'd learned leaves a ghost behind (not a brand-new word).
        if bunpro && !good && slot == Slot::Normal && was_review && self.data.settings.ghosts {
            self.update_ghost(idx, false, true);
        }
        // Answering a word's main review right also counts for its due ghost, so the same word
        // isn't asked twice in a row.
        let ghost_due = self.state(idx).ghost.is_some_and(|g| g.due <= Self::now());
        if bunpro && good && slot == Slot::Normal && ghost_due {
            self.update_ghost(idx, true, false);
        }
        if bunpro && !good {
            if let Some(Session::Srs { retry, .. }) = &mut self.session {
                if !retry.contains(&idx) {
                    retry.push_back(idx);
                }
            }
        }
    }

    /// Esc while answering: show the answer, counted as wrong.
    fn give_up(&mut self) {
        let Study::Asking { idx, .. } = &self.study else { return };
        let idx = *idx;
        self.grade(idx, false);
        self.retype.clear();
        self.study = Study::Revealed { idx, typed: String::new(), verdict: Verdict::Wrong };
        self.on_reveal(idx);
    }

    /// End of a random study / leech practice session: how it went, overall and by level and type.
    fn casual_summary_ui(&mut self, ui: &mut egui::Ui, enter: bool) {
        // In a timed run it's easy to hit Enter just as time runs out; give the stats screen a
        // moment before Enter closes it.
        const GRACE: f32 = 1.5;
        let since = *self.summary_since.get_or_insert_with(std::time::Instant::now);
        let waiting = since.elapsed().as_secs_f32() < GRACE;
        if waiting {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        let enter = enter && !waiting;
        let Some(Session::Casual { results, started, deadline, .. }) = &self.session else { return };
        let (results, started, timed) = (results.clone(), *started, deadline.is_some());
        // Each word's first answer decides "right first try" vs "missed".
        let mut seen = HashSet::new();
        let first: Vec<(usize, bool)> = results.iter().copied().filter(|(i, _)| seen.insert(*i)).collect();
        let words = first.len();
        let right_first = first.iter().filter(|(_, g)| *g).count();
        let missed: Vec<usize> = first.iter().filter(|(_, g)| !*g).map(|(i, _)| *i).collect();
        let answers = results.len();
        let ended = *self.summary_end.get_or_insert_with(Self::now);
        let end = match &self.session {
            Some(Session::Casual { deadline: Some(d), .. }) => ended.min(*d),
            _ => ended,
        };
        let secs = (end - started).max(0);
        let pct = |n: usize, d: usize| if d == 0 { "–".to_string() } else { format!("{:.0}%", n as f64 * 100.0 / d as f64) };

        let mut by_level = [(0usize, 0usize); 6]; // (words, right first try)
        let mut by_type = [(0usize, 0usize); 5];
        for &(i, good) in &first {
            let l = self.card_level(i);
            let t = word_type(&self.cards[i].notes);
            by_level[l].0 += 1;
            by_type[t].0 += 1;
            if good {
                by_level[l].1 += 1;
                by_type[t].1 += 1;
            }
        }

        let width = ui.available_width().min(600.0);
        let margin = ((ui.available_width() - width) / 2.0).max(0.0);
        let mut back = false;
        let mut again: Option<Vec<usize>> = None;
        let mut graph = None;
        egui::ScrollArea::vertical().id_salt("casual-summary").auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(margin);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.add_space(16.0);
                    ui.label(RichText::new("お疲れさま").font(display_font(40.0)));
                    ui.label(RichText::new(&self.session_label).color(MUTED));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        big_stat(ui, pct(right_first, words), "right first try", GREEN);
                        big_stat(ui, right_first.to_string(), "right", GREEN);
                        big_stat(ui, missed.len().to_string(), "missed", RED);
                        big_stat(ui, answers.to_string(), "answers in total", TEXT);
                        big_stat(ui, format!("{}:{:02}", secs / 60, secs % 60), "time", MUTED);
                    });
                    ui.add_space(14.0);

                    let table = |ui: &mut egui::Ui, id: &str, title: &str, names: &[&str], rows: &[(usize, usize)]| {
                        section(ui, title);
                        egui::Grid::new(id).num_columns(4).spacing([18.0, 6.0]).show(ui, |ui| {
                            ui.label("");
                            ui.label(RichText::new("right first try").small().color(MUTED));
                            ui.label(RichText::new("missed").small().color(MUTED));
                            ui.label(RichText::new("").small());
                            ui.end_row();
                            for (k, (n, ok)) in rows.iter().enumerate() {
                                if *n == 0 {
                                    continue;
                                }
                                ui.label(RichText::new(names[k]).size(16.0).color(BLUE));
                                progress(ui, *ok, *n, GREEN, "");
                                ui.label(RichText::new((n - ok).to_string()).color(if n > ok { RED } else { MUTED }));
                                ui.label(RichText::new(pct(*ok, *n)).color(MUTED));
                                ui.end_row();
                            }
                        });
                        ui.add_space(14.0);
                    };
                    table(ui, "summary-level", "By JLPT level", &["N5", "N4", "N3", "N2", "N1", "other"], &by_level);
                    table(ui, "summary-type", "By word type", &WORD_TYPES, &by_type);

                    if !missed.is_empty() {
                        section(ui, &format!("Missed ({})", missed.len()));
                        ui.horizontal_wrapped(|ui| {
                            for &i in &missed {
                                let c = &self.cards[i];
                                let r = ui
                                    .add(egui::Label::new(RichText::new(&c.word).size(19.0).color(RED)).sense(egui::Sense::click()))
                                    .on_hover_text(format!("{}\n{}\nclick for its graph", c.readings[0], c.meaning));
                                if r.clicked() {
                                    graph = Some(i);
                                }
                                ui.add_space(8.0);
                            }
                        });
                        ui.add_space(6.0);
                    }
                    let note = if self.bunpro() && self.data.settings.ghosts {
                        "Stages and due dates weren't changed. Each missed word got a ghost review."
                    } else {
                        "Stages and due dates weren't changed."
                    };
                    ui.label(RichText::new(note).small().color(MUTED));
                    ui.add_space(12.0);
                    row(ui, |ui| {
                        if ui.add(egui::Button::new("Back to menu").min_size(egui::vec2(150.0, 34.0))).clicked() || enter {
                            back = true;
                        }
                        if waiting {
                            ui.label(RichText::new("Enter works in a moment").small().color(MUTED));
                        }
                        let again_label = if timed {
                            format!("Review the {} failed (no time limit)", missed.len())
                        } else {
                            format!("Practise the {} missed", missed.len())
                        };
                        if !missed.is_empty()
                            && ui.add(egui::Button::new(again_label).min_size(egui::vec2(190.0, 34.0))).clicked()
                        {
                            again = Some(missed.clone());
                        }
                    });
                    ui.add_space(16.0);
                });
            });
        });
        if let Some(i) = graph {
            self.open_graph_for(i);
        }
        if again.is_some() || back {
            self.summary_since = None;
            self.summary_end = None;
        }
        if let Some(mut list) = again {
            self.shuffle(&mut list);
            let total = list.len();
            self.session_label = format!("Missed words · {total}");
            self.begin_session();
        self.session = Some(Session::Casual {
                queue: list.into(),
                right: 0,
                answered: 0,
                results: Vec::new(),
                started: Self::now(),
                deadline: None,
            });
            self.study = Study::Pick;
        } else if back {
            self.session = None;
            self.study = Study::Menu;
        }
    }

    /// Casual mode: missed cards come back at the end of the queue; nothing is scheduled.
    fn casual_answer(&mut self, idx: usize, good: bool) {
        if let Some(Session::Casual { queue, right, answered, results, deadline, .. }) = &mut self.session {
            *answered += 1;
            results.push((idx, good));
            if good {
                *right += 1;
            } else if deadline.is_none() {
                queue.push_back(idx);
            }
        }
    }

    fn request_sentences(&mut self, word: &str) {
        if !self.data.settings.show_sentences || self.sentences.contains_key(word) {
            return;
        }
        self.sentences.insert(word.to_string(), Remote::Loading);
        let w = word.to_string();
        self.spawn(move || Msg::Sentences(w.clone(), dict::sentences(&w)));
    }

    fn on_reveal(&mut self, idx: usize) {
        let card = self.cards[idx].clone();
        self.request_sentences(&card.word);
        if self.data.settings.autoplay_audio && self.data.settings.volume > 0 {
            self.request_audio(&card.word, &card.readings[0], true);
        }
        let ks = dict::kanji_of(&card.word);
        self.request_kanji(ks.clone());
        for k in ks {
            self.request_related(k);
        }
    }

    // ---------------------------------------------------------- deck helpers

    fn in_deck(&self, word: &str) -> bool {
        self.cards.iter().any(|c| c.deck.is_none() && c.word == word)
    }

    fn add_card(&mut self, word: &str, readings: Vec<String>, meaning: &str, notes: &str, priority: bool) -> Result<String, String> {
        if word.trim().is_empty() {
            return Err("The word is empty.".into());
        }
        let readings = if readings.is_empty() && word.trim().chars().all(is_kana) {
            vec![word.trim().to_string()]
        } else {
            readings
        };
        if readings.is_empty() {
            return Err("Add at least one reading.".into());
        }
        if let Some(bad) = readings.iter().find(|r| !r.chars().all(is_kana)) {
            return Err(format!("\"{bad}\" isn't kana. Readings must be hiragana."));
        }
        if self.cards.iter().any(|c| c.word == word.trim() && c.readings[0] == readings[0]) {
            return Err(format!("{} is already in your decks.", word.trim()));
        }
        let card = storage::add_user_card(word, &readings, meaning, notes, priority)?;
        let name = card.word.clone();
        self.cards.push(card);
        Ok(if priority {
            format!("Added {name} (priority): it comes first among new cards.")
        } else {
            format!("Added {name} to the word bank.")
        })
    }

    fn add_entry(&mut self, e: &Entry, priority: bool) -> Result<String, String> {
        self.add_card(&e.word, vec![e.reading.clone()], &e.meaning, &e.pos, priority)
    }

    fn open_browse(&mut self, query: String) {
        self.screen = Screen::Browse;
        self.browse.query = query;
        self.run_browse_search();
    }

    fn run_browse_search(&mut self) {
        let q = self.browse.query.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.browse.searched = q.clone();
        self.browse.results = Some(Remote::Loading);
        self.browse.status = None;
        self.spawn(move || Msg::Browse(dict::search(&q)));
    }

    // ---------------------------------------------------------- shared widgets

    /// Reading with pitch line (when known) and a play button.
    fn reading_line(&mut self, ui: &mut egui::Ui, word: &str, reading: &str, size: f32, color: Color32) {
        let accent = if self.data.settings.show_pitch { self.pitch_for(word, reading) } else { None };
        match accent.as_ref().and_then(|a| a.first()) {
            Some(&a) => {
                pitch::show(ui, reading, a, size, color)
                    .on_hover_text(format!("pitch: {} [{}]", pitch::pattern_name(reading, a), a));
            }
            None => {
                ui.label(RichText::new(reading).size(size).color(color));
            }
        }
        self.audio_button(ui, word, reading);
    }

    fn audio_button(&mut self, ui: &mut egui::Ui, word: &str, reading: &str) {
        let key = Self::audio_key(word, reading);
        match self.audio.get(&key) {
            Some(Remote::Loading) => {
                ui.spinner();
            }
            Some(Remote::Ready(None)) => {
                ui.label(RichText::new("no audio").small().color(MUTED));
            }
            _ => {
                if ui
                    .add(egui::Button::new(RichText::new("▶").color(MUTED)).frame(false))
                    .on_hover_text("Play recording")
                    .clicked()
                {
                    self.request_audio(word, reading, true);
                }
            }
        }
    }

    fn status_line(ui: &mut egui::Ui, status: &Option<(bool, String)>) {
        if let Some((ok, msg)) = status {
            ui.label(RichText::new(msg).color(if *ok { GREEN } else { RED }));
        }
    }

    // ---------------------------------------------------------- top bar

    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top")
            .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill).inner_margin(egui::Margin::symmetric(18, 12)))
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Dazai").size(18.0).color(MUTED));
                    ui.add_space(16.0);
                    for (screen, label) in [
                        (Screen::Study, "Study"),
                        (Screen::Browse, "Browse"),
                        (Screen::Add, "Add"),
                        (Screen::Reader, "Reader"),
                        (Screen::Conjugate, "Conjugate"),
                        (Screen::Pitch, "Pitch"),
                        (Screen::Stats, "Stats"),
                    ] {
                        let active = self.screen == screen;
                        let text = RichText::new(label).color(if active { TEXT } else { MUTED });
                        if ui.add(egui::Button::new(text).frame(false)).clicked() {
                            self.screen = screen;
                            if screen == Screen::Study && self.session.is_none() {
                                self.study = Study::Menu;
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let active = self.screen == Screen::Settings;
                        let text = RichText::new("Settings").color(if active { TEXT } else { MUTED });
                        if ui.add(egui::Button::new(text).frame(false)).clicked() {
                            self.screen = Screen::Settings;
                            self.draft = Some(SettingsDraft::from(&self.data.settings));
                        }
                        ui.add_space(10.0);
                        // Recording volume; 0% = silent (no autoplay either).
                        let vol = &mut self.data.settings.volume;
                        let resp = ui
                            .scope(|ui| {
                                ui.spacing_mut().slider_width = 80.0;
                                ui.spacing_mut().interact_size.y = 18.0;
                                ui.add(egui::Slider::new(vol, 0..=100).show_value(false))
                            })
                            .inner
                            .on_hover_text("Audio volume (0 = silent, no autoplay)");
                        let label = if *vol == 0 { "muted".to_string() } else { format!("vol {vol}%") };
                        ui.label(RichText::new(label).small().color(MUTED));
                        if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                            self.save();
                        }
                        if self.screen == Screen::Study && !self.cards.is_empty() {
                            let (n, l, r) = self.counts();
                            ui.add_space(12.0);
                            ui.label(RichText::new(r.to_string()).color(GREEN));
                            ui.label(RichText::new(l.to_string()).color(RED));
                            ui.label(RichText::new(n.to_string()).color(BLUE));
                        }
                    });
                });
            });
    }

    // ---------------------------------------------------------- study

    fn study_ui(&mut self, ui: &mut egui::Ui, enter: bool, esc: bool) {
        // Pick the next card; a finished SRS session keeps checking for learning cards coming due.
        let srs_waiting = matches!(self.study, Study::Done) && matches!(self.session, Some(Session::Srs { .. }));
        if matches!(self.study, Study::Pick) || srs_waiting {
            self.roll_day();
            self.study = match self.pick_next() {
                Some(idx) => {
                    let word = self.cards[idx].word.clone();
                    self.request_sentences(&word);
                    self.reverse = self.choose_reverse(idx);
                    Study::Asking { idx, input: String::new(), hint: None }
                }
                None => Study::Done,
            };
        }

        // Timed random study: the clock stops while an answer is shown. The pause starts when the
        // answer appears and the deadline moves on by its length when the next word comes up.
        let pause_id = egui::Id::new("timed-pause-start");
        let revealed = matches!(self.study, Study::Revealed { .. });
        let now_f = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        let paused: Option<f64> = ui.data(|d| d.get_temp(pause_id));
        if let Some(Session::Casual { deadline: Some(d), .. }) = &mut self.session {
            match (revealed, paused) {
                (true, None) => ui.data_mut(|m| m.insert_temp(pause_id, now_f)),
                (false, Some(start)) => {
                    *d += (now_f - start).round() as i64;
                    ui.data_mut(|m| m.remove::<f64>(pause_id));
                }
                _ => {}
            }
        } else if paused.is_some() {
            ui.data_mut(|m| m.remove::<f64>(pause_id));
        }
        // Timed random study: when time is up, the unanswered word on screen is dropped.
        if let Some(Session::Casual { deadline: Some(d), .. }) = &self.session {
            if Self::now() >= *d && matches!(self.study, Study::Asking { .. }) {
                self.study = Study::Done;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            }
        }
        if matches!(self.study, Study::Done) && self.is_casual() {
            self.casual_summary_ui(ui, enter);
            return;
        }
        // Session name, plus progress for random study / leech practice ("12 left · 7 right").
        let status = match &self.session {
            Some(Session::Casual { deadline: Some(d), answered, right, .. }) => {
                let left = (d - Self::now()).max(0);
                format!("{}  ·  {}:{:02} left  ·  {} right of {}", self.session_label, left / 60, left % 60, right, answered)
            }
            Some(Session::Casual { queue, right, .. }) => {
                // The card on screen was already taken off the queue.
                let current = usize::from(matches!(self.study, Study::Asking { .. }));
                format!("{}  ·  {} left  ·  {} right", self.session_label, queue.len() + current, right)
            }
            _ => self.session_label.clone(),
        };
        // Small tag above the word: why it's being asked.
        let tag = match &self.study {
            Study::Asking { idx, .. } => match (self.slot(), self.is_leech(*idx)) {
                (Slot::Ghost, _) => Some(("ghost review", BLUE)),
                (Slot::Retry, _) => Some(("missed earlier: try again", RED)),
                (_, true) => Some(("leech", AMBER)),
                _ => None,
            },
            _ => None,
        };
        let progress = self.session_progress();
        let avail = ui.available_height();
        match &mut self.study {
            Study::Menu => self.menu_ui(ui),
            Study::Pick => {}
            Study::Done => {
                let mut back = false;
                ui.vertical_centered(|ui| {
                    ui.add_space((avail * 0.22).max(20.0));
                    ui.label(RichText::new("お疲れさま").font(display_font(44.0)));
                    ui.add_space(8.0);
                    let (_, learn_left, review_left) = self.counts();
                    let still_due = review_left + learn_left + self.ghosts_due();
                    let msg = match &self.session {
                        _ if still_due > 0 => format!("Session done. {still_due} more reviews are due; start another session for them."),
                        _ if self.bunpro() => match self.next_batch() {
                            Some((t, n)) => format!(
                                "Session done. Next reviews: {n} at {}.",
                                clock(t)
                            ),
                            None => "Session done. Nothing else is due.".to_string(),
                        },
                        _ => match self.next_due_in() {
                            Some(s) if s < 3600 => format!("Session done. A learning card comes back in {}.", srs::format_secs(s)),
                            _ => "Session done. Nothing else is due.".to_string(),
                        },
                    };
                    ui.label(RichText::new(msg).color(MUTED));
                    ui.add_space(16.0);
                    if ui.add(egui::Button::new("Back to menu").min_size(egui::vec2(140.0, 34.0))).clicked() || enter {
                        back = true;
                    }
                });
                if back {
                    self.session = None;
                    self.study = Study::Menu;
                }
                ui.ctx().request_repaint_after(Duration::from_secs(10));
            }
            Study::Asking { idx, input, hint } => {
                let card = &self.cards[*idx];
                let reverse = self.reverse;
                // Kana-only words (onomatopoeia, loanwords…) have nothing to type: just reveal.
                let kana_card = !card.word.chars().any(dict::is_kanji) && !reverse;
                let mut submit = false;
                let mut quit = false;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&status).small().color(MUTED));
                    if let Some((t, c)) = tag {
                        ui.label(RichText::new(t).small().color(c));
                    }
                    if reverse {
                        ui.label(RichText::new("English → Japanese").small().color(BLUE));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("End session").small().color(MUTED)).frame(false)).clicked() {
                            quit = true;
                        }
                        if let Some(p) = progress {
                            ui.add_space(12.0);
                            ui.label(RichText::new(format!("{:.0}%", p * 100.0)).small().color(MUTED));
                        }
                    });
                });
                if let Some(p) = progress {
                    session_bar(ui, p);
                }
                ui.vertical_centered(|ui| {
                    ui.add_space((avail * 0.18).max(20.0));
                    if reverse {
                        // The meaning, and the part of speech as a nudge (without the level tags).
                        ui.set_max_width(ui.available_width().min(600.0));
                        ui.add(egui::Label::new(RichText::new(&card.meaning).size(26.0)).wrap());
                        let pos: Vec<&str> =
                            card.notes.split(" · ").filter(|t| !matches!(*t, "N5" | "N4" | "N3" | "N2" | "N1" | "Kaishi")).collect();
                        if !pos.is_empty() {
                            ui.label(RichText::new(pos.join(" · ")).small().color(MUTED));
                        }
                    } else {
                        ui.label(RichText::new(&card.word).font(display_font(76.0)).strong());
                    }
                    ui.add_space(24.0);
                    if kana_card {
                        let space = ui.input(|i| i.key_pressed(Key::Space));
                        let show = ui.add(egui::Button::new("Show meaning").min_size(egui::vec2(160.0, 36.0))).clicked();
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("nothing to type: Enter / Space to see the meaning, then grade yourself  ·  Esc if you don't know it")
                                .small()
                                .color(MUTED),
                        );
                        submit = enter || space || show;
                        return;
                    }
                    let edit = egui::TextEdit::singleline(input)
                        .font(FontId::new(28.0, FontFamily::Proportional))
                        .horizontal_align(egui::Align::Center)
                        .desired_width(300.0)
                        .hint_text(RichText::new(if reverse { "日本語" } else { "よみかた" }).color(MUTED.gamma_multiply(0.6)))
                        .margin(egui::Margin::symmetric(8, 8));
                    ui.add(edit).request_focus();
                    ui.add_space(6.0);
                    match hint {
                        Some(h) => ui.label(RichText::new(h.as_str()).color(AMBER)),
                        None => ui.label(
                            RichText::new(if reverse {
                                "type the Japanese word, with its kanji if it has any, then Enter  ·  Esc if you don't know it"
                            } else {
                                "type the reading, then Enter  ·  Esc if you don't know it"
                            })
                            .small()
                            .color(MUTED),
                        ),
                    };
                    submit = enter;
                });
                if quit {
                    self.session = None;
                    self.study = Study::Menu;
                } else if esc {
                    self.give_up();
                } else if submit && kana_card {
                    let idx = *idx;
                    self.study = Study::Revealed { idx, typed: String::new(), verdict: Verdict::Correct };
                    self.on_reveal(idx);
                } else if submit {
                    self.submit();
                }
            }
            Study::Revealed { idx, typed, verdict } => {
                let (idx, verdict, typed) = (*idx, *verdict, typed.clone());
                egui::ScrollArea::vertical().id_salt(("reveal", idx)).auto_shrink([false, false]).show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(24.0);
                        self.revealed_ui(ui, idx, &typed, verdict, enter);
                    });
                    // Custom cards (names, history, places) skip example sentences but keep the kanji.
                    if self.is_vocab(idx) {
                        ui.add_space(20.0);
                        self.sentences_ui(ui, idx);
                    }
                    ui.add_space(20.0);
                    self.kanji_section(ui, idx);
                });
            }
        }
    }

    /// Session start: reviews + word bank, a generated session, or casual random study.
    fn menu_ui(&mut self, ui: &mut egui::Ui) {
        let (_, learn, review) = self.counts();
        let bank = self.bank();
        let prio = bank.iter().filter(|&&i| self.cards[i].priority).count();
        let mut level_counts = [0usize; 6];
        for i in self.passed() {
            level_counts[self.card_level(i)] += 1;
        }
        let passed: usize = (0..6).filter(|&l| self.data.settings.casual_levels[l]).map(|l| level_counts[l]).sum();
        let width = ui.available_width().min(1000.0);
        let margin = ((ui.available_width() - width) / 2.0).max(0.0);
        let gap = 14.0;
        // Side by side when there's room; stacked in narrow windows.
        let two_cols = width >= 900.0;
        let col_w = if two_cols { ((width - gap) / 2.0).floor() } else { width };
        // Side by side, both boxes are drawn as tall as the taller one, Start buttons at the bottom.
        let target_h = if two_cols { self.menu_card_h } else { 0.0 };
        let mut heights = [0.0f32; 2];

        egui::ScrollArea::vertical().id_salt("menu").auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(margin);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.add_space(16.0);
                    ui.label(RichText::new("今日の勉強").font(display_font(34.0)));

                    // Status line: what's due now stands out, the rest is context.
                    let due_now = review + learn;
                    let ghosts = self.ghosts_due();
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let due_text = if ghosts > 0 {
                            format!("{due_now} reviews due (+{ghosts} ghosts)")
                        } else {
                            format!("{due_now} reviews due")
                        };
                        ui.label(RichText::new(due_text).color(if due_now + ghosts > 0 { TEXT } else { SOFT }));
                        let rest = if self.bunpro() {
                            let next = match self.next_batch() {
                                Some((t, n)) => format!("  ·  next: {n} at {}", clock(t)),
                                None => String::new(),
                            };
                            format!("{next}  ·  {} in the next 24h  ·  {} words in the bank", self.due_within(86_400), bank.len())
                        } else {
                            format!("  ·  {learn} learning  ·  {} words in the bank", bank.len())
                        };
                        ui.label(RichText::new(rest).color(MUTED));
                    });
                    ui.add_space(14.0);

                    let card_frame = || {
                        egui::Frame::new()
                            .fill(Color32::from_rgb(27, 27, 27))
                            .corner_radius(8.0)
                            .inner_margin(egui::Margin::symmetric(16, 14))
                    };
                    let start_button = |label: String, enabled: bool| {
                        egui::Button::new(RichText::new(label).color(if enabled { TEXT } else { MUTED }))
                            .min_size(egui::vec2(220.0, 34.0))
                            .stroke(egui::Stroke::new(1.0_f32, Color32::from_gray(if enabled { 80 } else { 55 })))
                    };

                    let due = review + learn + ghosts;
                    if self.review_count_auto {
                        self.review_count = due as u32;
                    }
                    self.review_count = self.review_count.min(due as u32);

                    let layout = if two_cols {
                        egui::Layout::left_to_right(egui::Align::Min)
                    } else {
                        egui::Layout::top_down(egui::Align::Min)
                    };
                    ui.with_layout(layout, |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(gap, gap);

                        // 1. Learning session: reviews, plus optional new words (word bank or generated).
                        ui.vertical(|ui| {
                            ui.set_width(col_w);
                            card_frame().show(ui, |ui| {
                                ui.set_width(col_w - 32.0);
                                let top = ui.cursor().top();
                                ui.label(RichText::new("Learning session").size(17.0));
                                ui.label(RichText::new("Due reviews, plus new words if you like.").small().color(MUTED));
                                ui.add_space(6.0);
                                field(ui, "Reviews", |ui| {
                                    if ui.add(egui::DragValue::new(&mut self.review_count).range(0..=due as u32)).changed() {
                                        self.review_count_auto = false;
                                    }
                                    ui.label(RichText::new(format!("of {due} due")).color(MUTED));
                                    if !self.review_count_auto
                                        && ui.add(egui::Button::new(RichText::new("all").small().color(MUTED)).frame(false)).clicked()
                                    {
                                        self.review_count_auto = true;
                                    }
                                });
                                field(ui, "English → Japanese", |ui| {
                                    percent_slider(ui, &mut self.data.settings.reverse_percent)
                                        .on_hover_text("Share of reviews of well-known words asked from the meaning. Replaces the normal question; no extra reviews.");
                                });
                                field(ui, "New words", |ui| {
                                    let st = &mut self.data.settings;
                                    ui.radio_value(&mut st.new_source, NewSource::None, "none");
                                    ui.radio_value(&mut st.new_source, NewSource::Bank, format!("bank ({})", bank.len()));
                                    ui.radio_value(&mut st.new_source, NewSource::Generate, "generate");
                                });
                                let source = self.data.settings.new_source;
                                match source {
                                    NewSource::None => {}
                                    NewSource::Bank => {
                                        field(ui, "How many", |ui| {
                                            self.bank_count = self.bank_count.min(bank.len() as u32);
                                            ui.add(egui::DragValue::new(&mut self.bank_count).range(0..=bank.len() as u32));
                                            let p = if prio > 0 { format!(" ({prio} priority)") } else { String::new() };
                                            ui.label(RichText::new(format!("of {}{p}", bank.len())).color(MUTED));
                                        });
                                        field(ui, "Order", |ui| {
                                            ui.radio_value(&mut self.data.settings.new_order, NewOrder::Added, "as added");
                                            ui.radio_value(&mut self.data.settings.new_order, NewOrder::Random, "random");
                                        });
                                    }
                                    NewSource::Generate => {
                                        let st = &mut self.data.settings;
                                        field(ui, "How many", |ui| {
                                            ui.add(egui::DragValue::new(&mut st.gen_total).range(1..=50));
                                        });
                                        field(ui, "With a known kanji", |ui| {
                                            st.gen_known = st.gen_known.min(st.gen_total);
                                            ui.add(egui::DragValue::new(&mut st.gen_known).range(0..=st.gen_total));
                                            ui.label(RichText::new(format!("{} only new kanji", st.gen_total - st.gen_known)).color(MUTED));
                                        });
                                    }
                                }

                                let reviews = self.review_count as usize;
                                let new = match source {
                                    NewSource::None => 0,
                                    NewSource::Bank => self.bank_count as usize,
                                    NewSource::Generate => self.data.settings.gen_total as usize,
                                };
                                let kind = if source == NewSource::Generate { "generated" } else { "new" };
                                let ready = (reviews > 0 || new > 0) && !self.gen.running;
                                let label = if reviews == 0 && new == 0 {
                                    "Nothing due".to_string()
                                } else {
                                    format!("Start: {}", Self::session_name(reviews, new, kind))
                                };
                                // Push the button to the bottom so both boxes' buttons line up.
                                let used = ui.cursor().top() - top;
                                heights[0] = used + 46.0;
                                ui.add_space((target_h - used - 46.0).max(0.0));
                                row(ui, |ui| {
                                    if ui.add_enabled(ready, start_button(label, ready)).clicked() {
                                        match source {
                                            NewSource::Generate => {
                                                self.pending_reviews = reviews;
                                                self.start_generation();
                                            }
                                            NewSource::Bank => self.start_bank_session(new, reviews),
                                            NewSource::None => self.start_bank_session(0, reviews),
                                        }
                                    }
                                    if self.gen.running {
                                        ui.spinner();
                                        ui.label(RichText::new(&self.gen.status).small().color(MUTED));
                                    }
                                });
                                if let Some(e) = &self.gen.error {
                                    ui.label(RichText::new(e).small().color(RED));
                                }
                            });
                        });

                        // 2. Drilling session: casual practice of passed words.
                        ui.vertical(|ui| {
                            ui.set_width(col_w);
                            card_frame().show(ui, |ui| {
                                ui.set_width(col_w - 32.0);
                                let top = ui.cursor().top();
                                ui.label(RichText::new("Drilling session").size(17.0));
                                ui.label(
                                    RichText::new("Words you've passed, at random. Stages don't change; misses leave a ghost review.")
                                        .small()
                                        .color(MUTED),
                                );
                                ui.add_space(6.0);
                                field(ui, "From", |ui| {
                                    egui::Grid::new("drill-levels").num_columns(3).spacing([14.0, 4.0]).show(ui, |ui| {
                                        let names = ["N5", "N4", "N3", "N2", "N1", "other"];
                                        for (l, name) in names.iter().enumerate() {
                                            let on = self.data.settings.casual_levels[l];
                                            let text = RichText::new(format!("{name} ({})", level_counts[l])).color(if on { TEXT } else { MUTED });
                                            ui.checkbox(&mut self.data.settings.casual_levels[l], text).on_hover_text(if l == 5 {
                                                "Passed words outside the JLPT lists"
                                            } else {
                                                "Passed words of this JLPT level"
                                            });
                                            if l == 2 {
                                                ui.end_row();
                                            }
                                        }
                                    });
                                });
                                field(ui, "English → Japanese", |ui| {
                                    percent_slider(ui, &mut self.data.settings.drill_reverse_percent)
                                        .on_hover_text("Share of drilled words asked from the meaning.");
                                });
                                field(ui, "Mode", |ui| {
                                    let st = &mut self.data.settings;
                                    ui.radio_value(&mut st.casual_timed, false, "by count");
                                    ui.radio_value(&mut st.casual_timed, true, "timed");
                                });
                                let timed = self.data.settings.casual_timed;
                                field(ui, if timed { "Minutes" } else { "Words" }, |ui| {
                                    let st = &mut self.data.settings;
                                    if timed {
                                        ui.add(egui::DragValue::new(&mut st.casual_minutes).range(1..=60));
                                    } else {
                                        st.casual_count = st.casual_count.clamp(1, passed.max(1) as u32);
                                        ui.add(egui::DragValue::new(&mut st.casual_count).range(1..=passed.max(1) as u32));
                                        ui.label(RichText::new(format!("of {passed} passed")).color(MUTED));
                                    }
                                });
                                if timed {
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new("Misses don't come back during the run; review them untimed afterwards.")
                                            .small()
                                            .color(MUTED),
                                    );
                                }
                                let label = match (passed > 0, timed) {
                                    (false, _) => "No passed words in those levels".to_string(),
                                    (true, true) => format!("Start timed drilling ({} min)", self.data.settings.casual_minutes),
                                    (true, false) => "Start drilling".to_string(),
                                };
                                let used = ui.cursor().top() - top;
                                heights[1] = used + 46.0;
                                ui.add_space((target_h - used - 46.0).max(0.0));
                                row(ui, |ui| {
                                    if ui.add_enabled(passed > 0, start_button(label, passed > 0)).clicked() {
                                        if timed {
                                            let m = self.data.settings.casual_minutes;
                                            self.start_timed(m);
                                        } else {
                                            let n = self.data.settings.casual_count as usize;
                                            self.start_casual(n);
                                        }
                                    }
                                });
                            });
                        });
                    });
                    // Next frame, both boxes take the natural height of the taller one.
                    let tallest = heights[0].max(heights[1]);
                    if (tallest - self.menu_card_h).abs() > 0.5 {
                        self.menu_card_h = tallest;
                        ui.ctx().request_repaint();
                    }
                    // 3. Leeches
                    let leeches = self.leeches();
                    if !leeches.is_empty() {
                        ui.add_space(10.0);
                        card_frame().show(ui, |ui| {
                            ui.set_width(width - 32.0);
                            ui.label(RichText::new(format!("Leeches ({})", leeches.len())).size(17.0).color(AMBER));
                            ui.label(
                                RichText::new(format!(
                                    "Words you've missed {}+ times. Hover for a reminder, click for the word's graph.",
                                    self.data.settings.leech_threshold
                                ))
                                .small()
                                .color(MUTED),
                            );
                            let mut open = None;
                            ui.horizontal_wrapped(|ui| {
                                for &i in leeches.iter().take(40) {
                                    let c = &self.cards[i];
                                    let r = ui
                                        .add(egui::Label::new(RichText::new(&c.word).size(18.0).color(AMBER)).sense(egui::Sense::click()))
                                        .on_hover_text(format!("{}\n{}\nmissed {} times", c.readings[0], c.meaning, self.state(i).lapses));
                                    if r.clicked() {
                                        open = Some(i);
                                    }
                                    ui.add_space(6.0);
                                }
                            });
                            ui.add_space(6.0);
                            field(ui, "Words", |ui| {
                                let st = &mut self.data.settings;
                                let max = leeches.len().max(1) as u32;
                                st.leech_count = st.leech_count.clamp(1, max);
                                ui.add(egui::DragValue::new(&mut st.leech_count).range(1..=max))
                                    .on_hover_text("The most-missed leeches are picked first.");
                                ui.label(RichText::new(format!("of {} leeches", leeches.len())).color(MUTED));
                            });
                            let n = (self.data.settings.leech_count as usize).min(leeches.len());
                            let label = if n == 1 { "Practise 1 leech".to_string() } else { format!("Practise {n} leeches") };
                            if ui.add(egui::Button::new(label).min_size(egui::vec2(180.0, 32.0))).clicked() {
                                self.start_leech_session();
                            }
                            ui.label(RichText::new("Casual practice: doesn't change stages, but misses still leave a ghost review.").small().color(MUTED));
                            if let Some(i) = open {
                                self.open_graph_for(i);
                            }
                        });
                    }
                    // 4. Custom decks: names, history, places; their own sessions, scheduled by day.
                    ui.add_space(10.0);
                    card_frame().show(ui, |ui| {
                        ui.set_width(width - 32.0);
                        ui.label(RichText::new("Custom decks").size(17.0));
                        ui.label(
                            RichText::new("Studied apart from your vocabulary, with the same stages, but by day: whatever is due waits for you until you open the deck.")
                                .small()
                                .color(MUTED),
                        );
                        field(ui, "New cards", |ui| {
                            ui.add(egui::DragValue::new(&mut self.custom_new).range(0..=50));
                            ui.label(RichText::new("per session").color(MUTED));
                        });
                        let mut start = None;
                        for (d, (title, _)) in storage::CUSTOM_DECKS.iter().enumerate() {
                            let (due, new, total) = self.custom_counts(d);
                            row(ui, |ui| {
                                ui.label(RichText::new(*title).size(16.0));
                                ui.label(RichText::new(format!("{due} due · {} of {total} started", total - new)).small().color(MUTED));
                                let n = self.custom_new.min(new);
                                let enabled = due + n > 0;
                                let label = if due > 0 { format!("Study {}", due + n) } else { format!("Learn {n}") };
                                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                                    start = Some(d);
                                }
                            });
                        }
                        if let Some(d) = start {
                            let n = self.custom_new;
                            self.start_custom_session(d, n);
                        }
                    });
                    ui.add_space(16.0);
                });
            });
        });
    }

    fn revealed_ui(&mut self, ui: &mut egui::Ui, idx: usize, typed: &str, verdict: Verdict, enter: bool) {
        let card = self.cards[idx].clone();
        if ui
            .add(egui::Label::new(RichText::new(&card.word).font(display_font(76.0)).strong()).sense(egui::Sense::click()))
            .on_hover_text("Show this word's graph")
            .clicked()
        {
            self.open_graph_for(idx);
        }
        ui.add_space(8.0);

        let color = if verdict == Verdict::Wrong { RED } else { GREEN };
        // Reading row, centered by estimating its width.
        let est = card.readings[0].chars().count() as f32 * 30.0 + 40.0;
        ui.horizontal(|ui| {
            ui.add_space(((ui.available_width() - est) / 2.0).max(0.0));
            self.reading_line(ui, &card.word, &card.readings[0], 30.0, color);
        });
        if card.readings.len() > 1 {
            ui.label(RichText::new(format!("also: {}", card.readings[1..].join("・"))).color(color));
        }
        match verdict {
            Verdict::Correct => {}
            Verdict::Close => {
                let why = self.leniency(idx).describe();
                ui.label(RichText::new(format!("close enough ({why}): you typed {typed}")).small().color(AMBER));
            }
            Verdict::Wrong if typed.is_empty() => {
                ui.label(RichText::new("skipped with Esc").small().color(MUTED));
            }
            Verdict::Wrong => {
                ui.label(RichText::new(typed).small().color(MUTED).strikethrough());
            }
        }
        if self.is_leech(idx) {
            ui.label(
                RichText::new(format!(
                    "leech · {} misses to pay back: each first-try right answer removes one. \
                     Take a moment with the kanji and examples below.",
                    self.state(idx).lapses
                ))
                .small()
                .color(AMBER),
            );
        }
        ui.add_space(12.0);
        ui.label(RichText::new(&card.meaning).size(20.0));
        if !card.notes.is_empty() {
            ui.label(RichText::new(&card.notes).small().color(MUTED));
        }
        if card.deck.is_some() {
            if let Some(tex) = self.portrait_texture(ui.ctx(), &card.word) {
                ui.add_space(8.0);
                let size = tex.size_vec2();
                let scale = (220.0 / size.y).min(260.0 / size.x).min(1.0);
                ui.add(egui::Image::new(&tex).fit_to_exact_size(size * scale).corner_radius(4.0))
                    .on_hover_text(format!("Portrait: Wikimedia Commons, {}", card.image.trim_start_matches("File:")));
            }
            if let Some(spot) = &card.map {
                ui.add_space(8.0);
                japan_map_ui(ui, spot);
            }
            if !card.description.is_empty() {
                ui.add_space(6.0);
                ui.scope(|ui| {
                    ui.set_max_width(520.0);
                    ui.add(egui::Label::new(RichText::new(&card.description).size(16.0).color(SOFT)).wrap());
                });
            }
        }
        ui.add_space(4.0);
        if ui
            .add(egui::Button::new(RichText::new("See graph").small().color(BLUE)).frame(false))
            .on_hover_text("Words linked to this one through shared kanji")
            .clicked()
        {
            self.open_graph_for(idx);
        }
        ui.add_space(20.0);

        let overlay = self.word_graph.is_some();
        let (space, k1, k2) = ui.input(|i| {
            (i.key_pressed(Key::Space), i.key_pressed(Key::Num1), i.key_pressed(Key::Num2))
        });
        let (space, k1, k2) = (space && !overlay, k1 && !overlay, k2 && !overlay);
        let casual = self.is_casual();

        let timed = matches!(self.session, Some(Session::Casual { deadline: Some(_), .. }));
        if verdict == Verdict::Wrong && self.data.settings.retype_misses && !timed {
            // Type the answer out once, with it on screen, before moving on.
            let reverse = self.directions.get(&idx).copied().unwrap_or(false) && card.word.chars().any(dict::is_kanji);
            ui.add(
                egui::TextEdit::singleline(&mut self.retype)
                    .font(FontId::new(28.0, FontFamily::Proportional))
                    .horizontal_align(egui::Align::Center)
                    .desired_width(300.0)
                    .hint_text(RichText::new(if reverse { "日本語" } else { "よみかた" }).color(MUTED.gamma_multiply(0.6)))
                    .margin(egui::Margin::symmetric(8, 8)),
            )
            .request_focus();
            let typed = check::normalize(&self.retype);
            let right = card.readings.iter().any(|r| check::normalize(r) == typed)
                || (!typed.is_empty() && typed == check::normalize(&card.word));
            let msg = if reverse { "type the word out to continue · Enter" } else { "type the reading out to continue · Enter" };
            if enter && right {
                self.retype.clear();
                self.study = Study::Pick;
            } else if enter && !self.retype.is_empty() {
                ui.label(RichText::new("not quite: copy it from above").small().color(AMBER));
            } else {
                ui.label(RichText::new(msg).small().color(MUTED));
            }
            return;
        }

        if verdict == Verdict::Wrong {
            let cont = ui.add(egui::Button::new("Continue").min_size(egui::vec2(140.0, 36.0)));
            let note = if casual || self.bunpro() {
                "you'll see it again this session · Enter"
            } else {
                "marked wrong · Enter"
            };
            ui.label(RichText::new(note).small().color(MUTED));
            if cont.clicked() || enter || space {
                self.study = Study::Pick;
            }
            return;
        }

        let (again_lbl, good_lbl) = if casual {
            ("Missed it".to_string(), "Got it".to_string())
        } else if self.is_retry() {
            ("Again  · retry".to_string(), "Good  · cleared".to_string())
        } else if self.slot() == Slot::Ghost {
            let st = self.state(idx);
            let next = st.ghost.map(|g| g.step as usize + 1).and_then(|n| srs::GHOST_HOURS.get(n).copied());
            let good = match next {
                Some(h) => format!("Good  · ghost {}", srs::format_secs((h * 3600.0) as i64)),
                None => "Good  · ghost gone".to_string(),
            };
            ("Again  · ghost 1d".to_string(), good)
        } else {
            let state = self.state(idx);
            let s = &self.data.settings;
            let now = Self::now();
            (
                format!("Again  {}", srs::preview(&state, Grade::Again, s, now)),
                format!("Good  {}", srs::preview(&state, Grade::Good, s, now)),
            )
        };

        let mut grade = None;
        let btn_w = 130.0;
        let total = btn_w * 2.0 + ui.spacing().item_spacing.x;
        ui.allocate_ui_with_layout(
            egui::vec2(total, 40.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                if ui.add(egui::Button::new(RichText::new(again_lbl).color(RED)).min_size(egui::vec2(btn_w, 36.0))).clicked() {
                    grade = Some(Grade::Again);
                }
                if ui.add(egui::Button::new(RichText::new(good_lbl).color(GREEN)).min_size(egui::vec2(btn_w, 36.0))).clicked() {
                    grade = Some(Grade::Good);
                }
            },
        );
        let hint = if casual { "1 · Missed      2 / Enter · Got it   (stage unchanged; misses leave a ghost)" } else { "1 · Again      2 / Enter · Good" };
        ui.label(RichText::new(hint).small().color(MUTED));

        if k1 {
            grade = Some(Grade::Again);
        } else if k2 || enter || space {
            grade = Some(Grade::Good);
        }
        if let Some(g) = grade {
            self.grade(idx, g == Grade::Good);
            self.study = Study::Pick;
        }
    }

    /// Card index for a word (first card with that spelling).
    fn card_for_word(&mut self, word: &str) -> Option<usize> {
        if self.card_index.0 != self.cards.len() {
            let mut m = HashMap::new();
            for (i, c) in self.cards.iter().enumerate().filter(|(_, c)| c.deck.is_none()) {
                m.entry(c.word.clone()).or_insert(i);
            }
            self.card_index = (self.cards.len(), m);
        }
        self.card_index.1.get(word).copied()
    }

    /// Example sentences, with the tested word highlighted and the words you've studied
    /// underlined: hover one for a summary, click for its graph.
    fn sentences_ui(&mut self, ui: &mut egui::Ui, idx: usize) {
        if !self.data.settings.show_sentences {
            return;
        }
        let word = self.cards[idx].word.clone();
        let sentences: Option<Vec<Sentence>> = match self.sentences.get(&word) {
            Some(Remote::Ready(v)) => Some(v.clone()),
            _ => None,
        };

        // Split the sentences into words once (about 0.3 ms each), then reuse.
        if let Some(v) = &sentences {
            if !self.example_tokens.contains_key(&word) {
                let keep = |w: &str| w.chars().count() >= 2 || w.chars().any(dict::is_kanji);
                let toks = v.iter().map(|snt| extract::tokenize_with(&snt.jp, &keep)).collect();
                self.example_tokens.insert(word.clone(), toks);
            }
        }

        // Pieces to draw: (text, colour, card to summarise on hover).
        let now = Self::now();
        let show_pitch = self.data.settings.show_pitch;
        let mut rendered: Vec<(Vec<(String, Color32, Option<usize>)>, String)> = Vec::new();
        if let (Some(v), Some(toks)) = (&sentences, self.example_tokens.get(&word).cloned()) {
            for (snt, tokens) in v.iter().zip(toks) {
                let target = snt.highlight.clone().unwrap_or_else(|| word.clone());
                // Character range of the tested word in the sentence.
                let hl = snt.jp.find(&target).map(|b| {
                    let start = snt.jp[..b].chars().count();
                    (start, start + target.chars().count())
                });
                let mut pieces = Vec::new();
                let mut pos = 0;
                for t in tokens {
                    let len = t.text.chars().count();
                    let in_target = hl.is_some_and(|(a, b)| pos < b && pos + len > a);
                    let card = t
                        .base
                        .as_deref()
                        .and_then(|b| self.card_for_word(b))
                        .filter(|&i| i != idx && self.state(i).phase != Phase::New);
                    let color = if in_target {
                        AMBER
                    } else if card.is_some() {
                        Color32::from_rgb(170, 205, 150)
                    } else {
                        TEXT
                    };
                    pieces.push((t.text, color, card));
                    pos += len;
                }
                rendered.push((pieces, snt.en.clone()));
            }
        }

        let width = ui.available_width().min(580.0);
        let margin = ((ui.available_width() - width) / 2.0).max(0.0);
        let mut open_graph = None;
        ui.horizontal(|ui| {
            ui.add_space(margin);
            ui.vertical(|ui| {
                ui.set_width(width);
                // Carousel: one sentence at a time; ‹ › or the ← → keys switch.
                let count = sentences.as_ref().map_or(0, |v| v.len());
                if self.example_pos.0 != word {
                    self.example_pos = (word.clone(), 0);
                }
                if count > 1 && self.word_graph.is_none() {
                    let (left, right) = ui.input(|i| (i.key_pressed(Key::ArrowLeft), i.key_pressed(Key::ArrowRight)));
                    if left {
                        self.example_pos.1 = (self.example_pos.1 + count - 1) % count;
                    }
                    if right {
                        self.example_pos.1 = (self.example_pos.1 + 1) % count;
                    }
                }
                let pos = if count > 0 { self.example_pos.1 % count } else { 0 };
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Examples").small().color(MUTED));
                    if count > 1 {
                        ui.add_space(6.0);
                        let arrow = |t: &str| egui::Button::new(RichText::new(t).color(SOFT)).frame(false).small();
                        if ui.add(arrow("‹")).on_hover_text("Previous (←)").clicked() {
                            self.example_pos.1 = (pos + count - 1) % count;
                        }
                        ui.label(RichText::new(format!("{} / {count}", pos + 1)).small().color(MUTED));
                        if ui.add(arrow("›")).on_hover_text("Next (→)").clicked() {
                            self.example_pos.1 = (pos + 1) % count;
                        }
                    }
                });
                // Room for two lines of Japanese plus the translation, so switching doesn't make
                // the screen below jump.
                let sentence_area = |ui: &mut egui::Ui| ui.set_min_height(78.0);
                match (self.sentences.get(&word), sentences.as_ref()) {
                    (Some(Remote::Failed(e)), _) => {
                        ui.label(RichText::new(e).small().color(RED));
                    }
                    (_, None) => {
                        ui.spinner();
                    }
                    (_, Some(v)) if v.is_empty() => {
                        ui.label(RichText::new("No example sentences found.").small().color(MUTED));
                    }
                    (_, Some(v)) if rendered.is_empty() => {
                        // Word list still loading: plain highlighted sentence.
                        ui.vertical(|ui| {
                            sentence_area(ui);
                            if let Some(snt) = v.get(pos) {
                                let target = snt.highlight.as_deref().unwrap_or(&word);
                                ui.add(egui::Label::new(highlight(&snt.jp, target, 19.0)).wrap());
                                ui.add(egui::Label::new(RichText::new(&snt.en).size(14.0).color(MUTED)).wrap());
                            }
                        });
                    }
                    _ => {
                        let font = FontId::new(19.0, FontFamily::Proportional);
                        ui.vertical(|ui| {
                        sentence_area(ui);
                        for (pieces, en) in rendered.iter().skip(pos).take(1) {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(0.0, 4.0);
                                for (text, color, card) in pieces {
                                    match card {
                                        None => {
                                            // One character at a time so lines can wrap anywhere.
                                            for ch in text.chars() {
                                                ui.label(RichText::new(ch.to_string()).font(font.clone()).color(*color));
                                            }
                                        }
                                        Some(i) => {
                                            let c = &self.cards[*i];
                                            let st = self.state(*i);
                                            let acc = if show_pitch {
                                                self.pitch_for(&c.word, &c.readings[0]).and_then(|a| a.first().copied())
                                            } else {
                                                None
                                            };
                                            let learned = st.phase == Phase::Review;
                                            let resp = ui
                                                .add(
                                                    egui::Label::new(RichText::new(text).font(font.clone()).color(*color).underline())
                                                        .sense(egui::Sense::click()),
                                                )
                                                .on_hover_ui(|ui| {
                                                    ui.set_max_width(280.0);
                                                    ui.label(RichText::new(&c.word).font(display_font(26.0)));
                                                    match acc {
                                                        Some(a) => {
                                                            pitch::show(ui, &c.readings[0], a, 17.0, SOFT);
                                                        }
                                                        None => {
                                                            ui.label(RichText::new(&c.readings[0]).size(17.0).color(SOFT));
                                                        }
                                                    }
                                                    ui.add(egui::Label::new(RichText::new(&c.meaning).size(14.0)).wrap());
                                                    let (status, col) = if learned {
                                                        (format!("learned · next review in {}", srs::format_secs(st.due - now)), GREEN)
                                                    } else {
                                                        ("learning".to_string(), RED)
                                                    };
                                                    ui.label(RichText::new(status).small().color(col));
                                                    ui.label(RichText::new("click for its graph").small().color(MUTED));
                                                });
                                            if resp.clicked() {
                                                open_graph = Some(*i);
                                            }
                                        }
                                    }
                                }
                            });
                            ui.add(egui::Label::new(RichText::new(en).size(14.0).color(MUTED)).wrap());
                        }
                        });
                        ui.label(RichText::new("underlined: words you've studied · hover for a reminder").small().color(MUTED.gamma_multiply(0.8)));
                    }
                }
            });
        });
        if let Some(i) = open_graph {
            self.open_graph_for(i);
        }
    }

    /// Per kanji: its meaning, words you've already studied with it, and more words to add.
    fn kanji_section(&mut self, ui: &mut egui::Ui, idx: usize) {
        let card = self.cards[idx].clone();
        let kanji = dict::kanji_of(&card.word);
        if kanji.is_empty() {
            return;
        }
        let width = ui.available_width().min(580.0);
        let margin = ((ui.available_width() - width) / 2.0).max(0.0);

        let mut open_graph: Option<String> = None;
        for k in kanji {
            ui.horizontal(|ui| {
                ui.add_space(margin);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui
                            .add(egui::Label::new(RichText::new(k.to_string()).font(display_font(36.0))).sense(egui::Sense::click()))
                            .on_hover_text("Browse words with this kanji")
                            .clicked()
                        {
                            self.open_browse(format!("*{k}*"));
                        }
                        ui.vertical(|ui| match self.kanji.get(&k.to_string()) {
                            Some(info) => {
                                ui.label(info.meanings.join(", "));
                                let mut r = Vec::new();
                                if !info.on_readings.is_empty() {
                                    r.push(info.on_readings.join("、"));
                                }
                                if !info.kun_readings.is_empty() {
                                    r.push(info.kun_readings.join("、"));
                                }
                                ui.label(RichText::new(r.join("   ")).small().color(MUTED));
                            }
                            None => {
                                ui.label(RichText::new("…").color(MUTED));
                            }
                        });
                    });

                    // Words you've already studied that use this kanji.
                    let now = Self::now();
                    let show_pitch = self.data.settings.show_pitch;
                    let known: Vec<(Card, CardState, Option<u8>)> = self
                        .cards
                        .iter()
                        .enumerate()
                        .filter(|(i, c)| *i != idx && c.word.contains(k))
                        .map(|(i, c)| (c.clone(), self.state(i)))
                        .filter(|(_, st)| st.phase != Phase::New)
                        .map(|(c, st)| {
                            let acc = if show_pitch {
                                self.pitch_for(&c.word, &c.readings[0]).and_then(|a| a.first().copied())
                            } else {
                                None
                            };
                            (c, st, acc)
                        })
                        .collect();
                    if !known.is_empty() {
                        ui.label(RichText::new(format!("You've studied ({})", known.len())).small().color(MUTED));
                        ui.horizontal_wrapped(|ui| {
                            for (c, st, acc) in &known {
                                let learned = st.phase == Phase::Review;
                                let col = if learned { GREEN } else { RED };
                                let lbl = ui.add(egui::Label::new(RichText::new(&c.word).size(18.0).color(col)).sense(egui::Sense::click()));
                                if lbl.clicked() {
                                    open_graph = Some(c.id.clone());
                                }
                                lbl.on_hover_ui(|ui| {
                                    ui.set_max_width(280.0);
                                    ui.label(RichText::new(&c.word).font(display_font(28.0)));
                                    match acc {
                                        Some(a) => {
                                            pitch::show(ui, &c.readings[0], *a, 17.0, SOFT);
                                        }
                                        None => {
                                            ui.label(RichText::new(&c.readings[0]).size(17.0).color(SOFT));
                                        }
                                    }
                                    ui.add(egui::Label::new(RichText::new(&c.meaning).size(14.0)).wrap());
                                    let status = if learned {
                                        format!("learned · next review in {}", srs::format_secs(st.due - now))
                                    } else {
                                        "learning".to_string()
                                    };
                                    ui.label(RichText::new(status).small().color(col));
                                    ui.label(RichText::new("click for its graph").small().color(MUTED));
                                });
                                ui.add_space(6.0);
                            }
                        });
                    }

                    // More words from the dictionary.
                    // One switch for every kanji block: hide words already in your decks.
                    let only_new_id = egui::Id::new("related-only-new");
                    let mut only_new: bool = ui.data_mut(|d| d.get_persisted(only_new_id)).unwrap_or(false);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("More words").small().color(MUTED));
                        if ui.checkbox(&mut only_new, RichText::new("only new").small().color(MUTED))
                            .on_hover_text("Hide words that are already in your decks")
                            .changed()
                        {
                            ui.data_mut(|d| d.insert_persisted(only_new_id, only_new));
                        }
                    });
                    // All of them, easiest JLPT level first, then those sharing more kanji you know;
                    // six per page.
                    const PER_PAGE: usize = 6;
                    let known = self.known_kanji();
                    let page_id = egui::Id::new(("related-page", k, idx));
                    let mut page: usize = ui.data(|d| d.get_temp(page_id)).unwrap_or(0);
                    let entries: Option<Vec<Entry>> = match self.related.get(&k) {
                        Some(Remote::Ready(v)) => {
                            let mut all: Vec<Entry> = v
                                .iter()
                                .filter(|e| e.word != card.word && !(only_new && self.in_deck(&e.word)))
                                .cloned()
                                .collect();
                            let level = |e: &Entry| match e.jlpt.as_deref() {
                                Some(j) => 5 - j.trim_start_matches('N').parse::<usize>().unwrap_or(0).min(5),
                                None => 9,
                            };
                            let shared = |e: &Entry| e.word.chars().filter(|c| *c != k && known.contains(c)).count();
                            // Stable sort keeps the dictionary's order (common first) within ties.
                            all.sort_by_key(|e| (level(e), std::cmp::Reverse(shared(e))));
                            let pages = all.len().div_ceil(PER_PAGE).max(1);
                            page = page.min(pages - 1);
                            if pages > 1 {
                                ui.horizontal(|ui| {
                                    if ui.add_enabled(page > 0, egui::Button::new("‹").frame(false)).clicked() {
                                        page -= 1;
                                    }
                                    ui.label(RichText::new(format!("{} / {} · {} words", page + 1, pages, all.len())).small().color(MUTED));
                                    if ui.add_enabled(page + 1 < pages, egui::Button::new("›").frame(false)).clicked() {
                                        page += 1;
                                    }
                                });
                                ui.data_mut(|d| d.insert_temp(page_id, page));
                            }
                            Some(all.into_iter().skip(page * PER_PAGE).take(PER_PAGE).collect())
                        }
                        Some(Remote::Failed(e)) => {
                            ui.label(RichText::new(e).small().color(RED));
                            None
                        }
                        _ => {
                            ui.spinner();
                            None
                        }
                    };
                    for e in entries.unwrap_or_default() {
                        self.entry_row(ui, &e, false, Some(k));
                    }
                    ui.add_space(8.0);
                });
            });
        }
        let status = self.browse.status.clone();
        ui.vertical_centered(|ui| Self::status_line(ui, &status));
        if let Some(id) = open_graph {
            self.open_graph(Root::Word(id));
        }
    }

    /// One dictionary result: word, reading (+pitch, audio), meaning, Add button.
    /// Kanji in words you've passed.
    fn known_kanji(&self) -> HashSet<char> {
        (0..self.cards.len())
            .filter(|&i| self.is_vocab(i) && self.state(i).phase == Phase::Review)
            .flat_map(|i| dict::kanji_of(&self.cards[i].word))
            .collect()
    }

    /// `focus`: the kanji this list is about; it stays white, not tinted as known.
    fn entry_row(&mut self, ui: &mut egui::Ui, e: &Entry, large: bool, focus: Option<char>) {
        let in_deck = self.in_deck(&e.word);
        // Kanji you already know are tinted yellow, and so is the reading of a word that has any.
        let mut known = self.known_kanji();
        if let Some(f) = focus {
            known.remove(&f);
        }
        let has_known = e.word.chars().any(|c| known.contains(&c));
        ui.horizontal(|ui| {
            let ws = if large { 28.0 } else { 20.0 };
            let mut job = egui::text::LayoutJob::default();
            for c in e.word.chars() {
                let color = if known.contains(&c) { AMBER } else { TEXT };
                job.append(&c.to_string(), 0.0, egui::TextFormat { font_id: display_font(ws), color, ..Default::default() });
            }
            ui.add_sized([if large { 120.0 } else { 90.0 }, ws + 10.0], egui::Label::new(job));
            let right_w = if large { 120.0 } else { 70.0 };
            let mid_w = (ui.available_width() - right_w).max(120.0);
            ui.vertical(|ui| {
                ui.set_width(mid_w);
                ui.horizontal(|ui| {
                    let rc = if has_known { AMBER.gamma_multiply(0.85) } else { SOFT };
                    self.reading_line(ui, &e.word, &e.reading, if large { 17.0 } else { 15.0 }, rc);
                    if e.common {
                        ui.label(RichText::new("common").small().color(GREEN));
                    }
                    if let Some(j) = &e.jlpt {
                        ui.label(RichText::new(j).small().color(BLUE));
                    }
                });
                ui.add(egui::Label::new(RichText::new(&e.meaning).size(14.0)).wrap());
                if large && !e.pos.is_empty() {
                    ui.label(RichText::new(&e.pos).small().color(MUTED));
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if in_deck {
                    if ui.add(egui::Button::new(RichText::new("Graph").color(MUTED)).frame(false)).clicked() {
                        if let Some(i) = self.cards.iter().position(|c| c.deck.is_none() && c.word == e.word) {
                            self.open_graph_for(i);
                        }
                    }
                    ui.label(RichText::new("in deck").small().color(MUTED));
                } else {
                    if ui.button("Add").clicked() {
                        self.browse.status = Some(match self.add_entry(e, self.add_priority) {
                            Ok(m) => (true, m),
                            Err(m) => (false, m),
                        });
                    }
                    if large && ui.add(egui::Button::new(RichText::new("Edit").color(MUTED)).frame(false)).clicked() {
                        self.add.mode = AddMode::Single;
                        self.add.fill(e);
                        self.screen = Screen::Add;
                    }
                }
            });
        });
    }

    // ---------------------------------------------------------- browse

    fn browse_ui(&mut self, ui: &mut egui::Ui, enter: bool) {
        ui.add_space(8.0);
        let mut go = false;
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.browse.query)
                .font(FontId::new(20.0, FontFamily::Proportional))
                .hint_text(RichText::new("日本語 · にほんご · japan · *学*").color(MUTED.gamma_multiply(0.7)))
                .desired_width(ui.available_width() - 90.0)
                .margin(egui::Margin::symmetric(8, 6));
            let resp = ui.add(edit);
            if (resp.has_focus() || resp.lost_focus()) && enter {
                go = true;
            }
            if ui.button("Search").clicked() {
                go = true;
            }
        });
        ui.label(
            RichText::new("Search the built-in dictionary (JMdict): kanji, kana, romaji or English. *学* finds words containing 学.")
                .small()
                .color(MUTED),
        );
        if go {
            self.run_browse_search();
        }
        let status = self.browse.status.clone();
        Self::status_line(ui, &status);
        ui.add_space(8.0);

        let results: Option<Vec<Entry>> = match &self.browse.results {
            None => None,
            Some(Remote::Loading) => {
                ui.spinner();
                None
            }
            Some(Remote::Failed(e)) => {
                ui.label(RichText::new(e).color(RED));
                None
            }
            Some(Remote::Ready(v)) => Some(v.clone()),
        };
        if let Some(results) = results {
            if results.is_empty() {
                ui.label(RichText::new(format!("No results for {}", self.browse.searched)).color(MUTED));
            }
            let salt = ("browse", self.browse.searched.clone());
            egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]).show(ui, |ui| {
                for e in &results {
                    self.entry_row(ui, e, true, None);
                    ui.separator();
                }
                ui.label(
                    RichText::new("Dictionary: JMdict (EDRDG, CC BY-SA 4.0), offline · audio: JapanesePod101 · pitch: Kanjium · portraits: Wikimedia Commons · map: Natural Earth")
                        .small()
                        .color(MUTED.gamma_multiply(0.7)),
                );
            });
        }
    }

    // ---------------------------------------------------------- add

    fn add_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            for (mode, label) in [(AddMode::Single, "Single word"), (AddMode::Text, "From text")] {
                let active = self.add.mode == mode;
                let text = RichText::new(label).size(17.0).color(if active { TEXT } else { MUTED });
                if ui.add(egui::Button::new(text).frame(false)).clicked() {
                    self.add.mode = mode;
                }
                ui.add_space(8.0);
            }
        });
        ui.add_space(8.0);
        match self.add.mode {
            AddMode::Single => self.add_single_ui(ui),
            AddMode::Text => self.add_text_ui(ui),
        }
    }

    fn priority_checkbox(&mut self, ui: &mut egui::Ui) {
        ui.checkbox(&mut self.add_priority, "Priority")
            .on_hover_text("Priority words are the first new words picked when you study from the word bank.");
    }

    /// Paste a text; its words are coloured (red = can add, yellow = in your decks). Hover a word
    /// for its summary; click a red word to add it, a yellow one to see its graph.
    fn add_text_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Paste Japanese text and press Find words. Hover a word for its meaning; click red words to add them.")
                .small()
                .color(MUTED),
        );
        // The box scrolls on its own, so a whole short story doesn't push the words off-screen.
        egui::ScrollArea::vertical().id_salt("text-input").max_height(120.0).show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.add.text)
                    .font(FontId::new(17.0, FontFamily::Proportional))
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .hint_text(RichText::new("昨日、図書館で面白い本を読みました。").color(MUTED.gamma_multiply(0.7))),
            );
        });
        let mut find = false;
        row(ui, |ui| {
            if ui.button("Find words").clicked() {
                find = true;
            }
            self.priority_checkbox(ui);
        });
        if find {
            self.add.tokens = extract::tokenize(&self.add.text);
            self.add.found = extract::words_of(&self.add.tokens);
            self.add.status = if self.add.found.is_empty() {
                Some((false, "No words with kanji found.".into()))
            } else {
                None
            };
            self.fetch_text_meanings();
        }
        let status = self.add.status.clone();
        Self::status_line(ui, &status);
        if self.add.tokens.is_empty() {
            return;
        }

        let in_deck: HashSet<String> = self.add.found.iter().filter(|f| self.in_deck(&f.word)).map(|f| f.word.clone()).collect();
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}", self.add.found.len() - in_deck.len())).color(RED));
            ui.label(RichText::new("to add").small().color(MUTED));
            ui.add_space(10.0);
            ui.label(RichText::new(format!("{}", in_deck.len())).color(AMBER));
            ui.label(RichText::new("already in your decks").small().color(MUTED));
        });
        ui.add_space(6.0);

        let tokens = self.add.tokens.clone();
        let found = self.add.found.clone();
        self.word_text_ui(ui, &tokens, &found, 22.0, 10.0, &[], "text-words");
    }

    /// Text split into words: red = can add, yellow = in your decks (hover for a summary, click
    /// to add / see the graph); characters of grammar patterns (`marks`) are blue with the
    /// grammar point on hover. Used by Add › From text and the Reader.
    #[allow(clippy::too_many_arguments)]
    fn word_text_ui(&mut self, ui: &mut egui::Ui, tokens: &[Token], found: &[Found], size: f32, gap: f32, marks: &[grammar::Mark], salt: &str) {
        let show_pitch = self.data.settings.show_pitch;
        let mut add: Option<Entry> = None;
        let mut graph: Option<usize> = None;
        let mut pending: Option<String> = None;
        let in_deck: HashSet<String> = found.iter().filter(|f| self.in_deck(&f.word)).map(|f| f.word.clone()).collect();
        let font = FontId::new(size, FontFamily::Proportional);
        egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(0.0, gap);
                let mut pos = 0usize;
                for t in tokens {
                    let Some(base) = &t.base else {
                        // Plain text, one character at a time so lines wrap anywhere.
                        for c in t.text.chars() {
                            let mark = marks.iter().find(|m| m.start <= pos && pos < m.end).copied();
                            pos += 1;
                            if c == '\n' {
                                ui.end_row();
                            } else if let Some(m) = mark {
                                // Part of a grammar pattern: blue, hover for the grammar point.
                                let r = ui.label(RichText::new(c.to_string()).font(font.clone()).color(BLUE));
                                grammar_hover(r, m.point);
                            } else {
                                ui.label(RichText::new(c.to_string()).font(font.clone()).color(SOFT));
                            }
                        }
                        continue;
                    };
                    pos += t.text.chars().count();
                    let known = in_deck.contains(base.as_str());
                    let entry = match self.add.meanings.get(base) {
                        Some(Remote::Ready(e)) => Some(e.clone()),
                        _ => None,
                    };
                    let color = if known { AMBER } else if matches!(entry, Some(None)) { RED.gamma_multiply(0.5) } else { RED };
                    let card_idx = if known { self.cards.iter().position(|c| c.deck.is_none() && &c.word == base) } else { None };
                    let reading = card_idx
                        .map(|i| self.cards[i].readings[0].clone())
                        .or_else(|| entry.as_ref().and_then(|e| e.as_ref().map(|e| e.reading.clone())))
                        .or_else(|| found.iter().find(|f| &f.word == base).map(|f| f.reading.clone()))
                        .unwrap_or_default();
                    let meaning: Option<String> = card_idx
                        .map(|i| self.cards[i].meaning.clone())
                        .or_else(|| entry.as_ref().and_then(|e| e.as_ref().map(|e| e.meaning.clone())));
                    let accent = if show_pitch { self.pitch_for(base, &reading).and_then(|a| a.first().copied()) } else { None };
                    let status_text = match card_idx {
                        Some(i) => {
                            let st = self.state(i);
                            let s = match st.phase {
                                Phase::New => "in your word bank".to_string(),
                                Phase::Learning | Phase::Relearning => "learning".to_string(),
                                Phase::Review => format!("known · next review in {}", srs::format_secs(st.due - Self::now())),
                            };
                            format!("{s} · click to see its graph")
                        }
                        None => match &entry {
                            Some(Some(_)) => "click to add it to your word bank".to_string(),
                            Some(None) => "not in the dictionary".to_string(),
                            None => "looking it up…".to_string(),
                        },
                    };
                    let jlpt = entry.as_ref().and_then(|e| e.as_ref().and_then(|e| e.jlpt.clone()));

                    let resp = ui
                        .add(
                            egui::Label::new(RichText::new(&t.text).font(font.clone()).color(color).underline())
                                .sense(egui::Sense::click()),
                        )
                        .on_hover_ui(|ui| {
                            ui.set_max_width(300.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(base).font(display_font(28.0)));
                                if let Some(j) = &jlpt {
                                    ui.label(RichText::new(j).small().color(BLUE));
                                }
                            });
                            match accent {
                                Some(a) => {
                                    pitch::show(ui, &reading, a, 17.0, SOFT);
                                }
                                None => {
                                    ui.label(RichText::new(&reading).size(17.0).color(SOFT));
                                }
                            }
                            match &meaning {
                                Some(m) => {
                                    ui.add(egui::Label::new(RichText::new(m).size(14.0)).wrap());
                                }
                                None => {
                                    ui.label(RichText::new("…").color(MUTED));
                                }
                            }
                            if t.text != *base {
                                ui.label(RichText::new(format!("appears as {}", t.text)).small().color(MUTED));
                            }
                            ui.label(RichText::new(&status_text).small().color(if known { AMBER } else { RED }));
                            // Its kanji, with words you've learned that share them.
                            for k in dict::kanji_of(base) {
                                let related: Vec<&str> = self
                                    .cards
                                    .iter()
                                    .enumerate()
                                    .filter(|(i, c)| c.word != *base && c.word.contains(k) && self.state(*i).phase == Phase::Review)
                                    .map(|(_, c)| c.word.as_str())
                                    .take(6)
                                    .collect();
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(k.to_string()).font(display_font(18.0)).color(if related.is_empty() { RED } else { GREEN }));
                                    if related.is_empty() {
                                        ui.label(RichText::new("new kanji").small().color(MUTED));
                                    } else {
                                        ui.label(RichText::new(related.join(" · ")).size(15.0).color(SOFT));
                                    }
                                });
                            }
                        });
                    if resp.clicked() {
                        match (card_idx, &entry) {
                            (Some(i), _) => graph = Some(i),
                            (None, Some(Some(e))) => add = Some(e.clone()),
                            (None, Some(None)) => {}
                            (None, None) => pending = Some(base.clone()),
                        }
                    }
                }
            });
            ui.add_space(16.0);
        });

        if let Some(e) = add {
            self.add.status = Some(match self.add_entry(&e, self.add_priority) {
                Ok(m) => (true, m),
                Err(m) => (false, m),
            });
        }
        if let Some(i) = graph {
            self.open_graph_for(i);
        }
        if let Some(w) = pending {
            self.add.status = Some((false, format!("Still looking up {w}, try again in a second.")));
        }
    }

    // ---------------------------------------------------------- pitch drill

    /// Next pitch question (skips words with no pitch data); `None` if nothing qualifies.
    fn pitch_next(&mut self) -> Option<PitchQ> {
        if self.pitch.by_reading.is_none() {
            let Remote::Ready(db) = &self.pitch_db else { return None };
            let mut m: HashMap<String, Vec<u8>> = HashMap::new();
            for list in db.values() {
                for (r, acc) in list {
                    let v = m.entry(r.clone()).or_default();
                    for &a in acc {
                        if !v.contains(&a) {
                            v.push(a);
                        }
                    }
                }
            }
            self.pitch.by_reading = Some(m);
        }
        for _ in 0..2 {
            while let Some(idx) = self.pitch.queue.pop() {
                let card = &self.cards[idx];
                let reading = card.readings[0].clone();
                let n = pitch::morae(&reading).len();
                if n < 2 {
                    continue;
                }
                let Some(accents) = self.pitch_for(&card.word, &reading) else { continue };
                let all = self.pitch.by_reading.as_ref().and_then(|m| m.get(&reading)).cloned().unwrap_or_default();
                let mut options: Vec<u8> = if self.pitch.pairs_only {
                    let mut o = all.clone();
                    o.extend(accents.iter().copied());
                    o
                } else {
                    (0..=n as u8).collect()
                };
                options.sort_unstable();
                options.dedup();
                if options.len() < 2 || (self.pitch.pairs_only && options.iter().all(|a| accents.contains(a))) {
                    continue;
                }
                return Some(PitchQ { idx, reading, accents, options, picked: None });
            }
            // Refill with passed words in random order.
            let mut pool = self.passed();
            self.shuffle(&mut pool);
            self.pitch.queue = pool;
        }
        None
    }

    fn pitch_ui(&mut self, ui: &mut egui::Ui, enter: bool) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.heading("Pitch");
            ui.add_space(16.0);
            let mut pairs = self.pitch.pairs_only;
            ui.radio_value(&mut pairs, false, "All words");
            ui.radio_value(&mut pairs, true, "Minimal pairs");
            if pairs != self.pitch.pairs_only {
                self.pitch.pairs_only = pairs;
                self.pitch.q = None;
            }
        });
        ui.label(
            RichText::new(
                "Listen and pick the pitch pattern: the line shows high and low per kana, and the short tail is a following particle (が). Your passed words only; nothing is scheduled. \
                 Number keys pick · Space replays · Enter next.",
            )
            .small()
            .color(MUTED),
        );
        if !matches!(self.pitch_db, Remote::Ready(_)) {
            ui.add_space(20.0);
            ui.label(RichText::new("Loading pitch data…").color(MUTED));
            return;
        }
        if self.data.settings.volume == 0 {
            ui.label(RichText::new("The volume (top bar) is at 0: turn it up to hear the words.").color(AMBER));
        }

        // A new question plays its word; words without a recording are skipped.
        if self.pitch.q.is_none() {
            self.pitch.q = self.pitch_next();
            if let Some(q) = &self.pitch.q {
                let (w, r) = (self.cards[q.idx].word.clone(), q.reading.clone());
                self.request_audio(&w, &r, true);
            }
        }
        let Some(q) = self.pitch.q.clone() else {
            ui.add_space(20.0);
            ui.label(RichText::new("No passed words with pitch data yet.").color(MUTED));
            return;
        };
        let card = self.cards[q.idx].clone();
        let key = Self::audio_key(&card.word, &q.reading);
        match self.audio.get(&key) {
            Some(Remote::Ready(None)) => {
                self.pitch.q = None; // no recording: next word
                ui.ctx().request_repaint();
                return;
            }
            Some(Remote::Failed(e)) => {
                ui.add_space(20.0);
                ui.label(RichText::new(format!("Couldn't get the recording ({e}). Audio needs the internet the first time.")).color(AMBER));
                if ui.button("Try another word").clicked() {
                    self.audio.remove(&key);
                    self.pitch.q = None;
                }
                return;
            }
            _ => {}
        }

        let (space, nums) = ui.input(|i| {
            let keys = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
            (i.key_pressed(Key::Space), keys.iter().position(|k| i.key_pressed(*k)))
        });
        let n = pitch::morae(&q.reading).len() as u8;
        let mut pick: Option<u8> = None;
        let mut next = false;
        let mut replay = space;

        ui.add_space(16.0);
        egui::ScrollArea::vertical().id_salt("pitch").auto_shrink([false, true]).max_height((ui.available_height() - 30.0).max(100.0)).show(ui, |ui| {
        ui.vertical_centered(|ui| {
            // Play and Next on top, so they're never pushed off screen.
            let loading = matches!(self.audio.get(&key), Some(Remote::Loading));
            let w = if q.picked.is_some() { 160.0 * 2.0 + 8.0 } else { 160.0 };
            ui.allocate_ui_with_layout(egui::vec2(w, 40.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new(if loading { "…" } else { "▶  Play again" }).size(18.0)).min_size(egui::vec2(160.0, 40.0))).clicked() {
                    replay = true;
                }
                if q.picked.is_some() && ui.add(egui::Button::new(RichText::new("Next  ›").size(18.0)).min_size(egui::vec2(160.0, 40.0))).clicked() {
                    next = true;
                }
            });
            if q.picked.is_some() && enter {
                next = true;
            }
            if !self.last_audio.is_empty() {
                ui.label(RichText::new(&self.last_audio).small().color(MUTED));
            }
            if let Some(p) = q.picked {
                let right = q.accents.contains(&p);
                let alike = !right && (p == 0 || p == n) && q.accents.iter().any(|&a| a == 0 || a == n);
                let (msg, c) = if right {
                    ("Right".to_string(), GREEN)
                } else if alike {
                    ("Counted as right: heiban and odaka sound the same said alone (the difference shows on a following particle).".to_string(), AMBER)
                } else {
                    (format!("It was {}", pitch::pattern_name(&q.reading, q.accents[0])), RED)
                };
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(msg).color(c)).wrap());
                // The word: kanji, pitch, meaning and where it stands in your reviews.
                ui.add_space(6.0);
                let stage = srs::stage_of(&self.state(q.idx), &self.data.settings);
                let g = stage_group(stage);
                let est = q.reading.chars().count() as f32 * 24.0 * q.accents.len() as f32 + 30.0;
                ui.label(RichText::new(&card.word).font(display_font(36.0)));
                ui.horizontal(|ui| {
                    ui.add_space(((ui.available_width() - est) / 2.0).max(0.0));
                    for &a in &q.accents {
                        pitch::show(ui, &q.reading, a, 24.0, SOFT);
                        ui.add_space(10.0);
                    }
                });
                ui.add(egui::Label::new(RichText::new(&card.meaning).size(18.0)).wrap());
                ui.label(
                    RichText::new(format!("stage {stage} · {}", srs::STAGE_GROUPS[g].0))
                        .small()
                        .color(STAGE_SHADES[g]),
                );
            }
            ui.add_space(12.0);
            for (k, &a) in q.options.iter().enumerate() {
                let color = match q.picked {
                    None => SOFT,
                    Some(_) if q.accents.contains(&a) => GREEN,
                    Some(p) if p == a => RED,
                    Some(_) => MUTED,
                };
                // A row: number + the reading with its pitch line (high/low per kana).
                let row = ui
                    .allocate_ui_with_layout(egui::vec2(260.0, 56.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        egui::Frame::new()
                            .fill(ui.visuals().widgets.inactive.weak_bg_fill)
                            .corner_radius(4.0)
                            .inner_margin(egui::Margin::symmetric(16, 6))
                            .show(ui, |ui| {
                                ui.set_min_size(egui::vec2(228.0, 44.0));
                                ui.label(RichText::new(format!("{}", k + 1)).size(22.0).color(MUTED));
                                ui.add_space(18.0);
                                pitch::show(ui, &q.reading, a, 26.0, color);
                            })
                            .response
                    })
                    .inner;
                let r = ui.interact(row.rect, ui.id().with(("pitch-opt", k)), egui::Sense::click());
                if r.hovered() && q.picked.is_none() {
                    ui.painter().rect_stroke(row.rect, 4.0, egui::Stroke::new(1.0_f32, MUTED), egui::StrokeKind::Inside);
                }
                if r.clicked() && q.picked.is_none() {
                    pick = Some(a);
                }
                r.on_hover_text(pitch::pattern_name(&q.reading, a));
                ui.add_space(6.0);
            }
            if q.picked.is_some() {
            } else if let Some(k) = nums {
                pick = q.options.get(k).copied();
            }
        });
        });

        if replay {
            self.request_audio(&card.word, &q.reading, true);
        }
        if let Some(p) = pick {
            let right = q.accents.contains(&p) || ((p == 0 || p == n) && q.accents.iter().any(|&a| a == 0 || a == n));
            let kind = match q.accents[0] {
                0 => 0,
                1 => 1,
                a if a == n => 3,
                _ => 2,
            };
            let t = &mut self.pitch.tally[kind];
            t.1 += 1;
            if right {
                t.0 += 1;
                self.pitch.streak += 1;
            } else {
                self.pitch.streak = 0;
            }
            if let Some(cur) = &mut self.pitch.q {
                cur.picked = Some(p);
            }
        }
        if next {
            self.pitch.q = None;
        }

        // Score by pattern.
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            for (k, name) in ["heiban", "atamadaka", "nakadaka", "odaka"].iter().enumerate() {
                let (r, t) = self.pitch.tally[k];
                if t > 0 {
                    ui.label(RichText::new(format!("{name} {r}/{t}")).small().color(MUTED));
                    ui.add_space(12.0);
                }
            }
            if self.pitch.streak > 1 {
                ui.label(RichText::new(format!("streak {}", self.pitch.streak)).small().color(GREEN));
            }
        });
    }

    // ---------------------------------------------------------- reader

    fn reader_ui(&mut self, ui: &mut egui::Ui) {
        if !self.reader.lib_loaded {
            self.reader.lib = reader::load_library();
            self.reader.lib_loaded = true;
        }
        // Files dropped on the window open in the Reader.
        let dropped: Vec<std::path::PathBuf> = ui.ctx().input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        for path in dropped {
            self.reader_open_file(path);
        }
        if self.reader.open.is_some() {
            self.reader_page_ui(ui);
        } else {
            self.reader_library_ui(ui);
        }
    }

    fn reader_fetch(&mut self, url: String, next_chapter: bool) {
        if url.trim().is_empty() {
            return;
        }
        self.reader.loading = true;
        self.reader.status = None;
        self.spawn(move || Msg::Reader(reader::fetch(&url), next_chapter));
    }

    fn reader_open_file(&mut self, path: std::path::PathBuf) {
        self.reader.loading = true;
        self.reader.status = None;
        self.spawn(move || Msg::Reader(reader::open_file(&path), false));
    }

    fn reader_loaded(&mut self, r: Result<reader::Loaded, String>) {
        self.reader.loading = false;
        match r {
            Err(e) => self.reader.status = Some((false, e)),
            Ok(l) => {
                self.reader.links = l.links.clone();
                let chars: usize = l.paras.iter().map(|p| p.chars().count()).sum();
                if chars < 80 {
                    self.reader.status = Some((
                        false,
                        if l.links.is_empty() {
                            "No Japanese text found on that page.".into()
                        } else {
                            "That looks like an index page: pick a link below.".into()
                        },
                    ));
                    self.reader.open = None;
                    return;
                }
                let meta = reader::store(&l);
                self.reader.lib.insert(0, meta);
                reader::save_library(&self.reader.lib);
                self.reader.open = Some((0, l.paras));
                self.reader.page = None;
            }
        }
    }

    fn reader_library_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.heading("Reader");
        ui.label(
            RichText::new("Read anything with your words marked: red = new, yellow = in your decks, blue = a grammar pattern. Hover for details.")
                .small()
                .color(MUTED),
        );
        ui.add_space(8.0);
        let mut fetch = false;
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.reader.url)
                    .desired_width((ui.available_width() - 90.0).max(200.0))
                    .hint_text("https://ncode.syosetu.com/…  ·  https://news.web.nhk/news/easy/  ·  any article"),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                fetch = true;
            }
            if ui.button("Fetch").clicked() {
                fetch = true;
            }
        });
        if fetch {
            let url = self.reader.url.clone();
            self.reader_fetch(url, false);
        }
        ui.horizontal(|ui| {
            if ui.button("Open file…").clicked() {
                if let Some(path) = rfd::FileDialog::new().add_filter("Books and text", &["epub", "pdf", "txt"]).pick_file() {
                    self.reader_open_file(path);
                }
            }
            ui.label(RichText::new("EPUB, PDF or TXT, or drop a file on the window").small().color(MUTED));
        });
        egui::CollapsingHeader::new("Paste text").show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("reader-paste").max_height(140.0).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut self.reader.paste).desired_rows(4).desired_width(f32::INFINITY));
            });
            if ui.button("Read it").clicked() && !self.reader.paste.trim().is_empty() {
                let l = reader::from_paste(&self.reader.paste);
                self.reader.paste.clear();
                self.reader_loaded(Ok(l));
            }
        });
        if self.reader.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Loading…").color(MUTED));
            });
        }
        let status = self.reader.status.clone();
        Self::status_line(ui, &status);
        ui.add_space(8.0);

        egui::ScrollArea::vertical().id_salt("reader-lib").auto_shrink([false, false]).show(ui, |ui| {
            // Links from an index page (a ranking, a table of contents, a news list).
            let mut go: Option<String> = None;
            if !self.reader.links.is_empty() {
                ui.label(RichText::new(format!("Links on that page ({})", self.reader.links.len())).color(MUTED));
                for (text, href) in self.reader.links.iter().take(150) {
                    if ui
                        .add(egui::Label::new(RichText::new(text).size(16.0).color(SOFT)).sense(egui::Sense::click()))
                        .on_hover_text(href)
                        .clicked()
                    {
                        go = Some(href.clone());
                    }
                }
                ui.add_space(12.0);
            }
            if let Some(u) = go {
                self.reader.url = u.clone();
                self.reader_fetch(u, false);
            }

            ui.label(RichText::new(format!("Library ({})", self.reader.lib.len())).color(MUTED));
            if self.reader.lib.is_empty() {
                ui.label(RichText::new("Nothing yet: fetch a page, open a file or paste a text.").small().color(MUTED));
            }
            let mut open = None;
            let mut delete = None;
            for (i, d) in self.reader.lib.iter().enumerate() {
                row(ui, |ui| {
                    if ui
                        .add(egui::Label::new(RichText::new(&d.title).size(17.0)).sense(egui::Sense::click()))
                        .on_hover_text(if d.source.is_empty() { "pasted text" } else { d.source.as_str() })
                        .clicked()
                    {
                        open = Some(i);
                    }
                    ui.label(RichText::new(format!("{} characters", d.chars)).small().color(MUTED));
                    if ui.add(egui::Button::new(RichText::new("remove").small().color(MUTED)).frame(false)).clicked() {
                        delete = Some(i);
                    }
                });
            }
            if let Some(i) = open {
                let paras = reader::load_text(&self.reader.lib[i].id);
                self.reader.open = Some((i, paras));
                self.reader.page = None;
            }
            if let Some(i) = delete {
                let d = self.reader.lib.remove(i);
                reader::delete(&d.id);
                reader::save_library(&self.reader.lib);
            }
        });
    }

    fn reader_page_ui(&mut self, ui: &mut egui::Ui) {
        let Some((i, paras)) = self.reader.open.take() else { return };
        let Some(meta) = self.reader.lib.get(i).cloned() else { return };
        let size = self.data.settings.reader_font.clamp(14.0, 40.0);
        let gap = (size * 0.6).round();

        // Header: back, title, text size.
        let mut back = false;
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new(RichText::new("‹ Library").color(MUTED)).frame(false)).clicked() {
                back = true;
            }
            ui.label(RichText::new(&meta.title).size(16.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let st = &mut self.data.settings;
                if ui.add(egui::Button::new(RichText::new("A+").color(MUTED)).frame(false)).clicked() {
                    st.reader_font = (st.reader_font + 2.0).min(40.0);
                }
                if ui.add(egui::Button::new(RichText::new("A−").color(MUTED)).frame(false)).clicked() {
                    st.reader_font = (st.reader_font - 2.0).max(14.0);
                }
            });
        });
        let status = self.add.status.clone();
        Self::status_line(ui, &status);

        // Pages sized to the space left (above the bottom bar).
        let avail = ui.available_size();
        let text_h = (avail.y - 96.0).max(120.0);
        let cols = ((avail.x - 30.0) / size) as usize;
        let rows = (text_h / (size + gap)) as usize;
        let starts = reader::paginate(&paras, cols, rows);
        let mut page = starts.iter().rposition(|&s| s <= meta.pos).unwrap_or(0);
        let pages = starts.len();
        let focus_free = ui.ctx().memory(|m| m.focused().is_none());
        if focus_free {
            ui.input(|inp| {
                if (inp.key_pressed(Key::ArrowRight) || inp.key_pressed(Key::PageDown)) && page + 1 < pages {
                    page += 1;
                }
                if (inp.key_pressed(Key::ArrowLeft) || inp.key_pressed(Key::PageUp)) && page > 0 {
                    page -= 1;
                }
            });
        }
        let (s0, e0) = (starts[page], starts.get(page + 1).copied().unwrap_or(paras.len()));

        // Tokens, words and grammar of this page, computed once per page.
        let key = (meta.id.clone(), s0, e0);
        if self.reader.page.as_ref().is_none_or(|p| p.0 != key) {
            let text = paras[s0..e0].iter().map(|p| format!("　{p}")).collect::<Vec<_>>().join("\n");
            let tokens = extract::tokenize(&text);
            let found = extract::words_of(&tokens);
            let marks = grammar::find(&text);
            self.fetch_meanings(found.iter().map(|f| f.word.clone()).collect());
            self.reader.page = Some((key, tokens, found, marks));
        }
        let (tokens, found, marks) = match &self.reader.page {
            Some((_, t, f, m)) => (t.clone(), f.clone(), m.clone()),
            None => Default::default(),
        };
        ui.allocate_ui(egui::vec2(avail.x, text_h), |ui| {
            ui.set_min_height(text_h);
            self.word_text_ui(ui, &tokens, &found, size, gap, &marks, &format!("reader-{}-{s0}", meta.id));
        });

        // Grammar points on this page.
        let mut seen: Vec<usize> = Vec::new();
        for m in &marks {
            if !seen.contains(&m.point) {
                seen.push(m.point);
            }
        }
        ui.horizontal_wrapped(|ui| {
            if !seen.is_empty() {
                ui.label(RichText::new("Grammar:").small().color(MUTED));
            }
            for p in seen {
                let r = ui.label(RichText::new(grammar::points()[p].name).size(14.0).color(BLUE));
                grammar_hover(r, p);
                ui.add_space(8.0);
            }
        });

        // Page bar.
        ui.horizontal(|ui| {
            if ui.add_enabled(page > 0, egui::Button::new("‹ Previous")).clicked() {
                page -= 1;
            }
            let mut shown = page + 1;
            ui.add(egui::DragValue::new(&mut shown).range(1..=pages));
            page = shown.clamp(1, pages) - 1;
            ui.label(RichText::new(format!("/ {pages}")).color(MUTED));
            if ui.add_enabled(page + 1 < pages, egui::Button::new("Next ›")).clicked() {
                page += 1;
            }
            if page + 1 == pages {
                if let Some(next) = meta.next.clone() {
                    if ui.button("Next chapter ›").on_hover_text(&next).clicked() {
                        self.reader_fetch(next, true);
                    }
                }
            }
            if self.reader.loading {
                ui.spinner();
            }
            ui.label(RichText::new("← → turn pages").small().color(MUTED));
        });

        // Remember the position.
        let pos = starts[page];
        if let Some(d) = self.reader.lib.get_mut(i) {
            if d.pos != pos {
                d.pos = pos;
                reader::save_library(&self.reader.lib);
            }
        }
        if back {
            self.reader.page = None;
            self.save(); // text size
        } else if self.reader.open.is_none() {
            // (a fetch may have opened something new meanwhile)
            self.reader.open = Some((i, paras));
        }
    }

    /// Looks up the found words in the bundled dictionary, for meanings.
    fn fetch_text_meanings(&mut self) {
        let words: Vec<String> = self.add.found.iter().map(|f| f.word.clone()).collect();
        self.fetch_meanings(words);
    }

    /// Looks up these words' meanings (on a worker thread), skipping ones already known.
    fn fetch_meanings(&mut self, words: Vec<String>) {
        let words: Vec<String> = words
            .into_iter()
            // No cap: a whole short story has hundreds of words, and each lookup is a hash hit.
            .filter(|w| !self.add.meanings.contains_key(w) && !self.in_deck(w))
            .collect();
        if words.is_empty() {
            return;
        }
        for w in &words {
            self.add.meanings.insert(w.clone(), Remote::Loading);
        }
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            for w in words {
                let r = Ok(crate::jmdict::lookup(&w, None).filter(|e| e.word == w));
                let _ = tx.send(Msg::TextMeaning(w, r));
                ctx.request_repaint();
            }
        });
    }

    fn add_single_ui(&mut self, ui: &mut egui::Ui) {
        let mut autofill = false;
        let mut submit = false;
        egui::Grid::new("add").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
            ui.label("Word");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.add.word)
                        .font(FontId::new(20.0, FontFamily::Proportional))
                        .desired_width(220.0),
                );
                if ui.button("Autofill").clicked() {
                    autofill = true;
                }
            });
            ui.end_row();
            ui.label("Reading(s)");
            ui.add(
                egui::TextEdit::singleline(&mut self.add.readings)
                    .hint_text(RichText::new("hiragana; separate several with spaces (leave empty for kana words)").color(MUTED.gamma_multiply(0.7)))
                    .desired_width(360.0),
            );
            ui.end_row();
            ui.label("Meaning");
            ui.add(egui::TextEdit::multiline(&mut self.add.meaning).desired_rows(2).desired_width(360.0));
            ui.end_row();
            ui.label("Notes");
            ui.add(
                egui::TextEdit::singleline(&mut self.add.notes)
                    .hint_text(RichText::new("e.g. noun, verb (godan)").color(MUTED.gamma_multiply(0.7)))
                    .desired_width(360.0),
            );
            ui.end_row();
        });

        let readings: Vec<String> = self
            .add
            .readings
            .split(|c: char| c.is_whitespace() || c == ',' || c == '、' || c == '・')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        if let (false, Some(r)) = (self.add.word.trim().is_empty(), readings.first()) {
            let (w, r) = (self.add.word.trim().to_string(), r.clone());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Preview").small().color(MUTED));
                ui.label(RichText::new(&w).font(display_font(26.0)));
                self.reading_line(ui, &w, &r, 18.0, SOFT);
            });
        }

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Add card").clicked() {
                submit = true;
            }
            self.priority_checkbox(ui);
        });
        let status = self.add.status.clone();
        Self::status_line(ui, &status);

        if autofill {
            let key = if self.add.word.trim().is_empty() { self.add.readings.trim() } else { self.add.word.trim() };
            if key.is_empty() {
                self.add.status = Some((false, "Type a word (or its reading) first.".into()));
            } else {
                let key = key.to_string();
                self.add.matches = Some(Remote::Loading);
                self.add.status = None;
                self.spawn(move || Msg::Autofill(dict::search(&key)));
            }
        }
        if submit {
            let (w, m, n) = (self.add.word.clone(), self.add.meaning.clone(), self.add.notes.clone());
            let prio = self.add_priority;
            self.add.status = Some(match self.add_card(&w, readings, &m, &n, prio) {
                Ok(msg) => {
                    let keep = std::mem::take(&mut self.add);
                    self.add = AddForm { text: keep.text, found: keep.found, meanings: keep.meanings, ..AddForm::default() };
                    (true, msg)
                }
                Err(e) => (false, e),
            });
        }

        // Other matches from the autofill search.
        ui.add_space(12.0);
        let mut pick = None;
        match &self.add.matches {
            Some(Remote::Loading) => {
                ui.spinner();
            }
            Some(Remote::Failed(e)) => {
                ui.label(RichText::new(e).color(RED));
            }
            Some(Remote::Ready(v)) if v.len() > 1 => {
                ui.label(RichText::new("Other matches (click to use)").small().color(MUTED));
                egui::ScrollArea::vertical().id_salt("matches").show(ui, |ui| {
                    for e in v.iter().take(12) {
                        let text = format!("{}  {}   {}", e.word, e.reading, e.meaning);
                        if ui.add(egui::Button::new(text).frame(false).wrap()).clicked() {
                            pick = Some(e.clone());
                        }
                    }
                });
            }
            _ => {}
        }
        if let Some(e) = pick {
            self.add.fill(&e);
        }
    }

    // ---------------------------------------------------------- graph / dashboard

    // ---------------------------------------------------------- conjugation drill

    /// Verbs and adjectives you've passed, in the enabled groups.
    fn drill_pool(&self) -> Vec<Word> {
        let mut seen = HashSet::new();
        self.passed()
            .into_iter()
            .filter_map(|i| {
                let c = &self.cards[i];
                conj::classify(&c.word, &c.readings[0], &c.notes, &c.meaning)
            })
            .filter(|w| self.drill.groups[drill_group(w.class)])
            .filter(|w| seen.insert(w.surface.clone()))
            .collect()
    }

    fn random_form(&mut self, w: &Word) -> Option<Form> {
        let kinds: Vec<Kind> = KINDS.iter().copied().enumerate().filter(|(i, _)| self.drill.kinds[*i]).map(|(_, k)| k).collect();
        if kinds.is_empty() {
            return None;
        }
        for _ in 0..30 {
            let kind = kinds[(self.rand() % kinds.len() as u64) as usize];
            let f = Form {
                kind,
                polite: self.drill.polite && self.rand() % 2 == 0,
                negative: self.drill.negative && self.rand() % 2 == 0,
                past: self.drill.past && self.rand() % 2 == 0,
            };
            let (p, n, t) = kind.toggles();
            let f = Form { polite: f.polite && p, negative: f.negative && n, past: f.past && t, kind };
            if conj::conjugate(w, f).is_some() {
                return Some(f);
            }
        }
        None
    }

    fn start_drill(&mut self) {
        let pool = self.drill_pool();
        if pool.is_empty() {
            return;
        }
        let mut questions = Vec::new();
        let mut tries = 0;
        while questions.len() < self.drill.count as usize && tries < self.drill.count * 50 {
            tries += 1;
            let w = pool[(self.rand() % pool.len() as u64) as usize].clone();
            let (Some(from), Some(to)) = (self.random_form(&w), self.random_form(&w)) else { continue };
            let shown = conj::conjugate(&w, from).unwrap().remove(0);
            let answers = conj::conjugate(&w, to).unwrap();
            let same = answers.iter().any(|a| *a == shown);
            if same && (!self.drill.trick || self.rand() % 4 != 0) {
                continue; // trick questions (answer = the given form) stay rare
            }
            questions.push(Question { word: w, from, shown, to, answers });
        }
        self.drill.run = Some(DrillRun { questions, pos: 0, input: String::new(), result: None, right: 0, mistakes: Vec::new() });
    }

    fn drill_ui(&mut self, ui: &mut egui::Ui, enter: bool, esc: bool) {
        if self.drill.run.is_none() {
            self.drill_setup_ui(ui, enter);
            return;
        }
        let furigana = self.drill.furigana;
        let show_meaning = self.drill.meaning;
        let run = self.drill.run.as_mut().unwrap();
        let avail = ui.available_height();

        // Finished: score and mistakes.
        if run.pos >= run.questions.len() {
            let (right, total) = (run.right, run.questions.len());
            let mistakes = run.mistakes.clone();
            let mut again = false;
            let mut back = false;
            egui::ScrollArea::vertical().id_salt("drill-end").auto_shrink([false, false]).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(30.0);
                    ui.label(RichText::new(format!("{right} / {total}")).font(display_font(48.0)));
                    ui.label(RichText::new("right").color(MUTED));
                    ui.add_space(16.0);
                    row(ui, |ui| {
                        ui.add_space((ui.available_width() - 300.0).max(0.0) / 2.0);
                        if ui.add(egui::Button::new("Again").min_size(egui::vec2(140.0, 34.0))).clicked() || enter {
                            again = true;
                        }
                        if ui.add(egui::Button::new("Change settings").min_size(egui::vec2(150.0, 34.0))).clicked() {
                            back = true;
                        }
                    });
                    if !mistakes.is_empty() {
                        ui.add_space(20.0);
                        ui.label(RichText::new("Mistakes").color(MUTED));
                        for (q, typed) in &mistakes {
                            let a = &q.answers[0];
                            ui.label(RichText::new(format!("{}  →  {}", q.shown.surface, q.to.describe())).size(16.0));
                            ui.label(RichText::new(format!("{}  ({})", a.surface, a.reading)).size(18.0).color(GREEN));
                            if !typed.is_empty() {
                                ui.label(RichText::new(typed).small().color(MUTED).strikethrough());
                            }
                            ui.add_space(8.0);
                        }
                    }
                });
            });
            if again {
                self.start_drill();
            } else if back {
                self.drill.run = None;
            }
            return;
        }

        let q = run.questions[run.pos].clone();
        let mut submit = false;
        let mut next = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} / {}  ·  {} right", run.pos + 1, run.questions.len(), run.right)).small().color(MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("Stop").small().color(MUTED)).frame(false)).clicked() {
                    run.pos = run.questions.len();
                }
            });
        });
        ui.vertical_centered(|ui| {
            ui.add_space((avail * 0.12).max(10.0));
            if furigana && q.shown.surface != q.shown.reading {
                ui.label(RichText::new(&q.shown.reading).size(16.0).color(MUTED));
            }
            ui.label(RichText::new(&q.shown.surface).font(display_font(52.0)));
            if show_meaning {
                ui.add(egui::Label::new(RichText::new(&q.word.meaning).size(14.0).color(SOFT)).wrap());
            }
            // The given form is named only after answering, so it doesn't give the answer away.
            if run.result.is_some() {
                ui.label(RichText::new(format!("given: {}", q.from.describe())).small().color(MUTED));
            }
            ui.add_space(14.0);
            ui.label(RichText::new("Change to").small().color(MUTED));
            ui.label(RichText::new(q.to.describe()).size(22.0).color(AMBER));
            ui.add_space(16.0);
            match run.result {
                None => {
                    let edit = egui::TextEdit::singleline(&mut run.input)
                        .font(FontId::new(26.0, FontFamily::Proportional))
                        .horizontal_align(egui::Align::Center)
                        .desired_width(380.0)
                        .hint_text(RichText::new("答え").color(MUTED.gamma_multiply(0.6)))
                        .margin(egui::Margin::symmetric(8, 8));
                    ui.add(edit).request_focus();
                    ui.label(RichText::new("kanji or hiragana · Enter to check · Esc if you don't know").small().color(MUTED));
                    submit = enter;
                }
                Some(ok) => {
                    let a = &q.answers[0];
                    ui.label(RichText::new(if ok { "Right" } else { "Not quite" }).size(18.0).color(if ok { GREEN } else { RED }));
                    if !ok && !run.input.trim().is_empty() {
                        ui.label(RichText::new(run.input.trim()).color(MUTED).strikethrough());
                    }
                    ui.label(RichText::new(&a.surface).font(display_font(34.0)).color(if ok { GREEN } else { TEXT }));
                    if a.surface != a.reading {
                        ui.label(RichText::new(&a.reading).size(17.0).color(SOFT));
                    }
                    if q.answers.len() > 1 {
                        let alts: Vec<&str> = q.answers[1..].iter().map(|p| p.surface.as_str()).collect();
                        ui.label(RichText::new(format!("also right: {}", alts.join(" · "))).small().color(MUTED));
                    }
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(format!("{} ({}) · {} · {}", q.word.surface, q.word.reading, q.word.class.label(), q.word.meaning))
                            .small()
                            .color(MUTED),
                    );
                    ui.add_space(10.0);
                    if ui.add(egui::Button::new("Next").min_size(egui::vec2(140.0, 34.0))).clicked() || enter {
                        next = true;
                    }
                }
            }
        });
        let run = self.drill.run.as_mut().unwrap();
        if run.result.is_none() && (submit || esc) {
            let typed = check::normalize(run.input.trim());
            if typed.is_empty() && !esc {
                return;
            }
            let ok = !esc
                && q.answers.iter().any(|a| check::normalize(&a.surface) == typed || check::normalize(&a.reading) == typed);
            run.result = Some(ok);
            if ok {
                run.right += 1;
            } else {
                run.mistakes.push((q, run.input.trim().to_string()));
            }
        } else if next {
            run.pos += 1;
            run.input.clear();
            run.result = None;
        }
    }

    fn drill_setup_ui(&mut self, ui: &mut egui::Ui, enter: bool) {
        let pool = self.drill_pool().len();
        let mut go = false;
        egui::ScrollArea::vertical().id_salt("drill-setup").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(8.0);
            ui.heading("Conjugation drill");
            ui.label(
                RichText::new("You get a word in one form and type it in another, using only verbs and adjectives you've learned. Doesn't affect your reviews.")
                    .small()
                    .color(MUTED),
            );
            ui.add_space(10.0);
            let d = &mut self.drill;
            row(ui, |ui| {
                ui.label("Questions");
                ui.add(egui::DragValue::new(&mut d.count).range(1..=200));
            });
            ui.add_space(6.0);
            ui.columns(2, |cols| {
                cols[0].label(RichText::new("Forms").color(MUTED));
                cols[0].checkbox(&mut d.polite, "Politeness (plain ↔ polite)");
                cols[0].checkbox(&mut d.negative, "Negative");
                cols[0].checkbox(&mut d.past, "Past");
                for (i, k) in KINDS.iter().enumerate() {
                    cols[0].checkbox(&mut d.kinds[i], k.label());
                }
                cols[1].label(RichText::new("Words").color(MUTED));
                for (i, g) in DRILL_GROUPS.iter().enumerate() {
                    cols[1].checkbox(&mut d.groups[i], *g);
                }
                cols[1].add_space(10.0);
                cols[1].label(RichText::new("Options").color(MUTED));
                cols[1].checkbox(&mut d.trick, "Trick questions (answer may be the given form)");
                cols[1].checkbox(&mut d.furigana, "Furigana on the given form");
                cols[1].checkbox(&mut d.meaning, "Show the word's meaning");
            });
            ui.add_space(10.0);
            ui.label(RichText::new(format!("{pool} learned words in the selected groups")).color(MUTED));
            let ready = pool > 0 && self.drill.kinds.iter().any(|k| *k);
            if ui.add_enabled(ready, egui::Button::new("Go").min_size(egui::vec2(160.0, 36.0))).clicked() || (enter && ready) {
                go = true;
            }
            if !ready {
                ui.label(RichText::new("Pick at least one form and one word group with learned words.").small().color(AMBER));
            }
        });
        if go {
            self.start_drill();
        }
    }

    // ---------------------------------------------------------- word graph

    fn open_graph(&mut self, root: Root) {
        match &mut self.word_graph {
            Some(g) => g.root = root,
            None => {
                self.word_graph = Some(WordGraph { root, distance: 1, studied_only: false, graph: Graph::default() })
            }
        }
    }

    fn open_graph_for(&mut self, idx: usize) {
        self.open_graph(Root::Word(self.cards[idx].id.clone()));
    }

    /// Words within `distance` steps of the root, nearest first: (card idx, hop), plus the total
    /// before capping.
    fn neighbourhood(&self, root: &Root, distance: usize, studied_only: bool) -> (Vec<(usize, usize)>, usize) {
        let mut by_kanji: HashMap<char, Vec<usize>> = HashMap::new();
        for (i, c) in self.cards.iter().enumerate() {
            if c.deck.is_some() || (studied_only && self.state(i).phase == Phase::New) {
                continue;
            }
            for k in dict::kanji_of(&c.word) {
                by_kanji.entry(k).or_default().push(i);
            }
        }
        let mut seen: HashSet<usize> = HashSet::new();
        let mut out: Vec<(usize, usize)> = Vec::new();
        let mut frontier: Vec<usize> = Vec::new();
        let mut used_kanji: HashSet<char> = HashSet::new();
        match root {
            Root::Word(id) => {
                if let Some(i) = self.cards.iter().position(|c| &c.id == id) {
                    seen.insert(i);
                    out.push((i, 0));
                    frontier.push(i);
                }
            }
            Root::Kanji(k) => {
                used_kanji.insert(*k);
                for &i in by_kanji.get(k).into_iter().flatten() {
                    if seen.insert(i) {
                        out.push((i, 1));
                        frontier.push(i);
                    }
                }
            }
        }
        let start = if matches!(root, Root::Kanji(_)) { 1 } else { 0 };
        for hop in start + 1..=distance {
            let mut next = Vec::new();
            for &w in &frontier {
                for k in dict::kanji_of(&self.cards[w].word) {
                    if !used_kanji.insert(k) {
                        continue;
                    }
                    for &i in by_kanji.get(&k).into_iter().flatten() {
                        if seen.insert(i) {
                            out.push((i, hop));
                            next.push(i);
                        }
                    }
                }
            }
            frontier = next;
        }
        let total = out.len();
        out.truncate(GRAPH_CAP);
        (out, total)
    }

    fn word_graph_ui(&mut self, ctx: &egui::Context) {
        let Some(mut wg) = self.word_graph.take() else { return };
        let (found, total) = self.neighbourhood(&wg.root, wg.distance, wg.studied_only);
        let words: Vec<GraphWord> = found
            .iter()
            .map(|&(i, hop)| GraphWord {
                id: self.cards[i].id.clone(),
                word: self.cards[i].word.clone(),
                reading: self.cards[i].readings[0].clone(),
                meaning: self.cards[i].meaning.clone(),
                status: status_of(&self.state(i)),
                hop,
            })
            .collect();
        // Kanji nodes: the root's kanji, plus any kanji shared by two or more words shown.
        let mut uses: HashMap<char, usize> = HashMap::new();
        for w in &words {
            for k in dict::kanji_of(&w.word) {
                *uses.entry(k).or_default() += 1;
            }
        }
        let mut keep: HashSet<char> = uses.iter().filter(|(_, n)| **n >= 2).map(|(k, _)| *k).collect();
        let (title, focus_key) = match &wg.root {
            Root::Word(id) => {
                let c = self.cards.iter().find(|c| &c.id == id);
                if let Some(c) = c {
                    keep.extend(dict::kanji_of(&c.word));
                }
                (c.map(|c| c.word.clone()).unwrap_or_default(), format!("w:{id}"))
            }
            Root::Kanji(k) => {
                keep.insert(*k);
                (k.to_string(), format!("k:{k}"))
            }
        };
        self.request_kanji(keep.iter().copied().collect());
        wg.graph.sync(&words, &keep);
        wg.graph.set_focus(Some(focus_key));

        let screen = ctx.screen_rect();
        let size = egui::vec2((screen.width() - 40.0).max(300.0), (screen.height() - 70.0).max(300.0));
        let mut open = true;
        let mut action = None;
        egui::Window::new(RichText::new(format!("{title}  ·  word graph")).size(16.0))
            .id(egui::Id::new("word-graph"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .fixed_size(size)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 18.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    match &wg.root {
                        Root::Word(id) => {
                            if let Some(c) = self.cards.iter().find(|c| &c.id == id) {
                                ui.label(RichText::new(&c.word).font(display_font(24.0)).color(BLUE));
                                ui.label(RichText::new(&c.readings[0]).color(SOFT));
                                let m: String = c.meaning.chars().take(60).collect();
                                ui.label(RichText::new(m).color(MUTED));
                            }
                        }
                        Root::Kanji(k) => {
                            ui.label(RichText::new(k.to_string()).font(display_font(24.0)).color(AMBER));
                            if let Some(info) = self.kanji.get(&k.to_string()) {
                                ui.label(RichText::new(info.meanings.iter().take(4).cloned().collect::<Vec<_>>().join(", ")).color(MUTED));
                            }
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Distance");
                    ui.add(egui::Slider::new(&mut wg.distance, 1..=5).show_value(true))
                        .on_hover_text("1 = words sharing a kanji with it; 2 = words sharing a kanji with those; …");
                    ui.add_space(12.0);
                    ui.checkbox(&mut wg.studied_only, "studied only");
                    ui.add_space(12.0);
                    let shown = words.len().saturating_sub(if matches!(wg.root, Root::Word(_)) { 1 } else { 0 });
                    let capped = if total > GRAPH_CAP { format!(" (nearest {GRAPH_CAP} of {total})") } else { String::new() };
                    ui.label(RichText::new(format!("{shown} related words{capped} · {} kanji", wg.graph.kanji_count())).color(MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("Recenter").color(MUTED)).frame(false)).clicked() {
                            wg.graph.recenter();
                        }
                    });
                });
                ui.add_space(4.0);
                action = wg.graph.ui(ui, &self.kanji);
            });
        match action {
            Some(graph::Action::OpenKanji(k)) => wg.root = Root::Kanji(k),
            Some(graph::Action::OpenWord(id)) => wg.root = Root::Word(id),
            None => {}
        }
        let esc = ctx.input(|i| i.key_pressed(Key::Escape));
        if open && !esc {
            self.word_graph = Some(wg);
        }
    }

    // ---------------------------------------------------------- stats

    fn stats_ui(&mut self, ui: &mut egui::Ui) {
        const DAY: i64 = 86_400;
        let now = Self::now();
        let (_, day_end) = Self::study_day();
        let day_start = day_end - DAY;
        // Custom decks (names, history, places) stay out of the vocabulary stats.
        let states: Vec<CardState> = (0..self.cards.len())
            .map(|i| if self.is_vocab(i) { self.state(i) } else { CardState::new(&self.data.settings) })
            .collect();

        egui::ScrollArea::vertical().id_salt("stats").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(8.0);
            ui.heading("Stats");
            ui.add_space(10.0);

            // Today
            let today: Vec<&ReviewLog> = self.data.log.iter().filter(|l| l.t >= day_start).collect();
            let good = today.iter().filter(|l| l.good).count();
            let new_today = today.iter().filter(|l| l.phase == Phase::New).count();
            let due_tomorrow = states.iter().filter(|s| s.phase == Phase::Review && s.due >= day_end && s.due < day_end + DAY).count();
            section(ui, "Today");
            ui.horizontal(|ui| {
                big_stat(ui, today.len().to_string(), "answers", TEXT);
                big_stat(
                    ui,
                    if today.is_empty() { "–".into() } else { format!("{:.0}%", good as f64 * 100.0 / today.len() as f64) },
                    "correct",
                    GREEN,
                );
                big_stat(ui, new_today.to_string(), "new words", BLUE);
                big_stat(ui, due_tomorrow.to_string(), "due tomorrow", AMBER);
            });
            ui.add_space(14.0);

            // Card counts
            let new = states.iter().filter(|s| s.phase == Phase::New).count();
            let learning = states.iter().filter(|s| matches!(s.phase, Phase::Learning | Phase::Relearning)).count();
            let young = states.iter().filter(|s| s.phase == Phase::Review && s.interval < 21.0).count();
            let mature = states.iter().filter(|s| s.phase == Phase::Review && s.interval >= 21.0).count();
            section(ui, "Cards");
            if self.bunpro() {
                // Bunpro's stage groups: Beginner … Mastered.
                let shades = STAGE_SHADES;
                let settings = &self.data.settings;
                let mut parts: Vec<(usize, &str, Color32)> = vec![(new, "new", MUTED)];
                for (g, (name, lo, hi)) in srs::STAGE_GROUPS.iter().enumerate() {
                    let n = states
                        .iter()
                        .filter(|s| s.phase != Phase::New)
                        .filter(|s| (*lo..=*hi).contains(&srs::stage_of(s, settings).max(1)))
                        .count();
                    parts.push((n, name, shades[g]));
                }
                stacked_bar(ui, &parts);
                ui.label(
                    RichText::new("Beginner 4h–1d · Adept 2–8d · Seasoned 2w–2mo · Expert 4–6mo · Mastered 1y")
                        .small()
                        .color(MUTED),
                );
            } else {
                let parts = [
                    (new, "new", MUTED),
                    (learning, "learning", RED),
                    (young, "young (< 21d)", Color32::from_rgb(160, 200, 130)),
                    (mature, "mature", Color32::from_rgb(90, 140, 80)),
                ];
                stacked_bar(ui, &parts);
            }
            ui.add_space(14.0);

            // Hourly forecast: what's due now, then each of the next 24 hourly batches.
            section(ui, "Next 24 hours");
            let base = srs::ceil_hour(now);
            let mut hourly = vec![0f32; 25];
            for s in states.iter().filter(|s| s.phase != Phase::New) {
                if s.due <= now {
                    hourly[0] += 1.0;
                } else {
                    let k = ((srs::ceil_hour(s.due) - base) / 3600 + 1) as usize;
                    if k < 25 {
                        hourly[k] += 1.0;
                    }
                }
            }
            let tips: Vec<String> = (0..25)
                .map(|k| {
                    if k == 0 {
                        format!("due now: {}", hourly[0])
                    } else {
                        format!("{}: {} cards", clock(base + (k as i64 - 1) * 3600), hourly[k])
                    }
                })
                .collect();
            bar_chart(ui, &hourly.iter().map(|&v| (v, 0.0)).collect::<Vec<_>>(), &tips, AMBER, "now", "+24h");
            ui.add_space(14.0);

            // Forecast
            section(ui, "Forecast: reviews due, next 30 days");
            let mut forecast = vec![0f32; 30];
            for s in states.iter().filter(|s| s.phase != Phase::New) {
                let d = ((s.due - day_start).max(0) / DAY) as usize;
                if d < 30 {
                    forecast[d] += 1.0;
                }
            }
            let tips: Vec<String> = (0..30)
                .map(|d| format!("{}: {} cards", if d == 0 { "today".to_string() } else { format!("in {d}d") }, forecast[d]))
                .collect();
            bar_chart(ui, &forecast.iter().map(|&v| (v, 0.0)).collect::<Vec<_>>(), &tips, BLUE, "today", "+30d");
            ui.add_space(14.0);

            // History
            section(ui, "Answers, last 30 days");
            let mut hist = vec![(0f32, 0f32); 30];
            for l in &self.data.log {
                let back = (day_end - 1 - l.t) / DAY;
                if (0..30).contains(&back) {
                    let i = 29 - back as usize;
                    if l.good {
                        hist[i].0 += 1.0;
                    } else {
                        hist[i].1 += 1.0;
                    }
                }
            }
            let tips: Vec<String> = (0..30)
                .map(|i| format!("{}: {} right, {} again", if i == 29 { "today".to_string() } else { format!("{}d ago", 29 - i) }, hist[i].0, hist[i].1))
                .collect();
            bar_chart(ui, &hist, &tips, GREEN, "-30d", "today");
            ui.add_space(6.0);
            let month: Vec<&ReviewLog> = self.data.log.iter().filter(|l| l.t >= now - 30 * DAY && l.phase == Phase::Review).collect();
            let rate = |pred: &dyn Fn(&ReviewLog) -> bool| {
                let v: Vec<_> = month.iter().filter(|l| pred(l)).collect();
                if v.is_empty() {
                    "–".to_string()
                } else {
                    format!("{:.0}% of {}", v.iter().filter(|l| l.good).count() as f64 * 100.0 / v.len() as f64, v.len())
                }
            };
            ui.label(
                RichText::new(format!(
                    "Retention (reviews, 30 days): young {} · mature {}",
                    rate(&|l| l.ivl < 21.0),
                    rate(&|l| l.ivl >= 21.0)
                ))
                .color(MUTED),
            );
            ui.add_space(14.0);

            // Leeches
            let leeches = self.leeches();
            section(ui, &format!("Leeches ({})", leeches.len()));
            if leeches.is_empty() {
                ui.label(RichText::new("None. Words missed often show up here.").small().color(MUTED));
            }
            let mut forgive = None;
            for &i in leeches.iter().take(30) {
                let c = &self.cards[i];
                row(ui, |ui| {
                    ui.label(RichText::new(&c.word).size(18.0).color(AMBER));
                    ui.label(RichText::new(&c.readings[0]).color(SOFT));
                    ui.label(RichText::new(format!("{} misses to pay back", states[i].lapses)).small().color(MUTED))
                        .on_hover_text("Each first-try right answer removes one; at zero the word is no longer a leech.");
                    if ui
                        .add(egui::Button::new(RichText::new("forgive").small().color(MUTED)).frame(false))
                        .on_hover_text("Reset its miss count so it's no longer a leech")
                        .clicked()
                    {
                        forgive = Some(i);
                    }
                });
            }
            if let Some(i) = forgive {
                let mut st = self.state(i);
                st.lapses = 0;
                st.leech = false;
                self.data.states.insert(self.cards[i].id.clone(), st);
                self.save();
            }
            ui.add_space(14.0);

            // JLPT
            section(ui, "JLPT");
            let mut words_known = [0usize; 5];
            let mut words_learning = [0usize; 5];
            let mut known_kanji: HashSet<char> = HashSet::new();
            // A word with several cards (日: ひ / にち) counts once: known if any card is passed.
            let mut word_best: HashMap<&str, Phase> = HashMap::new();
            // Words outside the JLPT lists (kana words count by their deck tags, like random study).
            let outside: HashSet<&str> =
                (0..self.cards.len()).filter(|&i| self.card_level(i) == 5).map(|i| self.cards[i].word.as_str()).collect();
            // Highest stage group per known word.
            let mut word_group: HashMap<&str, usize> = HashMap::new();
            for (i, c) in self.cards.iter().enumerate() {
                let phase = states[i].phase;
                if phase == Phase::Review {
                    known_kanji.extend(dict::kanji_of(&c.word));
                    let g = stage_group(srs::stage_of(&states[i], &self.data.settings));
                    let e = word_group.entry(c.word.as_str()).or_insert(g);
                    *e = (*e).max(g);
                }
                let rank = |p: Phase| match p {
                    Phase::Review => 2,
                    Phase::Learning | Phase::Relearning => 1,
                    Phase::New => 0,
                };
                let e = word_best.entry(c.word.as_str()).or_insert(phase);
                if rank(phase) > rank(*e) {
                    *e = phase;
                }
            }
            let mut word_groups = [[0usize; 5]; 5]; // [level][stage group]
            let (mut other_known, mut other_learning, mut other_groups) = (0usize, 0usize, [0usize; 5]);
            for (w, phase) in &word_best {
                if outside.contains(*w) && !self.jlpt.word_level.contains_key(*w) {
                    match phase {
                        Phase::Review => {
                            other_known += 1;
                            other_groups[word_group.get(*w).copied().unwrap_or(0)] += 1;
                        }
                        Phase::Learning | Phase::Relearning => other_learning += 1,
                        Phase::New => {}
                    }
                }
                if let Some(&l) = self.jlpt.word_level.get(*w) {
                    match phase {
                        Phase::Review => {
                            words_known[l] += 1;
                            word_groups[l][word_group.get(*w).copied().unwrap_or(0)] += 1;
                        }
                        Phase::Learning | Phase::Relearning => words_learning[l] += 1,
                        Phase::New => {}
                    }
                }
            }
            let mut kanji_known = [0usize; 5];
            for k in &known_kanji {
                if let Some(&l) = self.jlpt.kanji_level.get(k) {
                    kanji_known[l] += 1;
                }
            }
            egui::Grid::new("jlpt").num_columns(3).spacing([18.0, 8.0]).show(ui, |ui| {
                ui.label("");
                ui.label(RichText::new("words").small().color(MUTED));
                ui.label(RichText::new("kanji").small().color(MUTED));
                ui.end_row();
                let pct = |n: usize, d: usize| if d == 0 { 0.0 } else { n as f64 * 100.0 / d as f64 };
                for l in 0..5 {
                    ui.label(RichText::new(LEVELS[l]).size(16.0).color(BLUE));
                    let learning = if words_learning[l] > 0 { format!("  +{} learning", words_learning[l]) } else { String::new() };
                    let w = format!("{:.0}%{learning}", pct(words_known[l], self.jlpt.word_totals[l]));
                    stage_progress(ui, word_groups[l], self.jlpt.word_totals[l], &w);
                    let k = format!("{:.0}%", pct(kanji_known[l], self.jlpt.kanji_totals[l]));
                    progress(ui, kanji_known[l], self.jlpt.kanji_totals[l], AMBER, &k);
                    ui.end_row();
                }
                // Everything the JLPT covers, N5 to N1 together.
                let (wk, wt): (usize, usize) = (words_known.iter().sum(), self.jlpt.word_totals.iter().sum());
                let (kk, kt): (usize, usize) = (kanji_known.iter().sum(), self.jlpt.kanji_totals.iter().sum());
                ui.label(RichText::new("Total").size(16.0).strong());
                let sum = |rows: &[[usize; 5]; 5]| {
                    let mut t = [0usize; 5];
                    for r in rows {
                        for (g, n) in r.iter().enumerate() {
                            t[g] += n;
                        }
                    }
                    t
                };
                stage_progress(ui, sum(&word_groups), wt, &format!("{:.1}% of all JLPT words", pct(wk, wt)));
                progress(ui, kk, kt, AMBER, &format!("{:.1}% of all JLPT kanji", pct(kk, kt)));
                ui.end_row();
                // Words outside the JLPT: no list to measure against, so just the count.
                ui.label(RichText::new("Other").size(16.0).color(BLUE));
                let learning = if other_learning > 0 { format!("  +{other_learning} learning") } else { String::new() };
                ui.label(RichText::new(format!("{other_known} words known{learning}")).size(14.0))
                    .on_hover_ui(|ui| {
                        ui.label(RichText::new("Words in no JLPT list").color(MUTED));
                        for (g, (name, ..)) in srs::STAGE_GROUPS.iter().enumerate() {
                            ui.label(RichText::new(format!("{name}: {}", other_groups[g])).color(STAGE_SHADES[g]));
                        }
                    });
                ui.label("");
                ui.end_row();
            });
            ui.horizontal_wrapped(|ui| {
                for (g, (name, ..)) in srs::STAGE_GROUPS.iter().enumerate() {
                    ui.label(RichText::new("■").color(STAGE_SHADES[g]));
                    ui.label(RichText::new(*name).small().color(MUTED));
                    ui.add_space(6.0);
                }
                ui.label(RichText::new("· words by stage; hover a bar for the counts").small().color(MUTED));
            });
            ui.label(
                RichText::new(format!(
                    "Known = passed (in review). {} kanji known in total. Word lists: JMdict JLPT tags (kanji words); kanji: kanji-data.",
                    known_kanji.len()
                ))
                .small()
                .color(MUTED),
            );
            ui.add_space(20.0);
        });
    }

    // ---------------------------------------------------------- settings

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        if self.draft.is_none() {
            self.draft = Some(SettingsDraft::from(&self.data.settings));
        }
        let Some(d) = &mut self.draft else { return };
        let mut save = false;
        let mut reset = false;
        let mut cancel = false;

        egui::ScrollArea::vertical().id_salt("settings").show(ui, |ui| {
            ui.add_space(8.0);
            ui.heading("Settings");
            ui.add_space(12.0);

            // Recovery: copy the data files exactly as this process sees them (the clipboard isn't
            // affected by antivirus file virtualization, which once hid the real files).
            if ui.button("Copy my data files to the clipboard").clicked() {
                let dir = storage::data_dir();
                let read = |p: std::path::PathBuf| std::fs::read_to_string(&p).unwrap_or_else(|e| format!("<{e}>"));
                let dump = format!(
                    "=====PROGRESS=====\n{}\n=====MY_WORDS=====\n{}\n=====END=====",
                    read(dir.join("progress.json")),
                    read(dir.join("decks").join("my_words.json"))
                );
                ui.ctx().copy_text(dump);
            }
            ui.add_space(12.0);
            ui.label(RichText::new("Answer checking").color(MUTED));
            ui.horizontal(|ui| {
                ui.radio_value(&mut d.settings.check_mode, CheckMode::Strict, "Strict");
                ui.radio_value(&mut d.settings.check_mode, CheckMode::Graduated, "Graduated");
            });
            let desc = match d.settings.check_mode {
                CheckMode::Strict => "The reading must match exactly (katakana for hiragana is fine).",
                CheckMode::Graduated => {
                    "Stricter as a word matures. Beginner: one wrong, missing or extra kana is forgiven \
                     (readings of 3+ kana). Adept and Seasoned: only slips that sound alike, i.e. voicing \
                     (か/が, は/ば/ぱ), a missing long vowel or っ, small vs. big kana. Expert and Mastered: \
                     exact. A slip that spells another real word is always a mistake."
                }
            };
            ui.label(RichText::new(desc).small().color(MUTED));
            ui.add_space(16.0);

            ui.label(RichText::new("Answer screen").color(MUTED));
            ui.checkbox(&mut d.settings.autoplay_audio, "Play native audio when the answer is shown");
            ui.checkbox(&mut d.settings.show_pitch, "Show pitch accent");
            ui.checkbox(&mut d.settings.show_sentences, "Show example sentences (Tatoeba)");
            ui.checkbox(&mut d.settings.retype_misses, "After a miss, type the answer out (shown on screen) to continue");
            ui.add_space(16.0);
            ui.label(RichText::new("English → Japanese").color(MUTED));
            row(ui, |ui| {
                ui.label("Ask English → Japanese only for words at stage");
                ui.add(egui::DragValue::new(&mut d.settings.reverse_min_stage).range(1..=12));
                let h = d.settings.stage_hours.get(d.settings.reverse_min_stage.saturating_sub(1) as usize).copied().unwrap_or(0.0);
                ui.label(RichText::new(format!("({}) or higher", srs::format_secs((h * 3600.0) as i64))).color(MUTED));
            });
            ui.label(
                RichText::new(
                    "How often is set on the Study page (learning and drilling separately). It replaces the normal question (no extra reviews), and a word is asked one way per session.",
                )
                .small()
                .color(MUTED),
            );
            ui.add_space(16.0);
            ui.label(RichText::new("Misses").color(MUTED));
            ui.checkbox(&mut d.settings.ghosts, "Ghost reviews: after a miss, extra reviews in 1 day, 3 days and 1 week (Bunpro-style)");
            row(ui, |ui| {
                ui.label("A word becomes a leech after");
                ui.add(egui::DragValue::new(&mut d.settings.leech_threshold).range(2..=20));
                ui.label("misses");
            });
            ui.add_space(16.0);

            ui.label(RichText::new("Spacing").color(MUTED));
            ui.horizontal(|ui| {
                ui.radio_value(&mut d.settings.scheduler, Scheduler::Bunpro, "Bunpro-style (hourly SRS stages)");
                ui.radio_value(&mut d.settings.scheduler, Scheduler::Anki, "Anki-style (days, ease)");
            });
            if d.settings.scheduler == Scheduler::Bunpro {
                egui::Grid::new("stages").num_columns(2).spacing([24.0, 10.0]).show(ui, |ui| {
                    ui.label("Stage intervals (hours)");
                    ui.add(egui::TextEdit::singleline(&mut d.stage_hours).desired_width(320.0));
                    ui.end_row();
                    ui.label("New cards per day");
                    ui.add(egui::DragValue::new(&mut d.settings.new_per_day).range(0..=9999));
                    ui.end_row();
                });
                if ui.add(egui::Button::new(RichText::new("Bunpro defaults").small().color(MUTED)).frame(false)).clicked() {
                    d.stage_hours = steps_to_string(&srs::DEFAULT_STAGE_HOURS);
                }
                ui.label(
                    RichText::new(
                        "Right answers move a word up one stage, wrong ones down one (two from stage 7). \
                         Reviews come due on the hour; missed words come back in the same session.",
                    )
                    .small()
                    .color(MUTED),
                );
            } else {
            egui::Grid::new("spacing").num_columns(2).spacing([24.0, 10.0]).show(ui, |ui| {
                ui.label("Learning steps (minutes)");
                ui.add(egui::TextEdit::singleline(&mut d.learning_steps).desired_width(120.0));
                ui.end_row();
                ui.label("Relearning steps (minutes)");
                ui.add(egui::TextEdit::singleline(&mut d.relearning_steps).desired_width(120.0));
                ui.end_row();
                ui.label("Graduating interval (days)");
                ui.add(egui::DragValue::new(&mut d.settings.graduating_interval).range(1..=365));
                ui.end_row();
                ui.label("New cards per day");
                ui.add(egui::DragValue::new(&mut d.settings.new_per_day).range(0..=9999));
                ui.end_row();
                ui.label("Starting ease (%)");
                ui.add(egui::DragValue::new(&mut d.ease_pct).range(130..=500));
                ui.end_row();
                ui.label("Interval modifier (%)");
                ui.add(egui::DragValue::new(&mut d.modifier_pct).range(10..=500));
                ui.end_row();
                ui.label("Interval kept after a lapse (%)");
                ui.add(egui::DragValue::new(&mut d.lapse_pct).range(0..=100));
                ui.end_row();
                ui.label("Maximum interval (days)");
                ui.add(egui::DragValue::new(&mut d.settings.max_interval).range(1..=36500));
                ui.end_row();
                ui.label("Learn ahead limit (minutes)");
                ui.add(egui::DragValue::new(&mut d.settings.learn_ahead_minutes).range(0..=1440));
                ui.end_row();
            });
            ui.label(
                RichText::new("Steps are separated by spaces, e.g. \"1 10\". Changes to ease apply to new cards.")
                    .small()
                    .color(MUTED),
            );
            }

            if let Some(e) = &d.error {
                ui.add_space(8.0);
                ui.label(RichText::new(e).color(RED));
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    save = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
            ui.add_space(24.0);
            ui.label(
                RichText::new(format!("Your cards and progress live in {}", storage::data_dir().display()))
                    .small()
                    .color(MUTED),
            );
            let reset_label = if d.confirm_reset { "Really erase all progress?" } else { "Reset progress" };
            if ui
                .add(egui::Button::new(RichText::new(reset_label).small().color(RED)).frame(false))
                .clicked()
            {
                if d.confirm_reset {
                    reset = true;
                } else {
                    d.confirm_reset = true;
                }
            }
        });

        if cancel {
            self.draft = None;
            self.screen = Screen::Study;
            return;
        }
        if save {
            let Some(d) = &mut self.draft else { return };
            match d.build() {
                Ok(s) => {
                    self.data.settings = s;
                    self.save();
                    self.draft = None;
                    self.screen = Screen::Study;
                }
                Err(e) => d.error = Some(e),
            }
        }
        if reset {
            self.data.states.clear();
            self.data.log.clear();
            self.data.pending_log.clear();
            self.begin_session();
            if !self.save_blocked {
                storage::clear_log();
            }
            self.data.new_count = 0;
            self.init_known_cards();
            self.save();
            self.session = None;
            self.draft = None;
            self.screen = Screen::Study;
            self.study = Study::Menu;
        }
    }
}

impl eframe::App for DazaiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();

        // Japanese IMEs use Enter to commit a composition. Ignore that Enter so it
        // doesn't also submit the answer; the user presses Enter again to submit.
        let was_composing = self.ime_composing;
        let mut committed = false;
        // Composition of 2+ kana wiped in one go without a commit = the IME swallowed an Esc.
        let mut wiped = false;
        let enter_pressed = ctx.input(|i| {
            for e in &i.events {
                if let egui::Event::Ime(ime) = e {
                    match ime {
                        egui::ImeEvent::Preedit(t) => {
                            if t.is_empty() && self.preedit_len >= 2 {
                                wiped = true;
                            }
                            self.preedit_len = t.chars().count();
                            self.ime_composing = !t.is_empty();
                        }
                        egui::ImeEvent::Commit(_) => {
                            self.ime_composing = false;
                            self.preedit_len = 0;
                            committed = true;
                        }
                        egui::ImeEvent::Disabled => {
                            self.ime_composing = false;
                            self.preedit_len = 0;
                        }
                        egui::ImeEvent::Enabled => {}
                    }
                }
            }
            (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape))
        });
        let (enter_pressed, esc_pressed) = enter_pressed;
        let overlay = self.word_graph.is_some();
        let ime_busy = was_composing || committed || self.ime_composing;
        let enter = enter_pressed && !ime_busy && !overlay;
        // Esc while answering = "I don't know", even mid-composition (readings are plain kana,
        // so there's no conversion to cancel).
        // A 2+ kana composition wiped without a commit is probably an Esc the IME swallowed, but
        // it could be select-all + delete, so don't grade anything: just say how to give up.
        let ime_cancelled = wiped && !committed && !enter_pressed;
        if ime_cancelled {
            if let Study::Asking { hint, .. } = &mut self.study {
                *hint = Some("Text cleared. Press Esc again if you don't know it.".into());
            }
        }
        let esc = esc_pressed && !overlay;

        self.top_bar(ctx);

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill).inner_margin(egui::Margin::symmetric(24, 8)))
            .show(ctx, |ui| {
                for m in &self.messages {
                    ui.label(RichText::new(m).small().color(AMBER));
                }
                if let Some((w, t)) = &self.leech_cleared {
                    if Self::now() - t < 4 {
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new(format!("Leech cleared!  {w}")).size(20.0).color(GREEN));
                        });
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                    } else {
                        self.leech_cleared = None;
                    }
                }
                match self.screen {
                    Screen::Study => self.study_ui(ui, enter, esc),
                    Screen::Browse => self.browse_ui(ui, enter),
                    Screen::Add => self.add_ui(ui),
                    Screen::Reader => self.reader_ui(ui),
                    Screen::Stats => self.stats_ui(ui),
                    Screen::Conjugate => self.drill_ui(ui, enter, esc),
                    Screen::Pitch => self.pitch_ui(ui, enter),
                    Screen::Settings => self.settings_ui(ui),
                }
            });
        self.word_graph_ui(ctx);
    }
}

// ---------------------------------------------------------------- stats widgets

fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).color(MUTED));
    ui.add_space(4.0);
}

fn big_stat(ui: &mut egui::Ui, value: String, label: &str, color: Color32) {
    ui.vertical(|ui| {
        ui.label(RichText::new(value).size(26.0).color(color));
        ui.label(RichText::new(label).small().color(MUTED));
    });
    ui.add_space(20.0);
}

fn stacked_bar(ui: &mut egui::Ui, parts: &[(usize, &str, Color32)]) {
    let total: usize = parts.iter().map(|p| p.0).sum::<usize>().max(1);
    let width = ui.available_width().min(620.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 14.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, Color32::from_rgb(34, 34, 34));
    let mut x = rect.left();
    for (n, _, c) in parts {
        let w = width * *n as f32 / total as f32;
        if w > 0.0 {
            painter.rect_filled(egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(w, rect.height())), 0.0, *c);
        }
        x += w;
    }
    ui.horizontal_wrapped(|ui| {
        for (n, label, c) in parts {
            ui.label(RichText::new(n.to_string()).color(*c));
            ui.label(RichText::new(*label).small().color(MUTED));
            ui.add_space(10.0);
        }
    });
}

/// Bars of (main, stacked secondary in red), with a tooltip per bar.
fn bar_chart(ui: &mut egui::Ui, bars: &[(f32, f32)], tips: &[String], color: Color32, left: &str, right: &str) {
    let width = ui.available_width().min(620.0);
    let height = 90.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height + 16.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let max = bars.iter().map(|b| b.0 + b.1).fold(1.0f32, f32::max);
    let n = bars.len().max(1) as f32;
    let slot = width / n;
    let base = rect.top() + height;
    painter.line_segment([egui::pos2(rect.left(), base), egui::pos2(rect.right(), base)], egui::Stroke::new(1.0_f32, Color32::from_gray(50)));
    let hover_i = resp.hover_pos().map(|p| (((p.x - rect.left()) / slot) as usize).min(bars.len().saturating_sub(1)));
    for (i, (a, b)) in bars.iter().enumerate() {
        let x = rect.left() + i as f32 * slot + slot * 0.15;
        let w = slot * 0.7;
        let ha = height * a / max;
        let hb = height * b / max;
        let lit = hover_i == Some(i);
        let ca = if lit { color } else { color.gamma_multiply(0.75) };
        painter.rect_filled(egui::Rect::from_min_max(egui::pos2(x, base - ha), egui::pos2(x + w, base)), 2.0, ca);
        if hb > 0.0 {
            painter.rect_filled(egui::Rect::from_min_max(egui::pos2(x, base - ha - hb), egui::pos2(x + w, base - ha)), 2.0, RED.gamma_multiply(if lit { 1.0 } else { 0.75 }));
        }
    }
    painter.text(egui::pos2(rect.left(), base + 3.0), egui::Align2::LEFT_TOP, left, FontId::proportional(11.0), MUTED);
    painter.text(egui::pos2(rect.right(), base + 3.0), egui::Align2::RIGHT_TOP, right, FontId::proportional(11.0), MUTED);
    painter.text(egui::pos2(rect.left() + 2.0, rect.top()), egui::Align2::LEFT_TOP, format!("{max:.0}"), FontId::proportional(10.0), Color32::from_gray(80));
    if let Some(i) = hover_i {
        if let Some(t) = tips.get(i) {
            resp.on_hover_text_at_pointer(t);
        }
    }
}

fn progress(ui: &mut egui::Ui, n: usize, total: usize, color: Color32, extra: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(150.0, 10.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, Color32::from_rgb(34, 34, 34));
        let frac = if total == 0 { 0.0 } else { (n as f32 / total as f32).min(1.0) };
        painter.rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * frac, rect.height())), 3.0, color);
        ui.label(RichText::new(format!("{n} / {total}")).size(14.0));
        if !extra.is_empty() {
            ui.label(RichText::new(extra).small().color(MUTED));
        }
    });
}

/// Width of the label column on the Study page, so every control starts at the same x.
const FIELD_LABEL_W: f32 = 150.0;

/// A labelled row: the label in a fixed-width column, the controls after it (wrapping under
/// themselves, not under the label).
fn field<R>(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(FIELD_LABEL_W, ui.spacing().interact_size.y),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_width(FIELD_LABEL_W);
                ui.label(label);
            },
        );
        ui.vertical(|ui| ui.horizontal_wrapped(|ui| add(ui)).inner).inner
    })
    .inner
}

/// A small map of Japan: prefecture outlines, the place's prefectures shaded amber and a dot
/// where it is (places deck).
fn japan_map_ui(ui: &mut egui::Ui, spot: &storage::MapSpot) {
    // Equirectangular, squeezed by cos(36°) so Japan keeps its shape; Okinawa to the Kurils.
    const LON0: f32 = 122.5;
    const LON1: f32 = 149.0;
    const LAT0: f32 = 24.0;
    const LAT1: f32 = 46.0;
    let k = 36f32.to_radians().cos();
    let (wx, wy) = ((LON1 - LON0) * k, LAT1 - LAT0);
    let size = egui::vec2(300.0, 300.0 * wy / wx);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
    let scale = (size.x / wx).min(size.y / wy);
    let to = |lon: f32, lat: f32| egui::pos2(rect.left() + (lon - LON0) * k * scale, rect.top() + (LAT1 - lat) * scale);
    let painter = ui.painter_at(rect);
    let map = storage::japan_map();
    let line = egui::Stroke::new(0.6_f32, MUTED.gamma_multiply(0.7));
    let fill = AMBER.gamma_multiply(0.55);
    for (name, pref) in map {
        let shaded = spot.prefs.iter().any(|p| p == name);
        for (ring, tris) in pref.rings.iter().zip(&pref.tris) {
            let pts: Vec<egui::Pos2> = ring.chunks(2).map(|c| to(c[0], c[1])).collect();
            if shaded {
                let mut mesh = egui::Mesh::default();
                for p in &pts {
                    mesh.colored_vertex(*p, fill);
                }
                mesh.indices = tris.clone();
                painter.add(egui::Shape::mesh(mesh));
            }
            painter.add(egui::Shape::closed_line(pts, line));
        }
    }
    if let (Some(lat), Some(lon)) = (spot.lat, spot.lon) {
        let p = to(lon, lat);
        painter.circle(p, 4.5, RED, egui::Stroke::new(1.5_f32, TEXT));
    }
    if !spot.prefs.is_empty() {
        resp.on_hover_text(spot.prefs.join("・"));
    }
}

/// Hover card for a grammar point.
fn grammar_hover(r: egui::Response, point: usize) {
    let p = &grammar::points()[point];
    r.on_hover_ui(|ui| {
        ui.set_max_width(320.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(p.name).font(display_font(22.0)));
            ui.label(RichText::new(p.level).small().color(BLUE));
        });
        ui.add(egui::Label::new(RichText::new(p.meaning).size(15.0)).wrap());
        ui.label(RichText::new(p.form).small().color(MUTED));
        ui.label(RichText::new(p.example).size(16.0).color(SOFT));
    });
}

/// Thin full-width bar of how far the session is.
fn session_bar(ui: &mut egui::Ui, p: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 3.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 1.5, Color32::from_rgb(34, 34, 34));
    let mut fill = rect;
    fill.set_width(rect.width() * p.clamp(0.0, 1.0));
    painter.rect_filled(fill, 1.5, GREEN);
}

/// A 0–100 % slider that fills the space left in its row, with its value beside it.
fn percent_slider(ui: &mut egui::Ui, value: &mut u32) -> egui::Response {
    let h = ui.spacing().interact_size.y;
    let w = ui.available_width();
    ui.allocate_ui_with_layout(egui::vec2(w, h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.spacing_mut().slider_width = (w - 60.0).clamp(90.0, 260.0);
        // The handle is sized from the slider's height; a lower one keeps it small.
        ui.spacing_mut().interact_size.y = 20.0;
        let r = ui.add(egui::Slider::new(value, 0..=100).show_value(false));
        ui.label(RichText::new(format!("{value}%")).color(SOFT));
        r
    })
    .inner
}

/// A horizontal row of fixed height whose items are all vertically centred, so labels line up
/// with the taller buttons and number fields next to them.
fn row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let w = ui.available_width();
    ui.allocate_ui_with_layout(egui::vec2(w, 40.0), egui::Layout::left_to_right(egui::Align::Center), add).inner
}
