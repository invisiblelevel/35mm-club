# Privacy Policy — 35mm Club

_Last updated: 30 December 2026_

35mm Club is a local-first app. It has no accounts, no advertising, no analytics,
no telemetry and no cloud backend. The developer does not collect, receive or
sell any personal data.

## What is stored on your device

Your library, ratings, notes, diary, rewatches, achievements, XP, settings and
sync device keys are stored locally on your device:

- **Windows:** `%APPDATA%\com.invisiblelevel.thirtyfivemmclub\35mm_club.db`
- **macOS:** `~/Library/Application Support/com.invisiblelevel.thirtyfivemmclub/35mm_club.db`
- **Linux:** `~/.local/share/com.invisiblelevel.thirtyfivemmclub/35mm_club.db`
  (or `$XDG_DATA_HOME/com.invisiblelevel.thirtyfivemmclub/35mm_club.db`)
- **Android:** the app's private internal storage.

Deleting the app or clearing its data removes this information. Backups
exported from **Settings → Backup** are plain JSON files that you choose where
to save; they are your responsibility.

## Network requests

The app only contacts the following services to provide its features:

- **TMDB** (themoviedb.org) — movie and TV metadata, posters and search.
- **Shikimori**, **AniList** and **Bangumi** — anime metadata and search.
- **Iconify** (api.iconify.design) — achievement icon artwork.

As with any internet request, these providers can see your IP address and the
queries or item IDs you request. Their own privacy policies apply. Requests are
sent only when you search, add or refresh a title or open a screen that needs
that data; the app does not send your library, ratings, notes or profile to
these services.

## Wi-Fi sync

Sync works directly between your own devices on the same local network, with no
relay or cloud service. Devices identify each other with Ed25519 keys and you
confirm a new device the first time it connects. Sync traffic is **not end-to-end
encrypted**, so use it only on trusted local networks (for example your home
Wi-Fi) and never on public or shared networks.

## Backups

Backup files contain your full library and progress and are not encrypted.
Store them somewhere private. Restoring a backup replaces the data currently in
the app.

## Changes

Any change to this policy will be published in this file in the
[35mm-club repository](https://github.com/invisiblelevel/35mm-club).

## Contact

Questions about privacy? Open an issue at
<https://github.com/invisiblelevel/35mm-club/issues> or contact
[@invisiblelevel](https://github.com/invisiblelevel).
