//! A private list cursor is scoped to the Application that issued it.

use blackbox::admin::{expire_board, platform_sql};
use blackbox::http::form_encode;
use blackbox::people::{alice, bob};
use blackbox::project::checked_project;
use blackbox::sdk::{self, SDK_REQUEST_TIMEOUT};
use blackbox::storage::{Storage, version_body_with_kinds};
use serde_json::json;

#[test]
fn an_old_application_private_cursor_cannot_continue_on_the_replacement() {
    // The private-files project normally lists the entire scope. Exercise
    // a nonempty prefix on both pages, with an earlier key outside it.
    let project = checked_project("private-cursors");
    let files = include_str!("../fixtures/sdk/private-files/src/files.ts").replace(
        "cursor === null ? { limit } : { cursor, limit }",
        "cursor === null ? { prefix: 'docs/', limit } : { prefix: 'docs/', cursor, limit }",
    );
    project
        .write(
            "manifest.ts",
            include_str!("../fixtures/sdk/private-files/manifest.ts"),
        )
        .write(
            "src/index.ts",
            include_str!("../fixtures/sdk/private-files/src/index.ts"),
        )
        .write("src/files.ts", &files);
    let version = version_body_with_kinds(&sdk::build(&project.dir).unwrap().bundle, &[]);
    let storage = Storage::start();
    let vm = &storage.vm;
    let owner = vm.api_as(&alice());
    let request = |path: &str| {
        vm.request("board", path)
            .as_user(&bob())
            .timeout(SDK_REQUEST_TIMEOUT)
    };
    let list = |path: &str| request(path).send().expect_status(200).json();
    let deploy_and_page = |generation: &str| {
        owner.create_application("board").expect_status(201);
        owner.share_with_everyone("board");
        owner
            .send_version_verified("board", &version)
            .expect_status(201);
        let last = format!("docs/z-application-{generation}");
        for key in ["before", "docs/a", &last] {
            let put = request(&format!("/application/put?key={key}"))
                .method("POST")
                .header("content-type", "application/octet-stream")
                .body(generation.as_bytes())
                .send();
            assert_eq!(put.expect_status(200).json()["key"], key);
        }
        let path = "/application/list?limit=1".to_owned();
        let first = list(&path);
        assert_eq!(first["keys"], json!(["docs/a"]));
        let cursor = form_encode(first["cursor"].as_str().unwrap());
        let next = format!("{path}&cursor={cursor}");
        assert_eq!(
            list(&next),
            json!({"keys":[last],"folders":[],"cursor":null})
        );
        next
    };

    let old = deploy_and_page("original");
    expire_board(vm, &platform_sql(vm));
    let replacement = deploy_and_page("replacement");
    assert_ne!(old, replacement);
    assert_eq!(
        list(&old)["code"],
        "malformed",
        "an old Application's private cursor answered a page on the replacement"
    );
    // The replacement's own cursor still works.
    let first = list("/application/list?limit=1");
    let cursor = form_encode(first["cursor"].as_str().unwrap());
    assert_eq!(
        list(&format!("/application/list?limit=1&cursor={cursor}")),
        json!({"keys":["docs/z-application-replacement"],"folders":[],"cursor":null})
    );
}
