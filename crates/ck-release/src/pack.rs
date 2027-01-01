//! Packs a relocated runtime folder into a deterministic `tar.gz` (format in
//! `build/php/README.md`). Only links `ck_core::extract` accepts are kept.
//! Linux and macOS only.

use std::path::Path;

use ck_core::catalog::schema::{Platform, RuntimeName, RuntimeVersion};

#[cfg(not(unix))]
use self::other as imp;
#[cfg(unix)]
use self::unix as imp;
use crate::{Descriptor, Result};

/// The modification time of every entry, in Unix seconds.
pub const PACK_MTIME: u64 = 0;

/// What the archive is.
#[derive(Debug, Clone)]
pub struct PackSpec {
    pub name: RuntimeName,
    pub version: RuntimeVersion,
    pub platform: Platform,
    pub license: String,
}

/// Checks the whole tree first, then writes atomically. `out` must not be inside `root`.
pub fn pack(root: &Path, out: &Path, spec: &PackSpec) -> Result<Descriptor> {
    imp::pack(root, out, spec)
}

#[cfg(unix)]
mod unix {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use ck_core::catalog::schema::{ArchiveFormat, Sha256Digest};
    use ck_core::extract::names::EntryPath;
    use ck_core::extract::{MAX_ENTRIES, MAX_UNPACKED_BYTES};
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use sha2::{Digest, Sha256};
    use tar::{Builder, EntryType, Header};

    use super::{PACK_MTIME, PackSpec};
    use crate::{
        DESCRIPTOR_SCHEMA, Descriptor, Error, Result, asset_file_name, check_archive_format, lock,
    };

    const DIR_MODE: u32 = 0o755;
    const EXECUTABLE_MODE: u32 = 0o755;
    const FILE_MODE: u32 = 0o644;
    const LINK_MODE: u32 = 0o777;
    /// Longer chains are treated as cyclic.
    const LINK_CHAIN_MAX: usize = 10;

    struct Entry {
        name: String,
        path: PathBuf,
        kind: Kind,
    }

    enum Kind {
        Folder,
        File,
        Link { target: String, resolved: String },
    }

    pub(super) fn pack(root: &Path, out: &Path, spec: &PackSpec) -> Result<Descriptor> {
        check_archive_format(spec.platform, ArchiveFormat::TarGz)
            .map_err(|reason| Error::Invalid(format!("pack: {reason}")))?;
        let file = asset_file_name(&spec.name, &spec.version, spec.platform);
        if out.file_name() != Some(file.as_ref()) {
            return Err(Error::Invalid(format!(
                "the archive {} must be named {file}",
                out.display()
            )));
        }
        lock::check_license(&spec.license)
            .map_err(|reason| Error::Invalid(format!("pack: {reason}")))?;
        check_out_is_outside(root, out)?;
        let entries = walk(root)?;

        let temp = temp_path(out, &file);
        let result = write_archive(&entries, &temp).and_then(|(sha256, size)| {
            let descriptor = Descriptor {
                schema: DESCRIPTOR_SCHEMA,
                name: spec.name.clone(),
                version: spec.version.clone(),
                license: spec.license.clone(),
                os: spec.platform.os,
                cpu: spec.platform.arch,
                file,
                sha256,
                size,
                format: ArchiveFormat::TarGz,
            };
            descriptor.validate()?;
            fs::rename(&temp, out).map_err(|e| Error::io("replace", out, e))?;
            Ok(descriptor)
        });
        if result.is_err() {
            // The first error matters more.
            let _ = fs::remove_file(&temp);
        }
        result
    }

    /// Or the archive would pack itself.
    fn check_out_is_outside(root: &Path, out: &Path) -> Result<()> {
        let parent = out
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let root_real = fs::canonicalize(root).map_err(|e| Error::io("resolve", root, e))?;
        let parent_real = fs::canonicalize(parent).map_err(|e| Error::io("resolve", parent, e))?;
        if parent_real.starts_with(&root_real) {
            return Err(Error::Invalid(format!(
                "the archive {} is inside the folder it packs, {}",
                out.display(),
                root.display()
            )));
        }
        Ok(())
    }

    /// Refuses anything `ck_core::extract` would.
    fn walk(root: &Path) -> Result<Vec<Entry>> {
        let metadata = fs::symlink_metadata(root).map_err(|e| Error::io("read", root, e))?;
        if !metadata.is_dir() {
            return Err(refused(root, "is not a folder"));
        }
        let mut entries = Vec::new();
        // The extractor refuses names equal after lowercasing.
        let mut folded: HashMap<String, String> = HashMap::new();
        let mut bytes: u64 = 0;
        let mut pending = vec![(root.to_path_buf(), String::new())];
        while let Some((dir, prefix)) = pending.pop() {
            let listing = fs::read_dir(&dir).map_err(|e| Error::io("list", &dir, e))?;
            for item in listing {
                let item = item.map_err(|e| Error::io("list", &dir, e))?;
                let path = item.path();
                let base = item
                    .file_name()
                    .into_string()
                    .map_err(|_| refused(&path, "has a name that is not UTF-8"))?;
                let name = if prefix.is_empty() {
                    base
                } else {
                    format!("{prefix}/{base}")
                };
                check_name(&name, &path)?;
                if let Some(other) = folded.insert(name.to_lowercase(), name.clone()) {
                    return Err(refused(
                        &path,
                        &format!("differs only in case from {other:?}"),
                    ));
                }
                let metadata =
                    fs::symlink_metadata(&path).map_err(|e| Error::io("read", &path, e))?;
                let kind = metadata.file_type();
                let kind = if kind.is_dir() {
                    pending.push((path.clone(), name.clone()));
                    Kind::Folder
                } else if kind.is_file() {
                    bytes = bytes.saturating_add(metadata.len());
                    Kind::File
                } else if kind.is_symlink() {
                    let raw = fs::read_link(&path).map_err(|e| Error::io("read", &path, e))?;
                    let raw = raw
                        .into_string()
                        .map_err(|_| refused(&path, "has a link target that is not UTF-8"))?;
                    let (target, resolved) =
                        ck_core::extract::link_target(name.as_bytes(), raw.as_bytes()).map_err(
                            |error| {
                                Error::Invalid(format!("cannot pack {}: {error}", path.display()))
                            },
                        )?;
                    Kind::Link { target, resolved }
                } else {
                    return Err(refused(&path, "is not a regular file, a folder or a link"));
                };
                entries.push(Entry { name, path, kind });
                if entries.len() as u64 > MAX_ENTRIES {
                    return Err(refused(
                        root,
                        &format!("holds more than {MAX_ENTRIES} entries"),
                    ));
                }
            }
        }
        if bytes > MAX_UNPACKED_BYTES {
            return Err(refused(
                root,
                &format!("holds more than {MAX_UNPACKED_BYTES} bytes"),
            ));
        }
        if entries.is_empty() {
            return Err(refused(root, "is empty"));
        }
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        check_links(&entries)?;
        Ok(entries)
    }

    /// The extractor's link rules plus termination; soname chains must end inside the tree.
    fn check_links(entries: &[Entry]) -> Result<()> {
        let kind_of = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name == name)
                .map(|entry| &entry.kind)
        };
        for entry in entries {
            let Kind::Link { resolved, .. } = &entry.kind else {
                continue;
            };
            let is_link_on_the_way = |path: &str| {
                path.match_indices('/')
                    .map(|(end, _)| &path[..end])
                    .any(|folder| matches!(kind_of(folder), Some(Kind::Link { .. })))
            };
            if is_link_on_the_way(&entry.name) || is_link_on_the_way(resolved) {
                return Err(refused(
                    &entry.path,
                    "is a link whose path passes through another link",
                ));
            }
            let mut current = resolved.clone();
            for hop in 0..=LINK_CHAIN_MAX {
                match kind_of(&current) {
                    Some(Kind::File | Kind::Folder) => break,
                    Some(Kind::Link { resolved: next, .. }) => {
                        if hop == LINK_CHAIN_MAX {
                            return Err(refused(
                                &entry.path,
                                &format!(
                                    "is a link whose chain is deeper than {LINK_CHAIN_MAX} links"
                                ),
                            ));
                        }
                        current = next.clone();
                    }
                    None => return Err(refused(&entry.path, "is a link to nothing in the tree")),
                }
            }
        }
        Ok(())
    }

    /// The extractor's name rules.
    fn check_name(name: &str, path: &Path) -> Result<()> {
        match EntryPath::parse(name.as_bytes()) {
            Ok(Some(parsed)) if parsed.as_str() == name => Ok(()),
            Ok(_) => Err(refused(path, "has a name ck-core would change")),
            Err(error) => Err(Error::Invalid(format!(
                "cannot pack {}: {error}",
                path.display()
            ))),
        }
    }

    fn refused(path: &Path, why: &str) -> Error {
        Error::Invalid(format!("cannot pack {}: it {why}", path.display()))
    }

    fn temp_path(out: &Path, file: &str) -> PathBuf {
        let mut name = OsString::from(".");
        name.push(file);
        name.push(format!(".{}.tmp", std::process::id()));
        out.with_file_name(name)
    }

    fn write_archive(entries: &[Entry], temp: &Path) -> Result<(Sha256Digest, u64)> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp)
            .map_err(|e| Error::io("create", temp, e))?;
        let mut builder = Builder::new(GzEncoder::new(Hashing::new(file), Compression::best()));
        for entry in entries {
            append(&mut builder, entry)?;
        }
        let hashing = builder
            .into_inner()
            .and_then(GzEncoder::finish)
            .map_err(|e| Error::io("write", temp, e))?;
        let (file, sha256, size) = hashing.finish();
        file.sync_all().map_err(|e| Error::io("flush", temp, e))?;
        Ok((sha256, size))
    }

    /// A fresh GNU header has zeroed names, times and devices.
    fn append<W: Write>(builder: &mut Builder<W>, entry: &Entry) -> Result<()> {
        let mut header = Header::new_gnu();
        header.set_mtime(PACK_MTIME);
        header.set_uid(0);
        header.set_gid(0);
        let result = match &entry.kind {
            Kind::Folder => {
                header.set_entry_type(EntryType::Directory);
                header.set_mode(DIR_MODE);
                header.set_size(0);
                builder.append_data(&mut header, format!("{}/", entry.name), io::empty())
            }
            Kind::File => {
                let (data, executable) = read_file(&entry.path)?;
                header.set_entry_type(EntryType::Regular);
                header.set_mode(if executable {
                    EXECUTABLE_MODE
                } else {
                    FILE_MODE
                });
                header.set_size(data.len() as u64);
                builder.append_data(&mut header, &entry.name, data.as_slice())
            }
            Kind::Link { target, .. } => {
                header.set_entry_type(EntryType::Symlink);
                header.set_mode(LINK_MODE);
                header.set_size(0);
                header
                    .set_link_name_literal(target.as_bytes())
                    .map_err(|e| Error::io("set the link target", &entry.path, e))?;
                builder.append_data(&mut header, &entry.name, io::empty())
            }
        };
        result.map_err(|e| Error::io("pack", &entry.path, e))
    }

    /// Read whole, so header size and data agree if the file changes.
    fn read_file(path: &Path) -> Result<(Vec<u8>, bool)> {
        let file = File::open(path).map_err(|e| Error::io("open", path, e))?;
        let metadata = file.metadata().map_err(|e| Error::io("read", path, e))?;
        if !metadata.is_file() {
            return Err(refused(path, "is no longer a regular file"));
        }
        let mut data = Vec::new();
        file.take(metadata.len().saturating_add(1))
            .read_to_end(&mut data)
            .map_err(|e| Error::io("read", path, e))?;
        if data.len() as u64 != metadata.len() {
            return Err(refused(path, "changed while it was packed"));
        }
        Ok((data, metadata.permissions().mode() & 0o111 != 0))
    }

    struct Hashing<W> {
        inner: W,
        hasher: Sha256,
        bytes: u64,
    }

    impl<W> Hashing<W> {
        fn new(inner: W) -> Self {
            Self {
                inner,
                hasher: Sha256::new(),
                bytes: 0,
            }
        }

        fn finish(self) -> (W, Sha256Digest, u64) {
            let digest = Sha256Digest::from_bytes(self.hasher.finalize().into());
            (self.inner, digest, self.bytes)
        }
    }

    impl<W: Write> Write for Hashing<W> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let written = self.inner.write(buf)?;
            self.hasher.update(&buf[..written]);
            self.bytes += written as u64;
            Ok(written)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }
}

/// No build packs on Windows.
#[cfg(not(unix))]
mod other {
    use std::path::Path;

    use super::PackSpec;
    use crate::{Descriptor, Error, Result};

    pub(super) fn pack(_root: &Path, _out: &Path, _spec: &PackSpec) -> Result<Descriptor> {
        Err(Error::Invalid(
            "packing is supported on Linux and macOS only".to_owned(),
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, File, Permissions};
    use std::io::Read as _;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use ck_core::catalog::schema::{Arch, Os, Sha256Digest};
    use flate2::read::GzDecoder;
    use tar::{Archive, EntryType};

    use super::*;
    use crate::asset_file_name;
    use crate::test_support::TempDir;

    const FILES: [(&str, &[u8], u32); 5] = [
        ("bin/php", b"#!/bin/sh\n", 0o700),
        ("bin-x", b"sorts between bin and bin/php\n", 0o600),
        ("ck-runtime.json", b"{}\n", 0o644),
        ("etc/ssl/cert.pem", b"not a bundle\n", 0o664),
        ("lib/libz.so.1", b"inert\n", 0o755),
    ];

    fn spec() -> PackSpec {
        PackSpec {
            name: RuntimeName::new("php").unwrap(),
            version: RuntimeVersion::new("8.5.12-ck1").unwrap(),
            platform: Platform {
                os: Os::Linux,
                arch: Arch::X86_64,
            },
            license: "PHP-3.01".to_owned(),
        }
    }

    fn file_name() -> String {
        let spec = spec();
        asset_file_name(&spec.name, &spec.version, spec.platform)
    }

    fn fixture(tree: &Path) {
        for (name, contents, mode) in FILES {
            let path = tree.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        }
        fs::create_dir(tree.join("ext")).unwrap();
        fs::set_permissions(tree.join("ext"), Permissions::from_mode(0o700)).unwrap();
    }

    fn pack_into(dir: &Path, tree: &Path) -> (Descriptor, Vec<u8>) {
        fs::create_dir(dir).unwrap();
        let out = dir.join(file_name());
        let descriptor = pack(tree, &out, &spec()).unwrap();
        // The temp file was renamed.
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        (descriptor, fs::read(out).unwrap())
    }

    #[test]
    fn the_same_tree_packs_to_the_same_bytes_with_fixed_metadata() {
        let temp = TempDir::new();
        let tree = temp.0.join("tree");
        fixture(&tree);
        let first = pack_into(&temp.0.join("a"), &tree);

        // Times and owner-only bits must not reach the archive.
        File::options()
            .write(true)
            .open(tree.join("bin/php"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000))
            .unwrap();
        fs::set_permissions(tree.join("bin/php"), Permissions::from_mode(0o750)).unwrap();
        let second = pack_into(&temp.0.join("b"), &tree);
        assert_eq!(first, second);

        let (descriptor, bytes) = first;
        assert_eq!(descriptor.file, file_name());
        assert_eq!(descriptor.sha256, Sha256Digest::of(&bytes));
        assert_eq!(descriptor.size, bytes.len() as u64);

        let mut archive = Archive::new(GzDecoder::new(bytes.as_slice()));
        let mut listed = Vec::new();
        for entry in archive.entries().unwrap().raw(true) {
            let mut entry = entry.unwrap();
            let header = entry.header();
            let name = String::from_utf8(header.path_bytes().into_owned()).unwrap();
            assert_eq!(header.mtime().unwrap(), PACK_MTIME, "{name}");
            assert_eq!(header.uid().unwrap(), 0, "{name}");
            assert_eq!(header.gid().unwrap(), 0, "{name}");
            assert!(
                header.username_bytes().is_none_or(<[u8]>::is_empty),
                "{name}"
            );
            assert!(
                header.groupname_bytes().is_none_or(<[u8]>::is_empty),
                "{name}"
            );
            let kind = header.entry_type();
            let mode = header.mode().unwrap();
            if name == "bin/php" {
                let mut data = Vec::new();
                entry.read_to_end(&mut data).unwrap();
                assert_eq!(data, b"#!/bin/sh\n");
            }
            listed.push((name, kind, mode));
        }
        let expected = [
            ("bin/", EntryType::Directory, 0o755),
            ("bin-x", EntryType::Regular, 0o644),
            ("bin/php", EntryType::Regular, 0o755),
            ("ck-runtime.json", EntryType::Regular, 0o644),
            ("etc/", EntryType::Directory, 0o755),
            ("etc/ssl/", EntryType::Directory, 0o755),
            ("etc/ssl/cert.pem", EntryType::Regular, 0o644),
            ("ext/", EntryType::Directory, 0o755),
            ("lib/", EntryType::Directory, 0o755),
            ("lib/libz.so.1", EntryType::Regular, 0o755),
        ]
        .map(|(name, kind, mode)| (name.to_owned(), kind, mode));
        assert_eq!(listed, expected);
    }

    #[test]
    fn links_and_names_ck_core_refuses_are_refused() {
        let temp = TempDir::new();
        refuses(&temp.0, "link to nothing", |tree| {
            symlink("php-gone", tree.join("bin/php-link")).unwrap();
        });
        refuses(&temp.0, "link out", |tree| {
            symlink("../../etc/passwd", tree.join("bin/php-link")).unwrap();
        });
        // bin/php-link is on the way to bin/outer's target.
        refuses(&temp.0, "link through a link", |tree| {
            symlink("php", tree.join("bin/php-link")).unwrap();
            symlink("php-link/inner", tree.join("bin/outer")).unwrap();
        });
        refuses(&temp.0, "chain to nothing", |tree| {
            symlink("php-gone", tree.join("bin/one")).unwrap();
            symlink("one", tree.join("bin/two")).unwrap();
        });
        refuses(&temp.0, "chain in a circle", |tree| {
            symlink("two", tree.join("bin/one")).unwrap();
            symlink("one", tree.join("bin/two")).unwrap();
        });
        refuses(&temp.0, "link to an absolute path", |tree| {
            symlink("/etc/passwd", tree.join("bin/php-link")).unwrap();
        });
        refuses(&temp.0, "device-name", |tree| {
            fs::write(tree.join("lib/nul.txt"), b"").unwrap();
        });
        refuses(&temp.0, "trailing-dot", |tree| {
            fs::write(tree.join("lib/libz."), b"").unwrap();
        });
        // macOS usually folds case itself.
        #[cfg(target_os = "linux")]
        refuses(&temp.0, "case-twin", |tree| {
            fs::write(tree.join("lib/LIBZ.so.1"), b"").unwrap();
        });

        let tree = temp.0.join("tree");
        fixture(&tree);
        let out = temp.0.join("out");
        fs::create_dir(&out).unwrap();
        assert!(pack(&tree, &out.join("php.tar.gz"), &spec()).is_err());
        assert!(pack(&tree, &tree.join(file_name()), &spec()).is_err());
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        assert!(!tree.join(file_name()).exists());
    }

    /// Must fail and write nothing.
    fn refuses(base: &Path, case: &str, change: impl Fn(&Path)) {
        let dir = base.join(case);
        let tree = dir.join("tree");
        fixture(&tree);
        change(&tree);
        let out = dir.join(file_name());
        let result = pack(&tree, &out, &spec());
        assert!(result.is_err(), "{case}: {result:?}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "{case}");
    }

    #[test]
    fn safe_links_pack_deterministically_with_fixed_targets() {
        let temp = TempDir::new();
        let make = |tree: &Path| {
            fixture(tree);
            fs::create_dir_all(tree.join("lib/private")).unwrap();
            fs::write(tree.join("lib/private/libcrypto.so.3"), b"crypto\n").unwrap();
            symlink("libcrypto.so.3", tree.join("lib/private/libcrypto.so")).unwrap();
            symlink("../lib/libz.so.1", tree.join("ext/up")).unwrap();
            // The MySQL soname chain.
            fs::write(tree.join("lib/private/libaio.so.1.0.2"), b"aio\n").unwrap();
            symlink("libaio.so.1.0.2", tree.join("lib/private/libaio.so.1")).unwrap();
            symlink("libaio.so.1", tree.join("lib/private/libaio.so")).unwrap();
        };
        let tree = temp.0.join("tree");
        make(&tree);
        let first = pack_into(&temp.0.join("a"), &tree);
        let again = pack_into(&temp.0.join("b"), &tree);
        assert_eq!(first.0, again.0);
        assert_eq!(first.1, again.1);

        let bytes = first.1;
        let mut archive = Archive::new(GzDecoder::new(bytes.as_slice()));
        let mut links = Vec::new();
        for entry in archive.entries().unwrap().raw(true) {
            let entry = entry.unwrap();
            let header = entry.header();
            let name = String::from_utf8(header.path_bytes().into_owned()).unwrap();
            if header.entry_type() == EntryType::Symlink {
                let raw = header.link_name_bytes().unwrap_or_default();
                let target = String::from_utf8(raw.into_owned()).unwrap();
                links.push((name, target, header.mode().unwrap()));
            }
        }
        assert_eq!(
            links,
            [
                ("ext/up".to_owned(), "../lib/libz.so.1".to_owned(), 0o777),
                (
                    "lib/private/libaio.so".to_owned(),
                    "libaio.so.1".to_owned(),
                    0o777
                ),
                (
                    "lib/private/libaio.so.1".to_owned(),
                    "libaio.so.1.0.2".to_owned(),
                    0o777
                ),
                (
                    "lib/private/libcrypto.so".to_owned(),
                    "libcrypto.so.3".to_owned(),
                    0o777
                ),
            ]
        );
    }
}
