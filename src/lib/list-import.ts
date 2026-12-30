// Types shared between the list-import UI and the Rust commands in
// src-tauri/src/list_import.rs. Field names mirror the serde (snake_case) output.

export interface ImportRow {
  source: string;
  media_type: string;
  title: string;
  original_title: string | null;
  year: number | null;
  status: string | null;
  rating: number | null;
  watched_at: string | null;
  notes: string | null;
  rewatch: boolean;
  external_id: string | null;
  tmdb_id: number | null;
  mal_id: number | null;
  episodes_watched: number | null;
  row_index: number;
}

export interface ImportCounts {
  movie: number;
  tv: number;
  anime: number;
  watching: number;
  completed: number;
  planned: number;
  on_hold: number;
  dropped: number;
  unspecified: number;
}

export interface ImportPreview {
  source: string;
  format: string;
  total: number;
  counts: ImportCounts;
  rows: ImportRow[];
  warnings: string[];
}

export interface ImportUnmatched {
  title: string;
  year: number | null;
  media_type: string;
  reason: string;
}

/**
 * `unmatched` lists every row that was not imported (not found + errors);
 * `failed` is the subset of `unmatched` that failed because of a network/db
 * error. Imported rows = added + updated + skipped.
 */
export interface ImportReport {
  total: number;
  added: number;
  updated: number;
  skipped: number;
  failed: number;
  unmatched: ImportUnmatched[];
  achievements_unlocked: number;
}

export interface ImportProgress {
  done: number;
  total: number;
  current: string;
}

export type ImportSource = 'letterboxd' | 'imdb' | 'trakt' | 'kinopoisk' | 'anilist' | 'myanimelist' | 'generic';
