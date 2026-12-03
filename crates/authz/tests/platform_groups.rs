//! Groups of the platform below the program's outside (blackbox/CONTRACT.md,
//! "Groups of the platform: The lower seam"): `Holder::PlatformGroup`
//! reaches the User when its name is exactly one of `platform_groups`, and
//! never through `groups`; a `Group` Grant never through `platform_groups`,
//! also when the two have one name; among Grants that give the same level,
//! the person's own, then Groups by name with the directory's first of two
//! of one name, then everyone.
//!
//! Red now: `Holder` has no `PlatformGroup` and `Question` no
//! `platform_groups`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use authz::{AccessLevel, Actor, Decision, Grant, Holder, Question, Reason, decide};

use AccessLevel::{Read, Structure, Write};

const LEVELS: [AccessLevel; 3] = [Structure, Read, Write];

const USER: &str = "ada";

/// A question of [`USER`] in the directory's `groups` and the platform's
/// `platform_groups`, on a Resource declared `write` and registered.
fn asked<'a>(
    groups: &'a [&'a str],
    platform_groups: &'a [&'a str],
    grants: &'a [Grant<'a>],
    needed: AccessLevel,
) -> Question<'a> {
    Question {
        request_in_flight: true,
        actor: Actor::User,
        user: USER,
        own_database: false,
        groups,
        platform_groups,
        declared: Some(Write),
        registered: true,
        grants,
        needed,
    }
}

fn grant(holder: Holder<'_>, level: AccessLevel) -> Grant<'_> {
    Grant { holder, level }
}

fn expected<'a>(
    held: Option<AccessLevel>,
    through: Option<Holder<'a>>,
    needed: AccessLevel,
) -> Decision<'a> {
    match held {
        Some(level) if level >= needed => Decision::Allow { through },
        _ => Decision::Refuse(Reason::NoGrant {
            held,
            through,
            needed,
        }),
    }
}

/// Fails unless, for every level needed, the question is decided as the
/// Grants that reach the User giving `held` through `through`.
fn assert_table(
    case: &str,
    groups: &[&str],
    platform_groups: &[&str],
    grants: &[Grant<'_>],
    held: Option<AccessLevel>,
    through: Option<Holder<'_>>,
) {
    for needed in LEVELS {
        let q = asked(groups, platform_groups, grants, needed);
        assert_eq!(
            decide(&q),
            expected(held, through, needed),
            "{case}, needing {needed:?}: {q:?}"
        );
    }
}

#[test]
fn a_platform_group_s_grant_reaches_a_member_of_it_at_each_level() {
    for level in LEVELS {
        assert_table(
            "a member of the Group of the platform",
            &[],
            &["sre"],
            &[grant(Holder::PlatformGroup("sre"), level)],
            Some(level),
            Some(Holder::PlatformGroup("sre")),
        );
    }
}

#[test]
fn a_platform_group_s_grant_never_reaches_through_the_directory_s_groups() {
    for level in LEVELS {
        assert_table(
            "in the directory's Group of that name only",
            &["sre"],
            &[],
            &[grant(Holder::PlatformGroup("sre"), level)],
            None,
            None,
        );
    }
}

#[test]
fn a_directory_group_s_grant_never_reaches_through_the_platform_s_groups() {
    for level in LEVELS {
        assert_table(
            "in the platform's Group of that name only",
            &[],
            &["sre"],
            &[grant(Holder::Group("sre"), level)],
            None,
            None,
        );
    }
}

#[test]
fn of_two_groups_of_one_name_each_reaches_its_own_members_only() {
    let grants = [
        grant(Holder::Group("sre"), Structure),
        grant(Holder::PlatformGroup("sre"), Write),
    ];
    assert_table(
        "in the directory's sre",
        &["sre"],
        &[],
        &grants,
        Some(Structure),
        Some(Holder::Group("sre")),
    );
    assert_table(
        "in the platform's sre",
        &[],
        &["sre"],
        &grants,
        Some(Write),
        Some(Holder::PlatformGroup("sre")),
    );
    assert_table(
        "in both",
        &["sre"],
        &["sre"],
        &grants,
        Some(Write),
        Some(Holder::PlatformGroup("sre")),
    );
    assert_table("in neither", &["ops"], &["ops"], &grants, None, None);
}

#[test]
fn a_platform_group_is_compared_exactly() {
    for (case, member_of) in [
        ("another case", "SRE"),
        ("a space after it", "sre "),
        ("a prefix of it", "sr"),
        ("a Cyrillic letter that looks the same", "srе"),
    ] {
        assert_table(
            case,
            &[],
            &[member_of],
            &[grant(Holder::PlatformGroup("sre"), Read)],
            None,
            None,
        );
    }
}

#[test]
fn of_equal_levels_the_own_then_groups_by_name_the_directory_s_first_then_everyone() {
    for level in LEVELS {
        assert_table(
            "own before a Group of the platform",
            &[],
            &["ops"],
            &[
                grant(Holder::Everyone, level),
                grant(Holder::PlatformGroup("ops"), level),
                grant(Holder::User(USER), level),
            ],
            Some(level),
            Some(Holder::User(USER)),
        );
        assert_table(
            "two of one name: the directory's first",
            &["sre"],
            &["sre"],
            &[
                grant(Holder::PlatformGroup("sre"), level),
                grant(Holder::Group("sre"), level),
            ],
            Some(level),
            Some(Holder::Group("sre")),
        );
        assert_table(
            "by name first: the platform's `ops` before the directory's `sre`",
            &["sre"],
            &["ops"],
            &[
                grant(Holder::Group("sre"), level),
                grant(Holder::PlatformGroup("ops"), level),
            ],
            Some(level),
            Some(Holder::PlatformGroup("ops")),
        );
        assert_table(
            "a Group of the platform before everyone",
            &[],
            &["zzz"],
            &[
                grant(Holder::Everyone, level),
                grant(Holder::PlatformGroup("zzz"), level),
            ],
            Some(level),
            Some(Holder::PlatformGroup("zzz")),
        );
    }
    // Byte order: `B` (0x42) before `a` (0x61), whatever the source.
    assert_table(
        "byte order across sources",
        &["a"],
        &["B"],
        &[
            grant(Holder::Group("a"), Read),
            grant(Holder::PlatformGroup("B"), Read),
        ],
        Some(Read),
        Some(Holder::PlatformGroup("B")),
    );
}

#[test]
fn the_highest_decides_whichever_source_it_is_of() {
    assert_table(
        "the directory's higher",
        &["ops"],
        &["ops"],
        &[
            grant(Holder::PlatformGroup("ops"), Structure),
            grant(Holder::Group("ops"), Write),
        ],
        Some(Write),
        Some(Holder::Group("ops")),
    );
    assert_table(
        "the platform's higher than own and everyone",
        &[],
        &["zzz"],
        &[
            grant(Holder::User(USER), Read),
            grant(Holder::Everyone, Structure),
            grant(Holder::PlatformGroup("zzz"), Write),
        ],
        Some(Write),
        Some(Holder::PlatformGroup("zzz")),
    );
}

#[test]
fn on_the_own_database_platform_groups_change_nothing() {
    let grants = [grant(Holder::PlatformGroup("sre"), Read)];
    let q = Question {
        own_database: true,
        declared: None,
        ..asked(&[], &["sre"], &grants, Write)
    };
    assert_eq!(decide(&q), Decision::Allow { through: None }, "{q:?}");
}
