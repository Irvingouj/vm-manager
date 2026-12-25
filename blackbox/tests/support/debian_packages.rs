//! The Debian packages added to the hosted Git runtime image and their
//! copyright paths, shared by the static Dockerfile check and the image
//! rootfs test (CONTRACT.md, "Installing hosted Git").
#![expect(
    dead_code,
    reason = "each image test that includes this module uses some of these helpers, none all of them"
)]

/// The five Debian packages whose copyright files the image must carry.
pub const PACKAGES: [&str; 5] = [
    "git",
    "util-linux",
    "libpcre2-8-0",
    "zlib1g",
    "libsmartcols1",
];

/// A package's own copyright file in the build stage.
pub fn source_copyright_path(package: &str) -> String {
    format!("/usr/share/doc/{package}/copyright")
}

/// Where the build stage packages a package's copyright for the runtime tree.
pub fn runtime_copyright_path(package: &str) -> String {
    format!("/runtime/usr/share/doc/{package}/copyright")
}

/// The copyright file's path in the final image's exported rootfs.
pub fn image_copyright_path(package: &str) -> String {
    format!("usr/share/doc/{package}/copyright")
}
