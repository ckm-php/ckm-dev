use std::collections::BTreeSet;
use std::process::{Command, Output};

use super::*;
use crate::version::{PatchVersion, line_of};

/// The real Node candidate through install and launchers, with HOME and npm cache in the profile
/// and no network; globals go to the major's folder and `~/.npmrc` wins. `#[ignore]` unless
/// `CK_NODE_ARCHIVE` is set.
#[test]
#[ignore = "requires a locally built or CI-built Node candidate"]
fn node_candidate_runs_through_the_launchers() {
    let _spawns = test_support::spawn_guard();
    let (version, bytes) = candidate("node");
    let parsed = PatchVersion::parse_runtime("node", &version).expect("a Node version");
    let major = line_of("node", &parsed);
    let setup = Setup::for_runtime("node", &[(&version, bytes)]);
    let paths = &setup.paths;
    let name = RuntimeName::new("node").unwrap();
    let dir = paths.runtime_dir(&name, &ver(&version));

    let outcome = setup
        .runtime_service()
        .install("node", &version, || at(NOW));
    assert_eq!(outcome.unwrap(), InstallOutcome::Installed(dir.clone()));

    let root = paths.data.parent().unwrap().to_path_buf();
    let home = root.join("home");
    let project = root.join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join(".nvmrc"), format!("{major}\n")).unwrap();
    let cache = root.join("npm cache");
    let scripts = paths.launchers_dir().join("bin");
    let run = |tool: &str, args: &[&str]| -> Output {
        Command::new(scripts.join(tool))
            .args(args)
            .current_dir(&project)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("npm_config_cache", &cache)
            .env("npm_config_update_notifier", "false")
            .env("npm_config_offline", "true")
            .output()
            .unwrap()
    };
    let text = |out: &Output| {
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout.clone()).unwrap()
    };

    assert_eq!(
        text(&run("node", &["--version"])),
        format!("v{}\n", parsed.upstream())
    );
    let npm = text(&run("npm", &["--version"]));
    assert!(
        npm.trim()
            .split('.')
            .all(|part| part.parse::<u32>().is_ok()),
        "{npm}"
    );
    text(&run("npx", &["--version"]));
    let corepack = dir.join("lib/node_modules/corepack/dist/corepack.js");
    assert_eq!(scripts.join("corepack").is_file(), corepack.is_file());
    let prefix = paths.node_prefix_dir(&major);
    if corepack.is_file() {
        text(&run("corepack", &["--version"]));
        let names = |dir: &Path| -> BTreeSet<_> {
            fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect()
        };
        let runtime_bin = names(&dir.join("bin"));
        text(&run("corepack", &["enable"]));
        for link in ["yarn", "pnpm"] {
            let path = prefix.join("bin").join(link);
            let meta = fs::symlink_metadata(&path).unwrap();
            assert!(meta.file_type().is_symlink(), "{}", path.display());
        }
        assert_eq!(names(&dir.join("bin")), runtime_bin);
    }

    assert_eq!(
        text(&run("npm", &["config", "get", "prefix"])).trim_end(),
        prefix.to_str().unwrap()
    );
    let own = root.join("my prefix");
    fs::write(home.join(".npmrc"), format!("prefix={}\n", own.display())).unwrap();
    assert_eq!(
        text(&run("npm", &["config", "get", "prefix"])).trim_end(),
        own.to_str().unwrap()
    );

    // The global folder survives.
    crate::runtime::uninstall(paths, "node", &version).unwrap();
    assert!(!dir.exists());
    assert!(prefix.join("etc").join("npmrc").is_file());
    assert!(!scripts.join("node").exists());
}
