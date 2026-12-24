//! The paths of the sign-in address and of step 4 on an Application's
//! address, written once (ADR 0030): the router registers them, a page links
//! to them, the redirect URI and the tool's address are made of them.

words! {
    /// A path of OIDC sign-in, one variant a route.
    OidcPattern {
        SignIn => "/sign-in",
        Callback => "/callback",
        Result => "/sign-in/result",
        Tool => "/tool",
        Me => "/me",
        SignOut => "/sign-out",
        /// Step 4, on every Application's address.
        Session => "/_vm/session",
    }
}

#[cfg(test)]
mod tests {
    use super::OidcPattern;

    #[test]
    fn every_path_is_absolute_without_a_capture_and_once() {
        let mut words: Vec<&str> = OidcPattern::ALL.iter().map(|p| p.word()).collect();
        assert!(words.iter().all(|w| w.starts_with('/') && !w.contains('{')));
        words.sort_unstable();
        words.dedup();
        assert_eq!(words.len(), OidcPattern::ALL.len());
    }
}
