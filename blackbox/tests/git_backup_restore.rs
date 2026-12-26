//! Hosted Git backup/restore boundaries: a database from one point with a
//! Git store from a later point must refuse without touching a single byte of
//! the store; matching snapshots recover normally, including a committed
//! latest pack still in `pending` and stale `update-ref` lock files.

use std::fs;

use blackbox::Vm;
use blackbox::deploy::BUILDERS;
use blackbox::git_backup::{
    GitClient, MAIN, add_abandoned_pending_pair, assert_every_hosted_path_refused,
    assert_hidden_markers, assert_hosted_refused, assert_start_refused_and_unchanged,
    assert_tree_unchanged, audit, clone_platform, fetch_from_scratch, installation, installed,
    repository, restore_store, save_store, snapshot, strip_publishable_refs, volume_root,
};
use blackbox::people::dana;
use blackbox::tool::Machine;

const APP: &str = "backup-board";

#[test]
fn first_push_database_snapshot_with_later_git_volume_is_refused_and_preserved() {
    let vm = installation(APP);
    let client = GitClient::new(&vm, APP, Some(&dana().in_groups(&[BUILDERS])));
    client.init();
    let first = client.commit("first");
    let remote = client.remote(&vm);

    // Initialize the empty repository, then add the allowed empty directory
    // with no hosted push recorded.
    assert_eq!(client.ok(&["ls-remote", &remote]), "");
    let repo = repository(vm.platform());
    fs::create_dir_all(repo.join("refs/vibe/tips")).unwrap();
    assert_eq!(client.ok(&["ls-remote", &remote]), "");

    let platform = vm.platform().clone();
    let options = vm.options().clone().platform(&platform);
    drop(vm);
    let earlier = clone_platform(&platform);
    let earlier_options = options.clone().platform(&earlier);

    // The matching installation records its first push after the snapshot.
    let vm = Vm::start(&options);
    client.ok(&["push", &client.remote(&vm), MAIN]);
    client.tip(&vm, &first);
    drop(vm);

    let scratch = Machine::new();
    let after_first = scratch.root().join("after-first-push");
    save_store(&platform, &after_first);

    // Pair the pre-push database with the later Git volume.
    restore_store(&after_first, &earlier);
    let earlier_repo = repository(&earlier);
    add_abandoned_pending_pair(&earlier_repo);
    let store = volume_root(&earlier);
    let before = snapshot(&store);
    assert_hidden_markers(&before);
    assert!(
        before
            .keys()
            .any(|path| path.to_string_lossy().ends_with("refs/heads/main"))
    );
    assert!(before.keys().any(|path| {
        path.to_string_lossy()
            .ends_with(&format!("refs/vibe/tips/{first}"))
    }));
    assert!(
        before
            .keys()
            .any(|path| path.to_string_lossy().contains("pending/pack"))
    );
    assert_eq!(
        fs::read_to_string(earlier_repo.join("refs/heads/main"))
            .unwrap()
            .trim(),
        first
    );

    let vm = Vm::start(&earlier_options);
    assert_every_hosted_path_refused(&vm, APP, &first);
    drop(vm);
    assert_tree_unchanged(
        &before,
        &snapshot(&store),
        "the pre-push database with a later Git volume",
    );

    // The matching newer database receives the same post-refusal volume.
    restore_store(&store, &platform);
    let vm = Vm::start(&options);
    let builder = dana().in_groups(&[BUILDERS]);
    fetch_from_scratch(&vm, APP, &builder, &first, "first");
    client.tip(&vm, &first);
    let history = audit(&vm, APP, &[(&first, "dana")]);
    assert_eq!(history["pushes"][0]["git_commit"], first);
    drop(vm);

    // With no hosted push, another head is refused even without main/tips.
    restore_store(&after_first, &earlier);
    let earlier_repo = repository(&earlier);
    strip_publishable_refs(&earlier_repo);
    fs::write(earlier_repo.join("refs/heads/other"), format!("{first}\n")).unwrap();
    assert_start_refused_and_unchanged(&earlier_options, &earlier, APP, &first);

    // With no hosted push, non-empty packed-refs is refused.
    restore_store(&after_first, &earlier);
    let earlier_repo = repository(&earlier);
    strip_publishable_refs(&earlier_repo);
    fs::write(
        earlier_repo.join("packed-refs"),
        format!("# pack-refs with: peeled fully-peeled sorted\n{first} refs/heads/packed\n"),
    )
    .unwrap();
    assert_start_refused_and_unchanged(&earlier_options, &earlier, APP, &first);
}

#[test]
fn head_must_name_main_and_mismatches_refuse_without_changing_the_store() {
    let vm = installation(APP);
    let client = GitClient::new(&vm, APP, Some(&dana().in_groups(&[BUILDERS])));
    client.init();
    let first = client.commit("first");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    client.tip(&vm, &first);

    let platform = vm.platform().clone();
    let options = vm.options().clone().platform(&platform);
    drop(vm);
    let earlier = clone_platform(&platform);
    let earlier_options = options.clone().platform(&earlier);

    // The matching installation records a second tip and keeps its objects.
    let vm = Vm::start(&options);
    let second = client.commit("second");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    client.tip(&vm, &second);
    let expected_audit = audit(&vm, APP, &[(&second, "dana"), (&first, "dana")]);
    drop(vm);

    let scratch = Machine::new();
    let two_pushes = scratch.root().join("after-second-push");
    save_store(&platform, &two_pushes);

    // The one-push database with the two-push store, but only refs the old
    // database knows are published. A detached HEAD names the unregistered
    // second commit while all publishable refs pass the registration check.
    restore_store(&two_pushes, &earlier);
    let earlier_repo = repository(&earlier);
    fs::remove_file(earlier_repo.join("refs/vibe/tips").join(&second)).unwrap();
    fs::write(earlier_repo.join("refs/heads/main"), format!("{first}\n")).unwrap();
    fs::write(earlier_repo.join("HEAD"), format!("{second}\n")).unwrap();
    add_abandoned_pending_pair(&earlier_repo);
    let store = volume_root(&earlier);
    let before = snapshot(&store);
    assert_hidden_markers(&before);
    assert_eq!(
        fs::read_to_string(earlier_repo.join("HEAD"))
            .unwrap()
            .trim(),
        second
    );

    let vm = Vm::start(&earlier_options);
    assert_every_hosted_path_refused(&vm, APP, &second);
    drop(vm);
    assert_tree_unchanged(
        &before,
        &snapshot(&store),
        "a detached HEAD naming an unregistered commit",
    );
    assert_eq!(
        fs::read_to_string(earlier_repo.join("HEAD"))
            .unwrap()
            .trim(),
        second
    );

    // The matching newer database must also refuse an existing detached HEAD
    // rather than advertising it through Git.
    restore_store(&store, &platform);
    let matched_repo = repository(&platform);
    let matched_before = snapshot(&volume_root(&platform));
    let vm = Vm::start(&options);
    assert_hosted_refused(&vm, APP, &second);
    drop(vm);
    assert_tree_unchanged(
        &matched_before,
        &snapshot(&volume_root(&platform)),
        "a detached HEAD on the matching database",
    );

    // Repairing HEAD to the symbolic main reference lets the matching
    // database recover its committed latest refs and serve both tips.
    fs::write(matched_repo.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let vm = Vm::start(&options);
    client.tip(&vm, &second);
    assert_eq!(
        fs::read_to_string(matched_repo.join("refs/heads/main"))
            .unwrap()
            .trim(),
        second
    );
    assert_eq!(
        fs::read_to_string(matched_repo.join("refs/vibe/tips").join(&second))
            .unwrap()
            .trim(),
        second
    );
    let builder = dana().in_groups(&[BUILDERS]);
    fetch_from_scratch(&vm, APP, &builder, &first, "first");
    fetch_from_scratch(&vm, APP, &builder, &second, "second");
    assert_eq!(
        audit(&vm, APP, &[(&second, "dana"), (&first, "dana")]),
        expected_audit
    );
    drop(vm);

    // A symbolic HEAD pointing at another branch is refused as well.
    restore_store(&two_pushes, &earlier);
    let earlier_repo = repository(&earlier);
    fs::remove_file(earlier_repo.join("refs/vibe/tips").join(&second)).unwrap();
    fs::write(earlier_repo.join("refs/heads/main"), format!("{first}\n")).unwrap();
    fs::write(earlier_repo.join("HEAD"), "ref: refs/heads/other\n").unwrap();
    assert_start_refused_and_unchanged(&earlier_options, &earlier, APP, &second);
}

#[test]
fn earlier_push_database_with_later_second_tip_is_refused_and_matching_database_restores_both_tips()
{
    let vm = installation(APP);
    let client = GitClient::new(&vm, APP, Some(&dana().in_groups(&[BUILDERS])));
    client.init();
    let first = client.commit("first");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    client.tip(&vm, &first);

    let platform = vm.platform().clone();
    let options = vm.options().clone().platform(&platform);
    let scratch = Machine::new();
    let after_first = scratch.root().join("after-first-push");
    save_store(&platform, &after_first);
    drop(vm);
    let earlier = clone_platform(&platform);
    let earlier_options = options.clone().platform(&earlier);

    // The matching installation records a second pushed tip and pack.
    let vm = Vm::start(&options);
    let second = client.commit("second");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    client.tip(&vm, &second);
    let expected_audit = audit(&vm, APP, &[(&second, "dana"), (&first, "dana")]);
    drop(vm);

    // Pair the one-push database with the two-tip Git volume.
    restore_store(&volume_root(&platform), &earlier);
    let earlier_repo = repository(&earlier);
    add_abandoned_pending_pair(&earlier_repo);
    let store = volume_root(&earlier);
    let before = snapshot(&store);
    assert_hidden_markers(&before);
    assert_eq!(
        fs::read_to_string(earlier_repo.join("refs/heads/main"))
            .unwrap()
            .trim(),
        second
    );
    assert_eq!(
        fs::read_to_string(earlier_repo.join("refs/vibe/tips").join(&second))
            .unwrap()
            .trim(),
        second
    );

    let vm = Vm::start(&earlier_options);
    assert_every_hosted_path_refused(&vm, APP, &second);
    drop(vm);
    assert_tree_unchanged(
        &before,
        &snapshot(&store),
        "the one-push database with a later second tip",
    );
    assert_eq!(
        fs::read_to_string(earlier_repo.join("refs/heads/main"))
            .unwrap()
            .trim(),
        second,
        "the newer hidden tip must not be overwritten"
    );
    assert_eq!(
        fs::read_to_string(earlier_repo.join("refs/vibe/tips").join(&second))
            .unwrap()
            .trim(),
        second
    );

    // The matching newer database receives the same post-refusal volume.
    restore_store(&store, &platform);
    let vm = Vm::start(&options);
    let builder = dana().in_groups(&[BUILDERS]);
    fetch_from_scratch(&vm, APP, &builder, &first, "first");
    fetch_from_scratch(&vm, APP, &builder, &second, "second");
    client.tip(&vm, &second);
    assert_eq!(
        audit(&vm, APP, &[(&second, "dana"), (&first, "dana")]),
        expected_audit
    );
    drop(vm);

    // With pushes, another head beside the registered refs is refused.
    restore_store(&after_first, &earlier);
    let repo = repository(&earlier);
    fs::write(repo.join("refs/heads/other"), format!("{first}\n")).unwrap();
    assert_start_refused_and_unchanged(&earlier_options, &earlier, APP, &first);

    // With pushes, non-empty packed-refs is refused even when loose refs are
    // all registered.
    restore_store(&after_first, &earlier);
    let repo = repository(&earlier);
    fs::write(
        repo.join("packed-refs"),
        format!("# pack-refs with: peeled fully-peeled sorted\n{first} refs/heads/packed\n"),
    )
    .unwrap();
    assert_start_refused_and_unchanged(&earlier_options, &earlier, APP, &first);

    // A hidden tip whose file content is not its commit is refused.
    restore_store(&after_first, &earlier);
    let repo = repository(&earlier);
    fs::write(
        repo.join("refs/vibe/tips").join(&first),
        format!("{}\n", "0".repeat(40)),
    )
    .unwrap();
    assert_start_refused_and_unchanged(&earlier_options, &earlier, APP, &first);
}

#[test]
fn matching_database_recovers_committed_latest_pack_from_pending_despite_stale_ref_locks() {
    let vm = installation(APP);
    let client = GitClient::new(&vm, APP, Some(&dana().in_groups(&[BUILDERS])));
    client.init();
    let first = client.commit("first");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    client.tip(&vm, &first);

    let platform = vm.platform().clone();
    let options = vm.options().clone().platform(&platform);
    let repo = repository(&platform);
    let prior = installed(&repo);
    let second = client.commit("second");
    client.ok(&["push", &client.remote(&vm), MAIN]);
    client.tip(&vm, &second);
    let expected_audit = audit(&vm, APP, &[(&second, "dana"), (&first, "dana")]);
    let installed_after_second = installed(&repo);
    let latest_pack: Vec<_> = installed_after_second.difference(&prior).cloned().collect();
    assert_eq!(
        latest_pack.len(),
        2,
        "expected the second push to install one pack/index pair: {latest_pack:?}"
    );
    drop(vm);

    // The committed latest pack/index is durable only in pending; the hidden
    // latest tip is not yet written; main still names the older commit.
    let pending = repo.join("pending/pack");
    fs::create_dir_all(&pending).unwrap();
    for file in &latest_pack {
        let saved = pending.join(file.file_name().unwrap());
        fs::rename(file, &saved).unwrap();
        assert!(saved.is_file());
        assert!(!file.exists());
    }
    fs::remove_file(repo.join("refs/vibe/tips").join(&second)).unwrap();
    fs::write(repo.join("refs/heads/main"), format!("{first}\n")).unwrap();

    // Legitimate stale update-ref lock files beside main, the older hidden
    // tip and the missing newer hidden tip do not block recovery.
    for lock in [
        repo.join("refs/heads/main.lock"),
        repo.join(format!("refs/vibe/tips/{first}.lock")),
        repo.join(format!("refs/vibe/tips/{second}.lock")),
    ] {
        fs::write(lock, b"").unwrap();
    }

    let vm = Vm::start(&options);
    // Hosted Git triggers repository recovery on the matching database.
    client.tip(&vm, &second);
    assert_eq!(
        fs::read_to_string(repo.join("refs/heads/main"))
            .unwrap()
            .trim(),
        second
    );
    assert_eq!(
        fs::read_to_string(repo.join("refs/vibe/tips").join(&second))
            .unwrap()
            .trim(),
        second
    );
    for file in &latest_pack {
        assert!(
            file.is_file() && fs::metadata(file).unwrap().len() > 0,
            "the pending pack/index was not installed at {}",
            file.display()
        );
    }
    assert!(
        !repo.join("pending").exists(),
        "the recovered pending work was not discarded"
    );
    let builder = dana().in_groups(&[BUILDERS]);
    fetch_from_scratch(&vm, APP, &builder, &first, "first");
    fetch_from_scratch(&vm, APP, &builder, &second, "second");
    assert_eq!(
        audit(&vm, APP, &[(&second, "dana"), (&first, "dana")]),
        expected_audit
    );
}
