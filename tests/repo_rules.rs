//! Repository rules that a compiler does not check.

/// Lines are at most 120 characters, as in the Python Freehand (rustfmt.toml sets the same width).
#[test]
fn source_lines_are_at_most_120_characters() {
    let mut long = vec![];
    let mut dirs = vec![std::path::PathBuf::from("src"), std::path::PathBuf::from("tests")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                for (i, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
                    if line.chars().count() > 120 {
                        long.push(format!("{}:{}", path.display(), i + 1));
                    }
                }
            }
        }
    }
    assert!(long.is_empty(), "lines over 120 characters: {long:?}");
}

/// A release of the port is the upstream version, or `<upstream>-r<N>` for the Nth release of the port on that
/// upstream version: Homebrew upgrades a cask only when its version string changes.
#[test]
fn package_version_is_the_upstream_version_or_a_rust_revision() {
    let upstream = freehand::runtime::agent::VERSION;
    let package = env!("CARGO_PKG_VERSION");
    let ok = package == upstream
        || package
            .strip_prefix(upstream)
            .and_then(|rest| rest.strip_prefix("-r"))
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n >= 1 && !package.ends_with("-r0"));
    assert!(ok, "Cargo.toml version {package} is neither {upstream} nor {upstream}-r<N>");
    assert_eq!(freehand::runtime::agent::RUST_VERSION, package);
}

#[test]
fn bump_version_picks_the_next_release() {
    let next = |current: &str, upstream: &str| {
        let out = std::process::Command::new("bash")
            .args(["scripts/bump-version.sh", "--next", current, upstream])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    assert_eq!(next("0.1.3", "0.1.3"), "0.1.3-r1");
    assert_eq!(next("0.1.3-r1", "0.1.3"), "0.1.3-r2");
    assert_eq!(next("0.1.3-r9", "0.1.3"), "0.1.3-r10");
    assert_eq!(next("0.1.3-r4", "0.1.4"), "0.1.4");
    assert_eq!(next("0.1.3", "0.1.4"), "0.1.4");
}

#[test]
fn version_flag_prints_the_package_version() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_freehand")).arg("--version").output().unwrap();
    let printed = String::from_utf8(out.stdout).unwrap();
    assert_eq!(printed.trim(), format!("freehand {}", env!("CARGO_PKG_VERSION")));
}
