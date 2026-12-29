# PHP patches

`build/php/php.sh` applies `patches/<line>/*.patch` to the php.net source
of that line in name order, with `patch -p1 -N -t -F 0` (no fuzz). Three
kinds of patch live here, in this order:

- **`0000-security.patch`**: the security backports of an end-of-life line
  (D49). It is written only by `refresh-pins.sh php-patches`, which also
  pins its source and its SHA256 in `catalog/sources.lock.json`. Never edit
  it by hand: the build refuses a patch whose SHA256 is not the pin's. Its
  name sorts first, so it applies before any other patch.
- **`0001-<id>.patch`**: one security fix that neither php.net nor Remi's
  branch carries, from AlmaLinux's PHP package (D49 amendment), such as
  `0001-cve-2026-129474.patch`. It is written only by
  `refresh-pins.sh php-backport`, which pins it as
  `php-backport <php version>+<id>` with the file's own SHA256. The build
  refuses a `0001-*.patch` without its pin, a pin without its file, and
  other bytes.
- **Build fixes** (D14): small patches a line needs to build. Name them from
  `0100-` on, such as `0100-<what>.patch`, so they sort after both.

The build refuses a `.patch` with any other name, and a patch with a git
rename, copy, mode, symlink or binary header, which its file list would miss.

Other files (`waived.txt`, this README) are not patches and are not applied.
The build checks the security patch and the backports against their pins
(`lib/patches.sh`, which the refresh shares) before it applies anything.

## Lines and their source

| Line | php.net release                           | Security backports                          | Branch                                      | AlmaLinux backports (`php-backport`), planned                                       |
| ---- | ----------------------------------------- | ------------------------------------------- | ------------------------------------------- | ----------------------------------------------------------------------------------- |
| 8.0  | 8.0.30 (php.net support ended 2023-11-26) | Remi Collet's `php-src-security`            | `PHP-8.0-security-backports`                | CVE-2026-129474, from `a9` at `1fc7afc4e43f00c43d2a96f1f940c6e499bb9826`            |
| 8.1  | 8.1.34 (ended 2025-12-31)                 | the same                                    | `PHP-8.1-security-backports`                | CVE-2026-129474, from `a9-stream-8.1` at `f8f81740e506ff7e6d7c7a394428d4a941084572` |
| 8.2  | 8.2.37 (security support ends 2026-12-31) | none yet: no branch, so no patch and no pin | `PHP-8.2-security-backports` once it exists | CVE-2026-129474, from `a9-stream-8.2` at `d4e64fef0394f21df2f92af4aea9b4873acb24a0` |
| 8.3  | 8.3.38                                    | none: php.net still supports it             |                                             | CVE-2026-129474, from `a9-stream-8.3` at `1384e009d7ca81da31e70707903b506ace48f698` |
| 8.4  | 8.4.29                                    | the same                                    |                                             | CVE-2026-129474, from `a9-stream-8.4` at `ba744c7d3989a5b15589d4ec421d113d507d8ee8` |
| 8.5  | the newest php.net release                | the same                                    |                                             | none: 8.5.13 has the fix                                                            |

The AlmaLinux column is what the owner pins after the review of round 35's
addendum A; the lock is the record of what is pinned.

The source is `https://github.com/remicollet/php-src-security` (on
`github.com`; no other host, no key). Each branch is the official branch
plus security backports only. Its `NEWS` lists each backport under
"Backported from <version>". The branch names above were read from the
repository's heads on 2026-12-28. The tooling expects
`PHP-<line>-security-backports` for every line.

## Refreshing a line's security patch

Run this on the owner's machine, never in CI, after the line's `php` pin is
in the lock:

```bash
cargo build -p ck-release --locked
CK_RELEASE_BIN="$PWD/target/debug/ck-release" \
  bash build/php/refresh-pins.sh php-patches <line> --commit <head commit> \
  --ids <file or URL> [--ids <file or URL> ...]
```

- `--commit` is the branch head you reviewed. The script refuses it when it
  is no longer the head, and when the downloaded archive was not made from
  it (`git get-tar-commit-id`).
- `--none` replaces `--commit` for a line with no branch (8.2 today). The id
  check still runs, against the php.net tarball's own `NEWS`. No patch file
  and no pin are written, and an old `0000-security.patch` is removed. The
  script reads the branch heads first and refuses `--none` while the branch
  exists.
- **When Remi adds a branch for a line** (such as
  `PHP-8.2-security-backports`), first set `"branch":
"PHP-8.2-security-backports"` for the line in `catalog/php-lines.json`,
  then run the refresh with `--commit` and the reviewed head. A `php-patches`
  pin is refused for a line whose manifest names no branch.
- `--ids` names the cross-checks. Each one is a file, or an HTTPS URL on an
  approved host, and every CVE and GHSA id in it is read. Each must name at
  least one id, and the report prints each source's count. Use one or more
  of:
  - AlmaLinux's `php.spec` changelog from `git.almalinux.org` (`rpms/php`,
    branch `c9` for 8.0; `c9-stream-8.2` and `a9-stream-8.2` for 8.2). These
    are the planner's branch names; the exact raw URL is not checked yet.
  - Ondřej Surý's Debian changelog for the line, saved as a file (its host
    is not approved for downloads).
  - Any advisory list you trust, saved as a file.

What the script does:

1. It takes the php.net tarball the lock pins for the line, checked against
   that pin, and unpacks it.
2. It downloads the branch's commit archive (the pin) and the php-src tag
   `php-<version>` archive (a comparison only, never pinned).
3. It checks that the tarball holds every file of the tag, byte for byte.
   The tarball's other files are makedist's generated files (`configure`,
   the parsers and lexers, the PEAR phar). They are left out of the patch.
4. It writes one unified diff, from the tarball to the branch, for each
   file the branch changes, adds or deletes against the tag. The paths are
   in byte order, with fixed labels and no time stamps, so the same trees
   give the same bytes.
   - A file a text patch cannot carry (a NUL byte, or an empty file added or
     deleted) is left out and listed when it sits under a `tests` folder.
     Anywhere else, the script stops.
   - A change to a link also stops it.
5. It applies the patch to a copy of the tarball exactly as the build does,
   and checks that the result is the branch tree. The only differences
   allowed are the generated files and the listed test files.
6. It reads every CVE and GHSA id in the result's `NEWS`. Each id a `--ids`
   source lists must be there, or in `<line>/waived.txt`.
7. It renames the patch into place, then writes the pin
   `php-patches <version>+<commit>` with the patch's SHA256
   (`--patch-sha256`) through `ck-release lock set`. When that fails, it
   puts the previous patch back (or removes the new one), so the patch and
   the pin never disagree.

The report lists the following. The owner reviews it and the lock diff:

- the pinned commit;
- the patch's files and size;
- the version string the branch sets;
- the `.re`, `.l`, `.y`, `.m4` and `configure.ac` files the build must
  regenerate;
- the test files left out;
- the id comparison.

## A fix no upstream branch carries (`php-backport`)

When php.net fixes a CVE only in a newer line, and Remi's branch for an
end-of-life line does not have it yet, AlmaLinux's PHP package often does,
as one patch per CVE. Run this on the owner's machine, never in CI, after
the line's `php` pin is in the lock:

```bash
cargo build -p ck-release --locked
CK_RELEASE_BIN="$PWD/target/debug/ck-release" \
  bash build/php/refresh-pins.sh php-backport <line> \
  --url https://git.almalinux.org/rpms/php/raw/commit/<reviewed commit>/SOURCES/<file>.patch \
  --id <CVE or GHSA id>
```

- `--url` names one file at one commit of `rpms/php`, never a branch.
- The script downloads the patch and `SPECS/php.spec` at the same commit.
  The spec must list the file as a `Patch<N>:` line and name the id.
- The patch must be a unified diff the build reads. The script applies the
  line's whole stack to the pinned tarball, as the build does:
  `0000-security.patch` when the line has one, the other `0001-*` and the
  build fixes, with this file in its place by name. Any patch that does
  not apply with no fuzz stops it, and nothing is changed.
- It writes `0001-<id>.patch` (the id in lower case) and the pin
  `php-backport <php version>+<id>` with the file's SHA256 and size. When
  the pin cannot be written, the previous file (or none) is put back.
- The report names the commit, the file, its SHA256 and size, the files it
  touches, and whether `0000-security.patch` was in the stack. A line that
  names Remi's branch but has no `php-patches` pin yet is named too: the
  `php-patches` refresh applies the backport again on its new patch.

`refresh-pins.sh php-backport <line> --remove <id>` takes the file and the
pin out together, through `ck-release lock remove`. Run it once php.net or
Remi ships the fix:

- **php.net:** a line's `php` pin cannot move while it has a backport pin
  for the old version (`refresh-pins.sh php` and `ck-release` both refuse
  it). The new release may carry the fix, so check, remove, then refresh.
- **Remi:** `php-patches` warns when a backported id is now in `NEWS`, and
  refuses when a pinned backport no longer applies on the new tree (the
  error names `--remove`).

In `refresh-pins.sh php-patches`, each id a backport pin declares counts as
present in the id check, listed on its own line ("backported"), never
through `waived.txt`. A pin declares one id: when a cross-check also lists
the fix's other id (its GHSA as well as its CVE), waive that one with the
reason "the same fix as <id>, pinned as a php-backport".

The tree check of `php-patches` (the tarball plus the new
`0000-security.patch` equals the branch) runs before any backport is
applied, so the backports never count as differences from Remi's branch.
They are then applied on top of that tree, in the build's order.

## `waived.txt`

```text
# <id> <reason>; '#' starts a comment.
CVE-2026-000000 only 8.5 has the affected code
```

A waiver is the owner's decision. Each one names one CVE or GHSA id and why
the line does not need it. A waived id that later appears in `NEWS` is
reported, so its waiver can go.

## Limits

- A patched line's `php` pin cannot move to another patch release while its
  `php-patches` pin, or a `php-backport` pin, exists: `ck-release` refuses it, since the patch was
  derived from the old tarball. php.net ships no new releases for these
  lines, so this does not happen today.
- GitHub's archive bytes are not promised to stay the same forever. The
  build never downloads the archive; it applies the tracked patch, whose
  SHA256 the pin records. Only a later refresh would notice a change to the
  archive, and the refresh then measures it again.
