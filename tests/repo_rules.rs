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
