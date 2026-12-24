//! What a new project holds (blackbox/CONTRACT.md, "What a new project
//! holds"): the files of `crates/vibe/template/`, kept there as files, with
//! `{{name}}` and the versions filled in; and the SDK's tarball, made by
//! `crates/vibe/build.rs` from `sdk/`. The versions come from the root's
//! `package-lock.json` and `sdk/package.json` at build time (`versions`).

use std::borrow::Cow;

/// The versions `build.rs` read, handed over as compile-time variables.
mod versions {
    /// The version of `drizzle-orm` in the root's `package-lock.json`.
    pub const DRIZZLE_ORM: &str = env!("VIBE_VERSION_DRIZZLE_ORM");
    /// The version of `drizzle-kit` in the root's `package-lock.json`.
    pub const DRIZZLE_KIT: &str = env!("VIBE_VERSION_DRIZZLE_KIT");
    /// The version of `typescript` in the root's `package-lock.json`.
    pub const TYPESCRIPT: &str = env!("VIBE_VERSION_TYPESCRIPT");
    /// The version of `esbuild` in the root's `package-lock.json`.
    pub const ESBUILD: &str = env!("VIBE_VERSION_ESBUILD");
}

/// The SDK in the workspace, and the same SDK packaged with a content digest.
pub const WORKSPACE_SDK: &str = env!("VIBE_WORKSPACE_SDK");
pub const SDK: &str = env!("VIBE_VERSION_SDK");
pub const SDK_TARBALL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vm-sdk.tgz"));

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

#[derive(Clone, Copy, clap::ValueEnum)]
pub(super) enum Starter {
    Vite,
}

// Only the files that differ from the default project.
macro_rules! vite_file {
    ($path:literal) => {
        TextFile {
            path: $path,
            text: include_str!(concat!("../../template-vite/", $path)),
        }
    };
}

const VITE_FILES: &[TextFile] = &[
    vite_file!("README.md"),
    vite_file!("browser/index.html"),
    vite_file!("browser/main.ts"),
    vite_file!("browser/message.ts"),
    vite_file!("browser/tsconfig.json"),
    vite_file!("browser/worker.ts"),
    vite_file!("manifest.ts"),
    vite_file!("package.json"),
    vite_file!("package-lock.json"),
    vite_file!("src/index.ts"),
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
    format!(".vibe/packages/vm-sdk-{SDK}.tgz")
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
pub(super) fn files(name: &str, starter: Option<Starter>) -> Vec<File> {
    let overrides: &[TextFile] = match starter {
        None => &[],
        Some(Starter::Vite) => VITE_FILES,
    };
    let mut files: Vec<File> = TEXT_FILES
        .iter()
        .filter(|file| !overrides.iter().any(|other| other.path == file.path))
        .chain(overrides)
        .map(|file| File {
            path: file.path.to_owned(),
            bytes: if file.text.contains("{{") {
                Cow::Owned(filled(file.text, name, starter).into_bytes())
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

/// Fill in the project name, starter guidance and versions.
fn filled(text: &str, name: &str, starter: Option<Starter>) -> String {
    let browser_build = match starter {
        None => "",
        Some(Starter::Vite) => " — [Browser build instructions](README.md)",
    };
    let index = text.contains("{{docs}}").then(super::docs::starter_index);
    [
        ("{{name}}", name),
        ("{{browser-build}}", browser_build),
        ("{{docs}}", index.as_deref().unwrap_or_default()),
        ("{{sdk}}", SDK),
        ("{{sdk-integrity}}", env!("VIBE_SDK_INTEGRITY")),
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
