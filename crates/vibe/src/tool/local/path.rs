//! The local run's own paths, written once: what it answers itself on an
//! Application's address, and what the tool sends it (the control channel).
//! The server side of the channel is `dev.rs`, the client side `control.rs`;
//! both read the paths from here.

words! {
    /// A path of the local run's own, under [`LocalPath::Own`].
    LocalPath {
        /// Every path under it is the local run's, never the Application's.
        Own => "/_vm/",
        /// The page that chooses the test User.
        Chooser => "/_vm/test-user",
        /// The path a command is sent to, before its word.
        Control => "/_vm/control/",
    }
}

#[cfg(test)]
mod tests {
    use super::LocalPath;

    #[test]
    fn every_path_of_the_local_run_is_under_its_own() {
        for path in LocalPath::ALL {
            assert!(path.word().starts_with(LocalPath::Own.word()), "{path:?}");
        }
    }
}
