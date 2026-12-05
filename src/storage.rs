//! Deck files (read-only JSON) and the progress file (settings + scheduling state).

use crate::srs::{CardState, Phase, Settings};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct DeckFile {
    #[serde(default)]
    name: String,
    /// Cards of a "known" deck start out as passed review cards.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    known: bool,
    /// A custom deck (names, history, places): studied in its own sessions, scheduled by day.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    custom: bool,
    cards: Vec<DeckCard>,
}

#[derive(Serialize, Deserialize)]
struct DeckCard {
    word: String,
    readings: Vec<String>,
    meaning: String,
    #[serde(default)]
    notes: String,
    /// Picked before other new cards.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    priority: bool,
    /// Custom decks: a longer explanation shown with the answer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    /// Custom decks: the Wikimedia Commons file the bundled portrait comes from.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    image: String,
    /// Places deck: where it is, for the locator map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    map: Option<MapSpot>,
}

/// A place on the map of Japan: a point and/or prefectures to shade.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MapSpot {
    #[serde(default)]
    pub lat: Option<f32>,
    #[serde(default)]
    pub lon: Option<f32>,
    #[serde(default)]
    pub prefs: Vec<String>,
}

/// One prefecture's outline: rings of lon/lat pairs, and triangles (indices into each ring).
#[derive(Deserialize)]
pub struct Prefecture {
    pub rings: Vec<Vec<f32>>,
    pub tris: Vec<Vec<u32>>,
}

/// Prefecture outlines (Natural Earth, public domain), simplified and triangulated at build time.
pub fn japan_map() -> &'static HashMap<String, Prefecture> {
    static MAP: std::sync::OnceLock<HashMap<String, Prefecture>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| serde_json::from_str(include_str!("../assets/japan_map.json")).unwrap_or_default())
}

#[derive(Clone, Debug)]
pub struct Card {
    pub id: String,
    pub word: String,
    pub readings: Vec<String>,
    pub meaning: String,
    pub notes: String,
    /// Came from a "known" deck (e.g. JLPT N5–N4).
    pub known: bool,
    pub priority: bool,
    /// Index into `CUSTOM_DECKS` for cards of a custom deck; `None` for vocabulary.
    pub deck: Option<usize>,
    pub description: String,
    /// Commons file name of the portrait (custom decks), for the credit line.
    pub image: String,
    /// Places deck: location for the map.
    pub map: Option<MapSpot>,
}

/// One graded answer, for the stats screen.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewLog {
    /// Unix seconds.
    pub t: i64,
    pub id: String,
    /// true = Good, false = Again.
    pub good: bool,
    /// Phase before answering.
    pub phase: Phase,
    /// Interval (days) before answering.
    pub ivl: f64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveData {
    pub settings: Settings,
    pub states: HashMap<String, CardState>,
    /// Study day ("YYYY-MM-DD") the counter below belongs to.
    pub new_day: String,
    pub new_count: u32,
    /// Answer history, kept in memory. On disk it's the append-only `reviews.jsonl`.
    #[serde(skip)]
    pub log: Vec<ReviewLog>,
    /// Answers not yet in reviews.jsonl (from older progress files, or a failed write). Kept
    /// in progress.json until they've been appended, so history is never lost.
    #[serde(default, rename = "log", skip_serializing_if = "Vec::is_empty")]
    pub pending_log: Vec<ReviewLog>,
}

/// `%APPDATA%\Dazai` on Windows (or `DAZAI_DATA`, for testing on a throwaway folder).
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("DAZAI_DATA") {
        return PathBuf::from(d);
    }
    dirs::data_dir()
        .map(|d| d.join("Dazai"))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn progress_path() -> PathBuf {
    data_dir().join("progress.json")
}

/// Folders searched for `*.json` decks: `./decks`, `decks` next to the executable (and up to
/// three parents, so `cargo run` finds the project folder), and `%APPDATA%\Dazai\decks`.
pub fn deck_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("decks"));
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(4) {
            dirs.push(dir.join("decks"));
        }
    }
    dirs.push(data_dir().join("decks"));

    let mut seen = HashSet::new();
    dirs.into_iter()
        .filter(|d| d.is_dir())
        .filter(|d| seen.insert(d.canonicalize().unwrap_or_else(|_| d.clone())))
        .collect()
}

/// Decks built into the executable, so a lone Dazai.exe works anywhere. A deck file with the
/// same name in one of the deck folders replaces the built-in copy.
/// Custom decks, bundled: (title, JSON). Their cards get ids `custom<n>|word|reading`, so they
/// never collide with vocabulary cards of the same word (京都 as a word and as a place).
pub const CUSTOM_DECKS: [(&str, &str); 3] = [
    ("Japanese names", include_str!("../decks/custom/names.json")),
    ("Historical figures", include_str!("../decks/custom/history.json")),
    ("Places of Japan", include_str!("../decks/custom/geography.json")),
];

/// Portraits for the history deck, bundled as one zip of `<word>.jpg` files.
static PORTRAITS: &[u8] = include_bytes!("../assets/portraits.zip");

/// The bundled portrait of this card's word, if any (JPEG bytes).
pub fn portrait(word: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(PORTRAITS)).ok()?;
    let mut f = zip.by_name(&format!("{word}.jpg")).ok()?;
    let mut out = Vec::new();
    f.read_to_end(&mut out).ok()?;
    Some(out)
}

const BUNDLED: [(&str, &str); 2] = [
    ("known.json", include_str!("../decks/known.json")),
    ("starter.json", include_str!("../decks/starter.json")),
];

pub fn load_decks() -> (Vec<Card>, Vec<String>) {
    let mut cards = Vec::new();
    let mut errors = Vec::new();
    let mut ids = HashSet::new();

    // (file name, parsed deck), in load order: earlier decks win duplicate cards.
    let mut decks: Vec<(String, Result<DeckFile, String>)> = Vec::new();
    for dir in deck_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")))
            .collect();
        files.sort();
        for file in files {
            let name = file.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            decks.push((name, load_deck(&file).map_err(|e| format!("{}: {e}", file.display()))));
        }
    }
    // Built-in decks go first unless a folder already supplied a file of that name.
    for (i, (name, text)) in BUNDLED.iter().enumerate() {
        if !decks.iter().any(|(n, _)| n == name) {
            let deck = serde_json::from_str::<DeckFile>(text).map_err(|e| format!("built-in {name}: {e}"));
            decks.insert(i.min(decks.len()), (name.to_string(), deck));
        }
    }

    for (_, deck) in decks {
        match deck {
            Ok(deck) => {
                for c in deck.cards {
                    let readings: Vec<String> = c
                        .readings
                        .into_iter()
                        .map(|r| r.trim().to_string())
                        .filter(|r| !r.is_empty())
                        .collect();
                    if c.word.trim().is_empty() || readings.is_empty() {
                        continue;
                    }
                    let id = card_id(&c.word, &readings[0]);
                    if ids.insert(id.clone()) {
                        cards.push(Card {
                            id,
                            word: c.word.trim().to_string(),
                            readings,
                            meaning: c.meaning,
                            notes: c.notes,
                            known: deck.known,
                            priority: c.priority,
                            deck: None,
                            description: String::new(),
                            image: String::new(),
                            map: None,
                        });
                    }
                }
            }
            Err(e) => errors.push(e),
        }
    }
    // Custom decks, after the vocabulary.
    for (n, (title, text)) in CUSTOM_DECKS.iter().enumerate() {
        match serde_json::from_str::<DeckFile>(text) {
            Ok(deck) => {
                for c in deck.cards {
                    let readings: Vec<String> = c.readings.iter().map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
                    if c.word.trim().is_empty() || readings.is_empty() {
                        continue;
                    }
                    let id = format!("custom{n}|{}", card_id(c.word.trim(), &readings[0]));
                    if ids.insert(id.clone()) {
                        cards.push(Card {
                            id,
                            word: c.word.trim().to_string(),
                            readings,
                            meaning: c.meaning,
                            notes: c.notes,
                            known: false,
                            priority: c.priority,
                            deck: Some(n),
                            description: c.description,
                            image: c.image,
                            map: c.map,
                        });
                    }
                }
            }
            Err(e) => errors.push(format!("built-in {title}: {e}")),
        }
    }
    (cards, errors)
}

fn load_deck(path: &Path) -> Result<DeckFile, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let text = text.trim_start_matches('\u{feff}');
    serde_json::from_str(text).map_err(|e| e.to_string())
}

fn user_deck_path() -> PathBuf {
    data_dir().join("decks").join("my_words.json")
}

pub fn card_id(word: &str, first_reading: &str) -> String {
    format!("{}|{}", word.trim(), first_reading.trim())
}

/// Appends a card to `%APPDATA%\Dazai\decks\my_words.json` and returns it.
pub fn add_user_card(word: &str, readings: &[String], meaning: &str, notes: &str, priority: bool) -> Result<Card, String> {
    let path = user_deck_path();
    let mut deck = if path.exists() {
        load_deck(&path).map_err(|e| {
            format!("{} couldn't be read ({e}); fix or move it before adding words, so it isn't overwritten.", path.display())
        })?
    } else {
        DeckFile { name: "My words".into(), known: false, custom: false, cards: Vec::new() }
    };
    deck.cards.push(DeckCard {
        word: word.trim().to_string(),
        readings: readings.to_vec(),
        meaning: meaning.trim().to_string(),
        notes: notes.trim().to_string(),
        priority,
        description: String::new(),
        image: String::new(),
        map: None,
    });
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(&deck).map_err(|e| e.to_string())?;
    write_atomic(&path, json.as_bytes())?;
    Ok(Card {
        id: card_id(word, &readings[0]),
        word: word.trim().to_string(),
        readings: readings.to_vec(),
        meaning: meaning.trim().to_string(),
        notes: notes.trim().to_string(),
        known: false,
        priority,
        deck: None,
        description: String::new(),
        image: String::new(),
        map: None,
    })
}

/// Writes via a temporary file and a rename, so a crash never leaves a half-written file.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Progress and, if the file exists but can't be read, an error. In that case the file is
/// copied aside (`progress.bad-<time>.json`) and the caller must not save over it.
pub fn load_progress() -> (SaveData, Option<String>) {
    let path = progress_path();
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (SaveData::default(), None),
        Err(e) => return (SaveData::default(), Some(format!("Couldn't read {}: {e}", path.display()))),
    };
    match serde_json::from_str::<SaveData>(text.trim_start_matches('\u{feff}')) {
        Ok(mut data) => {
            // Once a day, keep a copy of the last good file.
            let bak = data_dir().join("progress.json.bak");
            let stale = fs::metadata(&bak)
                .and_then(|m| m.modified())
                .map(|t| t.elapsed().map_or(true, |d| d.as_secs() > 86_400))
                .unwrap_or(true);
            if stale {
                let _ = fs::copy(&path, &bak);
            }
            // Move answers from old progress files into the append-only log.
            // Skip entries already there (an older app version may have written them back).
            let mut log = load_log();
            let known: HashSet<(i64, String, bool)> = log.iter().map(|l| (l.t, l.id.clone(), l.good)).collect();
            let mut still_pending = Vec::new();
            for l in data.pending_log.drain(..) {
                if known.contains(&(l.t, l.id.clone(), l.good)) {
                    continue;
                }
                if append_log(&l).is_err() {
                    still_pending.push(l.clone());
                }
                log.push(l);
            }
            data.pending_log = still_pending;
            log.sort_by_key(|l| l.t);
            data.log = log;
            (data, None)
        }
        Err(e) => {
            let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
            let bad = data_dir().join(format!("progress.bad-{stamp}.json"));
            let _ = fs::copy(&path, &bad);
            (
                SaveData::default(),
                Some(format!(
                    "Your progress file couldn't be read ({e}). It was copied to {} and won't be overwritten: \
                     progress isn't being saved until you fix or restore it (a backup may be in progress.json.bak).",
                    bad.display()
                )),
            )
        }
    }
}

fn log_path() -> PathBuf {
    data_dir().join("reviews.jsonl")
}

/// The answer history: one JSON line per answer. Unreadable lines are skipped.
pub fn load_log() -> Vec<ReviewLog> {
    fs::read_to_string(log_path())
        .map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
        .unwrap_or_default()
}

pub fn append_log(entry: &ReviewLog) -> Result<(), String> {
    use std::io::Write;
    let _ = fs::create_dir_all(data_dir());
    let line = serde_json::to_string(entry).map_err(|e| e.to_string())?;
    let mut f = fs::OpenOptions::new().create(true).append(true).open(log_path()).map_err(|e| e.to_string())?;
    writeln!(f, "{line}").map_err(|e| e.to_string())
}

pub fn clear_log() {
    let _ = fs::remove_file(log_path());
}

pub fn save_progress(data: &SaveData) -> Result<(), String> {
    let json = serde_json::to_string(data).map_err(|e| e.to_string())?;
    write_atomic(&progress_path(), json.as_bytes())
}

#[cfg(test)]
mod custom_tests {
    use super::*;

    #[test]
    fn custom_decks_load() {
        let (cards, errors) = load_decks();
        assert!(errors.is_empty(), "{errors:?}");
        let count = |d: usize| cards.iter().filter(|c| c.deck == Some(d)).count();
        assert_eq!((count(0), count(1), count(2)), (400, 100, 200));
        // Same word as a vocabulary card and as a place: separate ids.
        let kyoto: Vec<&Card> = cards.iter().filter(|c| c.word == "広島").collect();
        assert!(kyoto.iter().all(|c| c.deck.is_none() || c.id.starts_with("custom")));
        let ieyasu = cards.iter().find(|c| c.word == "徳川家康").unwrap();
        assert!(!ieyasu.description.is_empty());
        let jpg = portrait("徳川家康").expect("portrait");
        assert!(jpg.starts_with(&[0xFF, 0xD8]));
        assert_eq!(cards.iter().filter(|c| c.deck == Some(1) && portrait(&c.word).is_some()).count(), 98);
        // Every place has a spot on the map, and every shaded prefecture exists in the outlines.
        let map = japan_map();
        assert_eq!(map.len(), 47);
        for c in cards.iter().filter(|c| c.deck == Some(2)) {
            let m = c.map.as_ref().unwrap_or_else(|| panic!("{} has no map", c.word));
            assert!(m.lat.is_some() || !m.prefs.is_empty(), "{}", c.word);
            for p in &m.prefs {
                assert!(map.contains_key(p), "{}: {p}", c.word);
            }
        }
    }
}
