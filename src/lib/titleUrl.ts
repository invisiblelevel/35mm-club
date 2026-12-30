/**
 * Route to a title's details page.
 *
 * Anime rows store their MAL id in `tmdb_id`, so they must go to `/anime/[mal_id]`.
 * Sending them to `/title/[tmdb_id]?type=anime` would hit the TMDB movie endpoint.
 */
export function titleUrl(
  type: string | null | undefined,
  id: number | string | null | undefined
): string {
  if (id === null || id === undefined || id === '') return '/search';
  if (type === 'anime') return `/anime/${id}`;
  return `/title/${id}?type=${type ?? 'movie'}`;
}
