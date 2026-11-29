//! What the structure tests (`structure_*.rs`) share: where the repository
//! is and how its files are read. A folder under `tests/` is not a test
//! target, so this is compiled into each file that says `mod support;`.
#![allow(
    dead_code,
    reason = "each structure test uses some of these, none all of them"
)]

use std::fs;
use std::path::{Path, PathBuf};

/// The repository's root: the folder above this crate's.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// The text of `path`, from the repository's root; a file that cannot be
/// read fails the test, naming it.
pub fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Every `.rs` file under `folder`, at any depth, added to `into`.
pub fn rust_files(folder: &Path, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}
