# Node runtime build

CK Dev repacks the official Node.js Linux x64 tarball of each major it offers (16, 18, 20, 22, 24, 26); no Node bytes are rebuilt (D26: Linux only). Each major is its own line: `build/node/lines/<major>` holds the release version our build publishes for it, such as `22.24.0-20261230-01` (D43), and its upstream part must be a `<major>.x` version with a pin in `catalog/sources.lock.json`.

`build.sh <major> <absolute empty output directory>` loads the pins, keeps only `node` at the major's exact upstream version (the lock holds one `node` pin per major), checks the pin's URL, file name and licence, and fetches and verifies the tarball's size and SHA-256. It refuses a member outside the one top folder `node-v<version>-linux-x64/`, then `ck_unpack` checks every path and link and lifts that folder's contents out as they are. `audit.sh` checks the tree, `LICENSE` is copied to `licenses/node.txt`, and `ck-release pack` packs the tree as `node-<version>-linux-x86_64.tar.gz` with its descriptor.

`audit.sh <runtime root> <major>` is static (`readelf` and `grep` only; nothing is run). It requires:

- exactly the top-level entries upstream ships: `CHANGELOG.md`, `LICENSE`, `README.md`, `bin`, `include`, `lib` and `share`, and no special files;
- exactly the launcher links `bin/npm` and `bin/npx`, plus `bin/corepack` on 16 to 24 (26 ships none), with upstream's relative targets, each a file inside the tree;
- `bin/node` as the only ELF file: an x86-64 ELF64 executable (PIE on 26) with the standard loader `/lib64/ld-linux-x86-64.so.2` and no RPATH or RUNPATH;
- only glibc, libstdc++ and libgcc libraries: `libc`, `libm`, `libdl`, `libpthread`, `librt`, `libstdc++`, `libgcc_s` and the loader, plus `libatomic.so.1` on 26 alone.

It prints the libraries and the glibc floor (16: 2.17; 18 to 26: 2.28).

**Node 26 needs the host's libatomic:** 26.15.1's `bin/node` also links `libatomic.so.1` (one symbol, `__atomic_compare_exchange@LIBATOMIC_1.0`), GCC's runtime library from Ubuntu's `libatomic1`. The archive does not bundle it; the deb depends on `libatomic1`. Any other major that starts linking it still fails the audit.

## Pin provenance

`build/php/refresh-pins.sh node <version>` records the pin: the tarball's SHA-256 from `SHASUMS256.txt`, whose detached signature `SHASUMS256.txt.sig` is checked with `gpgv` against the Node release keys in `build/php/keys/node.gpg` and `node.fingerprints`. A new upstream patch of a major replaces that major's pin; write its number, then what `ck-release version next node <major>` prints, into `lines/<major>`. A changed package always gets a new version.

## Licence

Upstream ships one `LICENSE`: Node's own MIT licence followed by the licence of every bundled component (npm under Artistic-2.0, V8, ICU, OpenSSL, libuv, undici, corepack and the others). The archive carries it unchanged as `licenses/node.txt`; the catalog licence is the pin's `MIT`.
