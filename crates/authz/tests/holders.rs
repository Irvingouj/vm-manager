//! Who holds a Grant, below the program's outside (blackbox/CONTRACT.md, "A
//! Grant is given to a person, a Group or everyone: Lower seam: the
//! Authorization decision"): a Grant is held by a person (`Holder::User`),
//! a Group or everyone; it reaches the User when it is held by exactly
//! their id, by exactly one of their Groups, or by everyone; the User holds
//! the highest level of the Grants that reach them; `through` is the Grant
//! that decides (the person's own before a Group's, the Group first in byte
//! order before another, a Group's before everyone's), `Some` exactly when a
//! Grant reaches the User on a path that came to the check of a Grant.
//!
//! A table, case by case: each kind alone at each level against each level
//! needed; two and three kinds together, each being the highest; equal
//! levels (which is named); a person's Grant of another id and a Group's of
//! no Group of theirs reach nothing; a Group whose text is the User's id is
//! not their own Grant; an empty `user`; the own database (`through`
//! `None`).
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

/// The User of every question: `ada`, in the Groups `ops` and `sre`.
const USER: &str = "ada";
const GROUPS: [&str; 2] = ["ops", "sre"];

/// A question of [`USER`] in [`GROUPS`] on a Resource declared `write` and
/// registered, with these Grants, needing `needed`.
fn asked<'a>(grants: &'a [Grant<'a>], needed: AccessLevel) -> Question<'a> {
    Question {
        request_in_flight: true,
        actor: Actor::User,
        user: USER,
        own_database: false,
        groups: &GROUPS,
        platform_groups: &[],
        declared: Some(Write),
        registered: true,
        grants,
        needed,
    }
}

fn user(id: &str, level: AccessLevel) -> Grant<'_> {
    Grant {
        holder: Holder::User(id),
        level,
    }
}

fn group(name: &str, level: AccessLevel) -> Grant<'_> {
    Grant {
        holder: Holder::Group(name),
        level,
    }
}

fn everyone(level: AccessLevel) -> Grant<'static> {
    Grant {
        holder: Holder::Everyone,
        level,
    }
}

/// What the decision must be when the Grants that reach the User give
/// `held` through `through`, and `needed` is needed.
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

/// Fails unless the question with these Grants, for every level needed, is
/// decided as the Grants that reach the User give `held` through `through`.
fn assert_table(
    case: &str,
    grants: &[Grant<'_>],
    held: Option<AccessLevel>,
    through: Option<Holder<'_>>,
) {
    for needed in LEVELS {
        let q = asked(grants, needed);
        assert_eq!(
            decide(&q),
            expected(held, through, needed),
            "{case}, needing {needed:?}: {q:?}"
        );
    }
}

#[test]
fn each_kind_alone_at_each_level_against_each_level_needed() {
    for level in LEVELS {
        assert_table(
            "the person's own Grant",
            &[user(USER, level)],
            Some(level),
            Some(Holder::User(USER)),
        );
        assert_table(
            "a Grant to one of their Groups",
            &[group("sre", level)],
            Some(level),
            Some(Holder::Group("sre")),
        );
        assert_table(
            "everyone's Grant",
            &[everyone(level)],
            Some(level),
            Some(Holder::Everyone),
        );
    }
}

#[test]
fn of_two_and_three_kinds_together_the_highest_decides_whichever_it_is() {
    let cases: [(&str, Vec<Grant<'_>>, AccessLevel, Holder<'_>); 9] = [
        (
            "own highest, with a Group",
            vec![group("ops", Read), user(USER, Write)],
            Write,
            Holder::User(USER),
        ),
        (
            "a Group highest, with own",
            vec![user(USER, Structure), group("ops", Read)],
            Read,
            Holder::Group("ops"),
        ),
        (
            "everyone highest, with own",
            vec![user(USER, Read), everyone(Write)],
            Write,
            Holder::Everyone,
        ),
        (
            "own highest, with everyone",
            vec![everyone(Structure), user(USER, Read)],
            Read,
            Holder::User(USER),
        ),
        (
            "a Group highest, with everyone",
            vec![everyone(Read), group("sre", Write)],
            Write,
            Holder::Group("sre"),
        ),
        (
            "everyone highest, with a Group",
            vec![group("sre", Structure), everyone(Read)],
            Read,
            Holder::Everyone,
        ),
        (
            "own highest of three",
            vec![everyone(Read), group("ops", Structure), user(USER, Write)],
            Write,
            Holder::User(USER),
        ),
        (
            "a Group highest of three",
            vec![user(USER, Structure), everyone(Read), group("sre", Write)],
            Write,
            Holder::Group("sre"),
        ),
        (
            "everyone highest of three",
            vec![user(USER, Read), group("ops", Structure), everyone(Write)],
            Write,
            Holder::Everyone,
        ),
    ];
    for (case, grants, held, through) in cases {
        assert_table(case, &grants, Some(held), Some(through));
    }
}

#[test]
fn of_equal_levels_the_own_then_the_first_group_in_byte_order_then_everyone_is_named() {
    for level in LEVELS {
        assert_table(
            "own, a Group and everyone at one level",
            &[everyone(level), group("sre", level), user(USER, level)],
            Some(level),
            Some(Holder::User(USER)),
        );
        assert_table(
            "two Groups and everyone at one level",
            &[everyone(level), group("sre", level), group("ops", level)],
            Some(level),
            Some(Holder::Group("ops")),
        );
        assert_table(
            "a Group and everyone at one level",
            &[everyone(level), group("sre", level)],
            Some(level),
            Some(Holder::Group("sre")),
        );
        assert_table(
            "own and everyone at one level",
            &[everyone(level), user(USER, level)],
            Some(level),
            Some(Holder::User(USER)),
        );
    }
    // Byte order, not letter order: `B` (0x42) comes before `a` (0x61).
    let groups = ["a", "B"];
    let grants = [group("a", Read), group("B", Read)];
    let q = Question {
        groups: &groups,
        ..asked(&grants, Read)
    };
    assert_eq!(
        decide(&q),
        Decision::Allow {
            through: Some(Holder::Group("B"))
        },
        "{q:?}"
    );
}

#[test]
fn the_highest_decides_even_when_a_lower_one_would_be_named_first() {
    // The person's own Grant at `read` and everyone's at `write`: `write`
    // is held, through everyone.
    assert_table(
        "own lower than everyone",
        &[user(USER, Read), everyone(Write)],
        Some(Write),
        Some(Holder::Everyone),
    );
    // A refusal names the Grant that gives `held`.
    let grants = [user(USER, Structure), group("ops", Read)];
    let q = asked(&grants, Write);
    assert_eq!(
        decide(&q),
        Decision::Refuse(Reason::NoGrant {
            held: Some(Read),
            through: Some(Holder::Group("ops")),
            needed: Write,
        }),
        "{q:?}"
    );
}

#[test]
fn a_person_s_grant_of_another_id_and_a_group_s_of_no_group_of_theirs_reach_nothing() {
    for level in LEVELS {
        for grants in [
            vec![user("bob", level)],
            vec![user("ADA", level)],
            vec![user("ada ", level)],
            vec![user("", level)],
            vec![group("finance", level)],
            vec![group("OPS", level)],
            vec![user("bob", level), group("finance", level)],
        ] {
            assert_table("a Grant that does not reach", &grants, None, None);
        }
    }
}

#[test]
fn a_group_whose_text_is_the_user_s_id_is_not_their_own_grant() {
    // `ada` is in no Group named `ada`.
    assert_table(
        "a Group named as the User's id",
        &[group(USER, Write)],
        None,
        None,
    );
    // And a person's Grant to the id of a Group of theirs does not reach
    // the Group's members.
    assert_table(
        "a person's Grant whose id is a Group of theirs",
        &[user("ops", Write)],
        None,
        None,
    );
    // When the User is in a Group of that text, the Group's Grant reaches
    // them as a Group's.
    let groups = [USER];
    let grants = [group(USER, Read)];
    let q = Question {
        groups: &groups,
        ..asked(&grants, Read)
    };
    assert_eq!(
        decide(&q),
        Decision::Allow {
            through: Some(Holder::Group(USER))
        },
        "{q:?}"
    );
}

#[test]
fn an_empty_user_is_reached_by_no_person_s_grant() {
    for grants in [vec![user("", Write)], vec![user("ada", Write)]] {
        let q = Question {
            user: "",
            groups: &[],
            ..asked(&grants, Read)
        };
        assert_eq!(
            decide(&q),
            Decision::Refuse(Reason::NoGrant {
                held: None,
                through: None,
                needed: Read,
            }),
            "{q:?}"
        );
    }
    // Everyone's still reaches them.
    let grants = [everyone(Read)];
    let q = Question {
        user: "",
        groups: &[],
        ..asked(&grants, Read)
    };
    assert_eq!(
        decide(&q),
        Decision::Allow {
            through: Some(Holder::Everyone)
        },
        "{q:?}"
    );
}

#[test]
fn nothing_held_says_through_none() {
    assert_table("no Grant at all", &[], None, None);
}

#[test]
fn on_the_own_database_the_answer_is_through_no_grant() {
    for actor in [Actor::User, Actor::Application] {
        for grants in [
            vec![],
            vec![user(USER, Write)],
            vec![everyone(Write)],
            vec![group("ops", Write)],
        ] {
            for needed in LEVELS {
                let q = Question {
                    actor,
                    own_database: true,
                    declared: None,
                    registered: false,
                    ..asked(&grants, needed)
                };
                assert_eq!(decide(&q), Decision::Allow { through: None }, "{q:?}");
            }
        }
    }
}

#[test]
fn a_refusal_before_the_check_of_a_grant_says_nothing_of_one() {
    // Declared lower than needed: refused before the Grants are looked at,
    // whatever reaches the User.
    let grants = [user(USER, Write), everyone(Write)];
    let q = Question {
        declared: Some(Read),
        ..asked(&grants, Write)
    };
    assert_eq!(
        decide(&q),
        Decision::Refuse(Reason::DeclaredLower {
            declared: Read,
            needed: Write,
        }),
        "{q:?}"
    );
}
