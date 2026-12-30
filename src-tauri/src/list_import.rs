//! Import lists from external watch trackers (Letterboxd, IMDb, Trakt,
//! Shikimori / MyAnimeList, Kinopoisk, AniList and generic CSV/TSV).
//!
//! Parsing (`build_preview` / `import_list_preview`) is pure, synchronous and
//! never touches the network. Applying (`import_list_apply`) resolves each
//! row against the local library first and only then asks TMDB / Shikimori.
//! All SQLite writes happen under `Database::conn`, never across an `.await`.

use std::collections::BTreeMap;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::Emitter;

use crate::achievements::{add_watch_minutes, award_xp_once, check_achievements_internal};
use crate::db::Database;
use crate::sync::log;

/// Hard cap on a single import. Big enough for real exports, small enough to
/// keep a runaway/mis-picked file from hammering the APIs for hours.
const MAX_IMPORT_ROWS: usize = 5000;
/// Parsers may generate hundreds of warnings (e.g. one per skipped episode);
/// the preview keeps at most this many.
const MAX_WARNINGS: usize = 20;

// ============================================================
// Data model
// ============================================================

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImportRow {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub media_type: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub original_title: Option<String>,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub rating: Option<f64>,
    #[serde(default)]
    pub watched_at: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub rewatch: bool,
    #[serde(default)]
    pub external_id: Option<String>,
    #[serde(default)]
    pub tmdb_id: Option<i64>,
    #[serde(default)]
    pub mal_id: Option<i64>,
    #[serde(default)]
    pub episodes_watched: Option<i64>,
    #[serde(default)]
    pub row_index: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ImportCounts {
    pub movie: usize,
    pub tv: usize,
    pub anime: usize,
    pub watching: usize,
    pub completed: usize,
    pub planned: usize,
    pub on_hold: usize,
    pub dropped: usize,
    pub unspecified: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportPreview {
    pub source: String,
    pub format: String,
    pub total: usize,
    pub counts: ImportCounts,
    pub rows: Vec<ImportRow>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImportUnmatched {
    pub title: String,
    pub year: Option<i64>,
    pub media_type: String,
    pub reason: String,
}

/// Result of an import run.
///
/// `unmatched` lists every row that was **not** imported (nothing found, a
/// network/DB error, an invalid row). `failed` is the subset of those caused
/// by a technical error; the rest are simply "not found". Therefore:
/// `total == added + updated + skipped + unmatched.len()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportReport {
    pub total: usize,
    pub added: usize,
    pub updated: usize,
    pub skipped: usize,
    pub failed: usize,
    pub unmatched: Vec<ImportUnmatched>,
    pub achievements_unlocked: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportProgress {
    pub done: usize,
    pub total: usize,
    pub current: String,
}

// ============================================================
// Small text helpers
// ============================================================

fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

fn clean_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn opt_text(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// Normalizes a title for comparisons: lowercase, punctuation → spaces,
/// whitespace collapsed. Keeps letters/digits of any script (Cyrillic, CJK…).
fn norm_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.to_lowercase().chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

/// First plausible 4-digit year in a cell. Handles "2020", "2020–2022",
/// "TV Series 2020–2022" and similar.
fn parse_year(raw: &str) -> Option<i64> {
    let mut digits = String::new();
    let check = |digits: &str| -> Option<i64> {
        if digits.len() == 4 {
            let y = digits.parse::<i64>().ok()?;
            if (1850..=2200).contains(&y) {
                return Some(y);
            }
        }
        None
    };
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if !digits.is_empty() {
            if let Some(y) = check(&digits) {
                return Some(y);
            }
            digits.clear();
        }
        if digits.len() > 4 {
            digits.remove(0);
        }
    }
    check(&digits)
}

/// Integer parser that tolerates "tt1234567", "1,234" and surrounding text
/// made of digits/punctuation (`+`/`-` are kept for negative numbers).
fn parse_int(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let mut cleaned = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_digit() {
            cleaned.push(ch);
        } else if (ch == '-' || ch == '+') && i == 0 {
            cleaned.push(ch);
        } else if ch == ',' || ch == '_' || ch == ' ' {
            continue;
        } else if !cleaned.is_empty() {
            break;
        }
    }
    if cleaned.is_empty() || cleaned == "-" || cleaned == "+" {
        return None;
    }
    cleaned.parse::<i64>().ok()
}

fn parse_opt_int(raw: &str) -> Option<i64> {
    parse_int(raw)
}

/// Parses the numeric part of a rating cell. Stops at "/" or a letter so
/// "8/10" and "8 stars" still yield 8.
fn parse_number(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let mut cleaned = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_digit() {
            cleaned.push(ch);
        } else if ch == '.' || ch == ',' {
            // "8,5" → 8.5; a second separator (thousands) is ignored.
            if !cleaned.contains('.') {
                cleaned.push('.');
            }
        } else if ch == '-' && i == 0 {
            cleaned.push('-');
        } else if !cleaned.is_empty() {
            break;
        }
    }
    if cleaned.is_empty() || cleaned == "-" || cleaned == "." {
        return None;
    }
    cleaned.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Converts a raw positive rating to the app's 0.5–10.0 scale using a
/// per-source factor (1.0 for ten-point sources, 2.0 for five-star sources).
/// Non-positive ("not rated") and out-of-range values are omitted.
fn normalize_rating_value(raw: f64, factor: f64) -> Option<f64> {
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let v = raw * factor;
    if !(0.5..=10.0).contains(&v) {
        return None;
    }
    Some((v * 100.0).round() / 100.0)
}

fn parse_rating(raw: &str, factor: f64) -> Option<f64> {
    let v = parse_number(raw)?;
    if v <= 0.0 {
        return None;
    }
    normalize_rating_value(v, factor)
}

fn parse_bool_flag(raw: &str) -> bool {
    let s = raw.trim().to_lowercase();
    if s.is_empty() {
        return false;
    }
    !matches!(
        s.as_str(),
        "no" | "false" | "0" | "n" | "нет" | "ложь" | "none" | "null" | "-" | "not rewatched"
    )
}

fn strip_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut in_tag = false;
    for ch in value.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn clean_description(raw: &str) -> Option<String> {
    let no_html = strip_html(
        raw.replace("<br />", "\n")
            .replace("<br/>", "\n")
            .replace("<br>", "\n")
            .as_str(),
    );
    let cleaned = no_html.replace("[br]", "\n").trim().to_string();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

// ============================================================
// Date handling
// ============================================================

fn parse_date_only(s: &str) -> Option<chrono::NaiveDate> {
    let s = s.trim();
    if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y%m%d") {
            return Some(d);
        }
    }
    // YYYY-MM-DD / YYYY/MM/DD first; day-first dot format (Russian exports),
    // then the ambiguous slash formats (US month-first first).
    for fmt in ["%Y-%m-%d", "%Y/%m/%d", "%d.%m.%Y", "%m/%d/%Y", "%d/%m/%Y"] {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(s, fmt) {
            return Some(d);
        }
    }
    None
}

/// Normalizes a date/time cell to `YYYY-MM-DD HH:MM:SS` (UTC assumed for
/// timestamps with an offset, noon for date-only values so diary ordering
/// within a day stays stable). Returns `None` for empty/invalid values
/// (including MAL's `0000-00-00`).
pub fn normalize_datetime(raw: &str) -> Option<String> {
    let s = raw.trim().trim_matches('"').trim();
    if s.is_empty() {
        return None;
    }
    // Unix timestamps (AniList `updatedAt`, generic exports).
    if s.len() >= 9 && s.chars().all(|c| c.is_ascii_digit()) && (s.len() == 10 || s.len() == 13) {
        if let Ok(n) = s.parse::<i64>() {
            let dt = if s.len() == 13 {
                chrono::DateTime::from_timestamp_millis(n)
            } else {
                chrono::DateTime::from_timestamp(n, 0)
            };
            if let Some(dt) = dt {
                return Some(dt.format("%Y-%m-%d %H:%M:%S").to_string());
            }
        }
    }
    let has_time = s.contains('T') || s.contains('t') || s.contains(' ');
    if has_time {
        let iso_like = if s.contains('T') || s.contains('t') {
            s.to_string()
        } else {
            let idx = s.find(' ')?;
            format!("{}T{}", &s[..idx], s[idx + 1..].trim())
        };
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&iso_like) {
            return Some(
                dt.with_timezone(&chrono::Utc)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string(),
            );
        }
        for fmt in [
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%dT%H:%M:%S",
            "%Y-%m-%dT%H:%M",
            "%Y-%m-%dT%H:%M:%S%.fZ",
            "%Y-%m-%dT%H:%M:%SZ",
        ] {
            if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(&iso_like, fmt) {
                return Some(dt.format("%Y-%m-%d %H:%M:%S").to_string());
            }
        }
        // Date-only value followed by garbage (e.g. "2024-01-02 00:00:00 +0000")
        // is still worth keeping if the date part is valid.
        let date_part = s.split(['T', 't', ' ']).next().unwrap_or("");
        if let Some(d) = parse_date_only(date_part) {
            return Some(format!("{} 12:00:00", d.format("%Y-%m-%d")));
        }
        return None;
    }
    let date = parse_date_only(s)?;
    Some(format!("{} 12:00:00", date.format("%Y-%m-%d")))
}

fn combine_notes(comment: &str, tags: &str) -> Option<String> {
    let c = comment.trim();
    let t = tags.trim();
    match (c.is_empty(), t.is_empty()) {
        (true, true) => None,
        (false, true) => Some(c.to_string()),
        (true, false) => Some(format!("Tags: {}", t)),
        (false, false) => Some(format!("{}\nTags: {}", c, t)),
    }
}

// ============================================================
// Warnings (capped)
// ============================================================

struct Warnings {
    items: Vec<String>,
    suppressed: usize,
}

impl Warnings {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            suppressed: 0,
        }
    }

    fn push(&mut self, msg: impl Into<String>) {
        if self.items.len() < MAX_WARNINGS {
            self.items.push(msg.into());
        } else {
            self.suppressed += 1;
        }
    }

    fn finish(mut self) -> Vec<String> {
        if self.suppressed > 0 {
            if self.items.len() >= MAX_WARNINGS {
                self.items.pop();
            }
            self.items
                .push(format!("…and {} more warnings", self.suppressed + 1));
        }
        self.items
    }
}

// ============================================================
// CSV / TSV tokenizer
// ============================================================

fn sniff_delimiter(text: &str) -> char {
    let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut semis = 0usize;
    let mut tabs = 0usize;
    let mut commas = 0usize;
    let mut in_quotes = false;
    for ch in first_line.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if in_quotes {
            continue;
        }
        match ch {
            ';' => semis += 1,
            '\t' => tabs += 1,
            ',' => commas += 1,
            _ => {}
        }
    }
    // Semicolon wins ties: semicolon exports (Kinopoisk, Excel) often contain
    // commas inside the header/title text.
    if semis > 0 && semis >= tabs && semis >= commas {
        ';'
    } else if tabs > 0 && tabs >= commas {
        '\t'
    } else {
        ','
    }
}

/// Minimal RFC-4180-ish CSV parser: quoted fields, escaped quotes, embedded
/// newlines and CRLF all work. Never panics on malformed input.
fn parse_csv_records(input: &str, delim: char) -> Vec<Vec<String>> {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if at_field_start => {
                in_quotes = true;
                at_field_start = false;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                record.push(std::mem::take(&mut field));
                if record.iter().any(|f| !f.trim().is_empty()) {
                    records.push(std::mem::take(&mut record));
                } else {
                    record.clear();
                }
                at_field_start = true;
            }
            _ if c == delim => {
                record.push(std::mem::take(&mut field));
                at_field_start = true;
            }
            _ => {
                field.push(c);
                at_field_start = false;
            }
        }
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        if record.iter().any(|f| !f.trim().is_empty()) {
            records.push(record);
        }
    }
    if let Some(first) = records.first_mut() {
        if let Some(cell) = first.first_mut() {
            let stripped = cell.strip_prefix('\u{feff}').unwrap_or(cell).to_string();
            *cell = stripped;
        }
    }
    records
}

/// Lowercase, trim, non-alphanumeric → `_`, collapse repeats. Makes header
/// matching tolerant of "IMDb Rating", "Name_Ru", "Название (рус.)" etc.
fn normalize_header(h: &str) -> String {
    let h = h.trim().trim_start_matches('\u{feff}').to_lowercase();
    let mut out = String::with_capacity(h.len());
    let mut prev_us = true;
    for ch in h.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_us = false;
        } else if !prev_us {
            out.push('_');
            prev_us = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

struct Delimited<'a> {
    delimiter: char,
    headers: Vec<String>,
    rows: &'a [Vec<String>],
}

impl<'a> Delimited<'a> {
    fn has(&self, name: &str) -> bool {
        self.headers.iter().any(|h| h == name)
    }

    fn col(&self, aliases: &[&str]) -> Option<usize> {
        aliases
            .iter()
            .find_map(|a| self.headers.iter().position(|h| h == a))
    }
}

fn cell<'a>(rec: &'a [String], idx: Option<usize>) -> &'a str {
    idx.and_then(|i| rec.get(i)).map(|s| s.trim()).unwrap_or("")
}

struct ParsedList {
    source: String,
    format: String,
    rows: Vec<ImportRow>,
    warnings: Vec<String>,
}

// ============================================================
// Status / type mappers
// ============================================================

fn map_status(raw: &str) -> Option<&'static str> {
    let lowered = raw.trim().to_lowercase().replace(['_', '-'], " ");
    let s = lowered.split_whitespace().collect::<Vec<_>>().join(" ");
    match s.as_str() {
        "" => None,
        "completed"
        | "complete"
        | "watched"
        | "seen"
        | "finished"
        | "done"
        | "просмотрено"
        | "просмотрен"
        | "просмотрена"
        | "просмотрены"
        | "завершено"
        | "завершён"
        | "завершен"
        | "завершённый"
        | "просмотрено полностью"
        | "просмотрен полностью"
        | "просмотрено целиком" => Some("completed"),
        "watching"
        | "in progress"
        | "currently watching"
        | "watching now"
        | "now watching"
        | "смотрю"
        | "в процессе"
        | "просматриваю"
        | "сейчас смотрю" => Some("watching"),
        "planned"
        | "plan"
        | "plan to watch"
        | "planning"
        | "watchlist"
        | "watch list"
        | "to watch"
        | "want to watch"
        | "not watched"
        | "not yet watched"
        | "в планах"
        | "запланировано"
        | "хочу посмотреть"
        | "буду смотреть"
        | "планирую"
        | "не просмотрено"
        | "к просмотру"
        | "посмотреть позже" => Some("planned"),
        "on hold"
        | "onhold"
        | "paused"
        | "hold"
        | "on pause"
        | "отложено"
        | "на паузе"
        | "приостановлено"
        | "в ожидании" => Some("on_hold"),
        "dropped"
        | "drop"
        | "abandoned"
        | "брошено"
        | "заброшено"
        | "брошен"
        | "брошена"
        | "заброшен"
        | "не буду смотреть" => Some("dropped"),
        _ => None,
    }
}

fn map_anilist_status(raw: &str) -> Option<&'static str> {
    match raw.trim().to_uppercase().as_str() {
        "CURRENT" | "REPEATING" => Some("watching"),
        "COMPLETED" => Some("completed"),
        "PLANNING" => Some("planned"),
        "PAUSED" => Some("on_hold"),
        "DROPPED" => Some("dropped"),
        _ => None,
    }
}

fn map_mal_status(raw: &str) -> Option<&'static str> {
    match raw.trim().to_lowercase().as_str() {
        "watching" | "current" | "reading" => Some("watching"),
        "completed" => Some("completed"),
        "on-hold" | "on hold" | "hold" | "paused" => Some("on_hold"),
        "dropped" => Some("dropped"),
        "plan to watch" | "plan to read" | "plan" | "planned" | "planning" => Some("planned"),
        _ => None,
    }
}

/// Maps a free-form media type value. Returns `fallback` for empty/unknown.
fn map_media_type(raw: &str, fallback: &str) -> String {
    let lowered = raw.trim().to_lowercase().replace(['_', '-'], " ");
    let s = lowered.split_whitespace().collect::<Vec<_>>().join(" ");
    match s.as_str() {
        "" => fallback.to_string(),
        "movie"
        | "movies"
        | "film"
        | "films"
        | "кино"
        | "фильм"
        | "фильмы"
        | "полнометражный"
        | "полнометражный фильм" => "movie".to_string(),
        "tv"
        | "tv show"
        | "tv shows"
        | "tv series"
        | "tv mini series"
        | "miniseries"
        | "series"
        | "show"
        | "shows"
        | "serial"
        | "телесериал"
        | "сериал"
        | "сериалы"
        | "тв"
        | "шоу" => "tv".to_string(),
        "anime" | "аниме" => "anime".to_string(),
        _ => fallback.to_string(),
    }
}

fn default_status_for(watched_at: Option<&str>, rating: Option<f64>) -> &'static str {
    if watched_at.is_some() || rating.is_some() {
        "completed"
    } else {
        "planned"
    }
}

fn dedup_push(v: &mut Vec<String>, s: String) {
    if !s.is_empty() && !v.iter().any(|x| x == &s) {
        v.push(s);
    }
}

// ============================================================
// Letterboxd
// ============================================================

fn parse_letterboxd(d: &Delimited, hint: &str) -> ParsedList {
    let mut w = Warnings::new();
    // The current Letterboxd `reviews.csv` only has `Letterboxd URI,Review`
    // columns — no film title, year or rating — so its rows cannot be matched
    // to a title. Explain that instead of importing review text as titles.
    let Some(name_i) = d.col(&["name", "title"]) else {
        let mut w = Warnings::new();
        if d.has("review") {
            w.push(
                "This Letterboxd reviews.csv contains only 'Letterboxd URI' and 'Review', without film titles — its entries cannot be matched. Import diary.csv, ratings.csv or watched.csv instead, then add reviews to the imported titles."
                    .to_string(),
            );
        } else {
            w.push(
                "This Letterboxd CSV has no 'Name' (film title) column and cannot be imported. Supported files: watched.csv, watchlist.csv, diary.csv, ratings.csv."
                    .to_string(),
            );
        }
        return ParsedList {
            source: "letterboxd".to_string(),
            format: if d.has("review") {
                "Letterboxd reviews CSV".to_string()
            } else {
                "Letterboxd CSV".to_string()
            },
            rows: Vec::new(),
            warnings: w.finish(),
        };
    };
    let year_i = d.col(&["year"]).unwrap_or(2);
    let date_i = d.col(&["date"]);
    let watched_i = d.col(&["watched_date"]);
    let rating_i = d.col(&["rating"]);
    let rewatch_i = d.col(&["rewatch"]);
    let review_i = d.col(&["review"]);
    let tags_i = d.col(&["tags"]);
    let uri_i = d.col(&["letterboxd_uri", "uri"]);

    let kind = if hint.contains("watchlist") {
        "watchlist"
    } else if hint.contains("diary") {
        "diary"
    } else if hint.contains("review") {
        "reviews"
    } else if hint.contains("rating") {
        "ratings"
    } else if hint.contains("watched") {
        "watched"
    } else if d.has("review") {
        "reviews"
    } else if d.has("rewatch") || d.has("tags") || d.has("watched_date") {
        "diary"
    } else if d.has("rating") {
        "ratings"
    } else {
        "watched"
    };
    let format = match kind {
        "watchlist" => "Letterboxd watchlist CSV",
        "diary" => "Letterboxd diary CSV",
        "reviews" => "Letterboxd reviews CSV",
        "ratings" => "Letterboxd ratings CSV",
        _ => "Letterboxd watched CSV",
    };
    let is_watchlist = kind == "watchlist";

    let mut rows = Vec::new();
    let mut empty_titles = 0usize;
    for (i, rec) in d.rows.iter().enumerate() {
        let title = clean_text(cell(rec, Some(name_i)));
        if title.is_empty() {
            empty_titles += 1;
            continue;
        }
        let rating = parse_rating(cell(rec, rating_i), 2.0);
        let watched_at = if is_watchlist {
            None
        } else {
            normalize_datetime(cell(rec, watched_i))
                .or_else(|| normalize_datetime(cell(rec, date_i)))
        };
        let review = cell(rec, review_i);
        let tags = cell(rec, tags_i);
        let notes = if review.trim().is_empty() && tags.trim().is_empty() {
            None
        } else if tags.trim().is_empty() {
            opt_text(review)
        } else if review.trim().is_empty() {
            Some(format!("Tags: {}", tags.trim()))
        } else {
            Some(format!("{}\nTags: {}", review.trim(), tags.trim()))
        };
        rows.push(ImportRow {
            source: "letterboxd".to_string(),
            media_type: "movie".to_string(),
            title,
            original_title: None,
            year: parse_year(cell(rec, Some(year_i))),
            status: Some(if is_watchlist { "planned" } else { "completed" }.to_string()),
            rating,
            watched_at,
            notes,
            rewatch: parse_bool_flag(cell(rec, rewatch_i)),
            external_id: opt_text(cell(rec, uri_i)),
            tmdb_id: None,
            mal_id: None,
            episodes_watched: None,
            row_index: i + 1,
        });
    }
    if empty_titles > 0 {
        w.push(format!("Skipped {} rows without a title", empty_titles));
    }
    if rows.is_empty() {
        w.push("No entries found in this Letterboxd file".to_string());
    }
    ParsedList {
        source: "letterboxd".to_string(),
        format: format.to_string(),
        rows,
        warnings: w.finish(),
    }
}

// ============================================================
// IMDb
// ============================================================

fn parse_imdb(d: &Delimited, hint: &str) -> ParsedList {
    let mut w = Warnings::new();
    let title_i = d.col(&["title"]);
    let orig_i = d.col(&["original_title"]);
    let year_i = d.col(&["year"]);
    let type_i = d.col(&["title_type"]);
    let rating_i = d.col(&["your_rating"]);
    let rated_i = d.col(&["date_rated"]);
    let const_i = d.col(&["const", "imdb_id"]);
    let is_ratings = rating_i.is_some() || rated_i.is_some() || hint.contains("rating");
    let format = if is_ratings {
        "IMDb ratings CSV"
    } else {
        "IMDb watchlist CSV"
    };

    let mut rows = Vec::new();
    let mut skipped_episodes = 0usize;
    let mut skipped_other: BTreeMap<String, usize> = BTreeMap::new();
    let mut unknown_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut empty_titles = 0usize;
    for (i, rec) in d.rows.iter().enumerate() {
        let title = clean_text(cell(rec, title_i));
        if title.is_empty() {
            empty_titles += 1;
            continue;
        }
        let raw_type = cell(rec, type_i)
            .trim()
            .to_lowercase()
            .replace([' ', '-', '_'], "");
        let media_type = match raw_type.as_str() {
            "" | "movie" | "tvmovie" | "tvshort" | "tvspecial" | "short" | "video"
            | "musicvideo" => Some("movie"),
            "tvseries" | "tvminiseries" => Some("tv"),
            "tvepisode" => {
                skipped_episodes += 1;
                None
            }
            "videogame" | "podcastseries" | "podcastepisode" | "audiobook" => {
                *skipped_other.entry(raw_type.clone()).or_insert(0) += 1;
                None
            }
            other => {
                *unknown_types.entry(other.to_string()).or_insert(0) += 1;
                None
            }
        };
        let Some(media_type) = media_type else {
            continue;
        };
        let rating = if is_ratings {
            parse_rating(cell(rec, rating_i), 1.0)
        } else {
            None
        };
        let original_raw = clean_text(cell(rec, orig_i));
        let original_title =
            if !original_raw.is_empty() && norm_title(&original_raw) != norm_title(&title) {
                Some(original_raw)
            } else {
                None
            };
        rows.push(ImportRow {
            source: "imdb".to_string(),
            media_type: media_type.to_string(),
            title,
            original_title,
            year: parse_year(cell(rec, year_i)),
            status: Some(if is_ratings { "completed" } else { "planned" }.to_string()),
            rating,
            watched_at: if is_ratings {
                normalize_datetime(cell(rec, rated_i))
            } else {
                None
            },
            notes: None,
            rewatch: false,
            external_id: opt_text(cell(rec, const_i)),
            tmdb_id: None,
            mal_id: None,
            episodes_watched: None,
            row_index: i + 1,
        });
    }
    if skipped_episodes > 0 {
        w.push(format!(
            "Skipped {} episode rows (IMDb tvEpisode): episodes are not imported as separate titles",
            skipped_episodes
        ));
    }
    for (name, count) in skipped_other {
        w.push(format!(
            "Skipped {} '{}' rows (not a movie or series)",
            count, name
        ));
    }
    for (name, count) in unknown_types {
        w.push(format!(
            "Skipped {} rows with unknown IMDb title type '{}'",
            count, name
        ));
    }
    if empty_titles > 0 {
        w.push(format!("Skipped {} rows without a title", empty_titles));
    }
    if rows.is_empty() {
        w.push("No importable entries found in this IMDb file".to_string());
    }
    ParsedList {
        source: "imdb".to_string(),
        format: format.to_string(),
        rows,
        warnings: w.finish(),
    }
}

// ============================================================
// Kinopoisk (userscript CSV: `;`-separated, BOM, KP_ID;Type;Name_Ru;…)
// ============================================================

fn parse_kinopoisk(d: &Delimited, _hint: &str) -> ParsedList {
    let mut w = Warnings::new();
    let kp_i = d.col(&["kp_id", "kinopoisk_id", "kinopoisk"]);
    let type_i = d.col(&["type", "kind"]);
    let name_ru_i = d.col(&[
        "name_ru",
        "name_rus",
        "russian_name",
        "russian_title",
        "название",
    ]);
    let name_en_i = d.col(&[
        "name_eng",
        "name_en",
        "english_name",
        "english_title",
        "original_title",
        "original_name",
    ]);
    let year_i = d.col(&["year_start", "year", "start_year", "year_released"]);
    let year_end_i = d.col(&["year_end", "end_year"]);
    let date_i = d.col(&[
        "date_watched",
        "watched_at",
        "watched_date",
        "date watched",
        "last_watched_at",
        "date",
    ]);
    let rating_i = d.col(&["my_rating", "rating", "score", "user_rating", "your_rating"]);
    let primary_title_i = name_ru_i.or(d.col(&["title", "name"]));
    let orig_i = d.col(&["original_title", "name_eng", "name_en", "english_title"]);

    let mut rows = Vec::new();
    let mut skipped_empty = 0usize;
    let mut unknown_types: BTreeMap<String, usize> = BTreeMap::new();

    for (i, rec) in d.rows.iter().enumerate() {
        let mut title = clean_text(cell(rec, primary_title_i));
        if title.is_empty() {
            title = clean_text(cell(rec, name_en_i));
        }
        if title.is_empty() {
            skipped_empty += 1;
            continue;
        }
        let raw_type = cell(rec, type_i).trim().to_lowercase();
        let media_type = match raw_type.as_str() {
            "" => "movie",
            "movie" | "movies" | "film" | "фильм" | "кино" => "movie",
            "series"
            | "tv"
            | "tvseries"
            | "tv_series"
            | "tv show"
            | "show"
            | "сериал"
            | "телесериал" => "tv",
            "anime" | "аниме" => "anime",
            other => {
                *unknown_types.entry(other.to_string()).or_insert(0) += 1;
                "movie"
            }
        };
        let original_raw = clean_text(cell(rec, orig_i));
        let original_title =
            if !original_raw.is_empty() && norm_title(&original_raw) != norm_title(&title) {
                Some(original_raw)
            } else {
                None
            };
        let watched_at = normalize_datetime(cell(rec, date_i));
        // Kinopoisk's user rating is 1–10 → ten-point scale, no factor.
        let rating = parse_rating(cell(rec, rating_i), 1.0);
        let year = parse_year(cell(rec, year_i)).or_else(|| parse_year(cell(rec, year_end_i)));
        let status = if watched_at.is_some() || rating.is_some() {
            "completed"
        } else {
            "planned"
        };
        rows.push(ImportRow {
            source: "kinopoisk".to_string(),
            media_type: media_type.to_string(),
            title,
            original_title,
            year,
            status: Some(status.to_string()),
            rating,
            watched_at,
            notes: None,
            rewatch: false,
            external_id: opt_text(cell(rec, kp_i)),
            tmdb_id: None,
            mal_id: None,
            episodes_watched: None,
            row_index: i + 1,
        });
    }
    if skipped_empty > 0 {
        w.push(format!("Skipped {} rows without a title", skipped_empty));
    }
    for (name, count) in unknown_types {
        w.push(format!(
            "{} rows have unknown Kinopoisk type '{}' and were treated as movies",
            count, name
        ));
    }
    if rows.is_empty() {
        w.push("No importable entries found in this Kinopoisk file".to_string());
    }
    ParsedList {
        source: "kinopoisk".to_string(),
        format: "Kinopoisk CSV".to_string(),
        rows,
        warnings: w.finish(),
    }
}

// ============================================================
// Trakt CSV (generic third-party export: Type/Title/Year/Status/…)
// ============================================================

/// A CSV is labelled as a Trakt CSV only when it carries a Trakt-specific
/// column. Generic exports with Type/Title/Year/Status/Rating/Watched At/Notes
/// look exactly like a generic CSV and are handled (identically) by the
/// generic parser, so we don't mislabel them.
fn is_trakt_csv(headers: &[String]) -> bool {
    headers
        .iter()
        .any(|h| h == "trakt_id" || h == "trakt" || h == "trakt_slug")
}

fn parse_trakt_csv(d: &Delimited, _hint: &str) -> ParsedList {
    let mut w = Warnings::new();
    let title_i = d.col(&["title", "name"]);
    let orig_i = d.col(&["original_title", "original_name"]);
    let year_i = d.col(&["year", "release_year"]);
    let type_i = d.col(&["type", "media_type"]);
    let status_i = d.col(&["status"]);
    let rating_i = d.col(&["rating", "user_rating"]);
    let watched_i = d.col(&[
        "watched_at",
        "watched",
        "watched_date",
        "last_watched_at",
        "last_watched",
        "date",
    ]);
    let notes_i = d.col(&["notes", "note", "comments", "comment"]);
    let rewatch_i = d.col(&["rewatch", "rewatched", "is_rewatch"]);
    let tmdb_i = d.col(&["tmdb_id", "tmdb"]);
    let mal_i = d.col(&["mal_id", "mal"]);
    let trakt_i = d.col(&["trakt_id", "trakt"]);
    let imdb_i = d.col(&["imdb_id", "imdb"]);
    let episodes_i = d.col(&["episodes_watched", "watched_episodes", "progress"]);

    let mut rows = Vec::new();
    let mut empty_titles = 0usize;
    for (i, rec) in d.rows.iter().enumerate() {
        let title = clean_text(cell(rec, title_i));
        if title.is_empty() {
            empty_titles += 1;
            continue;
        }
        let mal_id = parse_opt_int(cell(rec, mal_i));
        let tmdb_id = parse_opt_int(cell(rec, tmdb_i));
        let media_type = map_media_type(
            cell(rec, type_i),
            if mal_id.is_some() { "anime" } else { "movie" },
        );
        let rating = parse_rating(cell(rec, rating_i), 1.0);
        let watched_at = normalize_datetime(cell(rec, watched_i));
        let status = map_status(cell(rec, status_i))
            .map(|s| s.to_string())
            .unwrap_or_else(|| default_status_for(watched_at.as_deref(), rating).to_string());
        let original_raw = clean_text(cell(rec, orig_i));
        let original_title =
            if !original_raw.is_empty() && norm_title(&original_raw) != norm_title(&title) {
                Some(original_raw)
            } else {
                None
            };
        let external_id = opt_text(cell(rec, trakt_i))
            .map(|v| format!("trakt:{}", v))
            .or_else(|| opt_text(cell(rec, imdb_i)));
        rows.push(ImportRow {
            source: "trakt".to_string(),
            media_type,
            title,
            original_title,
            year: parse_year(cell(rec, year_i)),
            status: Some(status),
            rating,
            watched_at: watched_at.or_else(|| None),
            notes: opt_text(cell(rec, notes_i)),
            rewatch: parse_bool_flag(cell(rec, rewatch_i)),
            external_id,
            tmdb_id,
            mal_id,
            episodes_watched: parse_opt_int(cell(rec, episodes_i)).map(|n| n.max(0)),
            row_index: i + 1,
        });
    }
    if empty_titles > 0 {
        w.push(format!("Skipped {} rows without a title", empty_titles));
    }
    if rows.is_empty() {
        w.push("No importable entries found in this Trakt CSV".to_string());
    }
    ParsedList {
        source: "trakt".to_string(),
        format: "Trakt CSV".to_string(),
        rows,
        warnings: w.finish(),
    }
}

// ============================================================
// Generic CSV / TSV
// ============================================================

const GENERIC_TITLE_ALIASES: &[&str] = &[
    "title",
    "name",
    "name_ru",
    "name_rus",
    "russian_name",
    "russian_title",
    "title_ru",
    "название",
    "наименование",
    "название_фильма",
    "название_сериала",
    "фильм",
    "name_en",
    "name_eng",
    "english_title",
    "english_name",
    "title_en",
    "original_title",
    "original_name",
    "оригинальное_название",
];

fn has_generic_title(headers: &[String]) -> bool {
    GENERIC_TITLE_ALIASES
        .iter()
        .any(|a| headers.iter().any(|h| h == a))
}

fn parse_generic(d: &Delimited, _hint: &str) -> ParsedList {
    let mut w = Warnings::new();
    let title_i = d.col(GENERIC_TITLE_ALIASES);
    let orig_i = d.col(&[
        "original_title",
        "original_name",
        "original",
        "оригинальное_название",
        "name_eng",
        "name_en",
        "english_title",
        "english_name",
        "title_en",
    ]);
    let year_i = d.col(&[
        "year",
        "release_year",
        "year_start",
        "start_year",
        "season_year",
        "year_released",
        "год",
        "год_выхода",
    ]);
    let type_i = d.col(&[
        "type",
        "media_type",
        "content_type",
        "kind",
        "category",
        "тип",
        "тип_контента",
        "категория",
        "вид",
    ]);
    let status_i = d.col(&[
        "status",
        "watch_status",
        "state",
        "list",
        "list_name",
        "статус",
        "состояние",
    ]);
    let rating_i = d.col(&[
        "rating",
        "my_rating",
        "score",
        "my_score",
        "user_rating",
        "your_rating",
        "stars",
        "rating_5",
        "rating_stars",
        "rating_out_of_5",
        "score_5",
        "оценка",
        "моя_оценка",
        "рейтинг",
        "оценка_пользователя",
        "оценка_5",
        "оценка_из_5",
    ]);
    let watched_i = d.col(&[
        "watched_at",
        "watched",
        "watched_date",
        "watched_at_date",
        "date_watched",
        "last_watched_at",
        "last_watched",
        "finished_at",
        "finish_date",
        "completed_at",
        "дата_просмотра",
        "когда_просмотрено",
        "дата_завершения",
        "date",
    ]);
    let notes_i = d.col(&[
        "notes",
        "note",
        "comment",
        "comments",
        "review",
        "отзыв",
        "рецензия",
        "заметки",
        "заметка",
        "комментарий",
        "комментарии",
    ]);
    let rewatch_i = d.col(&[
        "rewatch",
        "rewatched",
        "is_rewatch",
        "rewatched_flag",
        "пересмотр",
        "пересмотрено",
        "повторный_просмотр",
    ]);
    let tmdb_i = d.col(&["tmdb_id", "tmdb", "tmdbid"]);
    let mal_i = d.col(&["mal_id", "mal", "malid", "myanimelist_id"]);
    let episodes_i = d.col(&[
        "episodes_watched",
        "watched_episodes",
        "episodes_watched_count",
        "progress",
        "episodes",
        "просмотрено_серий",
        "просмотрено_эпизодов",
        "серии",
    ]);
    let external_i = d.col(&[
        "external_id",
        "external",
        "id",
        "const",
        "imdb_id",
        "imdb",
        "trakt_id",
        "kp_id",
        "kinopoisk_id",
    ]);

    // Five-star sources are recognized by their column header ("Stars",
    // "Rating (5)", "из 5") — otherwise a generic rating is ten-point.
    let rating_header = rating_i.map(|i| d.headers[i].as_str()).unwrap_or("");
    let factor = if rating_header.contains("star")
        || rating_header.ends_with("_5")
        || rating_header.contains("out_of_5")
        || rating_header.contains("iz_5")
        || rating_header.contains("из_5")
    {
        2.0
    } else {
        1.0
    };

    let mut rows = Vec::new();
    let mut empty_titles = 0usize;
    let mut skipped_manga = 0usize;

    for (i, rec) in d.rows.iter().enumerate() {
        let title = clean_text(cell(rec, title_i));
        if title.is_empty() {
            empty_titles += 1;
            continue;
        }
        let tmdb_id = parse_opt_int(cell(rec, tmdb_i));
        let mal_id = parse_opt_int(cell(rec, mal_i));
        let mut media_type = map_media_type(
            cell(rec, type_i),
            if mal_id.is_some() { "anime" } else { "movie" },
        );
        // "manga"/"novel" rows are not watchable entries.
        let raw_type = cell(rec, type_i).trim().to_lowercase();
        if matches!(
            raw_type.as_str(),
            "manga" | "манга" | "novel" | "book" | "книга"
        ) {
            skipped_manga += 1;
            continue;
        }
        if media_type == "movie" && mal_id.is_some() && raw_type.is_empty() {
            media_type = "anime".to_string();
        }
        let rating = parse_rating(cell(rec, rating_i), factor);
        let watched_at = normalize_datetime(cell(rec, watched_i));
        let status = map_status(cell(rec, status_i))
            .map(|s| s.to_string())
            .unwrap_or_else(|| default_status_for(watched_at.as_deref(), rating).to_string());
        let original_title = match orig_i {
            Some(oi) if Some(oi) != title_i => {
                let raw = clean_text(cell(rec, Some(oi)));
                if !raw.is_empty() && norm_title(&raw) != norm_title(&title) {
                    Some(raw)
                } else {
                    None
                }
            }
            _ => None,
        };
        rows.push(ImportRow {
            source: "generic".to_string(),
            media_type,
            title,
            original_title,
            year: parse_year(cell(rec, year_i)),
            status: Some(status),
            rating,
            watched_at,
            notes: opt_text(cell(rec, notes_i)),
            rewatch: parse_bool_flag(cell(rec, rewatch_i)),
            external_id: opt_text(cell(rec, external_i)),
            tmdb_id,
            mal_id,
            episodes_watched: parse_opt_int(cell(rec, episodes_i)).map(|n| n.max(0)),
            row_index: i + 1,
        });
    }
    if skipped_manga > 0 {
        w.push(format!(
            "Skipped {} manga/book rows: only films, series and anime are supported",
            skipped_manga
        ));
    }
    if empty_titles > 0 {
        w.push(format!("Skipped {} rows without a title", empty_titles));
    }
    if rows.is_empty() {
        w.push("No importable entries found in this file".to_string());
    }
    ParsedList {
        source: "generic".to_string(),
        format: if d.delimiter == '\t' {
            "Generic TSV".to_string()
        } else {
            "Generic CSV".to_string()
        },
        rows,
        warnings: w.finish(),
    }
}

fn detect_and_parse_delimited(content: &str, hint: &str) -> Result<ParsedList, String> {
    // Excel's `sep=;` preamble.
    let mut text = content;
    let mut forced: Option<char> = None;
    if let Some(line_end) = content.find(['\n', '\r']) {
        let first = content[..line_end].trim().trim_start_matches('\u{feff}');
        if let Some(rest) = first.strip_prefix("sep=") {
            forced = rest.trim().chars().next();
            text = content[line_end..].trim_start_matches(['\r', '\n']);
        }
    }
    let delim = forced.unwrap_or_else(|| sniff_delimiter(text));
    let records = parse_csv_records(text, delim);
    if records.is_empty() {
        return Err("The file does not contain any readable CSV rows.".to_string());
    }
    let headers: Vec<String> = records[0].iter().map(|h| normalize_header(h)).collect();
    let d = Delimited {
        delimiter: delim,
        headers,
        rows: &records[1..],
    };

    if d.has("letterboxd_uri") || d.headers.iter().any(|h| h.contains("letterboxd")) {
        return Ok(parse_letterboxd(&d, hint));
    }
    if (d.has("const") || d.has("imdb_id"))
        && (d.has("title_type") || d.has("your_rating") || d.has("date_rated"))
        && d.has("title")
    {
        return Ok(parse_imdb(&d, hint));
    }
    if d.has("kp_id") || d.has("kinopoisk_id") {
        return Ok(parse_kinopoisk(&d, hint));
    }
    if d.has("name_ru") && d.has("date_watched") && d.has("my_rating") {
        return Ok(parse_kinopoisk(&d, hint));
    }
    if is_trakt_csv(&d.headers) {
        return Ok(parse_trakt_csv(&d, hint));
    }
    if has_generic_title(&d.headers) {
        return Ok(parse_generic(&d, hint));
    }
    Err(format!(
        "Unrecognized CSV/TSV format. Detected columns: {}. Supported: Letterboxd, IMDb, Trakt, Kinopoisk, AniList (JSON), MyAnimeList/Shikimori (XML) and generic CSV/TSV with a title column.",
        if records[0].is_empty() {
            "none".to_string()
        } else {
            records[0]
                .iter()
                .map(|h| h.trim())
                .filter(|h| !h.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        }
    ))
}

// ============================================================
// MyAnimeList / Shikimori XML
// ============================================================

/// Extracts textual contents of all `<tag>…</tag>` blocks. Case-insensitive
/// on the tag name, attribute-tolerant, never panics.
fn extract_xml_blocks(xml: &str, tag: &str) -> Vec<String> {
    let lower = xml.to_ascii_lowercase();
    let lower_tag = tag.to_ascii_lowercase();
    let open_pat = format!("<{}", lower_tag);
    let close_pat = format!("</{}>", lower_tag);
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < lower.len() {
        let Some(rel) = lower[pos..].find(&open_pat) else {
            break;
        };
        let start = pos + rel;
        let after = start + open_pat.len();
        if after >= lower.len() {
            break;
        }
        let next = lower[after..].chars().next().unwrap_or(' ');
        if !matches!(next, '>' | ' ' | '\t' | '\r' | '\n' | '/') {
            pos = after;
            continue;
        }
        let Some(open_end_rel) = lower[after..].find('>') else {
            break;
        };
        let content_start = after + open_end_rel + 1;
        if lower[after..content_start].ends_with("/>") {
            pos = content_start;
            continue;
        }
        let Some(close_rel) = lower[content_start..].find(&close_pat) else {
            break;
        };
        let content_end = content_start + close_rel;
        out.push(xml[content_start..content_end].to_string());
        pos = content_end + close_pat.len();
    }
    out
}

fn decode_xml_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let semi = tail
            .char_indices()
            .take(14)
            .find(|(_, c)| *c == ';')
            .map(|(idx, _)| idx);
        let mut decoded = false;
        if let Some(end) = semi {
            let ent = &tail[1..end];
            let replacement = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(c) = replacement {
                out.push(c);
                rest = &tail[end + 1..];
                decoded = true;
            }
        }
        if !decoded {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

fn xml_text(block: &str, tag: &str) -> Option<String> {
    let raw = extract_xml_blocks(block, tag).into_iter().next()?;
    let raw = raw.replace("<![CDATA[", "").replace("]]>", "");
    Some(decode_xml_entities(&raw).trim().to_string())
}

fn parse_mal_xml(content: &str) -> Result<ParsedList, String> {
    if !content.contains("<myanimelist") && !content.contains("<anime>") {
        return Err(
            "Unsupported XML file. Expected a MyAnimeList/Shikimori export with a <myanimelist> root element."
                .to_string(),
        );
    }
    let mut w = Warnings::new();
    let anime_blocks = extract_xml_blocks(content, "anime");
    let manga_blocks = extract_xml_blocks(content, "manga");
    if !manga_blocks.is_empty() {
        w.push(format!(
            "Skipped {} manga entries: only anime lists can be imported",
            manga_blocks.len()
        ));
    }
    let mut rows = Vec::new();
    let mut empty_titles = 0usize;
    for (i, block) in anime_blocks.iter().enumerate() {
        let id = xml_text(block, "series_animedb_id").and_then(|s| s.parse::<i64>().ok());
        let title = clean_text(&xml_text(block, "series_title").unwrap_or_default());
        if title.is_empty() {
            empty_titles += 1;
            continue;
        }
        let status_raw = xml_text(block, "my_status").unwrap_or_default();
        let status = map_mal_status(&status_raw).unwrap_or("planned");
        let rating = xml_text(block, "my_score").and_then(|s| parse_rating(&s, 1.0));
        let watched = xml_text(block, "my_watched_episodes")
            .and_then(|s| parse_int(&s))
            .map(|n| n.max(0));
        let finish = xml_text(block, "my_finish_date").and_then(|s| normalize_datetime(&s));
        let start = xml_text(block, "my_start_date").and_then(|s| normalize_datetime(&s));
        let last_updated = xml_text(block, "my_last_updated").and_then(|s| normalize_datetime(&s));
        let watched_at = finish.or(start).or(if status == "completed" {
            last_updated
        } else {
            None
        });
        let comments = xml_text(block, "my_comments").unwrap_or_default();
        let tags = xml_text(block, "my_tags").unwrap_or_default();
        let notes = combine_notes(&comments, &tags);
        let rewatch = xml_text(block, "my_rewatching")
            .map(|s| s.trim() == "1" || s.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        rows.push(ImportRow {
            source: "myanimelist".to_string(),
            media_type: "anime".to_string(),
            title,
            original_title: None,
            year: None,
            status: Some(status.to_string()),
            rating,
            watched_at,
            notes,
            rewatch,
            external_id: id.map(|x| x.to_string()),
            tmdb_id: None,
            mal_id: id,
            episodes_watched: watched,
            row_index: i + 1,
        });
    }
    if empty_titles > 0 {
        w.push(format!(
            "Skipped {} anime entries without a title",
            empty_titles
        ));
    }
    if rows.is_empty() && manga_blocks.is_empty() {
        w.push("No anime entries found in this XML file".to_string());
    }
    Ok(ParsedList {
        source: "myanimelist".to_string(),
        format: "MyAnimeList / Shikimori XML".to_string(),
        rows,
        warnings: w.finish(),
    })
}

// ============================================================
// AniList JSON
// ============================================================

fn anilist_lists(root: &Value) -> Option<Vec<Value>> {
    let pointer_paths = [
        "/data/MediaListCollection/lists",
        "/MediaListCollection/lists",
        "/data/lists",
    ];
    for path in pointer_paths {
        if let Some(Value::Array(a)) = root.pointer(path) {
            if path == "/data/lists" {
                // A generic "lists" array only counts as AniList when it looks like it.
                if !a
                    .iter()
                    .any(|l| l.get("entries").map(|e| e.is_array()).unwrap_or(false))
                {
                    continue;
                }
            }
            return Some(a.clone());
        }
    }
    if let Some(Value::Array(a)) = root.get("lists") {
        if a.iter()
            .any(|l| l.get("entries").map(|e| e.is_array()).unwrap_or(false))
        {
            return Some(a.clone());
        }
    }
    // Some AniList tools export the `lists` array directly (no wrapper object).
    if let Value::Array(a) = root {
        if !a.is_empty()
            && a.iter()
                .all(|l| l.is_object() && l.get("entries").map(|e| e.is_array()).unwrap_or(false))
        {
            return Some(a.clone());
        }
    }
    None
}

fn find_key_recursive<'a>(value: &'a Value, key: &str, depth: usize) -> Option<&'a Value> {
    if depth > 6 {
        return None;
    }
    let obj = value.as_object()?;
    if let Some(v) = obj.get(key) {
        return Some(v);
    }
    for v in obj.values() {
        if v.is_object() {
            if let Some(found) = find_key_recursive(v, key, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

fn anilist_fuzzy_date(value: Option<&Value>) -> Option<String> {
    let obj = value?.as_object()?;
    let year = obj.get("year").and_then(|v| v.as_i64()).unwrap_or(0);
    if year <= 0 {
        return None;
    }
    let month = obj.get("month").and_then(|v| v.as_i64()).unwrap_or(0);
    let day = obj.get("day").and_then(|v| v.as_i64()).unwrap_or(0);
    let (m, d) = if (1..=12).contains(&month) && (1..=31).contains(&day) {
        (month, day)
    } else if (1..=12).contains(&month) {
        (month, 1)
    } else {
        (1, 1)
    };
    let date = chrono::NaiveDate::from_ymd_opt(year as i32, m as u32, d as u32)
        .or_else(|| chrono::NaiveDate::from_ymd_opt(year as i32, m as u32, 1))?;
    Some(format!("{} 12:00:00", date.format("%Y-%m-%d")))
}

struct AniListScoreCtx {
    format: Option<String>,
    max_raw: f64,
    all_integer: bool,
}

fn normalize_anilist_score(raw: f64, ctx: &AniListScoreCtx) -> Option<f64> {
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let v = match ctx.format.as_deref() {
        Some("POINT_100") => raw / 10.0,
        Some("POINT_10_DECIMAL") | Some("POINT_10") => raw,
        Some("POINT_5") => raw * 2.0,
        Some("POINT_3") => raw * 10.0 / 3.0,
        _ => {
            if raw > 10.0 && raw <= 100.0 {
                raw / 10.0
            } else if ctx.max_raw <= 5.0 && ctx.all_integer {
                // A whole file of integer scores no greater than 5 → 5-star scale.
                raw * 2.0
            } else {
                raw
            }
        }
    };
    if !v.is_finite() || v <= 0.0 {
        return None;
    }
    // AniList scoring formats can produce values slightly outside the app's
    // range at the edges (e.g. 1/100) — clamp those, they are real scores.
    let clamped = v.clamp(0.5, 10.0);
    Some((clamped * 10.0).round() / 10.0)
}

fn infer_anilist_status(list: &Value, entry: &Value) -> Option<&'static str> {
    if let Some(s) = entry.get("status").and_then(|v| v.as_str()) {
        if let Some(st) = map_anilist_status(s) {
            return Some(st);
        }
    }
    if let Some(s) = list.get("status").and_then(|v| v.as_str()) {
        if let Some(st) = map_anilist_status(s) {
            return Some(st);
        }
    }
    let name = list
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    if name.contains("rewatch")
        || name.contains("repeat")
        || name.contains("watching")
        || name.contains("current")
    {
        Some("watching")
    } else if name.contains("complete") || name.contains("done") || name.contains("finish") {
        Some("completed")
    } else if name.contains("plan") || name.contains("wish") || name.contains("watchlist") {
        Some("planned")
    } else if name.contains("pause") || name.contains("hold") {
        Some("on_hold")
    } else if name.contains("drop") {
        Some("dropped")
    } else {
        None
    }
}

fn parse_anilist_json(root: &Value) -> Result<ParsedList, String> {
    let lists = anilist_lists(root).ok_or_else(|| "Not an AniList export".to_string())?;
    let mut w = Warnings::new();
    let score_format = find_key_recursive(root, "scoreFormat", 0)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    // First pass: raw score statistics for the scale heuristic.
    let mut max_raw = 0.0f64;
    let mut all_integer = true;
    for list in &lists {
        if let Some(entries) = list.get("entries").and_then(|v| v.as_array()) {
            for entry in entries {
                if let Some(score) = entry.get("score").and_then(|v| v.as_f64()) {
                    if score > 0.0 {
                        if score > max_raw {
                            max_raw = score;
                        }
                        if score.fract() != 0.0 {
                            all_integer = false;
                        }
                    }
                }
            }
        }
    }
    let ctx = AniListScoreCtx {
        format: score_format,
        max_raw,
        all_integer,
    };

    let mut rows = Vec::new();
    let mut missing_media = 0usize;
    let mut missing_title = 0usize;
    let mut idx = 0usize;
    for list in &lists {
        let Some(entries) = list.get("entries").and_then(|v| v.as_array()) else {
            continue;
        };
        for entry in entries {
            idx += 1;
            let Some(media) = entry.get("media").filter(|m| m.is_object()) else {
                missing_media += 1;
                continue;
            };
            let title_obj = media.get("title");
            let pick = |key: &str| -> String {
                title_obj
                    .and_then(|t| t.get(key))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            };
            let user_preferred = pick("userPreferred");
            let english = pick("english");
            let romaji = pick("romaji");
            let native = pick("native");
            let title = [&user_preferred, &english, &romaji, &native]
                .into_iter()
                .find(|s| !s.is_empty())
                .cloned()
                .unwrap_or_default();
            if title.is_empty() {
                missing_title += 1;
                continue;
            }
            // The app treats the romaji title as the anime's original title.
            // Native is only a fallback when romaji is missing.
            let original_title = {
                let romaji_clean = clean_text(&romaji);
                let native_clean = clean_text(&native);
                if !romaji_clean.is_empty() {
                    if norm_title(&romaji_clean) != norm_title(&title) {
                        Some(romaji_clean)
                    } else {
                        None
                    }
                } else if !native_clean.is_empty()
                    && norm_title(&native_clean) != norm_title(&title)
                {
                    Some(native_clean)
                } else {
                    None
                }
            };
            let raw_status = entry
                .get("status")
                .and_then(|v| v.as_str())
                .or_else(|| list.get("status").and_then(|v| v.as_str()))
                .unwrap_or("");
            let mut status = map_anilist_status(raw_status)
                .or_else(|| infer_anilist_status(list, entry))
                .unwrap_or("planned");
            let repeat = entry.get("repeat").and_then(|v| v.as_i64()).unwrap_or(0);
            let rewatch = repeat > 0 || raw_status.eq_ignore_ascii_case("REPEATING");
            if raw_status.eq_ignore_ascii_case("REPEATING") {
                status = "watching";
            }
            let score = entry
                .get("score")
                .and_then(|v| v.as_f64())
                .and_then(|s| normalize_anilist_score(s, &ctx));
            let progress = entry.get("progress").and_then(|v| v.as_i64());
            let year = media
                .get("seasonYear")
                .and_then(|v| v.as_i64())
                .or_else(|| {
                    media
                        .get("startDate")
                        .and_then(|d| d.get("year"))
                        .and_then(|v| v.as_i64())
                })
                .filter(|y| *y > 0);
            let mal_id = media
                .get("idMal")
                .and_then(|v| v.as_i64())
                .filter(|id| *id > 0);
            let anilist_id = media.get("id").and_then(|v| v.as_i64());
            let watched_at = anilist_fuzzy_date(entry.get("completedAt"))
                .or_else(|| anilist_fuzzy_date(entry.get("startedAt")));
            let notes = entry
                .get("notes")
                .and_then(|v| v.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            rows.push(ImportRow {
                source: "anilist".to_string(),
                media_type: "anime".to_string(),
                title,
                original_title,
                year,
                status: Some(status.to_string()),
                rating: score,
                watched_at,
                notes,
                rewatch,
                external_id: anilist_id.map(|id| format!("anilist:{}", id)),
                tmdb_id: None,
                mal_id,
                episodes_watched: progress.map(|p| p.max(0)),
                row_index: idx,
            });
        }
    }
    if missing_media > 0 {
        w.push(format!(
            "Skipped {} AniList entries without media details",
            missing_media
        ));
    }
    if missing_title > 0 {
        w.push(format!(
            "Skipped {} AniList entries without a title",
            missing_title
        ));
    }
    if rows.is_empty() {
        w.push("No entries found in this AniList export".to_string());
    }
    Ok(ParsedList {
        source: "anilist".to_string(),
        format: "AniList JSON export".to_string(),
        rows,
        warnings: w.finish(),
    })
}

// ============================================================
// Trakt JSON
// ============================================================

fn has_trakt_item(v: &Value) -> bool {
    match v.as_object() {
        Some(o) => {
            o.get("movie").map(|x| x.is_object()).unwrap_or(false)
                || o.get("show").map(|x| x.is_object()).unwrap_or(false)
                || o.get("episode").map(|x| x.is_object()).unwrap_or(false)
        }
        None => false,
    }
}

fn trakt_looks_like(root: &Value) -> bool {
    match root {
        Value::Array(a) => a.iter().any(has_trakt_item),
        Value::Object(o) => {
            if has_trakt_item(root) {
                return true;
            }
            for (key, value) in o {
                if let Value::Array(a) = value {
                    if a.iter().any(has_trakt_item) {
                        return true;
                    }
                    if (key.contains("watched")
                        || key.contains("watchlist")
                        || key.contains("rating"))
                        && a.iter().any(|x| {
                            x.get("title").is_some()
                                && x.get("ids").map(|i| i.is_object()).unwrap_or(false)
                        })
                    {
                        return true;
                    }
                }
            }
            false
        }
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum TraktKind {
    Watched,
    Watchlist,
    Ratings,
}

fn trakt_kind_from_key(word: &str) -> Option<TraktKind> {
    let w = word.to_lowercase();
    if w.contains("watchlist") {
        Some(TraktKind::Watchlist)
    } else if w.contains("rating") {
        Some(TraktKind::Ratings)
    } else if w.contains("watched") || w.contains("history") || w.contains("play") {
        Some(TraktKind::Watched)
    } else {
        None
    }
}

fn parse_trakt_json(root: &Value, hint: &str) -> Result<ParsedList, String> {
    let mut w = Warnings::new();
    let hint_kind = trakt_kind_from_key(hint);

    // Flatten the possible export shapes into (item, kind-from-key).
    let mut items: Vec<(Value, Option<TraktKind>)> = Vec::new();
    match root {
        Value::Array(a) => {
            for v in a {
                items.push((v.clone(), None));
            }
        }
        Value::Object(o) => {
            if has_trakt_item(root) {
                items.push((root.clone(), None));
            } else {
                for (key, value) in o {
                    let key_kind = trakt_kind_from_key(key);
                    if let Value::Array(a) = value {
                        for v in a {
                            items.push((v.clone(), key_kind));
                        }
                    }
                }
            }
        }
        _ => {}
    }

    let mut rows = Vec::new();
    let mut skipped_episodes = 0usize;
    let mut missing_items = 0usize;
    let mut idx = 0usize;
    for (item, key_kind) in items {
        let kind = key_kind
            .or(hint_kind)
            .or_else(|| {
                let is_episode = item.get("episode").map(|x| x.is_object()).unwrap_or(false);
                if is_episode {
                    return None;
                }
                let rated = item.get("rating").map(|v| !v.is_null()).unwrap_or(false)
                    && item.get("rated_at").map(|v| !v.is_null()).unwrap_or(false);
                if rated {
                    return Some(TraktKind::Ratings);
                }
                if item.get("listed_at").is_some() && item.get("plays").is_none() {
                    return Some(TraktKind::Watchlist);
                }
                if item.get("plays").is_some()
                    || item.get("last_watched_at").is_some()
                    || item.get("watched_at").is_some()
                {
                    return Some(TraktKind::Watched);
                }
                None
            })
            .or(Some(TraktKind::Watched));

        let Some(kind) = kind else {
            skipped_episodes += 1;
            continue;
        };
        // Episode-level entries (history, episode ratings) are not separate titles.
        if item.get("episode").map(|x| x.is_object()).unwrap_or(false) {
            skipped_episodes += 1;
            continue;
        }
        let (media, media_key) = if let Some(m) = item.get("movie").filter(|m| m.is_object()) {
            (m, "movie")
        } else if let Some(s) = item.get("show").filter(|s| s.is_object()) {
            (s, "tv")
        } else if item.get("title").is_some() {
            // Flat object (combined exports): type decides.
            let t = item
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            (
                &item,
                if t == "show" || t == "tv" || t == "series" {
                    "tv"
                } else {
                    "movie"
                },
            )
        } else {
            missing_items += 1;
            continue;
        };
        idx += 1;
        let title = clean_text(media.get("title").and_then(|v| v.as_str()).unwrap_or(""));
        if title.is_empty() {
            missing_items += 1;
            continue;
        }
        let year = media
            .get("year")
            .and_then(|v| v.as_i64())
            .filter(|y| *y > 0);
        let ids = media.get("ids");
        let id_num = |key: &str| -> Option<i64> {
            ids.and_then(|i| i.get(key))
                .and_then(|v| v.as_i64())
                .filter(|x| *x > 0)
        };
        let tmdb_id = id_num("tmdb");
        let imdb = ids
            .and_then(|i| i.get("imdb"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty());
        let trakt = ids
            .and_then(|i| i.get("trakt"))
            .and_then(|v| v.as_i64())
            .map(|n| format!("trakt:{}", n));
        let slug = ids
            .and_then(|i| i.get("slug"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string());
        let external_id = imdb.map(|s| s.to_string()).or(trakt).or(slug);

        let is_watchlist = kind == TraktKind::Watchlist;
        let status = if is_watchlist { "planned" } else { "completed" };
        let rating = item
            .get("rating")
            .and_then(|v| v.as_f64())
            .filter(|r| *r > 0.0)
            .and_then(|r| normalize_rating_value(r, 1.0));
        let watched_at = if is_watchlist {
            None
        } else {
            ["last_watched_at", "watched_at", "rated_at", "listed_at"]
                .iter()
                .find_map(|k| {
                    item.get(*k)
                        .and_then(|v| v.as_str())
                        .and_then(|s| normalize_datetime(s))
                })
        };
        let plays = item.get("plays").and_then(|v| v.as_i64()).unwrap_or(0);
        let rewatch = plays > 1
            || item
                .get("rewatch")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        let notes = item
            .get("notes")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let episodes_watched = None; // Trakt show exports do not carry episode progress in this shape.
        let row = ImportRow {
            source: "trakt".to_string(),
            media_type: media_key.to_string(),
            title,
            original_title: None,
            year,
            status: Some(status.to_string()),
            rating,
            watched_at,
            notes,
            rewatch,
            external_id,
            tmdb_id,
            mal_id: None,
            episodes_watched,
            row_index: idx,
        };
        rows.push(row);
    }
    if skipped_episodes > 0 {
        w.push(format!(
            "Skipped {} episode-level rows: episodes are not imported as separate titles",
            skipped_episodes
        ));
    }
    if missing_items > 0 {
        w.push(format!(
            "Skipped {} Trakt entries without a title",
            missing_items
        ));
    }
    if rows.is_empty() {
        w.push("No importable entries found in this Trakt export".to_string());
    }
    Ok(ParsedList {
        source: "trakt".to_string(),
        format: "Trakt JSON export".to_string(),
        rows,
        warnings: w.finish(),
    })
}

// ============================================================
// Auto-detect + preview
// ============================================================

fn parse_json_export(content: &str, hint: &str) -> Result<ParsedList, String> {
    let root: Value = serde_json::from_str(content).map_err(|e| format!("Invalid JSON: {}", e))?;
    if anilist_lists(&root).is_some() {
        return parse_anilist_json(&root);
    }
    if trakt_looks_like(&root) {
        return parse_trakt_json(&root, hint);
    }
    Err("Unrecognized JSON export. Supported JSON formats: AniList (MediaListCollection / lists) and Trakt (watched, watchlist and ratings exports).".to_string())
}

fn count_rows(rows: &[ImportRow]) -> ImportCounts {
    let mut c = ImportCounts::default();
    for r in rows {
        match r.media_type.as_str() {
            "movie" => c.movie += 1,
            "tv" => c.tv += 1,
            "anime" => c.anime += 1,
            _ => {}
        }
        match r.status.as_deref() {
            Some("watching") => c.watching += 1,
            Some("completed") => c.completed += 1,
            Some("planned") => c.planned += 1,
            Some("on_hold") => c.on_hold += 1,
            Some("dropped") => c.dropped += 1,
            _ => c.unspecified += 1,
        }
    }
    c
}

/// Pure parse + auto-detect. No network access, no database access.
pub fn build_preview(file_name: &str, content: &str) -> Result<ImportPreview, String> {
    let content = strip_bom(content);
    if content.trim().is_empty() {
        return Err("The file is empty.".to_string());
    }
    let hint = file_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(file_name)
        .to_lowercase();
    let trimmed = content.trim_start();
    let parsed = if trimmed.starts_with('<') || trimmed.contains("<myanimelist") {
        parse_mal_xml(content)?
    } else if trimmed.starts_with('{') || trimmed.starts_with('[') {
        parse_json_export(content, &hint)?
    } else {
        detect_and_parse_delimited(content, &hint)?
    };
    if parsed.rows.len() > MAX_IMPORT_ROWS {
        return Err(format!(
            "The list contains {} items, which is more than the {} items allowed per import. Split it into smaller files.",
            parsed.rows.len(),
            MAX_IMPORT_ROWS
        ));
    }
    let counts = count_rows(&parsed.rows);
    Ok(ImportPreview {
        source: parsed.source,
        format: parsed.format,
        total: parsed.rows.len(),
        counts,
        rows: parsed.rows,
        warnings: parsed.warnings,
    })
}

#[tauri::command]
pub fn import_list_preview(file_name: String, content: String) -> Result<ImportPreview, String> {
    build_preview(&file_name, &content)
}

// ============================================================
// Applying an import: local matching
// ============================================================

#[derive(Debug, Clone)]
struct LocalTitle {
    id: i64,
    tmdb_id: Option<i64>,
    type_field: String,
    year: Option<i64>,
    norm_title: String,
    norm_original: Option<String>,
}

impl LocalTitle {
    fn new(
        id: i64,
        tmdb_id: Option<i64>,
        type_field: String,
        title: &str,
        original_title: Option<&str>,
        year: Option<i64>,
    ) -> Self {
        let key = norm_title(title);
        let key_original = original_title.map(norm_title).filter(|s| !s.is_empty());
        Self {
            id,
            tmdb_id,
            type_field,
            year,
            norm_title: key,
            norm_original: key_original,
        }
    }
}

fn load_local_titles(db: &Arc<Database>) -> Result<Vec<LocalTitle>, String> {
    let conn = db
        .conn
        .lock()
        .map_err(|e| format!("Database lock error: {}", e))?;
    let mut stmt = conn
        .prepare("SELECT id, tmdb_id, type, title, original_title, year FROM titles ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            let title: String = r.get(3)?;
            let original: Option<String> = r.get(4)?;
            Ok(LocalTitle::new(
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                &title,
                original.as_deref(),
                r.get(5)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

fn load_local_title(conn: &Connection, id: i64) -> Option<LocalTitle> {
    conn.query_row(
        "SELECT id, tmdb_id, type, title, original_title, year FROM titles WHERE id = ?1",
        [id],
        |r| {
            let title: String = r.get(3)?;
            let original: Option<String> = r.get(4)?;
            Ok(LocalTitle::new(
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                &title,
                original.as_deref(),
                r.get(5)?,
            ))
        },
    )
    .optional()
    .ok()
    .flatten()
}

/// Finds an existing `titles` row for a row without any network access.
/// 1. stable external id (TMDB id for movies/TV, MAL id for anime);
/// 2. normalized title (or original title) + year ±1 + same media type.
/// Title-only matches are accepted when either side has no year.
fn find_local(local: &[LocalTitle], row: &ImportRow) -> Option<i64> {
    let mt = row.media_type.as_str();
    match mt {
        "anime" => {
            if let Some(mal) = row.mal_id {
                if let Some(t) = local
                    .iter()
                    .find(|t| t.type_field == "anime" && t.tmdb_id == Some(mal))
                {
                    return Some(t.id);
                }
            }
        }
        "movie" | "tv" => {
            if let Some(id) = row.tmdb_id {
                if let Some(t) = local
                    .iter()
                    .find(|t| t.type_field == mt && t.tmdb_id == Some(id))
                {
                    return Some(t.id);
                }
            }
        }
        _ => {}
    }
    let mut keys: Vec<String> = Vec::new();
    dedup_push(&mut keys, norm_title(&row.title));
    if let Some(o) = &row.original_title {
        dedup_push(&mut keys, norm_title(o));
    }
    if keys.is_empty() {
        return None;
    }
    let mut best: Option<(i32, i64)> = None;
    for lt in local {
        if lt.type_field != mt {
            continue;
        }
        let name_score = keys
            .iter()
            .map(|k| {
                if k == &lt.norm_title {
                    3
                } else if lt.norm_original.as_deref() == Some(k.as_str()) {
                    2
                } else {
                    0
                }
            })
            .max()
            .unwrap_or(0);
        if name_score == 0 {
            continue;
        }
        let year_score = match (row.year, lt.year) {
            (Some(a), Some(b)) => {
                let d = (a - b).abs();
                if d == 0 {
                    2
                } else if d == 1 {
                    1
                } else {
                    continue;
                }
            }
            _ => 0,
        };
        let score = name_score * 10 + year_score;
        if best.map(|(s, _)| score > s).unwrap_or(true) {
            best = Some((score, lt.id));
        }
    }
    best.map(|(_, id)| id)
}

// ============================================================
// Applying an import: network resolution
// ============================================================

#[derive(Debug, Clone, Default)]
struct TitleCandidate {
    tmdb_id: i64,
    type_field: String,
    title: String,
    original_title: Option<String>,
    year: Option<i64>,
    poster_path: Option<String>,
    overview: Option<String>,
    imdb_rating: Option<f64>,
    runtime: Option<i64>,
    language: Option<String>,
    episodes_total: Option<i64>,
    anime_format: Option<String>,
    anime_status: Option<String>,
    studio: Option<String>,
    cast_ids: Vec<i64>,
    director_ids: Vec<i64>,
    producer_ids: Vec<i64>,
    production_company_ids: Vec<i64>,
    keyword_ids: Vec<i64>,
    collection_id: Option<i64>,
    has_metadata: bool,
}

enum RemoteResult {
    Found(Box<TitleCandidate>),
    NotFound(String),
    Error(String),
}

fn tmdb_poster_path(url: Option<String>) -> Option<String> {
    let u = url?;
    if u.starts_with("data:") {
        return None;
    }
    if let Some(rest) = u.strip_prefix("https://image.tmdb.org/t/p/w500") {
        // The app stores TMDB posters as paths relative to the w500 base.
        return if rest.is_empty() {
            None
        } else {
            Some(rest.to_string())
        };
    }
    if let Some(rest) = u.strip_prefix("//") {
        return Some(format!("https:{}", rest));
    }
    Some(u)
}

/// Original title to store for a title resolved through the network. Prefers
/// the source's own original title; when the localized display title differs
/// from the source title (e.g. Letterboxd/Trakt always use the English title
/// while TMDB returns a Russian one), keeps the source title as the original
/// title. This also lets a repeated import match the title locally offline.
fn source_original_title(row: &ImportRow, display_title: &str) -> Option<String> {
    row.original_title.clone().or_else(|| {
        if !row.title.trim().is_empty() && norm_title(&row.title) != norm_title(display_title) {
            Some(row.title.clone())
        } else {
            None
        }
    })
}

fn candidate_from_tmdb(
    item: crate::tmdb::MovieSearchItem,
    details: Option<crate::tmdb::TitleDetails>,
    row: &ImportRow,
) -> TitleCandidate {
    match details {
        Some(d) => {
            let title = if d.title.trim().is_empty() || d.title == "Unknown" {
                item.title.clone()
            } else {
                d.title.clone()
            };
            let original_title = source_original_title(row, &title);
            TitleCandidate {
                tmdb_id: item.tmdb_id,
                type_field: row.media_type.clone(),
                title,
                original_title,
                year: d.year.or(item.year).or(row.year),
                poster_path: tmdb_poster_path(d.poster_url.clone())
                    .or_else(|| tmdb_poster_path(item.poster_url.clone())),
                overview: d.overview.clone().or(item.overview.clone()),
                imdb_rating: d.rating.or(item.rating),
                runtime: d.runtime,
                language: item.original_language.clone(),
                cast_ids: d.cast_ids.clone(),
                director_ids: d.director_ids.clone(),
                producer_ids: d.producer_ids.clone(),
                production_company_ids: d.production_company_ids.clone(),
                keyword_ids: d.keyword_ids.clone(),
                collection_id: d.collection_id,
                has_metadata: true,
                ..Default::default()
            }
        }
        None => TitleCandidate {
            tmdb_id: item.tmdb_id,
            type_field: row.media_type.clone(),
            original_title: source_original_title(row, &item.title),
            title: item.title,
            year: item.year.or(row.year),
            poster_path: tmdb_poster_path(item.poster_url),
            overview: item.overview,
            imdb_rating: item.rating,
            runtime: None,
            language: item.original_language,
            ..Default::default()
        },
    }
}

fn cover_url_for_db(cover: Option<String>) -> Option<String> {
    cover.map(|c| {
        if c.starts_with("//") {
            format!("https:{}", c)
        } else {
            c
        }
    })
}

fn candidate_from_anime_details(
    d: crate::shikimori::ShikiAnimeDetails,
    row: &ImportRow,
) -> TitleCandidate {
    let title = if d.title.trim().is_empty() {
        row.title.clone()
    } else {
        d.title
    };
    let original_title = match d.title_original {
        Some(o) if !o.trim().is_empty() => Some(o),
        _ => source_original_title(row, &title),
    };
    TitleCandidate {
        tmdb_id: d.mal_id,
        type_field: "anime".to_string(),
        title,
        original_title,
        year: d.year.or(row.year),
        poster_path: cover_url_for_db(d.cover_url),
        overview: d.description.as_deref().and_then(clean_description),
        imdb_rating: d.average_score,
        runtime: None,
        language: None,
        episodes_total: d.episodes,
        anime_format: d.format,
        anime_status: d.status,
        studio: d.studio,
        has_metadata: false,
        ..Default::default()
    }
}

fn candidate_from_anime_search(
    item: crate::shikimori::ShikiSearchItem,
    row: &ImportRow,
) -> TitleCandidate {
    let title = if item.title.trim().is_empty() {
        row.title.clone()
    } else {
        item.title
    };
    let original_title = match item.title_original {
        Some(o) if !o.trim().is_empty() => Some(o),
        _ => source_original_title(row, &title),
    };
    TitleCandidate {
        tmdb_id: item.mal_id,
        type_field: "anime".to_string(),
        title,
        original_title,
        year: item.year.or(row.year),
        poster_path: cover_url_for_db(item.cover_url),
        overview: item.description.as_deref().and_then(clean_description),
        imdb_rating: item.average_score,
        runtime: None,
        language: None,
        episodes_total: item.episodes,
        anime_format: item.format,
        anime_status: None,
        studio: None,
        has_metadata: false,
        ..Default::default()
    }
}

fn minimal_anime_candidate(row: &ImportRow, mal_id: i64) -> TitleCandidate {
    TitleCandidate {
        tmdb_id: mal_id,
        type_field: "anime".to_string(),
        title: row.title.clone(),
        original_title: row.original_title.clone(),
        year: row.year,
        ..Default::default()
    }
}

/// Returns the index of the best TMDB search result: exact normalized title
/// and compatible year first, otherwise the only year-compatible result.
fn pick_tmdb_result(results: &[crate::tmdb::MovieSearchItem], row: &ImportRow) -> Option<usize> {
    let mut keys: Vec<String> = Vec::new();
    dedup_push(&mut keys, norm_title(&row.title));
    if let Some(o) = &row.original_title {
        dedup_push(&mut keys, norm_title(o));
    }
    let mut best: Option<(i32, usize)> = None;
    for (i, r) in results.iter().enumerate() {
        if r.media_type != row.media_type {
            continue;
        }
        let nt = norm_title(&r.title);
        if !keys.iter().any(|k| k == &nt) {
            continue;
        }
        let year_score = match (row.year, r.year) {
            (Some(a), Some(b)) => {
                let d = (a - b).abs();
                if d == 0 {
                    2
                } else if d == 1 {
                    1
                } else {
                    continue;
                }
            }
            _ => 0,
        };
        let score = 10 + year_score;
        if best.map(|(s, _)| score > s).unwrap_or(true) {
            best = Some((score, i));
        }
    }
    if let Some((_, i)) = best {
        return Some(i);
    }
    // No exact name: accept the only strong (year ±1) candidate, if there is one.
    if row.year.is_some() {
        let strong: Vec<usize> = results
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.media_type == row.media_type
                    && matches!((row.year, r.year), (Some(a), Some(b)) if (a - b).abs() <= 1)
            })
            .map(|(i, _)| i)
            .collect();
        if strong.len() == 1 {
            return Some(strong[0]);
        }
    }
    None
}

fn pick_anime_result(
    results: &[crate::shikimori::ShikiSearchItem],
    row: &ImportRow,
) -> Option<usize> {
    let mut keys: Vec<String> = Vec::new();
    dedup_push(&mut keys, norm_title(&row.title));
    if let Some(o) = &row.original_title {
        dedup_push(&mut keys, norm_title(o));
    }
    let mut best: Option<(i32, usize)> = None;
    for (i, r) in results.iter().enumerate() {
        let mut names: Vec<String> = Vec::new();
        dedup_push(&mut names, norm_title(&r.title));
        if let Some(o) = &r.title_original {
            dedup_push(&mut names, norm_title(o));
        }
        if !names.iter().any(|n| keys.iter().any(|k| k == n)) {
            continue;
        }
        let year_score = match (row.year, r.year) {
            (Some(a), Some(b)) => {
                let d = (a - b).abs();
                if d == 0 {
                    2
                } else if d == 1 {
                    1
                } else {
                    continue;
                }
            }
            _ => 0,
        };
        let score = 10 + year_score;
        if best.map(|(s, _)| score > s).unwrap_or(true) {
            best = Some((score, i));
        }
    }
    if let Some((_, i)) = best {
        return Some(i);
    }
    if row.year.is_some() {
        let strong: Vec<usize> = results
            .iter()
            .enumerate()
            .filter(|(_, r)| matches!((row.year, r.year), (Some(a), Some(b)) if (a - b).abs() <= 1))
            .map(|(i, _)| i)
            .collect();
        if strong.len() == 1 {
            return Some(strong[0]);
        }
    }
    None
}

async fn resolve_tmdb(row: &ImportRow, locale: &str, api_key: &Option<String>) -> RemoteResult {
    let mut queries: Vec<String> = Vec::new();
    dedup_push(&mut queries, row.title.trim().to_string());
    if let Some(o) = &row.original_title {
        let o = o.trim();
        if !o.is_empty() && norm_title(o) != norm_title(&row.title) {
            queries.push(o.to_string());
        }
    }
    let mut chosen: Option<crate::tmdb::MovieSearchItem> = None;
    let mut last_error: Option<String> = None;
    for q in &queries {
        match crate::tmdb::search_movies(q, &row.media_type, api_key.clone(), locale).await {
            Ok(results) => {
                if let Some(idx) = pick_tmdb_result(&results, row) {
                    chosen = results.into_iter().nth(idx);
                    break;
                }
            }
            Err(e) => last_error = Some(e),
        }
    }
    let Some(item) = chosen else {
        return match last_error {
            Some(e) => RemoteResult::Error(e),
            None => RemoteResult::NotFound("Not found on TMDB".to_string()),
        };
    };
    let details =
        crate::tmdb::get_title_details(item.tmdb_id, &row.media_type, api_key.clone(), locale)
            .await
            .ok();
    RemoteResult::Found(Box::new(candidate_from_tmdb(item, details, row)))
}

async fn resolve_anime(row: &ImportRow, locale: &str) -> RemoteResult {
    if let Some(mal_id) = row.mal_id {
        return match crate::shikimori::get_anime_details(mal_id, locale).await {
            Ok(d) => RemoteResult::Found(Box::new(candidate_from_anime_details(d, row))),
            // Offline / API error: fall back to the minimal row data, we already
            // know the stable MAL id.
            Err(_) => RemoteResult::Found(Box::new(minimal_anime_candidate(row, mal_id))),
        };
    }
    let results = match crate::commands::search_anime(row.title.clone(), locale.to_string()).await {
        Ok(v) => v,
        Err(e) => return RemoteResult::Error(e),
    };
    let Some(idx) = pick_anime_result(&results, row) else {
        return RemoteResult::NotFound("Not found on Shikimori / AniList".to_string());
    };
    let Some(item) = results.into_iter().nth(idx) else {
        return RemoteResult::NotFound("Not found on Shikimori / AniList".to_string());
    };
    let mal_id = item.mal_id;
    match crate::shikimori::get_anime_details(mal_id, locale).await {
        Ok(d) => RemoteResult::Found(Box::new(candidate_from_anime_details(d, row))),
        Err(_) => RemoteResult::Found(Box::new(candidate_from_anime_search(item, row))),
    }
}

async fn resolve_remote(row: &ImportRow, locale: &str, api_key: &Option<String>) -> RemoteResult {
    match row.media_type.as_str() {
        "movie" | "tv" => resolve_tmdb(row, locale, api_key).await,
        "anime" => resolve_anime(row, locale).await,
        other => RemoteResult::Error(format!("Unsupported media type '{}'", other)),
    }
}

// ============================================================
// Applying an import: database writes (one transaction per row)
// ============================================================

#[derive(Debug)]
enum RowOutcome {
    Added,
    Updated,
    Skipped,
    Failed(String),
}

struct ExistingUt {
    id: i64,
    status: String,
    rating: Option<f64>,
    notes: Option<String>,
    anime_watched: i64,
}

/// Defensive cleanup of a row received back from the frontend. The preview
/// already produces normalized rows, but the command must not trust its input.
fn sanitize_row(row: &mut ImportRow) -> Result<(), String> {
    row.title = clean_text(&row.title);
    if row.title.is_empty() {
        return Err("Missing title".to_string());
    }
    let media = row.media_type.trim().to_lowercase();
    row.media_type = match media.as_str() {
        "movie" | "film" => "movie",
        "tv" | "tvshow" | "tv_show" | "tv show" | "series" | "show" => "tv",
        "anime" => "anime",
        _ => return Err(format!("Unsupported media type '{}'", row.media_type)),
    }
    .to_string();
    // Normalize the rating before deriving a default status from it: an
    // out-of-range rating must not make a planned row look "completed".
    if let Some(r) = row.rating {
        row.rating = if r.is_finite() && (0.5..=10.0).contains(&r) {
            Some((r * 100.0).round() / 100.0)
        } else {
            None
        };
    }
    let raw_status = row.status.as_deref().unwrap_or("").trim().to_lowercase();
    row.status = Some(match raw_status.as_str() {
        "watching" | "completed" | "planned" | "on_hold" | "dropped" => raw_status,
        _ => default_status_for(row.watched_at.as_deref(), row.rating).to_string(),
    });
    if let Some(w) = &row.watched_at {
        row.watched_at = normalize_datetime(w);
    }
    row.notes = row
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    row.original_title = row
        .original_title
        .as_deref()
        .map(clean_text)
        .filter(|s| !s.is_empty() && norm_title(s) != norm_title(&row.title));
    row.year = row.year.filter(|y| (1800..=2200).contains(y));
    if let Some(e) = row.episodes_watched {
        row.episodes_watched = Some(e.max(0));
    }
    if row.media_type == "anime" {
        row.tmdb_id = None;
    } else {
        row.mal_id = None;
    }
    Ok(())
}

/// Target `anime_episodes_watched` value. Never decreases existing progress;
/// caps at the known episode count (unless the existing value already exceeds it).
fn anime_target(
    row: &ImportRow,
    status: &str,
    old_watched: i64,
    episodes_total: Option<i64>,
) -> i64 {
    let old = old_watched.max(0);
    let mut target = old;
    if let Some(n) = row.episodes_watched {
        target = target.max(n.max(0));
    }
    if status == "completed" && row.episodes_watched.is_none() {
        if let Some(total) = episodes_total {
            if total > 0 {
                target = target.max(total);
            }
        }
    }
    if let Some(total) = episodes_total {
        if total > 0 {
            target = target.min(total.max(old));
        }
    }
    target.max(old)
}

/// Applies anime episode progress from `old_watched` to `target`.
/// When the source carried an explicit episode count, each newly reached
/// episode gets the same `anime_episode:<mal_id>:<n>` XP key as the manual
/// progress editor (2 XP + 24 minutes, once). Returns `(new_watched, counted)`
/// where `counted` is the number of episodes whose watch minutes are already
/// covered (old progress + explicitly processed episodes) so an import that
/// completes a show can add the remaining minutes without double counting.
fn apply_anime_progress(
    conn: &Connection,
    ut_id: i64,
    mal_id: i64,
    old_watched: i64,
    target: i64,
    explicit: bool,
) -> Result<(i64, i64), String> {
    let old = old_watched.max(0);
    let target = target.max(old);
    if target <= old {
        return Ok((old, old));
    }
    if explicit {
        for ep in (old + 1)..=target {
            let key = format!("anime_episode:{}:{}", mal_id, ep);
            if award_xp_once(conn, &key, 2)? {
                add_watch_minutes(conn, 24)?;
            }
        }
    }
    conn.execute(
        "UPDATE user_titles SET anime_episodes_watched = ?1 WHERE id = ?2",
        params![target, ut_id],
    )
    .map_err(|e| e.to_string())?;
    Ok((target, if explicit { target } else { old }))
}

/// Awards the completion XP once (ledger key `title_completed:<ut_id>`) and
/// the same watch minutes as the regular "add to library" flow.
fn award_completion(
    conn: &Connection,
    ut_id: i64,
    type_field: &str,
    runtime: Option<i64>,
    new_watched: i64,
    counted_eps: i64,
) -> Result<(), String> {
    let (xp, minutes) = match type_field {
        "anime" => (25, ((new_watched - counted_eps).max(0)) * 24),
        "tv" => (40, 0),
        _ => (15, runtime.unwrap_or(0).max(0)),
    };
    if award_xp_once(conn, &format!("title_completed:{}", ut_id), xp)? && minutes > 0 {
        add_watch_minutes(conn, minutes)?;
    }
    Ok(())
}

/// Ensures a completed item has a base watch entry and, when the row carries a
/// rewatch flag, one rewatch entry for the same date. Idempotent: re-importing
/// the same rows never creates additional entries.
fn ensure_completed_watch_entries(
    conn: &Connection,
    ut_id: i64,
    row: &ImportRow,
    status: &str,
    watched_at: Option<&str>,
    now: &str,
) -> Result<bool, String> {
    if status != "completed" {
        return Ok(false);
    }
    let entry_date = watched_at
        .map(|s| s.to_string())
        .unwrap_or_else(|| now.to_string());
    let mut changed = false;
    let base_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM watch_entries WHERE user_title_id = ?1 AND is_rewatch = 0",
            [ut_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if base_count == 0 {
        conn.execute(
            "INSERT INTO watch_entries (user_title_id, watched_at, rating, notes, is_rewatch)
             VALUES (?1, ?2, ?3, ?4, 0)",
            params![ut_id, entry_date, row.rating, row.notes],
        )
        .map_err(|e| e.to_string())?;
        let wid = conn.last_insert_rowid();
        let _ = log::record_watch_entry(conn, wid);
        changed = true;
    }
    if row.rewatch {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM watch_entries WHERE user_title_id = ?1 AND is_rewatch = 1 AND watched_at = ?2",
                params![ut_id, entry_date],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if exists == 0 {
            conn.execute(
                "INSERT INTO watch_entries (user_title_id, watched_at, rating, notes, is_rewatch)
                 VALUES (?1, ?2, ?3, ?4, 1)",
                params![ut_id, entry_date, row.rating, row.notes],
            )
            .map_err(|e| e.to_string())?;
            let wid = conn.last_insert_rowid();
            let _ = log::record_watch_entry(conn, wid);
            changed = true;
        }
    }
    Ok(changed)
}

/// Applies one row inside an open transaction. Returns the outcome and the
/// fresh local snapshot of the touched title (to keep the in-memory index
/// current after commit).
fn apply_row_tx(
    conn: &Connection,
    row: &ImportRow,
    matched_title_id: Option<i64>,
    candidate: Option<TitleCandidate>,
) -> Result<(RowOutcome, Option<LocalTitle>), String> {
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let status = row
        .status
        .clone()
        .filter(|s| {
            matches!(
                s.as_str(),
                "watching" | "completed" | "planned" | "on_hold" | "dropped"
            )
        })
        .unwrap_or_else(|| default_status_for(row.watched_at.as_deref(), row.rating).to_string());
    let watched_at = row.watched_at.clone();

    // ---------- 1. Resolve / create the `titles` row ----------
    let mut title_touched = false;
    let mut meta_touched = false;

    let title_id: i64 = if let Some(id) = matched_title_id {
        id
    } else {
        let Some(c) = candidate.as_ref() else {
            return Err("Internal error: no title or candidate to apply".to_string());
        };
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM titles WHERE tmdb_id = ?1 AND type = ?2 ORDER BY id LIMIT 1",
                params![c.tmdb_id, c.type_field],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        match existing {
            Some(id) => {
                let n = conn
                    .execute(
                        "UPDATE titles SET
                            title = CASE WHEN ?1 <> '' THEN ?1 ELSE title END,
                            original_title = COALESCE(?2, original_title),
                            year = COALESCE(?3, year),
                            poster_path = COALESCE(?4, poster_path),
                            overview = COALESCE(?5, overview),
                            imdb_rating = COALESCE(?6, imdb_rating),
                            runtime = COALESCE(?7, runtime),
                            language = COALESCE(?8, language),
                            episodes_total = COALESCE(?9, episodes_total),
                            anime_format = COALESCE(?10, anime_format),
                            anime_status = COALESCE(?11, anime_status),
                            studio = COALESCE(?12, studio)
                         WHERE id = ?13",
                        params![
                            c.title,
                            c.original_title,
                            c.year,
                            c.poster_path,
                            c.overview,
                            c.imdb_rating,
                            c.runtime,
                            c.language,
                            c.episodes_total,
                            c.anime_format,
                            c.anime_status,
                            c.studio,
                            id
                        ],
                    )
                    .map_err(|e| e.to_string())?;
                if n > 0 {
                    title_touched = true;
                }
                id
            }
            None => {
                conn.execute(
                    "INSERT INTO titles (tmdb_id, type, title, original_title, year, poster_path, overview,
                                         imdb_rating, runtime, language, episodes_total, anime_format, anime_status, studio)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        c.tmdb_id,
                        c.type_field,
                        c.title,
                        c.original_title,
                        c.year,
                        c.poster_path,
                        c.overview,
                        c.imdb_rating,
                        c.runtime,
                        c.language,
                        c.episodes_total,
                        c.anime_format,
                        c.anime_status,
                        c.studio
                    ],
                )
                .map_err(|e| e.to_string())?;
                title_touched = true;
                conn.last_insert_rowid()
            }
        }
    };

    if let Some(c) = candidate.as_ref() {
        if c.has_metadata {
            let json_ids =
                |ids: &Vec<i64>| serde_json::to_string(ids).unwrap_or_else(|_| "[]".to_string());
            conn.execute(
                "INSERT INTO title_metadata (title_id, cast_ids, director_ids, producer_ids, production_company_ids,
                                             keyword_ids, runtime, release_year, collection_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(title_id) DO UPDATE SET
                    cast_ids = CASE WHEN title_metadata.cast_ids IS NULL OR title_metadata.cast_ids IN ('', '[]')
                                    THEN excluded.cast_ids ELSE title_metadata.cast_ids END,
                    director_ids = CASE WHEN title_metadata.director_ids IS NULL OR title_metadata.director_ids IN ('', '[]')
                                        THEN excluded.director_ids ELSE title_metadata.director_ids END,
                    producer_ids = CASE WHEN title_metadata.producer_ids IS NULL OR title_metadata.producer_ids IN ('', '[]')
                                        THEN excluded.producer_ids ELSE title_metadata.producer_ids END,
                    production_company_ids = CASE WHEN title_metadata.production_company_ids IS NULL
                                                    OR title_metadata.production_company_ids IN ('', '[]')
                                                  THEN excluded.production_company_ids ELSE title_metadata.production_company_ids END,
                    keyword_ids = CASE WHEN title_metadata.keyword_ids IS NULL OR title_metadata.keyword_ids IN ('', '[]')
                                       THEN excluded.keyword_ids ELSE title_metadata.keyword_ids END,
                    runtime = COALESCE(title_metadata.runtime, excluded.runtime),
                    release_year = COALESCE(title_metadata.release_year, excluded.release_year),
                    collection_id = COALESCE(title_metadata.collection_id, excluded.collection_id)",
                params![
                    title_id,
                    json_ids(&c.cast_ids),
                    json_ids(&c.director_ids),
                    json_ids(&c.producer_ids),
                    json_ids(&c.production_company_ids),
                    json_ids(&c.keyword_ids),
                    c.runtime,
                    c.year,
                    c.collection_id
                ],
            )
            .map_err(|e| e.to_string())?;
            meta_touched = true;
        }
    }

    if title_touched {
        let _ = log::record_title(conn, title_id);
    }
    if meta_touched {
        let _ = log::record_title_metadata(conn, title_id);
    }

    let (type_field, runtime, episodes_total, title_tmdb_id): (
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    ) = conn
        .query_row(
            "SELECT type, runtime, episodes_total, tmdb_id FROM titles WHERE id = ?1",
            [title_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(|e| format!("Title {} not found after upsert: {}", title_id, e))?;

    let existing: Option<ExistingUt> = conn
        .query_row(
            "SELECT id, status, rating, notes, anime_episodes_watched FROM user_titles WHERE title_id = ?1",
            [title_id],
            |r| {
                Ok(ExistingUt {
                    id: r.get(0)?,
                    status: r.get(1)?,
                    rating: r.get(2)?,
                    notes: r.get(3)?,
                    anime_watched: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let outcome = match existing {
        // ---------- 2a. New library entry ----------
        None => {
            let started_at: Option<String> = match status.as_str() {
                "completed" | "watching" => Some(watched_at.clone().unwrap_or_else(|| now.clone())),
                _ => None,
            };
            let completed_at: Option<String> = if status == "completed" {
                Some(watched_at.clone().unwrap_or_else(|| now.clone()))
            } else {
                None
            };
            let added_at = if status == "completed" {
                watched_at.clone().unwrap_or_else(|| now.clone())
            } else {
                now.clone()
            };
            conn.execute(
                "INSERT INTO user_titles (title_id, status, rating, notes, started_at, completed_at,
                                          anime_episodes_watched, added_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8)",
                params![
                    title_id,
                    status,
                    row.rating,
                    row.notes,
                    started_at,
                    completed_at,
                    added_at,
                    now
                ],
            )
            .map_err(|e| e.to_string())?;
            let ut_id = conn.last_insert_rowid();

            let mut new_watched = 0i64;
            let mut counted_eps = 0i64;
            if type_field == "anime" {
                let target = anime_target(row, &status, 0, episodes_total);
                let mal_id = title_tmdb_id.unwrap_or_else(|| row.mal_id.unwrap_or(0));
                let (w, counted) = apply_anime_progress(
                    conn,
                    ut_id,
                    mal_id,
                    0,
                    target,
                    row.episodes_watched.is_some(),
                )?;
                new_watched = w;
                counted_eps = counted;
            }
            if status == "completed" {
                award_completion(conn, ut_id, &type_field, runtime, new_watched, counted_eps)?;
            } else {
                let add_xp = match status.as_str() {
                    "watching" => 5,
                    "planned" => 1,
                    _ => 0,
                };
                if add_xp > 0 {
                    let _ = award_xp_once(conn, &format!("title_added:{}", ut_id), add_xp)?;
                }
            }
            let _ = ensure_completed_watch_entries(
                conn,
                ut_id,
                row,
                &status,
                watched_at.as_deref(),
                &now,
            )?;

            let _ = log::record_user_title(conn, ut_id);
            let _ = log::record_profile(conn);
            RowOutcome::Added
        }
        // ---------- 2b. Existing library entry: merge without downgrades ----------
        Some(existing) => {
            let ut_id = existing.id;
            let date_or_now = watched_at.clone().unwrap_or_else(|| now.clone());
            let mut changed = false;
            let mut completion_transition = false;

            match status.as_str() {
                "completed" => {
                    if existing.status != "completed" {
                        completion_transition = true;
                        changed = true;
                        conn.execute(
                            "UPDATE user_titles SET status = 'completed',
                                completed_at = COALESCE(completed_at, ?1),
                                started_at = COALESCE(started_at, ?1)
                             WHERE id = ?2",
                            params![date_or_now, ut_id],
                        )
                        .map_err(|e| e.to_string())?;
                    } else {
                        // Completed stays completed; only fill missing timestamps.
                        let n = conn
                            .execute(
                                "UPDATE user_titles SET completed_at = COALESCE(completed_at, ?1),
                                    started_at = COALESCE(started_at, ?1)
                                 WHERE id = ?2 AND (completed_at IS NULL OR started_at IS NULL)",
                                params![date_or_now, ut_id],
                            )
                            .map_err(|e| e.to_string())?;
                        if n > 0 {
                            changed = true;
                        }
                    }
                }
                "watching" => {
                    // Never downgrade a completed title (or restart its timestamps).
                    if existing.status != "completed" && existing.status != "watching" {
                        changed = true;
                        conn.execute(
                            "UPDATE user_titles SET status = 'watching', started_at = COALESCE(started_at, ?1) WHERE id = ?2",
                            params![date_or_now, ut_id],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                }
                "on_hold" | "dropped" => {
                    if existing.status != "completed" && existing.status != status {
                        changed = true;
                        conn.execute(
                            "UPDATE user_titles SET status = ?1 WHERE id = ?2",
                            params![status, ut_id],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                }
                _ => {
                    // "planned" never replaces an existing status.
                }
            }

            // Rating: fill an empty slot only, preserve the user's own value.
            if existing.rating.is_none() {
                if let Some(r) = row.rating {
                    let n = conn
                        .execute(
                            "UPDATE user_titles SET rating = ?1 WHERE id = ?2 AND rating IS NULL",
                            params![r, ut_id],
                        )
                        .map_err(|e| e.to_string())?;
                    if n > 0 {
                        changed = true;
                    }
                }
            }
            // Notes: fill an empty slot only.
            if existing
                .notes
                .as_deref()
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
            {
                if let Some(notes) = row.notes.as_deref() {
                    let n = conn
                        .execute(
                            "UPDATE user_titles SET notes = ?1 WHERE id = ?2 AND (notes IS NULL OR TRIM(notes) = '')",
                            params![notes, ut_id],
                        )
                        .map_err(|e| e.to_string())?;
                    if n > 0 {
                        changed = true;
                    }
                }
            }

            // Anime progress: max(old, imported), XP per newly reached episode.
            let mut new_watched = existing.anime_watched.max(0);
            let mut counted_eps = new_watched;
            if type_field == "anime" {
                let target = anime_target(row, &status, new_watched, episodes_total);
                let mal_id = title_tmdb_id.unwrap_or_else(|| row.mal_id.unwrap_or(0));
                let (w, counted) = apply_anime_progress(
                    conn,
                    ut_id,
                    mal_id,
                    new_watched,
                    target,
                    row.episodes_watched.is_some(),
                )?;
                if w != new_watched {
                    changed = true;
                }
                new_watched = w;
                counted_eps = counted;
            }

            if completion_transition {
                award_completion(conn, ut_id, &type_field, runtime, new_watched, counted_eps)?;
            }
            if ensure_completed_watch_entries(
                conn,
                ut_id,
                row,
                &status,
                watched_at.as_deref(),
                &now,
            )? {
                changed = true;
            }
            if changed {
                conn.execute(
                    "UPDATE user_titles SET updated_at = ?1 WHERE id = ?2",
                    params![now, ut_id],
                )
                .map_err(|e| e.to_string())?;
                let _ = log::record_user_title(conn, ut_id);
                let _ = log::record_profile(conn);
                RowOutcome::Updated
            } else {
                RowOutcome::Skipped
            }
        }
    };

    Ok((outcome, load_local_title(conn, title_id)))
}

/// Locks the DB, runs `apply_row_tx` in a transaction and commits. The lock is
/// never held across an `.await` — callers resolve the network candidate first.
fn apply_row(
    db: &Arc<Database>,
    local: &mut Vec<LocalTitle>,
    row: &ImportRow,
    matched_title_id: Option<i64>,
    candidate: Option<TitleCandidate>,
) -> RowOutcome {
    let mut guard = match db.conn.lock() {
        Ok(g) => g,
        Err(e) => return RowOutcome::Failed(format!("Database lock error: {}", e)),
    };
    let tx = match guard.transaction() {
        Ok(t) => t,
        Err(e) => return RowOutcome::Failed(format!("Database error: {}", e)),
    };
    match apply_row_tx(&tx, row, matched_title_id, candidate) {
        Ok((outcome, fresh)) => {
            if let Err(e) = tx.commit() {
                return RowOutcome::Failed(format!("Database commit error: {}", e));
            }
            drop(guard);
            if let Some(lt) = fresh {
                if let Some(pos) = local.iter().position(|x| x.id == lt.id) {
                    local[pos] = lt;
                } else {
                    local.push(lt);
                }
            }
            outcome
        }
        Err(e) => RowOutcome::Failed(e),
    }
}

fn unmatched_of(row: &ImportRow, reason: String) -> ImportUnmatched {
    ImportUnmatched {
        title: row.title.clone(),
        year: row.year,
        media_type: row.media_type.clone(),
        reason,
    }
}

fn emit_progress(app: &tauri::AppHandle, done: usize, total: usize, current: &str) {
    let _ = app.emit(
        "list-import:progress",
        ImportProgress {
            done,
            total,
            current: current.to_string(),
        },
    );
}

#[tauri::command]
pub async fn import_list_apply(
    app: tauri::AppHandle,
    db: tauri::State<'_, Arc<Database>>,
    rows: Vec<ImportRow>,
    locale: String,
    api_key: Option<String>,
) -> Result<ImportReport, String> {
    if rows.len() > MAX_IMPORT_ROWS {
        return Err(format!(
            "Too many rows: {} (limit {})",
            rows.len(),
            MAX_IMPORT_ROWS
        ));
    }
    // Clone the Arc so the State (and its lifetime) is not held across awaits.
    let db_arc: Arc<Database> = db.inner().clone();
    let total = rows.len();
    let mut report = ImportReport {
        total,
        added: 0,
        updated: 0,
        skipped: 0,
        failed: 0,
        unmatched: Vec::new(),
        achievements_unlocked: 0,
    };
    let mut local = load_local_titles(&db_arc)?;
    emit_progress(&app, 0, total, "");

    for (i, raw) in rows.iter().enumerate() {
        let mut row = raw.clone();
        emit_progress(&app, i, total, &row.title);

        if let Err(reason) = sanitize_row(&mut row) {
            report.failed += 1;
            report.unmatched.push(ImportUnmatched {
                title: raw.title.clone(),
                year: raw.year,
                media_type: raw.media_type.clone(),
                reason,
            });
            continue;
        }

        // 1) Local match first — no network for rows already in the library.
        let matched = find_local(&local, &row);

        // 2) Network matching only for unmatched rows.
        let mut candidate: Option<TitleCandidate> = None;
        if matched.is_none() {
            match resolve_remote(&row, &locale, &api_key).await {
                RemoteResult::Found(c) => candidate = Some(*c),
                RemoteResult::NotFound(reason) => {
                    report.unmatched.push(unmatched_of(&row, reason));
                    continue;
                }
                RemoteResult::Error(reason) => {
                    report.failed += 1;
                    report
                        .unmatched
                        .push(unmatched_of(&row, format!("Search error: {}", reason)));
                    continue;
                }
            }
        }

        // 3) Write under a single lock/transaction for this row.
        match apply_row(&db_arc, &mut local, &row, matched, candidate) {
            RowOutcome::Added => report.added += 1,
            RowOutcome::Updated => report.updated += 1,
            RowOutcome::Skipped => report.skipped += 1,
            RowOutcome::Failed(reason) => {
                report.failed += 1;
                report.unmatched.push(unmatched_of(&row, reason));
            }
        }
    }

    emit_progress(&app, total, total, "");

    // Achievements are checked once, after all rows have been written.
    let unlocked = {
        let conn = db_arc
            .conn
            .lock()
            .map_err(|e| format!("Database lock error: {}", e))?;
        match check_achievements_internal(&conn) {
            Ok(v) => v.len(),
            Err(e) => {
                let _ = e;
                0
            }
        }
    };
    report.achievements_unlocked = unlocked;
    Ok(report)
}

// ============================================================
// Tests
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn row<'a>(preview: &'a ImportPreview, idx: usize) -> &'a ImportRow {
        &preview.rows[idx]
    }

    // ---------- Letterboxd ----------

    #[test]
    fn letterboxd_watched_watchlist_diary() {
        let watched = "Date,Name,Year,Letterboxd URI\n2024-03-01,The Matrix,1999,https://boxd.it/1\n2024-03-02,\"Good, Bad & Ugly\",1966,https://boxd.it/2\n";
        let p = build_preview("watched.csv", watched).unwrap();
        assert_eq!(p.source, "letterboxd");
        assert_eq!(p.format, "Letterboxd watched CSV");
        assert_eq!(p.total, 2);
        assert_eq!(p.counts.movie, 2);
        assert_eq!(p.counts.completed, 2);
        assert_eq!(row(&p, 0).title, "The Matrix");
        assert_eq!(row(&p, 0).year, Some(1999));
        assert_eq!(row(&p, 0).status.as_deref(), Some("completed"));
        assert_eq!(
            row(&p, 0).watched_at.as_deref(),
            Some("2024-03-01 12:00:00")
        );
        assert_eq!(row(&p, 0).external_id.as_deref(), Some("https://boxd.it/1"));
        assert_eq!(row(&p, 1).title, "Good, Bad & Ugly");

        let watchlist =
            "Date,Name,Year,Letterboxd URI\n2024-03-05,Arrival,2016,https://boxd.it/3\n";
        let p = build_preview("watchlist.csv", watchlist).unwrap();
        assert_eq!(p.format, "Letterboxd watchlist CSV");
        assert_eq!(row(&p, 0).status.as_deref(), Some("planned"));
        assert_eq!(row(&p, 0).watched_at, None);
        assert_eq!(p.counts.planned, 1);

        let diary = "Date,Name,Year,Letterboxd URI,Rating,Rewatch,Tags,Watched Date\n2024-04-10,Dune,2021,https://boxd.it/4,4.5,Yes,\"sci-fi, epic\",2024-04-09\n2024-04-11,Heat,1995,https://boxd.it/5,,No,,\n";
        let p = build_preview("diary.csv", diary).unwrap();
        assert_eq!(p.format, "Letterboxd diary CSV");
        assert_eq!(row(&p, 0).rating, Some(9.0));
        assert_eq!(row(&p, 0).rewatch, true);
        assert_eq!(
            row(&p, 0).watched_at.as_deref(),
            Some("2024-04-09 12:00:00")
        );
        assert_eq!(row(&p, 0).notes.as_deref(), Some("Tags: sci-fi, epic"));
        assert_eq!(row(&p, 1).rating, None);
        assert_eq!(
            row(&p, 1).watched_at.as_deref(),
            Some("2024-04-11 12:00:00")
        );
        assert_eq!(p.counts.completed, 2);

        // Ratings can also be inferred from the header when the filename is unhelpful.
        let ratings =
            "Date,Name,Year,Letterboxd URI,Rating\n2024-01-01,Alien,1979,https://boxd.it/6,2.5\n";
        let p = build_preview("export.csv", ratings).unwrap();
        assert_eq!(p.format, "Letterboxd ratings CSV");
        assert_eq!(row(&p, 0).rating, Some(5.0));
    }

    #[test]
    fn letterboxd_reviews_use_review_as_notes() {
        let csv = "Date,Name,Year,Letterboxd URI,Rating,Rewatch,Review,Tags,Watched Date\n2024-05-01,Whiplash,2014,https://boxd.it/9,5,No,\"Loved it, again\",,2024-04-30\n";
        let p = build_preview("reviews.csv", csv).unwrap();
        assert_eq!(p.format, "Letterboxd reviews CSV");
        assert_eq!(row(&p, 0).notes.as_deref(), Some("Loved it, again"));
        assert_eq!(row(&p, 0).rating, Some(10.0));
        assert_eq!(row(&p, 0).status.as_deref(), Some("completed"));
    }

    #[test]
    fn letterboxd_current_reviews_csv_without_titles_is_explained_not_misparsed() {
        // Current Letterboxd exports: reviews.csv = Letterboxd URI,Review only.
        let csv = "Letterboxd URI,Review\nhttps://boxd.it/abc,\"A great film, go watch it\"\n";
        let p = build_preview("reviews.csv", csv).unwrap();
        assert_eq!(p.source, "letterboxd");
        assert_eq!(p.format, "Letterboxd reviews CSV");
        assert_eq!(p.total, 0);
        assert!(p.rows.is_empty());
        assert!(p.warnings.iter().any(|w| w.contains("without film titles")));
    }

    // ---------- IMDb ----------

    #[test]
    fn imdb_ratings_maps_types_and_skips_episodes() {
        let csv = "Const,Your Rating,Date Rated,Title,Original Title,URL,Title Type,IMDb Rating,Runtime (mins),Year,Genres,Num Votes,Release Date,Directors\n\
tt0133093,10,2024-01-02,The Matrix,The Matrix,https://www.imdb.com/title/tt0133093/,movie,8.7,136,1999,Sci-Fi,2000000,1999-03-31,The Wachowskis\n\
tt0944947,9,2024-01-03,Game of Thrones,Game of Thrones,https://www.imdb.com/title/tt0944947/,tvSeries,9.2,57,2011–2019,Drama,2000000,2011-04-17,David Benioff\n\
tt1234567,8,2024-01-04,\"Pilot, Part 1\",,https://www.imdb.com/title/tt1234567/,tvEpisode,8.1,57,2011,Drama,1000,2011-04-17,\n\
tt0111161,10,2024-01-05,The Shawshank Redemption,The Shawshank Redemption,https://www.imdb.com/title/tt0111161/,movie,9.3,142,1994,Drama,2900000,1994-09-23,Frank Darabont\n";
        let p = build_preview("ratings.csv", csv).unwrap();
        assert_eq!(p.source, "imdb");
        assert_eq!(p.format, "IMDb ratings CSV");
        assert_eq!(p.total, 3);
        assert_eq!(p.counts.movie, 2);
        assert_eq!(p.counts.tv, 1);
        assert_eq!(p.counts.completed, 3);
        assert_eq!(row(&p, 0).title, "The Matrix");
        assert_eq!(row(&p, 0).rating, Some(10.0));
        assert_eq!(row(&p, 0).external_id.as_deref(), Some("tt0133093"));
        assert_eq!(
            row(&p, 0).watched_at.as_deref(),
            Some("2024-01-02 12:00:00")
        );
        assert_eq!(row(&p, 1).media_type, "tv");
        assert_eq!(row(&p, 1).year, Some(2011));
        assert_eq!(row(&p, 1).rating, Some(9.0));
        assert_eq!(row(&p, 2).title, "The Shawshank Redemption");
        assert!(p.warnings.iter().any(|w| w.contains("episode")));
        // row_index keeps the original source row (episode skipped in between).
        assert_eq!(row(&p, 2).row_index, 4);
    }

    #[test]
    fn imdb_watchlist_is_planned_without_rating() {
        let csv = "Const,Title,Year,Title Type,IMDb Rating,Runtime (mins),Genres,Num Votes,Release Date,Directors\n\
tt1375666,Inception,2010,movie,8.8,148,Sci-Fi,2500000,2010-07-16,Christopher Nolan\n\
tt0306414,The Wire,2002,tvSeries,9.3,59,Crime,400000,2002-06-02,\n";
        let p = build_preview("watchlist.csv", csv).unwrap();
        assert_eq!(p.format, "IMDb watchlist CSV");
        assert_eq!(p.total, 2);
        assert_eq!(p.counts.planned, 2);
        assert_eq!(row(&p, 0).status.as_deref(), Some("planned"));
        assert_eq!(row(&p, 0).rating, None);
        assert_eq!(row(&p, 1).media_type, "tv");
        assert_eq!(row(&p, 1).year, Some(2002));
    }

    // ---------- Kinopoisk ----------

    #[test]
    fn kinopoisk_semicolon_bom() {
        let csv = "\u{feff}KP_ID;Type;Name_Ru;Year_Start;Year_End;Name_Eng;Date_Watched;My_Rating\n\
301;movie;Матрица;1999;1999;The Matrix;2024-02-01;9\n\
464963;series;Игра престолов;2011;2019;Game of Thrones;;\n\
326;movie;Побег из Шоушенка;1994;1994;The Shawshank Redemption;15.03.2024;10\n";
        let p = build_preview("kinopoisk.csv", csv).unwrap();
        assert_eq!(p.source, "kinopoisk");
        assert_eq!(p.format, "Kinopoisk CSV");
        assert_eq!(p.total, 3);
        assert_eq!(p.counts.movie, 2);
        assert_eq!(p.counts.tv, 1);
        assert_eq!(p.counts.completed, 2);
        assert_eq!(p.counts.planned, 1);
        assert_eq!(row(&p, 0).title, "Матрица");
        assert_eq!(row(&p, 0).original_title.as_deref(), Some("The Matrix"));
        assert_eq!(row(&p, 0).year, Some(1999));
        assert_eq!(row(&p, 0).rating, Some(9.0));
        assert_eq!(row(&p, 0).status.as_deref(), Some("completed"));
        assert_eq!(
            row(&p, 0).watched_at.as_deref(),
            Some("2024-02-01 12:00:00")
        );
        assert_eq!(row(&p, 0).external_id.as_deref(), Some("301"));
        assert_eq!(row(&p, 1).media_type, "tv");
        assert_eq!(row(&p, 1).status.as_deref(), Some("planned"));
        assert_eq!(row(&p, 1).rating, None);
        assert_eq!(
            row(&p, 2).watched_at.as_deref(),
            Some("2024-03-15 12:00:00")
        );
        assert_eq!(row(&p, 2).external_id.as_deref(), Some("326"));
    }

    #[test]
    fn kinopoisk_header_aliases_without_kp_id() {
        let csv = "Name_Ru;Name_Eng;Year_Start;My_Rating;Type;Date_Watched\n\
Брат;Brother;1997;8;movie;2024-01-10\n";
        let p = build_preview("my-list.csv", csv).unwrap();
        assert_eq!(p.source, "kinopoisk");
        assert_eq!(row(&p, 0).title, "Брат");
        assert_eq!(row(&p, 0).original_title.as_deref(), Some("Brother"));
        assert_eq!(row(&p, 0).rating, Some(8.0));
        assert_eq!(row(&p, 0).status.as_deref(), Some("completed"));
    }

    // ---------- MyAnimeList / Shikimori XML ----------

    const MAL_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<myanimelist>
  <myinfo><user_name>someone</user_name><user_export_type>1</user_export_type></myinfo>
  <anime>
    <series_animedb_id>21</series_animedb_id>
    <series_title>One Piece</series_title>
    <series_type>TV</series_type>
    <series_episodes>0</series_episodes>
    <my_watched_episodes>1080</my_watched_episodes>
    <my_start_date>2015-01-01</my_start_date>
    <my_finish_date>0000-00-00</my_finish_date>
    <my_score>9</my_score>
    <my_status>Watching</my_status>
    <my_rewatching>0</my_rewatching>
    <my_last_updated>1700000000</my_last_updated>
    <my_tags>adventure, pirates</my_tags>
    <my_comments>Still going &amp; loving it</my_comments>
  </anime>
  <anime>
    <series_animedb_id>5114</series_animedb_id>
    <series_title>Fullmetal Alchemist: Brotherhood</series_title>
    <my_watched_episodes>64</my_watched_episodes>
    <my_start_date>2020-02-01</my_start_date>
    <my_finish_date>2020-02-20</my_finish_date>
    <my_score>10</my_score>
    <my_status>Completed</my_status>
    <my_rewatching>1</my_rewatching>
    <my_tags></my_tags>
    <my_comments></my_comments>
  </anime>
  <anime>
    <series_animedb_id>1</series_animedb_id>
    <series_title>Cowboy Bebop</series_title>
    <my_watched_episodes>0</my_watched_episodes>
    <my_score>0</my_score>
    <my_status>On-Hold</my_status>
  </anime>
  <anime>
    <series_animedb_id>2</series_animedb_id>
    <series_title>Bleach</series_title>
    <my_watched_episodes>0</my_watched_episodes>
    <my_score>0</my_score>
    <my_status>Dropped</my_status>
  </anime>
  <anime>
    <series_animedb_id>3</series_animedb_id>
    <series_title>Steins;Gate</series_title>
    <my_watched_episodes>0</my_watched_episodes>
    <my_score>0</my_score>
    <my_status>Plan to Watch</my_status>
  </anime>
  <manga>
    <manga_mangadb_id>13</manga_mangadb_id>
    <manga_title>One Piece</manga_title>
    <my_status>Reading</my_status>
  </manga>
</myanimelist>"#;

    #[test]
    fn mal_xml_parses_anime_and_skips_manga() {
        let p = build_preview("animelist.xml", MAL_XML).unwrap();
        assert_eq!(p.source, "myanimelist");
        assert_eq!(p.format, "MyAnimeList / Shikimori XML");
        assert_eq!(p.total, 5);
        assert_eq!(p.counts.anime, 5);
        assert_eq!(p.counts.watching, 1);
        assert_eq!(p.counts.completed, 1);
        assert_eq!(p.counts.on_hold, 1);
        assert_eq!(p.counts.dropped, 1);
        assert_eq!(p.counts.planned, 1);
        assert!(p.warnings.iter().any(|w| w.contains("1 manga")));

        let first = row(&p, 0);
        assert_eq!(first.title, "One Piece");
        assert_eq!(first.media_type, "anime");
        assert_eq!(first.mal_id, Some(21));
        assert_eq!(first.episodes_watched, Some(1080));
        assert_eq!(first.rating, Some(9.0));
        assert_eq!(first.status.as_deref(), Some("watching"));
        assert_eq!(first.watched_at.as_deref(), Some("2015-01-01 12:00:00"));
        assert_eq!(first.rewatch, false);
        assert_eq!(
            first.notes.as_deref(),
            Some("Still going & loving it\nTags: adventure, pirates")
        );

        let second = row(&p, 1);
        assert_eq!(second.status.as_deref(), Some("completed"));
        assert_eq!(second.rewatch, true);
        assert_eq!(second.watched_at.as_deref(), Some("2020-02-20 12:00:00"));
        assert_eq!(second.rating, Some(10.0));

        let hold = row(&p, 2);
        assert_eq!(hold.status.as_deref(), Some("on_hold"));
        assert_eq!(hold.rating, None);
        assert_eq!(hold.watched_at, None);
        assert_eq!(row(&p, 3).status.as_deref(), Some("dropped"));
        assert_eq!(row(&p, 4).status.as_deref(), Some("planned"));
    }

    #[test]
    fn mal_xml_with_only_manga_yields_zero_rows_and_warning() {
        let xml = "<myanimelist><manga><manga_title>Berserk</manga_title><my_status>Reading</my_status></manga></myanimelist>";
        let p = build_preview("manga.xml", xml).unwrap();
        assert_eq!(p.total, 0);
        assert!(p.warnings.iter().any(|w| w.contains("manga")));
    }

    // ---------- Trakt JSON ----------

    #[test]
    fn trakt_watched_and_watchlist_json() {
        let watched = r#"[
          {"plays": 2, "last_watched_at": "2024-03-01T20:15:00.000Z", "movie": {"title": "Dune: Part Two", "year": 2024, "ids": {"trakt": 1, "slug": "dune-part-two-2024", "imdb": "tt15239678", "tmdb": 693134}}},
          {"plays": 1, "last_watched_at": "2024-02-01T10:00:00Z", "show": {"title": "Severance", "year": 2022, "ids": {"trakt": 2, "slug": "severance", "imdb": "tt11280740", "tmdb": 95396}}}
        ]"#;
        let p = build_preview("watched-movies.json", watched).unwrap();
        assert_eq!(p.source, "trakt");
        assert_eq!(p.format, "Trakt JSON export");
        assert_eq!(p.total, 2);
        assert_eq!(p.counts.completed, 2);
        assert_eq!(p.counts.movie, 1);
        assert_eq!(p.counts.tv, 1);
        let m = row(&p, 0);
        assert_eq!(m.title, "Dune: Part Two");
        assert_eq!(m.media_type, "movie");
        assert_eq!(m.year, Some(2024));
        assert_eq!(m.tmdb_id, Some(693134));
        assert_eq!(m.external_id.as_deref(), Some("tt15239678"));
        assert_eq!(m.status.as_deref(), Some("completed"));
        assert_eq!(m.rewatch, true);
        assert_eq!(m.watched_at.as_deref(), Some("2024-03-01 20:15:00"));
        assert_eq!(m.episodes_watched, None);
        assert_eq!(row(&p, 1).media_type, "tv");
        assert_eq!(row(&p, 1).title, "Severance");
        assert_eq!(row(&p, 1).rewatch, false);

        let watchlist = r#"[{"rank": 1, "listed_at": "2024-05-01T12:00:00.000Z", "type": "movie", "movie": {"title": "Arrival", "year": 2016, "ids": {"tmdb": 329865}}}]"#;
        let p = build_preview("watchlist-movies.json", watchlist).unwrap();
        assert_eq!(row(&p, 0).status.as_deref(), Some("planned"));
        assert_eq!(row(&p, 0).watched_at, None);
        assert_eq!(p.counts.planned, 1);

        let ratings = r#"[{"rated_at": "2024-06-01T12:00:00.000Z", "rating": 8, "type": "movie", "movie": {"title": "Heat", "year": 1995, "ids": {"tmdb": 949}}}]"#;
        let p = build_preview("ratings-movies.json", ratings).unwrap();
        assert_eq!(p.counts.completed, 1);
        assert_eq!(row(&p, 0).status.as_deref(), Some("completed"));
        assert_eq!(row(&p, 0).rating, Some(8.0));
        assert_eq!(
            row(&p, 0).watched_at.as_deref(),
            Some("2024-06-01 12:00:00")
        );
    }

    #[test]
    fn trakt_episode_rows_are_skipped_with_warning() {
        let json = r#"[
          {"id": 1, "watched_at": "2024-01-01T10:00:00Z", "action": "watch", "type": "episode", "episode": {"season": 1, "number": 1, "title": "Pilot"}, "show": {"title": "Lost", "year": 2004, "ids": {"tmdb": 4607}}},
          {"id": 2, "watched_at": "2024-01-02T10:00:00Z", "action": "watch", "type": "movie", "movie": {"title": "Lost in Translation", "year": 2003, "ids": {"tmdb": 153}}}
        ]"#;
        let p = build_preview("watched-history.json", json).unwrap();
        assert_eq!(p.total, 1);
        assert_eq!(row(&p, 0).title, "Lost in Translation");
        assert_eq!(row(&p, 0).status.as_deref(), Some("completed"));
        assert!(p.warnings.iter().any(|w| w.contains("episode")));
    }

    #[test]
    fn trakt_third_party_csv_is_detected() {
        // With a Trakt ID column → recognized as a Trakt CSV.
        let csv = "Trakt ID,Type,Title,Year,Status,Rating,Watched At,Notes\n\
123,movie,Interstellar,2014,completed,9,2024-04-01,Great\n\
456,show,Dark,2017,watching,,,\n\
789,movie,Watchlist Movie,2020,watchlist,,,\n";
        let p = build_preview("trakt-export.csv", csv).unwrap();
        assert_eq!(p.source, "trakt");
        assert_eq!(p.format, "Trakt CSV");
        assert_eq!(p.total, 3);
        assert_eq!(row(&p, 0).external_id.as_deref(), Some("trakt:123"));
        assert_eq!(row(&p, 0).media_type, "movie");
        assert_eq!(row(&p, 0).rating, Some(9.0));
        assert_eq!(row(&p, 0).status.as_deref(), Some("completed"));
        assert_eq!(
            row(&p, 0).watched_at.as_deref(),
            Some("2024-04-01 12:00:00")
        );
        assert_eq!(row(&p, 0).notes.as_deref(), Some("Great"));
        assert_eq!(row(&p, 1).media_type, "tv");
        assert_eq!(row(&p, 1).status.as_deref(), Some("watching"));
        assert_eq!(row(&p, 2).status.as_deref(), Some("planned"));

        // The same columns without any Trakt-specific header are still accepted,
        // through the generic CSV fallback (same parsed values).
        let csv_plain = "Type,Title,Year,Status,Rating,Watched At,Notes\n\
movie,Interstellar,2014,completed,9,2024-04-01,Great\n\
show,Dark,2017,watching,,,\n\
movie,Watchlist Movie,2020,watchlist,,,\n";
        let p = build_preview("generic-tracker.csv", csv_plain).unwrap();
        assert_eq!(p.source, "generic");
        assert_eq!(p.total, 3);
        assert_eq!(row(&p, 0).rating, Some(9.0));
        assert_eq!(row(&p, 0).status.as_deref(), Some("completed"));
        assert_eq!(row(&p, 1).media_type, "tv");
        assert_eq!(row(&p, 2).status.as_deref(), Some("planned"));
    }

    // ---------- AniList JSON ----------

    #[test]
    fn anilist_json_export_detection_and_rating_heuristics() {
        let json = r#"{
          "data": {
            "MediaListCollection": {
              "lists": [
                {
                  "name": "Completed",
                  "status": "COMPLETED",
                  "entries": [
                    {
                      "id": 1, "status": "COMPLETED", "score": 85, "progress": 64, "repeat": 0,
                      "notes": "Amazing",
                      "startedAt": {"year": 2024, "month": 1, "day": 2},
                      "completedAt": {"year": 2024, "month": 1, "day": 20},
                      "media": {"id": 5114, "idMal": 5114, "title": {"romaji": "Hagane no Renkinjutsushi", "english": "Fullmetal Alchemist: Brotherhood", "native": "鋼の錬金術師", "userPreferred": "Fullmetal Alchemist: Brotherhood"}, "format": "TV", "episodes": 64, "seasonYear": 2009, "startDate": {"year": 2009, "month": 4, "day": 5}}
                    },
                    {
                      "id": 2, "status": "COMPLETED", "score": 70, "progress": 26, "repeat": 1,
                      "media": {"id": 30, "idMal": 30, "title": {"romaji": "Shin Seiki Evangelion", "english": "Neon Genesis Evangelion", "native": "新世紀エヴァンゲリオン", "userPreferred": "Neon Genesis Evangelion"}, "format": "TV", "episodes": 26, "seasonYear": 1995}
                    }
                  ]
                },
                {
                  "name": "Watching",
                  "entries": [
                    {"id": 3, "status": "CURRENT", "score": 0, "progress": 12, "repeat": 0, "media": {"id": 21, "idMal": 21, "title": {"romaji": "One Piece", "english": null, "native": "ワンピース", "userPreferred": "One Piece"}, "format": "TV", "episodes": null, "seasonYear": 1999}}
                  ]
                },
                {
                  "name": "Planning",
                  "entries": [
                    {"id": 4, "status": "PLANNING", "score": 0, "progress": 0, "repeat": 0, "media": {"id": 100, "idMal": null, "title": {"romaji": "Bocchi the Rock!", "english": "Bocchi the Rock!", "native": null, "userPreferred": "Bocchi the Rock!"}, "format": "TV", "episodes": 12, "seasonYear": 2022}}
                  ]
                },
                {
                  "name": "Paused",
                  "entries": [
                    {"id": 5, "status": "PAUSED", "score": 60, "progress": 3, "repeat": 0, "media": {"id": 200, "idMal": 200, "title": {"romaji": "Test Show", "english": null, "native": null, "userPreferred": "Test Show"}, "format": "TV", "episodes": 12, "seasonYear": 2020}}
                  ]
                },
                {
                  "name": "Dropped",
                  "entries": [
                    {"id": 6, "status": "DROPPED", "score": 40, "progress": 1, "repeat": 0, "media": {"id": 300, "idMal": 300, "title": {"romaji": "Bad Show", "english": null, "native": null, "userPreferred": "Bad Show"}, "format": "TV", "episodes": 12, "seasonYear": 2021}}
                  ]
                }
              ]
            }
          }
        }"#;
        let p = build_preview("anilist-export.json", json).unwrap();
        assert_eq!(p.source, "anilist");
        assert_eq!(p.format, "AniList JSON export");
        assert_eq!(p.total, 6);
        assert_eq!(p.counts.anime, 6);
        assert_eq!(p.counts.completed, 2);
        assert_eq!(p.counts.watching, 1);
        assert_eq!(p.counts.planned, 1);
        assert_eq!(p.counts.on_hold, 1);
        assert_eq!(p.counts.dropped, 1);

        // 85 on a 0–100 scale → 8.5; 70 → 7.0. No scoreFormat present.
        let first = row(&p, 0);
        assert_eq!(first.title, "Fullmetal Alchemist: Brotherhood");
        assert_eq!(
            first.original_title.as_deref(),
            Some("Hagane no Renkinjutsushi")
        );
        assert_eq!(first.rating, Some(8.5));
        assert_eq!(first.status.as_deref(), Some("completed"));
        assert_eq!(first.mal_id, Some(5114));
        assert_eq!(first.year, Some(2009));
        assert_eq!(first.episodes_watched, Some(64));
        assert_eq!(first.notes.as_deref(), Some("Amazing"));
        assert_eq!(first.watched_at.as_deref(), Some("2024-01-20 12:00:00"));
        assert_eq!(first.external_id.as_deref(), Some("anilist:5114"));
        assert_eq!(row(&p, 1).rating, Some(7.0));
        assert_eq!(row(&p, 1).rewatch, true);

        let watching = row(&p, 2);
        assert_eq!(watching.status.as_deref(), Some("watching"));
        assert_eq!(watching.rating, None); // score 0 = unrated
        assert_eq!(watching.episodes_watched, Some(12));
        assert_eq!(watching.original_title, None); // romaji == title, native is not used as "original"
        let planned = row(&p, 3);
        assert_eq!(planned.status.as_deref(), Some("planned"));
        assert_eq!(planned.mal_id, None);
        assert_eq!(planned.year, Some(2022));
        assert_eq!(row(&p, 4).status.as_deref(), Some("on_hold"));
        assert_eq!(row(&p, 4).rating, Some(6.0));
        assert_eq!(row(&p, 5).status.as_deref(), Some("dropped"));
        assert_eq!(row(&p, 5).rating, Some(4.0));
    }

    #[test]
    fn anilist_raw_lists_and_small_scale_scores() {
        let json = r#"{
          "lists": [
            {"name": "Completed", "status": "COMPLETED", "entries": [
              {"status": "COMPLETED", "score": 5, "progress": 12, "media": {"id": 1, "idMal": 1, "title": {"romaji": "A", "userPreferred": "A"}, "format": "TV", "episodes": 12, "seasonYear": 2020}},
              {"status": "COMPLETED", "score": 4, "progress": 12, "media": {"id": 2, "idMal": 2, "title": {"romaji": "B", "userPreferred": "B"}, "format": "TV", "episodes": 12, "seasonYear": 2021}}
            ]},
            {"name": "Custom", "entries": [
              {"status": "PAUSED", "score": 3, "progress": 2, "media": {"id": 3, "idMal": 3, "title": {"romaji": "C", "userPreferred": "C"}, "format": "TV", "episodes": 12, "seasonYear": 2022}}
            ]}
          ]
        }"#;
        let p = build_preview("anilist.json", json).unwrap();
        assert_eq!(p.source, "anilist");
        assert_eq!(p.total, 3);
        // Whole file ≤ 5, integer only → treated as a 5-star scale (×2).
        assert_eq!(row(&p, 0).rating, Some(10.0));
        assert_eq!(row(&p, 1).rating, Some(8.0));
        assert_eq!(row(&p, 2).rating, Some(6.0));
        assert_eq!(row(&p, 2).status.as_deref(), Some("on_hold"));
    }

    #[test]
    fn anilist_top_level_array_of_lists_is_accepted() {
        let json = r#"[
          {"name": "Watching", "status": "CURRENT", "entries": [
            {"status": "CURRENT", "score": 0, "progress": 5, "media": {"id": 1, "idMal": 10, "title": {"romaji": "Show A", "userPreferred": "Show A"}, "format": "TV", "episodes": 12, "seasonYear": 2024}}
          ]},
          {"name": "Completed", "entries": [
            {"status": "COMPLETED", "score": 0, "progress": 12, "media": {"id": 2, "idMal": 11, "title": {"romaji": "Show B", "userPreferred": "Show B"}, "format": "TV", "episodes": 12, "seasonYear": 2023}}
          ]}
        ]"#;
        let p = build_preview("anilist-export.json", json).unwrap();
        assert_eq!(p.source, "anilist");
        assert_eq!(p.total, 2);
        assert_eq!(row(&p, 0).status.as_deref(), Some("watching"));
        assert_eq!(row(&p, 0).episodes_watched, Some(5));
        assert_eq!(row(&p, 1).status.as_deref(), Some("completed"));
        assert_eq!(row(&p, 1).mal_id, Some(11));
    }

    #[test]
    fn anilist_explicit_score_format_is_respected() {
        let json = r#"{
          "scoreFormat": "POINT_10_DECIMAL",
          "data": {"MediaListCollection": {"lists": [
            {"name": "Completed", "entries": [
              {"status": "COMPLETED", "score": 8.5, "progress": 10, "media": {"id": 1, "idMal": 1, "title": {"romaji": "A", "userPreferred": "A"}, "format": "TV", "episodes": 10, "seasonYear": 2020}},
              {"status": "COMPLETED", "score": 4.0, "progress": 10, "media": {"id": 2, "idMal": 2, "title": {"romaji": "B", "userPreferred": "B"}, "format": "TV", "episodes": 10, "seasonYear": 2021}}
            ]}
          ]}}
        }"#;
        let p = build_preview("anilist.json", json).unwrap();
        assert_eq!(row(&p, 0).rating, Some(8.5));
        assert_eq!(row(&p, 1).rating, Some(4.0));
    }

    // ---------- Generic CSV ----------

    #[test]
    fn generic_csv_russian_headers_and_aliases() {
        let csv = "Название;Год;Тип;Статус;Оценка;Дата просмотра;Заметки;Пересмотр;tmdb_id;mal_id\n\
Начало;2010;фильм;Просмотрено;8,5;15.03.2024;\"Отличный фильм; пересматриваю\";да;27205;\n\
Атака титанов;2013;аниме;Смотрю;9;;;нет;;16498\n\
Твин Пикс;1990;сериал;В планах;;;Хочу посмотреть;нет;1396;;\n\
Матрица;1999;movie;completed;7;2023-12-31;;no;603;\n";
        let p = build_preview("my-list.csv", csv).unwrap();
        assert_eq!(p.source, "generic");
        assert_eq!(p.format, "Generic CSV");
        assert_eq!(p.total, 4);
        assert_eq!(p.counts.movie, 2);
        assert_eq!(p.counts.anime, 1);
        assert_eq!(p.counts.tv, 1);
        assert_eq!(p.counts.completed, 2);
        assert_eq!(p.counts.watching, 1);
        assert_eq!(p.counts.planned, 1);

        let a = row(&p, 0);
        assert_eq!(a.title, "Начало");
        assert_eq!(a.year, Some(2010));
        assert_eq!(a.media_type, "movie");
        assert_eq!(a.status.as_deref(), Some("completed"));
        assert_eq!(a.rating, Some(8.5));
        assert_eq!(a.watched_at.as_deref(), Some("2024-03-15 12:00:00"));
        assert_eq!(a.notes.as_deref(), Some("Отличный фильм; пересматриваю"));
        assert_eq!(a.rewatch, true);
        assert_eq!(a.tmdb_id, Some(27205));
        assert_eq!(a.mal_id, None);

        let b = row(&p, 1);
        assert_eq!(b.media_type, "anime");
        assert_eq!(b.mal_id, Some(16498));
        assert_eq!(b.status.as_deref(), Some("watching"));
        assert_eq!(b.rating, Some(9.0));

        let c = row(&p, 2);
        assert_eq!(c.media_type, "tv");
        assert_eq!(c.status.as_deref(), Some("planned"));
        assert_eq!(c.notes.as_deref(), Some("Хочу посмотреть"));
        assert_eq!(c.tmdb_id, Some(1396));
        assert_eq!(c.rewatch, false);
    }

    #[test]
    fn generic_five_star_header_is_doubled() {
        let csv = "Title,Year,Type,Status,Rating (5),Watched Date\n\
Arrival,2016,movie,completed,4.5,2024-01-01\n\
Moon,2009,movie,completed,3,2024-01-02\n";
        let p = build_preview("five-star.csv", csv).unwrap();
        assert_eq!(p.source, "generic");
        assert_eq!(row(&p, 0).rating, Some(9.0));
        assert_eq!(row(&p, 1).rating, Some(6.0));
    }

    #[test]
    fn generic_tsv_and_english_headers() {
        let tsv = "Title\tOriginal Title\tYear\tMedia Type\tStatus\tMy Rating\tWatched At\tNotes\tRewatch\tTMDB ID\n\
Spirited Away\tSen to Chihiro no Kamikakushi\t2001\tanime\tCompleted\t10\t2024-02-02 18:30:00\tA classic\tyes\t129\n";
        let p = build_preview("list.tsv", tsv).unwrap();
        assert_eq!(p.source, "generic");
        assert_eq!(p.format, "Generic TSV");
        let r = row(&p, 0);
        assert_eq!(r.title, "Spirited Away");
        assert_eq!(
            r.original_title.as_deref(),
            Some("Sen to Chihiro no Kamikakushi")
        );
        assert_eq!(r.year, Some(2001));
        assert_eq!(r.media_type, "anime");
        assert_eq!(r.rating, Some(10.0));
        assert_eq!(r.watched_at.as_deref(), Some("2024-02-02 18:30:00"));
        assert_eq!(r.notes.as_deref(), Some("A classic"));
        assert_eq!(r.rewatch, true);
        assert_eq!(r.tmdb_id, Some(129));
    }

    #[test]
    fn unknown_files_produce_helpful_errors() {
        let err = build_preview("mystery.csv", "foo,bar,baz\n1,2,3\n").unwrap_err();
        assert!(err.contains("Unrecognized CSV/TSV format"), "{}", err);
        assert!(err.contains("foo, bar, baz"), "{}", err);

        let err = build_preview("empty.csv", "   \n").unwrap_err();
        assert!(err.contains("empty"), "{}", err);

        let err = build_preview("mystery.json", r#"{"hello": "world"}"#).unwrap_err();
        assert!(err.contains("Unrecognized JSON export"), "{}", err);

        let err = build_preview("broken.json", "{not json").unwrap_err();
        assert!(err.contains("Invalid JSON"), "{}", err);

        let err = build_preview(
            "weird.xml",
            "<rss><channel><title>x</title></channel></rss>",
        )
        .unwrap_err();
        assert!(err.contains("Unsupported XML"), "{}", err);
    }

    #[test]
    fn malformed_csv_does_not_panic() {
        let csv = "Title,Year,Rating\n\"Unterminated,2000,8\nAnother,2001,7\n";
        let p = build_preview("broken.csv", csv).unwrap();
        // The unterminated quote swallows the rest, but parsing still succeeds.
        assert_eq!(p.source, "generic");
        assert!(p.total >= 1);
    }

    // ---------- Value helpers ----------

    #[test]
    fn dates_normalize_supported_shapes() {
        assert_eq!(
            normalize_datetime("2024-03-01").as_deref(),
            Some("2024-03-01 12:00:00")
        );
        assert_eq!(
            normalize_datetime("2024/03/01").as_deref(),
            Some("2024-03-01 12:00:00")
        );
        assert_eq!(
            normalize_datetime("01.03.2024").as_deref(),
            Some("2024-03-01 12:00:00")
        );
        assert_eq!(
            normalize_datetime("2024-03-01T20:15:30Z").as_deref(),
            Some("2024-03-01 20:15:30")
        );
        assert_eq!(
            normalize_datetime("2024-03-01 20:15:30").as_deref(),
            Some("2024-03-01 20:15:30")
        );
        assert_eq!(
            normalize_datetime("2024-03-01T20:15:30+03:00").as_deref(),
            Some("2024-03-01 17:15:30")
        );
        assert_eq!(
            normalize_datetime("2024-03-01T20:15").as_deref(),
            Some("2024-03-01 20:15:00")
        );
        assert_eq!(normalize_datetime("0000-00-00"), None);
        assert_eq!(normalize_datetime("not a date"), None);
        assert_eq!(normalize_datetime(""), None);
        assert_eq!(
            normalize_datetime("1700000000").as_deref(),
            Some("2023-11-14 22:13:20")
        );
    }

    #[test]
    fn rating_helpers_respect_scale_and_range() {
        assert_eq!(parse_rating("4.5", 2.0), Some(9.0));
        assert_eq!(parse_rating("0.5", 2.0), Some(1.0));
        assert_eq!(parse_rating("5", 2.0), Some(10.0));
        assert_eq!(parse_rating("6", 2.0), None); // would be 12 — out of range
        assert_eq!(parse_rating("8,5", 1.0), Some(8.5));
        assert_eq!(parse_rating("0", 1.0), None);
        assert_eq!(parse_rating("", 1.0), None);
        assert_eq!(parse_rating("11", 1.0), None);
        assert_eq!(parse_rating("8/10", 1.0), Some(8.0));
        assert_eq!(parse_year("2011–2019"), Some(2011));
        assert_eq!(parse_year("TV Series 2020–2022"), Some(2020));
        assert_eq!(parse_year(""), None);
        assert_eq!(parse_int("tt0133093"), Some(133093));
        assert_eq!(parse_int(" 1,234 "), Some(1234));
    }

    #[test]
    fn large_lists_are_capped() {
        let mut csv = String::from("Title,Year,Type\n");
        for i in 0..(MAX_IMPORT_ROWS + 1) {
            csv.push_str(&format!("Film {},{},movie\n", i, 2000 + (i % 20)));
        }
        let err = build_preview("huge.csv", &csv).unwrap_err();
        assert!(err.contains("more than"), "{}", err);
    }

    // ---------- Applying: local match + write path (no network) ----------

    fn fresh_db() -> Arc<Database> {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        crate::db::apply_migrations(&conn).expect("apply migrations");
        Arc::new(Database {
            conn: std::sync::Mutex::new(conn),
        })
    }

    fn blank_row() -> ImportRow {
        ImportRow {
            source: String::new(),
            media_type: String::new(),
            title: String::new(),
            original_title: None,
            year: None,
            status: None,
            rating: None,
            watched_at: None,
            notes: None,
            rewatch: false,
            external_id: None,
            tmdb_id: None,
            mal_id: None,
            episodes_watched: None,
            row_index: 0,
        }
    }

    fn local_id(db: &Arc<Database>, tmdb_id: i64, type_field: &str) -> i64 {
        let conn = db.conn.lock().unwrap();
        conn.query_row(
            "SELECT id FROM titles WHERE tmdb_id = ?1 AND type = ?2",
            params![tmdb_id, type_field],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn local_matching_uses_ids_titles_years_and_original_titles() {
        let db = fresh_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, original_title, year) VALUES (438631, 'movie', 'Дюна', 'Dune', 2021)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, original_title, year) VALUES (1396, 'tv', 'Breaking Bad', NULL, 2008)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, original_title, year) VALUES (21, 'anime', 'Ван-Пис', 'One Piece', 1999)",
                [],
            )
            .unwrap();
        }
        let local = load_local_titles(&db).unwrap();
        let dune = local_id(&db, 438631, "movie");

        // Original title match + year within ±1.
        let r = ImportRow {
            media_type: "movie".into(),
            title: "Dune".into(),
            year: Some(2022),
            ..blank_row()
        };
        assert_eq!(find_local(&local, &r), Some(dune));
        // Localized title match, year within ±1.
        let r = ImportRow {
            media_type: "movie".into(),
            title: "дюна".into(),
            year: Some(2020),
            ..blank_row()
        };
        assert_eq!(find_local(&local, &r), Some(dune));
        // Year too far away → no match.
        let r = ImportRow {
            media_type: "movie".into(),
            title: "Dune".into(),
            year: Some(2024),
            ..blank_row()
        };
        assert_eq!(find_local(&local, &r), None);
        // Wrong media type → no match.
        let r = ImportRow {
            media_type: "tv".into(),
            title: "Breaking Bad".into(),
            year: Some(2008),
            ..blank_row()
        };
        assert_eq!(find_local(&local, &r), Some(local_id(&db, 1396, "tv")));
        let r = ImportRow {
            media_type: "movie".into(),
            title: "Breaking Bad".into(),
            year: Some(2008),
            ..blank_row()
        };
        assert_eq!(find_local(&local, &r), None);
        // Stable external ids win even when the title differs (localized DB name).
        let r = ImportRow {
            media_type: "movie".into(),
            title: "Some other localized name".into(),
            year: None,
            tmdb_id: Some(438631),
            ..blank_row()
        };
        assert_eq!(find_local(&local, &r), Some(dune));
        // Anime rows are matched by MAL id stored in titles.tmdb_id.
        let r = ImportRow {
            media_type: "anime".into(),
            title: "One Piece".into(),
            mal_id: Some(21),
            ..blank_row()
        };
        assert_eq!(find_local(&local, &r), Some(local_id(&db, 21, "anime")));
        // No year on the imported row → title match is accepted.
        let r = ImportRow {
            media_type: "movie".into(),
            title: "Dune".into(),
            ..blank_row()
        };
        assert_eq!(find_local(&local, &r), Some(dune));
    }

    #[test]
    fn apply_local_completed_is_idempotent_and_awards_xp_once() {
        let db = fresh_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, year, runtime) VALUES (550, 'movie', 'Fight Club', 1999, 139)",
                [],
            )
            .unwrap();
        }
        let mut local = load_local_titles(&db).unwrap();
        let mut r = ImportRow {
            source: "letterboxd".into(),
            media_type: "movie".into(),
            title: "Fight Club".into(),
            year: Some(1999),
            status: Some("completed".into()),
            rating: Some(9.0),
            watched_at: Some("2024-01-02 12:00:00".into()),
            notes: Some("great".into()),
            ..blank_row()
        };
        sanitize_row(&mut r).unwrap();
        let matched = find_local(&local, &r);
        assert!(matched.is_some());

        let outcome = apply_row(&db, &mut local, &r, matched, None);
        assert!(matches!(outcome, RowOutcome::Added), "expected Added");

        {
            let conn = db.conn.lock().unwrap();
            let (status, rating, watched): (String, Option<f64>, i64) = conn
                .query_row(
                    "SELECT status, rating, anime_episodes_watched FROM user_titles",
                    [],
                    |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
                )
                .unwrap();
            assert_eq!(status, "completed");
            assert_eq!(rating, Some(9.0));
            assert_eq!(watched, 0);
            let entries: Vec<(String, f64, String, i64)> = conn
                .prepare(
                    "SELECT watched_at, rating, notes, is_rewatch FROM watch_entries ORDER BY id",
                )
                .unwrap()
                .query_map([], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].0, "2024-01-02 12:00:00");
            assert_eq!(entries[0].1, 9.0);
            assert_eq!(entries[0].2, "great");
            assert_eq!(entries[0].3, 0);
            let (xp, minutes): (i64, i64) = conn
                .query_row(
                    "SELECT xp, total_watch_minutes FROM user_profile WHERE id = 1",
                    [],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )
                .unwrap();
            assert_eq!((xp, minutes), (15, 139));
            let completed_keys: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM xp_events WHERE event_key LIKE 'title_completed:%'",
                    [],
                    |x| x.get(0),
                )
                .unwrap();
            assert_eq!(completed_keys, 1);
            // started_at/completed_at/added_at use the imported watch date.
            let (started, completed, added): (String, String, String) = conn
                .query_row(
                    "SELECT started_at, completed_at, added_at FROM user_titles",
                    [],
                    |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
                )
                .unwrap();
            assert_eq!(started, "2024-01-02 12:00:00");
            assert_eq!(completed, "2024-01-02 12:00:00");
            assert_eq!(added, "2024-01-02 12:00:00");
        }

        // Re-import: skipped, nothing duplicated, no extra XP/minutes.
        let outcome = apply_row(&db, &mut local, &r, matched, None);
        assert!(matches!(outcome, RowOutcome::Skipped), "expected Skipped");
        let conn = db.conn.lock().unwrap();
        let n = |sql: &str| -> i64 { conn.query_row(sql, [], |x| x.get(0)).unwrap() };
        assert_eq!(n("SELECT COUNT(*) FROM user_titles"), 1);
        assert_eq!(n("SELECT COUNT(*) FROM watch_entries"), 1);
        assert_eq!(n("SELECT COUNT(*) FROM titles"), 1);
        assert_eq!(n("SELECT xp FROM user_profile WHERE id = 1"), 15);
        assert_eq!(
            n("SELECT total_watch_minutes FROM user_profile WHERE id = 1"),
            139
        );
    }

    #[test]
    fn apply_never_downgrades_completed_and_preserves_rating_and_notes() {
        let db = fresh_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, year) VALUES (100, 'movie', 'Existing', 2000)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO user_titles (title_id, status, rating, notes) SELECT id, 'completed', 7.0, 'my note' FROM titles WHERE tmdb_id = 100",
                [],
            )
            .unwrap();
        }
        let mut local = load_local_titles(&db).unwrap();
        let planned = ImportRow {
            media_type: "movie".into(),
            title: "Existing".into(),
            year: Some(2000),
            status: Some("planned".into()),
            tmdb_id: Some(100),
            ..blank_row()
        };
        // Watchlist import must not downgrade a completed title.
        let matched = find_local(&local, &planned).unwrap();
        let out = apply_row(&db, &mut local, &planned, Some(matched), None);
        assert!(
            matches!(out, RowOutcome::Skipped),
            "planned on completed must skip"
        );
        {
            let conn = db.conn.lock().unwrap();
            let status: String = conn
                .query_row("SELECT status FROM user_titles", [], |x| x.get(0))
                .unwrap();
            assert_eq!(status, "completed");
            let entries: i64 = conn
                .query_row("SELECT COUNT(*) FROM watch_entries", [], |x| x.get(0))
                .unwrap();
            assert_eq!(entries, 0);
            let xp: i64 = conn
                .query_row("SELECT xp FROM user_profile WHERE id = 1", [], |x| x.get(0))
                .unwrap();
            assert_eq!(xp, 0);
        }

        // Completed row with a different rating/notes → status stays completed,
        // existing rating/notes are preserved, the missing base diary entry is added.
        let completed = ImportRow {
            media_type: "movie".into(),
            title: "Existing".into(),
            year: Some(2000),
            status: Some("completed".into()),
            rating: Some(10.0),
            notes: Some("other".into()),
            watched_at: Some("2024-02-02 12:00:00".into()),
            tmdb_id: Some(100),
            ..blank_row()
        };
        let out = apply_row(&db, &mut local, &completed, Some(matched), None);
        assert!(matches!(out, RowOutcome::Updated), "expected Updated");
        {
            let conn = db.conn.lock().unwrap();
            let (status, rating, notes): (String, f64, String) = conn
                .query_row("SELECT status, rating, notes FROM user_titles", [], |x| {
                    Ok((x.get(0)?, x.get(1)?, x.get(2)?))
                })
                .unwrap();
            assert_eq!(status, "completed");
            assert_eq!(rating, 7.0);
            assert_eq!(notes, "my note");
            let (n, watched_at): (i64, String) = conn
                .query_row(
                    "SELECT COUNT(*), MIN(watched_at) FROM watch_entries WHERE is_rewatch = 0",
                    [],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )
                .unwrap();
            assert_eq!(n, 1);
            assert_eq!(watched_at, "2024-02-02 12:00:00");
        }
        // Same row again → skipped (watch entry already exists).
        let out = apply_row(&db, &mut local, &completed, Some(matched), None);
        assert!(
            matches!(out, RowOutcome::Skipped),
            "expected Skipped on re-import"
        );
    }

    #[test]
    fn apply_watching_then_completed_awards_completion_xp_and_watch_entry() {
        let db = fresh_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, year, runtime) VALUES (603, 'movie', 'The Matrix', 1999, 136)",
                [],
            )
            .unwrap();
        }
        let mut local = load_local_titles(&db).unwrap();
        let watching = ImportRow {
            media_type: "movie".into(),
            title: "The Matrix".into(),
            year: Some(1999),
            status: Some("watching".into()),
            ..blank_row()
        };
        let matched = find_local(&local, &watching);
        let out = apply_row(&db, &mut local, &watching, matched, None);
        assert!(matches!(out, RowOutcome::Added));
        {
            let conn = db.conn.lock().unwrap();
            let xp: i64 = conn
                .query_row("SELECT xp FROM user_profile WHERE id = 1", [], |x| x.get(0))
                .unwrap();
            assert_eq!(xp, 5); // title_added: watching
            let entries: i64 = conn
                .query_row("SELECT COUNT(*) FROM watch_entries", [], |x| x.get(0))
                .unwrap();
            assert_eq!(entries, 0);
        }

        // planned on a watching title → no status change, skipped
        let planned = ImportRow {
            media_type: "movie".into(),
            title: "The Matrix".into(),
            year: Some(1999),
            status: Some("planned".into()),
            ..blank_row()
        };
        let out = apply_row(&db, &mut local, &planned, matched, None);
        assert!(matches!(out, RowOutcome::Skipped));
        {
            let conn = db.conn.lock().unwrap();
            let status: String = conn
                .query_row("SELECT status FROM user_titles", [], |x| x.get(0))
                .unwrap();
            assert_eq!(status, "watching");
        }

        // watching → completed: 15 more XP, 136 watch minutes, one base diary entry
        let completed = ImportRow {
            media_type: "movie".into(),
            title: "The Matrix".into(),
            year: Some(1999),
            status: Some("completed".into()),
            watched_at: Some("2024-03-03 12:00:00".into()),
            ..blank_row()
        };
        let out = apply_row(&db, &mut local, &completed, matched, None);
        assert!(matches!(out, RowOutcome::Updated));
        let conn = db.conn.lock().unwrap();
        let (status, xp, minutes): (String, i64, i64) = conn
            .query_row(
                "SELECT ut.status, (SELECT xp FROM user_profile WHERE id = 1), (SELECT total_watch_minutes FROM user_profile WHERE id = 1) FROM user_titles ut",
                [],
                |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
            )
            .unwrap();
        assert_eq!(status, "completed");
        assert_eq!(xp, 20);
        assert_eq!(minutes, 136);
        let watched_at: String = conn
            .query_row(
                "SELECT watched_at FROM watch_entries WHERE is_rewatch = 0",
                [],
                |x| x.get(0),
            )
            .unwrap();
        assert_eq!(watched_at, "2024-03-03 12:00:00");
    }

    #[test]
    fn apply_anime_progress_uses_per_episode_keys_and_minutes_once() {
        let db = fresh_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, original_title, year, episodes_total) VALUES (21, 'anime', 'One Piece', 'One Piece', 1999, 10)",
                [],
            )
            .unwrap();
        }
        let mut local = load_local_titles(&db).unwrap();
        let watching = ImportRow {
            source: "myanimelist".into(),
            media_type: "anime".into(),
            title: "One Piece".into(),
            mal_id: Some(21),
            status: Some("watching".into()),
            episodes_watched: Some(3),
            ..blank_row()
        };
        let mut r = watching.clone();
        sanitize_row(&mut r).unwrap();
        let matched = find_local(&local, &r);
        assert!(matched.is_some());
        let out = apply_row(&db, &mut local, &r, matched, None);
        assert!(matches!(out, RowOutcome::Added));
        {
            let conn = db.conn.lock().unwrap();
            let xp: i64 = conn
                .query_row("SELECT xp FROM user_profile WHERE id = 1", [], |x| x.get(0))
                .unwrap();
            let minutes: i64 = conn
                .query_row(
                    "SELECT total_watch_minutes FROM user_profile WHERE id = 1",
                    [],
                    |x| x.get(0),
                )
                .unwrap();
            assert_eq!(xp, 5 + 3 * 2);
            assert_eq!(minutes, 3 * 24);
            let ep_keys: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM xp_events WHERE event_key LIKE 'anime_episode:21:%'",
                    [],
                    |x| x.get(0),
                )
                .unwrap();
            assert_eq!(ep_keys, 3);
            let watched: i64 = conn
                .query_row("SELECT anime_episodes_watched FROM user_titles", [], |x| {
                    x.get(0)
                })
                .unwrap();
            assert_eq!(watched, 3);
        }

        // Later import reports 10 watched + completed: episodes 4..10 once,
        // completion XP once, total minutes == 10 * 24 (no double counting).
        let completed = ImportRow {
            media_type: "anime".into(),
            title: "One Piece".into(),
            mal_id: Some(21),
            status: Some("completed".into()),
            episodes_watched: Some(10),
            watched_at: Some("2024-05-05 12:00:00".into()),
            ..blank_row()
        };
        let mut r2 = completed.clone();
        sanitize_row(&mut r2).unwrap();
        let out = apply_row(&db, &mut local, &r2, matched, None);
        assert!(matches!(out, RowOutcome::Updated));
        {
            let conn = db.conn.lock().unwrap();
            let xp: i64 = conn
                .query_row("SELECT xp FROM user_profile WHERE id = 1", [], |x| x.get(0))
                .unwrap();
            let minutes: i64 = conn
                .query_row(
                    "SELECT total_watch_minutes FROM user_profile WHERE id = 1",
                    [],
                    |x| x.get(0),
                )
                .unwrap();
            assert_eq!(xp, 5 + 10 * 2 + 25);
            assert_eq!(minutes, 10 * 24);
            let watched: i64 = conn
                .query_row("SELECT anime_episodes_watched FROM user_titles", [], |x| {
                    x.get(0)
                })
                .unwrap();
            assert_eq!(watched, 10);
            let completed_keys: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM xp_events WHERE event_key LIKE 'title_completed:%'",
                    [],
                    |x| x.get(0),
                )
                .unwrap();
            assert_eq!(completed_keys, 1);
            let entry_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM watch_entries WHERE is_rewatch = 0",
                    [],
                    |x| x.get(0),
                )
                .unwrap();
            assert_eq!(entry_count, 1);
        }

        // Re-import → skipped, XP/minutes unchanged.
        let out = apply_row(&db, &mut local, &r2, matched, None);
        assert!(matches!(out, RowOutcome::Skipped));
        let conn = db.conn.lock().unwrap();
        let xp: i64 = conn
            .query_row("SELECT xp FROM user_profile WHERE id = 1", [], |x| x.get(0))
            .unwrap();
        let minutes: i64 = conn
            .query_row(
                "SELECT total_watch_minutes FROM user_profile WHERE id = 1",
                [],
                |x| x.get(0),
            )
            .unwrap();
        // 5 (added: watching) + 10 × 2 (episodes) + 25 (completion) = 50.
        assert_eq!((xp, minutes), (50, 240));
    }

    #[test]
    fn apply_rewatch_inserts_one_entry_per_date_and_is_idempotent() {
        let db = fresh_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, year) VALUES (77, 'movie', 'Rewatch Me', 2010)",
                [],
            )
            .unwrap();
        }
        let mut local = load_local_titles(&db).unwrap();
        let mut r = ImportRow {
            media_type: "movie".into(),
            title: "Rewatch Me".into(),
            year: Some(2010),
            status: Some("completed".into()),
            watched_at: Some("2024-06-01 12:00:00".into()),
            rewatch: true,
            ..blank_row()
        };
        sanitize_row(&mut r).unwrap();
        let matched = find_local(&local, &r);
        let out = apply_row(&db, &mut local, &r, matched, None);
        assert!(matches!(out, RowOutcome::Added));
        {
            let conn = db.conn.lock().unwrap();
            let (base, rewatch): (i64, i64) = conn
                .query_row(
                    "SELECT SUM(is_rewatch = 0), SUM(is_rewatch = 1) FROM watch_entries",
                    [],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )
                .unwrap();
            assert_eq!((base, rewatch), (1, 1));
        }
        let out = apply_row(&db, &mut local, &r, matched, None);
        assert!(matches!(out, RowOutcome::Skipped));
        let conn = db.conn.lock().unwrap();
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM watch_entries", [], |x| x.get(0))
            .unwrap();
        assert_eq!(total, 2);
    }

    #[test]
    fn apply_sanitizes_rows_and_planned_gets_title_added_xp() {
        // Missing title → error reason, no panic.
        let mut bad = ImportRow {
            media_type: "movie".into(),
            title: "   ".into(),
            ..blank_row()
        };
        assert!(sanitize_row(&mut bad).is_err());
        // Unknown media type → error.
        let mut unknown = ImportRow {
            media_type: "book".into(),
            title: "Dune".into(),
            ..blank_row()
        };
        assert!(sanitize_row(&mut unknown).is_err());
        // Out-of-range rating is dropped; missing status defaults by date/rating.
        let mut r = ImportRow {
            media_type: "movie".into(),
            title: "  Some   Film ".into(),
            rating: Some(42.0),
            ..blank_row()
        };
        sanitize_row(&mut r).unwrap();
        assert_eq!(r.title, "Some Film");
        assert_eq!(r.rating, None);
        assert_eq!(r.status.as_deref(), Some("planned"));

        let db = fresh_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, year) VALUES (999, 'movie', 'Some Film', 2020)",
                [],
            )
            .unwrap();
        }
        // Simulate a planned row with no external id but an exact local title match.
        let mut planned = ImportRow {
            media_type: "movie".into(),
            title: "Some Film".into(),
            year: Some(2020),
            ..blank_row()
        };
        sanitize_row(&mut planned).unwrap();
        let mut local = load_local_titles(&db).unwrap();
        let matched = find_local(&local, &planned);
        assert!(matched.is_some());
        let out = apply_row(&db, &mut local, &planned, matched, None);
        assert!(matches!(out, RowOutcome::Added));
        let conn = db.conn.lock().unwrap();
        let xp: i64 = conn
            .query_row("SELECT xp FROM user_profile WHERE id = 1", [], |x| x.get(0))
            .unwrap();
        assert_eq!(xp, 1);
        let entries: i64 = conn
            .query_row("SELECT COUNT(*) FROM watch_entries", [], |x| x.get(0))
            .unwrap();
        assert_eq!(entries, 0);
    }

    #[test]
    fn apply_on_a_title_that_exists_without_user_title_adds_it() {
        let db = fresh_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, year) VALUES (888, 'movie', 'Orphan Title', 2015)",
                [],
            )
            .unwrap();
        }
        let mut local = load_local_titles(&db).unwrap();
        let mut r = ImportRow {
            media_type: "movie".into(),
            title: "Orphan Title".into(),
            year: Some(2015),
            status: Some("completed".into()),
            ..blank_row()
        };
        sanitize_row(&mut r).unwrap();
        let matched = find_local(&local, &r);
        let out = apply_row(&db, &mut local, &r, matched, None);
        assert!(matches!(out, RowOutcome::Added));
        let conn = db.conn.lock().unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM user_titles", [], |x| x.get(0))
            .unwrap();
        assert_eq!(n, 1);
        let titles: i64 = conn
            .query_row("SELECT COUNT(*) FROM titles", [], |x| x.get(0))
            .unwrap();
        assert_eq!(titles, 1);
    }

    // ---------- Network smoke tests (opt-in: `cargo test -- --ignored`) ----------
    // They need internet access and the bundled TMDB API key, so they are
    // ignored by default and never run in the regular test suite.

    #[tokio::test]
    #[ignore = "network: requires TMDB API key and internet"]
    async fn network_resolve_tmdb_smoke() {
        let row = ImportRow {
            media_type: "movie".into(),
            title: "Fight Club".into(),
            year: Some(1999),
            status: Some("completed".into()),
            ..blank_row()
        };
        match resolve_tmdb(&row, "en", &None).await {
            RemoteResult::Found(c) => {
                assert_eq!(c.tmdb_id, 550);
                assert_eq!(c.type_field, "movie");
                assert!(!c.title.is_empty());
                assert!(c.year.is_none() || (c.year.unwrap() - 1999).abs() <= 1);
            }
            RemoteResult::NotFound(e) | RemoteResult::Error(e) => {
                panic!("TMDB lookup failed: {}", e)
            }
        }
    }

    #[tokio::test]
    #[ignore = "network: requires Shikimori/AniList and internet"]
    async fn network_resolve_anime_by_title_smoke() {
        let row = ImportRow {
            media_type: "anime".into(),
            title: "Cowboy Bebop".into(),
            year: Some(1998),
            status: Some("completed".into()),
            ..blank_row()
        };
        match resolve_anime(&row, "en").await {
            RemoteResult::Found(c) => {
                assert_eq!(c.tmdb_id, 1);
                assert_eq!(c.type_field, "anime");
                assert!(!c.title.is_empty());
            }
            RemoteResult::NotFound(e) | RemoteResult::Error(e) => {
                panic!("anime search failed: {}", e)
            }
        }
    }

    #[tokio::test]
    #[ignore = "network: requires Shikimori/AniList and internet"]
    async fn network_resolve_anime_by_mal_id_smoke() {
        let row = ImportRow {
            media_type: "anime".into(),
            title: "Cowboy Bebop".into(),
            mal_id: Some(1),
            status: Some("completed".into()),
            ..blank_row()
        };
        match resolve_anime(&row, "en").await {
            RemoteResult::Found(c) => {
                assert_eq!(c.tmdb_id, 1);
                assert_eq!(c.type_field, "anime");
                assert!(!c.title.is_empty());
            }
            RemoteResult::NotFound(e) | RemoteResult::Error(e) => {
                panic!("anime lookup failed: {}", e)
            }
        }
    }
}
