//! The Reader's documents: fetched from the web (syosetu, NHK Easy, newspapers…), pasted, or
//! opened from EPUB / PDF files; turned into paragraphs, kept in a small library with the
//! reading position, and split into pages that fit the window.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// One document in the library. Its text lives in `reader/<id>.txt`, one paragraph per line.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DocMeta {
    pub id: String,
    pub title: String,
    /// URL or file path it came from ("" for pasted text).
    pub source: String,
    /// Paragraph at the top of the page the reader was on.
    pub pos: usize,
    /// Next chapter / article, when the page linked to one.
    pub next: Option<String>,
    pub added: i64,
    pub chars: usize,
}

/// What a fetch or file open produces.
pub struct Loaded {
    pub title: String,
    pub source: String,
    pub paras: Vec<String>,
    pub next: Option<String>,
    /// Links with Japanese titles, for index pages (rankings, article lists).
    pub links: Vec<(String, String)>,
}

fn dir() -> PathBuf {
    crate::storage::data_dir().join("reader")
}

pub fn load_library() -> Vec<DocMeta> {
    std::fs::read_to_string(dir().join("library.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_library(lib: &[DocMeta]) {
    let _ = std::fs::create_dir_all(dir());
    if let Ok(json) = serde_json::to_string_pretty(lib) {
        let tmp = dir().join("library.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(tmp, dir().join("library.json"));
        }
    }
}

pub fn load_text(id: &str) -> Vec<String> {
    std::fs::read_to_string(dir().join(format!("{id}.txt")))
        .map(|t| t.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Stores a loaded document and returns its library entry.
pub fn store(l: &Loaded) -> DocMeta {
    let _ = std::fs::create_dir_all(dir());
    let id = format!("{}", chrono::Utc::now().timestamp_millis());
    let _ = std::fs::write(dir().join(format!("{id}.txt")), l.paras.join("\n"));
    DocMeta {
        id,
        title: l.title.clone(),
        source: l.source.clone(),
        pos: 0,
        next: l.next.clone(),
        added: chrono::Utc::now().timestamp(),
        chars: l.paras.iter().map(|p| p.chars().count()).sum(),
    }
}

pub fn delete(id: &str) {
    let _ = std::fs::remove_file(dir().join(format!("{id}.txt")));
}

// ------------------------------------------------------------------ text cleanup

fn is_japanese(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}' | '々')
}

fn japanese_count(s: &str) -> usize {
    s.chars().filter(|c| is_japanese(*c)).count()
}

/// Long paragraphs are split at sentence ends, so one never overflows a page.
fn split_long(paras: Vec<String>) -> Vec<String> {
    const MAX: usize = 300;
    let mut out = Vec::new();
    for p in paras {
        if p.chars().count() <= MAX {
            out.push(p);
            continue;
        }
        let mut cur = String::new();
        for c in p.chars() {
            cur.push(c);
            let n = cur.chars().count();
            if (n >= MAX / 2 && "。！？」".contains(c)) || n >= MAX {
                out.push(std::mem::take(&mut cur));
            }
        }
        if !cur.trim().is_empty() {
            out.push(cur);
        }
    }
    out
}

fn re(pat: &str) -> Regex {
    Regex::new(pat).expect("valid regex")
}

fn decode_entities(s: &str) -> String {
    static NUM: OnceLock<Regex> = OnceLock::new();
    let num = NUM.get_or_init(|| re(r"&#(x?)([0-9a-fA-F]+);"));
    let s = num.replace_all(s, |c: &regex::Captures| {
        let radix = if c[1].is_empty() { 10 } else { 16 };
        u32::from_str_radix(&c[2], radix).ok().and_then(char::from_u32).map(String::from).unwrap_or_default()
    });
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// HTML → lines of text: scripts and styles dropped, ruby readings (<rt>) dropped so the base
/// text reads naturally, block ends turned into line breaks.
fn html_lines(html: &str) -> Vec<String> {
    static DROP: OnceLock<Regex> = OnceLock::new();
    static BREAK: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    let drop = DROP.get_or_init(|| {
        re(r"(?is)<(script|style|noscript|head|nav|footer|header|rt|rp|template|svg)\b.*?</(script|style|noscript|head|nav|footer|header|rt|rp|template|svg)\s*>|<!--.*?-->")
    });
    let brk = BREAK.get_or_init(|| re(r"(?i)<br\s*/?>|</(p|div|h[1-6]|li|tr|section|article|blockquote|dd|dt)\s*>"));
    let tag = TAG.get_or_init(|| re(r"(?s)<[^>]*>"));
    let s = drop.replace_all(html, "");
    let s = brk.replace_all(&s, "\n");
    let s = tag.replace_all(&s, "");
    decode_entities(&s)
        .lines()
        .map(|l| l.trim().trim_start_matches('\u{3000}').trim().to_string())
        .collect()
}

fn html_title(html: &str) -> String {
    static T: OnceLock<Regex> = OnceLock::new();
    let t = T.get_or_init(|| re(r"(?is)<title[^>]*>(.*?)</title>"));
    t.captures(html).map(|c| decode_entities(c[1].trim())).unwrap_or_default()
}

/// The part of a page that's the article / chapter: syosetu's and NHK's text containers when
/// present, otherwise lines that read like Japanese prose.
fn main_text(html: &str, url: &str) -> Vec<String> {
    // Site containers, tried in order (the first that yields text wins).
    let containers: &[&str] = if url.contains("syosetu.com") {
        &[r#"(?is)<div[^>]*class="[^"]*js-novel-text[^"]*"[^>]*>(.*?)</div>"#,
           r#"(?is)<div[^>]*id="novel_honbun"[^>]*>(.*?)</div>"#]
    } else if url.contains("aozora.gr.jp") {
        &[r#"(?is)<div[^>]*class="main_text"[^>]*>(.*)<div[^>]*class="bibliographical_information""#]
    } else if url.contains("nhk") {
        &[r#"(?is)<div[^>]*class="[^"]*(?:article-body|article-main__body|content--body|body-text)[^"]*"[^>]*>(.*?)</div>"#]
    } else {
        &[r#"(?is)<article\b[^>]*>(.*?)</article>"#]
    };
    for c in containers {
        let r = re(c);
        let text: String = r.captures_iter(html).map(|m| m[1].to_string()).collect::<Vec<_>>().join("\n");
        let lines: Vec<String> = html_lines(&text).into_iter().filter(|l| japanese_count(l) > 0).collect();
        if japanese_count(&lines.concat()) > 100 {
            return lines;
        }
    }
    // Fallback: prose-like lines (enough Japanese, or a full sentence).
    html_lines(html)
        .into_iter()
        .filter(|l| {
            let n = japanese_count(l);
            n >= 12 || (n >= 4 && (l.contains('。') || l.contains('」')))
        })
        .collect()
}

fn absolute(base: &str, href: &str) -> String {
    let href = decode_entities(href);
    if href.starts_with("http://") || href.starts_with("https://") {
        return href;
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    let host = rest.split('/').next().unwrap_or("");
    if let Some(h) = href.strip_prefix("//") {
        return format!("{scheme}://{h}");
    }
    if href.starts_with('/') {
        return format!("{scheme}://{host}{href}");
    }
    let dir = base.rsplit_once('/').map(|(d, _)| d).unwrap_or(base);
    format!("{dir}/{href}")
}

/// "Next" link: rel=next, or a link whose class or text says next / 次.
fn next_link(html: &str, url: &str) -> Option<String> {
    let pats = [
        r#"(?is)<a[^>]*rel="next"[^>]*href="([^"]+)""#,
        r#"(?is)<a[^>]*href="([^"]+)"[^>]*rel="next""#,
        r#"(?is)<a[^>]*href="([^"]+)"[^>]*class="[^"]*(?:next|c-pager__item--next)[^"]*""#,
        r#"(?is)<a[^>]*class="[^"]*(?:next|c-pager__item--next)[^"]*"[^>]*href="([^"]+)""#,
        r#"(?is)<a[^>]*href="([^"]+)"[^>]*>\s*次へ"#,
    ];
    pats.iter().find_map(|p| re(p).captures(html).map(|c| absolute(url, &c[1])))
}

/// Links whose text is Japanese (4+ characters): chapters, articles, ranking entries.
fn page_links(html: &str, url: &str) -> Vec<(String, String)> {
    let a = re(r##"(?is)<a\b[^>]*href="([^"#][^"]*)"[^>]*>(.*?)</a>"##);
    let tag = re(r"(?s)<[^>]*>");
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for c in a.captures_iter(html) {
        let text = decode_entities(tag.replace_all(&c[2], "").trim());
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if japanese_count(&text) < 4 {
            continue;
        }
        let href = absolute(url, &c[1]);
        if seen.insert(href.clone()) {
            out.push((text, href));
        }
    }
    out
}

/// Fetches a page and keeps its main text (blocking: call from a worker thread).
pub fn fetch(url: &str) -> Result<Loaded, String> {
    let url = url.trim();
    let url = if url.starts_with("http") { url.to_string() } else { format!("https://{url}") };
    let resp = crate::dict::agent()
        .get(&url)
        .set("Accept-Language", "ja,en;q=0.5")
        // syosetu asks for an age check on some novels; this cookie answers it.
        .set("Cookie", "over18=yes")
        .call()
        .map_err(|e| format!("Couldn't fetch the page: {e}"))?;
    let mut bytes = Vec::new();
    resp.into_reader().take(20_000_000).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let html = decode_page(&bytes);
    if url.contains("news.web.nhk/news/easy") {
        return Err("NHK Easy loads its articles with JavaScript behind a consent page, so they can't be fetched. Open the article in your browser, select the text, copy it and use Paste text."
            .into());
    }
    let paras = split_long(main_text(&html, &url));
    let mut title = html_title(&html);
    if title.is_empty() {
        title = url.clone();
    }
    Ok(Loaded { title, source: url.clone(), next: next_link(&html, &url), links: page_links(&html, &url), paras })
}

/// Page bytes as text: UTF-8 unless the page declares Shift_JIS or EUC-JP (Aozora Bunko, older sites).
fn decode_page(bytes: &[u8]) -> String {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]).to_lowercase();
    let enc = if head.contains("shift_jis") || head.contains("shift-jis") || head.contains("sjis") {
        encoding_rs::SHIFT_JIS
    } else if head.contains("euc-jp") {
        encoding_rs::EUC_JP
    } else {
        encoding_rs::UTF_8
    };
    enc.decode(bytes).0.into_owned()
}

/// Pasted text: one paragraph per non-empty line.
pub fn from_paste(text: &str) -> Loaded {
    let paras: Vec<String> = text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    let title: String = paras.first().map(|p| p.chars().take(24).collect()).unwrap_or_else(|| "Pasted text".into());
    Loaded { title, source: String::new(), paras: split_long(paras), next: None, links: Vec::new() }
}

/// Opens an EPUB or PDF file.
pub fn open_file(path: &Path) -> Result<Loaded, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Document").to_string();
    let source = path.display().to_string();
    match ext.as_str() {
        "epub" => epub(path).map(|(title, paras)| Loaded {
            title: if title.is_empty() { name } else { title },
            source,
            paras: split_long(paras),
            next: None,
            links: Vec::new(),
        }),
        "pdf" => {
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            let text = pdf_extract::extract_text_from_mem(&bytes).map_err(|e| format!("Couldn't read the PDF: {e}"))?;
            Ok(Loaded { title: name, source, paras: split_long(pdf_paragraphs(&text)), next: None, links: Vec::new() })
        }
        "txt" => {
            let t = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
            let mut l = from_paste(&t);
            l.title = name;
            l.source = source;
            Ok(l)
        }
        _ => Err("Open an .epub, .pdf or .txt file.".into()),
    }
}

/// PDF text comes with a line break at every printed line: join lines into paragraphs, breaking
/// after a sentence end or at blank lines.
fn pdf_paragraphs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push_str(l);
        if l.ends_with(['。', '」', '！', '？', '』']) {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.into_iter().filter(|p| japanese_count(p) > 0).collect()
}

/// EPUB: container.xml → package (.opf) → spine order → each XHTML file's text.
fn epub(path: &Path) -> Result<(String, Vec<String>), String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("Not a valid EPUB: {e}"))?;
    let mut read = |name: &str| -> Option<String> {
        let mut s = String::new();
        zip.by_name(name).ok()?.read_to_string(&mut s).ok()?;
        Some(s)
    };
    let container = read("META-INF/container.xml").ok_or("EPUB without META-INF/container.xml")?;
    let opf_path = re(r#"full-path="([^"]+)""#).captures(&container).map(|c| c[1].to_string()).ok_or("EPUB without a package file")?;
    let opf = read(&opf_path).ok_or("EPUB package file missing")?;
    let base = opf_path.rsplit_once('/').map(|(d, _)| format!("{d}/")).unwrap_or_default();
    let title = re(r"(?is)<dc:title[^>]*>(.*?)</dc:title>").captures(&opf).map(|c| decode_entities(c[1].trim())).unwrap_or_default();
    let item = re(r#"(?is)<item\b[^>]*>"#);
    let attr = |tag: &str, name: &str| -> Option<String> {
        re(&format!(r#"\b{name}="([^"]*)""#)).captures(tag).map(|c| c[1].to_string())
    };
    let mut manifest = std::collections::HashMap::new();
    for m in item.find_iter(&opf) {
        if let (Some(id), Some(href)) = (attr(m.as_str(), "id"), attr(m.as_str(), "href")) {
            manifest.insert(id, href);
        }
    }
    let mut paras = Vec::new();
    for c in re(r#"(?is)<itemref\b[^>]*idref="([^"]+)""#).captures_iter(&opf) {
        let Some(href) = manifest.get(&c[1]) else { continue };
        let href = href.split('#').next().unwrap_or(href).replace("%20", " ");
        if let Some(x) = read(&format!("{base}{href}")) {
            paras.extend(html_lines(&x).into_iter().filter(|l| japanese_count(l) > 0));
        }
    }
    if paras.is_empty() {
        return Err("No Japanese text found in this EPUB.".into());
    }
    Ok((title, paras))
}

// ------------------------------------------------------------------ pagination

/// Page starts (paragraph indexes) for a page of `cols` × `rows` characters: each paragraph
/// takes its wrapped lines plus a small gap.
pub fn paginate(paras: &[String], cols: usize, rows: usize) -> Vec<usize> {
    let cols = cols.max(8);
    let rows = rows.max(4);
    let mut starts = vec![0];
    let mut used = 0usize;
    for (i, p) in paras.iter().enumerate() {
        let lines = p.chars().count().div_ceil(cols).max(1);
        if used > 0 && used + lines > rows {
            starts.push(i);
            used = 0;
        }
        used += lines;
    }
    starts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_to_text() {
        let html = "<html><head><title>テスト</title></head><body><nav>メニュー</nav><p><ruby>漢字<rt>かんじ</rt></ruby>を読む練習をしています。</p><script>x</script><p>二つ目の段落です。</p></body></html>";
        let l = main_text(html, "https://example.com/a");
        assert_eq!(l, vec!["漢字を読む練習をしています。", "二つ目の段落です。"]);
        assert_eq!(html_title(html), "テスト");
        assert_eq!(absolute("https://ncode.syosetu.com/n1234ab/1/", "/n1234ab/2/"), "https://ncode.syosetu.com/n1234ab/2/");
    }

    #[test]
    fn pages() {
        let paras: Vec<String> = (0..10).map(|_| "あ".repeat(25)).collect();
        // 25 chars at 10 cols = 3 lines each; 7 rows fit two paragraphs per page.
        assert_eq!(paginate(&paras, 10, 7), vec![0, 2, 4, 6, 8]);
        assert_eq!(split_long(vec!["あ。".repeat(200)]).len(), 3);
    }

    /// Live fetch of NHK Easy and a syosetu chapter. Run: cargo test --release fetch_sites -- --ignored --nocapture
    #[test]
    #[ignore]
    fn fetch_sites() {
        for url in [
            "https://news.web.nhk/news/easy/",
            "https://ncode.syosetu.com/n9669bk/1/",
            "https://www.aozora.gr.jp/cards/000879/files/127_15260.html",
            "https://ja.wikipedia.org/wiki/羅生門_(小説)",
        ] {
            match fetch(url) {
                Ok(l) => println!("{url}\n  title: {}\n  {} paras, {} links, next {:?}\n  {:?}", l.title, l.paras.len(), l.links.len(), l.next, l.paras.iter().take(3).collect::<Vec<_>>()),
                Err(e) => println!("{url}: {e}"),
            }
        }
    }
}
