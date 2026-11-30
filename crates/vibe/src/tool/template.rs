//! What a new project holds (blackbox/CONTRACT.md, "What a new project
//! holds"): the files of `crates/vibe/template/`, kept there as files, with
//! `{{name}}` and the versions filled in; and the SDK's tarball, made by
//! `crates/vibe/build.rs` from `sdk/`. The versions come from the root's
//! `package-lock.json` and `sdk/package.json` at build time (`versions`).

use std::borrow::Cow;

/// The versions `build.rs` read, handed over as compile-time variables.
mod versions {
    /// The SDK's version, as `sdk/package.json` gives it.
    pub const SDK: &str = env!("VIBE_VERSION_SDK");
    /// The version of `drizzle-orm` in the root's `package-lock.json`.
    pub const DRIZZLE_ORM: &str = env!("VIBE_VERSION_DRIZZLE_ORM");
    /// The version of `drizzle-kit` in the root's `package-lock.json`.
    pub const DRIZZLE_KIT: &str = env!("VIBE_VERSION_DRIZZLE_KIT");
    /// The version of `typescript` in the root's `package-lock.json`.
    pub const TYPESCRIPT: &str = env!("VIBE_VERSION_TYPESCRIPT");
    /// The version of `esbuild` in the root's `package-lock.json`.
    pub const ESBUILD: &str = env!("VIBE_VERSION_ESBUILD");
}

/// The SDK's package, as `npm pack` would make it of `sdk/`.
const SDK_TARBALL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vm-sdk.tgz"));

/// The template's text files: the path in a new project, and the text,
/// with `{{...}}` to fill in.
const TEXT_FILES: [TextFile; 11] = [
    TextFile {
        path: ".gitignore",
        text: include_str!("../../template/gitignore"),
    },
    TextFile {
        path: "AGENTS.md",
        text: include_str!("../../template/AGENTS.md"),
    },
    TextFile {
        path: "CLAUDE.md",
        text: include_str!("../../template/CLAUDE.md"),
    },
    TextFile {
        path: "manifest.ts",
        text: include_str!("../../template/manifest.ts"),
    },
    TextFile {
        path: "migrations/.gitkeep",
        text: include_str!("../../template/migrations/.gitkeep"),
    },
    TextFile {
        path: "package.json",
        text: include_str!("../../template/package.json"),
    },
    TextFile {
        path: "src/db/schema.ts",
        text: include_str!("../../template/src/db/schema.ts"),
    },
    TextFile {
        path: "src/index.ts",
        text: include_str!("../../template/src/index.ts"),
    },
    TextFile {
        path: "test-rows/README.md",
        text: include_str!("../../template/test-rows/README.md"),
    },
    TextFile {
        path: "tsconfig.json",
        text: include_str!("../../template/tsconfig.json"),
    },
    TextFile {
        path: "vibe.dev.json",
        text: NEW_TEST_USERS,
    },
];

/// One of the template's text files: its path in a new project, and its
/// text.
struct TextFile {
    path: &'static str,
    text: &'static str,
}

/// The test Users file of a new project.
pub const NEW_TEST_USERS: &str = include_str!("../../template/vibe.dev.json");

/// The path of the SDK's tarball in a project.
pub fn tarball_path() -> String {
    format!(".vibe/packages/vm-sdk-{}.tgz", versions::SDK)
}

/// One file of a new project.
pub struct File {
    /// Relative to the project, with `/` between names.
    pub path: String,
    /// Borrowed from the program when there is nothing to fill in.
    pub bytes: Cow<'static, [u8]>,
}

/// Every file of a new project named `name` (an Application's name, so
/// plain in JSON and in a TypeScript string), in the order of their paths.
pub fn files(name: &str) -> Vec<File> {
    let mut files: Vec<File> = TEXT_FILES
        .iter()
        .map(|file| File {
            path: file.path.to_owned(),
            bytes: if file.text.contains("{{") {
                Cow::Owned(filled(file.text, name).into_bytes())
            } else {
                Cow::Borrowed(file.text.as_bytes())
            },
        })
        .collect();
    files.push(File {
        path: tarball_path(),
        bytes: Cow::Borrowed(SDK_TARBALL),
    });
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// `text` with `{{name}}` and the versions filled in.
fn filled(text: &str, name: &str) -> String {
    [
        ("{{name}}", name),
        ("{{sdk}}", versions::SDK),
        ("{{drizzle-orm}}", versions::DRIZZLE_ORM),
        ("{{drizzle-kit}}", versions::DRIZZLE_KIT),
        ("{{typescript}}", versions::TYPESCRIPT),
        ("{{esbuild}}", versions::ESBUILD),
    ]
    .iter()
    .fold(text.to_owned(), |text, (mark, value)| {
        text.replace(mark, value)
    })
}

#[cfg(test)]
mod tests {
    use super::{TEXT_FILES, TextFile};
    use std::collections::BTreeSet;
    use std::path::Path;

    const TEMPLATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/template");

    /// The files under `folder`, as paths relative to `root` with `/`.
    fn walk(root: &Path, folder: &Path, found: &mut BTreeSet<String>) {
        let entries = std::fs::read_dir(folder).unwrap_or_else(|e| panic!("{folder:?}: {e}"));
        for entry in entries {
            let path = entry.unwrap_or_else(|e| panic!("{folder:?}: {e}")).path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let relative = path.strip_prefix(root).unwrap_or(&path);
                let parts: Vec<_> = relative
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                found.insert(parts.join("/"));
            }
        }
    }

    /// The path a template file has in a new project: `gitignore` is
    /// stored without its dot (a `.gitignore` in the folder would ignore
    /// the template's own files), `vibe.dev.json` and the rest keep theirs.
    fn in_project(stored: &str) -> String {
        if stored == "gitignore" {
            ".gitignore".to_owned()
        } else {
            stored.to_owned()
        }
    }

    #[test]
    fn every_file_of_the_template_folder_is_written_by_a_new_project() {
        let mut on_disk = BTreeSet::new();
        walk(Path::new(TEMPLATE), Path::new(TEMPLATE), &mut on_disk);
        let on_disk: BTreeSet<String> = on_disk.iter().map(|p| in_project(p)).collect();
        let listed: BTreeSet<String> = TEXT_FILES.iter().map(|f| f.path.to_owned()).collect();
        assert_eq!(
            on_disk, listed,
            "crates/vibe/template/ and TEXT_FILES in crates/vibe/src/tool/template.rs name \
             different files (left: the folder, with `gitignore` as `.gitignore`; right: the \
             list). A file added to the folder needs a line in TEXT_FILES (and its count in the \
             array's type); a file removed from the folder needs its line removed"
        );
    }

    #[test]
    fn every_listed_file_holds_the_text_of_the_file_it_is_named_for() {
        for TextFile { path, text } in TEXT_FILES {
            let stored = if path == ".gitignore" {
                "gitignore"
            } else {
                path
            };
            let on_disk = std::fs::read_to_string(Path::new(TEMPLATE).join(stored))
                .unwrap_or_else(|e| panic!("{stored}: {e}"));
            assert_eq!(
                on_disk, text,
                "TEXT_FILES in crates/vibe/src/tool/template.rs pairs {path} with the text of \
                 another file: include_str! the file crates/vibe/template/{stored}"
            );
        }
    }
}
