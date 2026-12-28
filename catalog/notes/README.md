# Release notes

One plain-text file per runtime build, written by the owner. The app shows a build's notes before its Update, as text only. They are signed into the catalog with everything else.

## File names

`<name>-<version>.txt`, with the runtime's name and full version as the catalog spells them, the same as its release tag. Examples: `php-8.5.13-ck1.txt`, `nginx-1.30.8-ck2.txt`, `mysql-8.4.13.1-ck1.txt`, and a dated build: `php-8.5.13-20261228-01.txt`.

The app's own release has one too: `ck-dev-<X.Y.Z>.txt`, with the app version as three plain numbers (for release `v0.3.0`, `ck-dev-0.3.0.txt`). It is **required**: the app shows it before its Update, and `payload build --app` refuses to build the app entry without it. A name that starts with `ck-dev-` is always read as an app notes file, so `ck-dev-0.3.txt` or `ck-dev-v0.3.0.txt` fails the check.

This folder holds only notes files and this `README.md`. `ck-release notes check` refuses anything else (another extension, a folder, a link), so a misnamed file fails the check instead of leaving a build without its notes.

## Rules

- UTF-8 text that ends in exactly one line feed. That last line feed is not part of the note.
- The note: 1 to 500 characters and at most 2048 bytes, at most 8 lines, LF line endings only.
- No control characters other than the line feed (a tab is refused too), no bidirectional embedding, override or isolate characters, and no blank line at the start or the end.

The app applies the same rules to the signed `notes` field (`ck_core::catalog::schema::check_notes`).

## How they are used

- `ck-release notes check [<dir>]` checks every file here (the default folder is this one).
- `ck-release payload build --notes catalog/notes …` gives each runtime it measures the note from its file (with `--base`, only the new ones; carried entries keep their signed notes). Files for runtimes that are not in the payload are ignored. A bad file refuses the build.
- With `--app <dir>`, the app entry takes the note from `ck-dev-<X.Y.Z>.txt`; a missing or bad file refuses the build. Later catalogs carry the entry and its note as signed.
- Commit the file with the pin or version bump of the build it describes. To fix a typo after publishing, edit the file and run `./release.sh re-sign` (or a job with `--full`); other jobs keep the signed note.
