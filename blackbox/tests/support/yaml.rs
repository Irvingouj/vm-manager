//! A file of the repository read as YAML, for the tests that read `deploy/`
//! as a parser does. `yaml-rust2` is a dev-dependency of the rig, so this
//! lives beside the tests, included with `#[path]` by the files that need it.

use blackbox::release::read_repository_file;
use yaml_rust2::{Yaml, YamlLoader};

/// The one YAML document of `file` (a path from the repository's root);
/// fails unless it is YAML and one document.
pub fn yaml_of(file: &str) -> Yaml {
    let text = read_repository_file(file);
    let mut docs = YamlLoader::load_from_str(&text)
        .unwrap_or_else(|e| panic!("expected {file} to be YAML: {e}"));
    assert_eq!(docs.len(), 1, "expected one YAML document in {file}");
    docs.remove(0)
}
