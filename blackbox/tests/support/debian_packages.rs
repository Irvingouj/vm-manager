//! The Debian packages added to the hosted Git runtime image and their
//! relative copyright path, shared by the static Dockerfile check and the
//! image rootfs test (CONTRACT.md, "Installing hosted Git").

/// The five Debian packages whose copyright files the image must carry.
pub const PACKAGES: [&str; 5] = [
    "git",
    "util-linux",
    "libpcre2-8-0",
    "zlib1g",
    "libsmartcols1",
];

/// A package's copyright file relative to the filesystem root.
pub fn copyright_path(package: &str) -> String {
    format!("usr/share/doc/{package}/copyright")
}
