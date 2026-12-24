//! The agent interface (MCP). Speak JSON-RPC directly to the installed tool
//! on a disposable machine. The shell commands supply the expected results.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use blackbox::deploy::{self, DEPLOY_TIMEOUT, Deployed, commit_all, notes_project, versions_of};
use blackbox::dev::{STOP_WAIT, assert_nothing_left, free_port};
use blackbox::generate::{Generated, generate};
use blackbox::local::{Local, OUTSIDER, Requested, local_project, port_open, postmaster_of};
use blackbox::people::{administrator, bea, nora, rita};
use blackbox::project::{
    KillOnDrop, NOTES_SCHEMA_TS, check, help_commands, pids_in, sql_files, stand_ins,
    still_running_after,
};
use blackbox::scenario::{READERS, RESOURCE, Scenario};
use blackbox::structure::{STOCK, Stock, assert_no_grant_message, pull_into, pull_project};
use blackbox::tool::{
    Machine, Run, Running, TOOL_TIMEOUT, refs, sign_in_args, signed_in_as, windows_in,
};
use blackbox::vm::vm;
use blackbox::wait;
use serde_json::{Value, json};

const LATEST: &str = "2025-11-25";
const MARKER: &str = "private-input-do-not-reflect";

struct Client {
    input: UnixStream,
    process: Running,
    replies: usize,
    secret: Option<String>,
}

impl Client {
    fn start(machine: &Machine, env: &[(&str, &str)]) -> Self {
        // A socket pair lets even a write over the line limit time out.
        let (input, reader) = UnixStream::pair().unwrap();
        input.set_write_timeout(Some(TOOL_TIMEOUT)).unwrap();
        let process =
            machine.spawn_with_input(&machine.cwd(), &["mcp"], env, OwnedFd::from(reader).into());
        Self {
            input,
            process,
            replies: 0,
            secret: None,
        }
    }

    fn ready(machine: &Machine) -> Self {
        let mut client = Self::start(machine, &[("PATH", &deploy::tool_path(machine))]);
        client.initialize(LATEST);
        client
    }

    fn local(local: &Local) -> Self {
        let env = local.env();
        let vars: Vec<_> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let mut client = Self::start(&local.machine, &vars);
        client.initialize(LATEST);
        client
    }

    fn send(&mut self, line: &str) {
        writeln!(self.input, "{line}").expect("MCP server closed stdin or stopped reading");
    }

    fn read(&mut self, timeout: Duration) -> Value {
        let line = wait::until(
            "a complete MCP reply",
            timeout,
            Duration::from_millis(25),
            || {
                let output = self.process.stdout_so_far();
                if let Some(line) = output.split_terminator('\n').nth(self.replies)
                    && output.ends_with('\n')
                {
                    return Some(line.to_owned());
                }
                assert!(
                    !self.process.has_ended(),
                    "vibe mcp exited before reply {}",
                    self.replies + 1
                );
                None
            },
        );
        self.replies += 1;
        assert!(!line.contains(MARKER));
        if let Some(secret) = &self.secret {
            assert!(windows_in(&[("reply".into(), line.clone())], secret).is_empty());
        }
        let reply: Value = serde_json::from_str(&line).expect("one JSON object per line");
        assert_eq!(reply["jsonrpc"], "2.0");
        assert!(reply.get("id").is_some());
        assert_ne!(reply.get("result").is_some(), reply.get("error").is_some());
        reply
    }

    fn rpc(&mut self, method: &str, params: &Value) -> Value {
        let id = self.replies + 1;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string());
        let reply = self.read(if method == "tools/call" {
            DEPLOY_TIMEOUT
        } else {
            TOOL_TIMEOUT
        });
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    fn initialize(&mut self, version: &str) {
        let answer = self.rpc(
            "initialize",
            &json!({
                "protocolVersion": version, "capabilities":{},
                "clientInfo":{"name":"blackbox","version":"1"}
            }),
        );
        let result = &answer["result"];
        let expected = if version == "unknown" {
            LATEST
        } else {
            version
        };
        assert_eq!(result["protocolVersion"], expected, "{answer}");
        assert!(result["capabilities"]["tools"].is_object());
        for key in ["name", "version"] {
            assert!(!result["serverInfo"][key].as_str().unwrap().is_empty());
        }
        self.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    }

    fn ping(&mut self) {
        self.send(r#"{"jsonrpc":"2.0","id":"still here","method":"ping"}"#);
        assert_eq!(
            self.read(TOOL_TIMEOUT),
            json!({"jsonrpc":"2.0","id":"still here","result":{}})
        );
    }

    fn call(&mut self, name: &str, args: &[&str]) -> Value {
        let reply = self.rpc(
            "tools/call",
            &json!({"name":name,"arguments":{"args":args}}),
        );
        assert!(reply["result"].is_object(), "{name}: {reply}");
        reply["result"].clone()
    }

    fn ok(&mut self, name: &str, args: &[&str]) -> Value {
        command_json(&self.call(name, args), false)
    }

    fn refused(&mut self, name: &str, args: &[&str]) -> Value {
        command_json(&self.call(name, args), true)
    }

    fn finish(self) {
        drop(self.input);
        let run = self.process.wait(STOP_WAIT);
        if let Some(secret) = self.secret {
            assert!(windows_in(&run.texts(), &secret).is_empty());
        }
        assert!(!run.stderr.contains(MARKER));
        run.expect_code(0);
        assert_eq!(
            run.stdout.lines().count(),
            self.replies,
            "extra output on stdout"
        );
    }
}

fn command_json(result: &Value, failed: bool) -> Value {
    assert_eq!(result["isError"], failed, "{result}");
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "text");
    let body: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert!(body.is_object());
    body
}

// Reuse the shell rig's full response checks even where two real runs
// necessarily carry different request ids, Versions or timestamps.
fn successful_output(body: &Value) -> Run {
    Run {
        args: vec!["mcp".into()],
        code: Some(0),
        stdout: format!("{body}\n"),
        stderr: String::new(),
        elapsed: Duration::ZERO,
    }
}

fn builder_commands(machine: &Machine, path: &mut Vec<String>, expected: &mut BTreeSet<String>) {
    let mut args: Vec<_> = path.iter().map(String::as_str).collect();
    args.push("--help");
    let commands = help_commands(&machine.run(&args).ok_text());
    if commands.is_empty() {
        expected.insert(format!("vibe_{}", path.join("_").replace('-', "_")));
        return;
    }
    assert!(path.len() < 8, "unexpected command nesting: {path:?}");
    for command in commands {
        if command == "help"
            || (path.is_empty()
                && matches!(
                    command.as_str(),
                    "admin" | "setup" | "serve" | "engine" | "mcp"
                ))
        {
            continue;
        }
        path.push(command);
        builder_commands(machine, path, expected);
        path.pop();
    }
}

#[test]
fn discovery_matches_every_builder_command_and_only_those_commands() {
    let machine = Machine::new();
    let mut client = Client::ready(&machine);
    let reply = client.rpc("tools/list", &json!({}));
    let mut names = BTreeSet::new();
    for tool in reply["result"]["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        assert!(names.insert(name.to_owned()), "duplicate {name}");
        let description = tool["description"].as_str().unwrap();
        assert!(description.split_whitespace().count() >= 4, "{tool}");
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema.get("required").is_none_or(|r| r == &json!([])));
        let props = schema["properties"].as_object().unwrap();
        assert_eq!(props.len(), 1);
        assert_eq!(props["args"]["type"], "array");
        assert_eq!(props["args"]["items"]["type"], "string");
    }
    let mut expected = BTreeSet::new();
    builder_commands(&machine, &mut vec![], &mut expected);
    for name in [
        "vibe_local_reset",
        "vibe_jobs_list",
        "vibe_contributors_add",
        "vibe_go_back",
        "vibe_clone",
        "vibe_push",
        "vibe_pushes",
    ] {
        assert!(expected.contains(name));
    }
    assert!(names.contains("vibe_drift"));
    assert!(names.contains("vibe_delete"));
    assert!(!names.contains("vibe_admin_restore"));
    assert!(!names.contains("vibe_admin_drift"));
    assert_eq!(names, expected);
    client.finish();
}

#[test]
fn deletion_needs_fresh_confirmation_and_restore_is_unavailable_even_to_an_administrator() {
    let vm = blackbox::admin::start();
    // The same person is both Contributor and Platform administrator.
    let admin = administrator();
    let owner = vm.api_as(&admin);
    let name = "agent-board";
    owner.create_with_bundle(name, &blackbox::api::marked_bundle("original"));
    let machine = signed_in_as(&vm, &admin);
    let mut client = Client::ready(&machine);
    client.secret = Some(machine.kept_credential(&vm));
    let assert_live = || {
        blackbox::api::assert_served_by(&vm, &vm.get_as(&bea(), name, "/"), name, "original", 1);
    };
    for args in [&[name][..], &[name, "--confirm", "another-board"]] {
        let refused = client.refused("vibe_delete", args);
        assert_eq!(refused["error"]["reason"], "confirmation-required");
        assert_live();
    }
    let confirmed = [name, "--confirm", name];
    let deleted = client.ok("vibe_delete", &confirmed);
    assert_eq!(deleted["application"], name);
    let deadline = deleted["expires_at"].as_str().unwrap();
    assert!(blackbox::api::parse_rfc3339(deadline).is_some());
    vm.get_as(&bea(), name, "/").expect_status(404);
    let repeated = client.refused("vibe_delete", &confirmed);
    assert_eq!(repeated["error"]["reason"], "not-found");
    let restore = client.rpc(
        "tools/call",
        &json!({"name":"vibe_admin_restore","arguments":{"args":[name]}}),
    );
    assert_eq!(restore["error"]["code"], -32602, "{restore}");
    vm.get_as(&bea(), name, "/").expect_status(404);
    let sql = blackbox::admin::platform_sql(&vm);
    assert_eq!(
        sql.value(&format!(
            "SELECT expires_at = {}::timestamptz FROM applications WHERE name='agent-board'",
            blackbox::own_database::literal(deadline)
        ))
        .as_deref(),
        Some("t")
    );
    owner
        .post("/v1/admin/applications/agent-board/restore", &json!({}))
        .expect_status(200);
    assert_live();
    let unconfirmed = client.refused("vibe_delete", &[name]);
    assert_eq!(unconfirmed["error"]["reason"], "confirmation-required");
    assert_live();
    client.finish();
}

#[test]
fn negotiation_notifications_and_string_ids() {
    let machine = Machine::new();
    for version in [LATEST, "2025-06-18", "2025-03-26", "2024-11-05", "unknown"] {
        let mut client = Client::start(&machine, &[]);
        client.initialize(version);
        client.send(r#"{"jsonrpc":"2.0","method":"notifications/unknown"}"#);
        client.ping();
        client.finish();
    }
}

#[test]
fn errors_are_protocol_errors_and_the_next_line_is_still_read() {
    let machine = Machine::new();
    let mut client = Client::start(&machine, &[]);
    assert!(client.rpc("tools/list", &json!({}))["error"]["code"].is_number());
    client.initialize(LATEST);
    client.send(&format!("{{{MARKER}"));
    let malformed = client.read(TOOL_TIMEOUT);
    assert_eq!(malformed["id"], Value::Null);
    assert_eq!(malformed["error"]["code"], -32700);
    client.send(&json!({"jsonrpc":"2.0","method":42,"params":[MARKER]}).to_string());
    assert_eq!(client.read(TOOL_TIMEOUT)["error"]["code"], -32600);
    assert_eq!(client.rpc(MARKER, &json!({}))["error"]["code"], -32601);
    for params in [
        json!({"name":"vibe_resources","arguments":{"credential":MARKER}}),
        json!({"name":"vibe_resources","arguments":{"args":MARKER}}),
        json!({"name":"vibe_resources","arguments":{"args":[42]}}),
        json!({"name":"vibe_admin_administrators"}),
        json!({"name":"vibe_mcp"}),
        json!({"name":"vibe_serve"}),
        json!({"name":MARKER}),
    ] {
        assert_eq!(client.rpc("tools/call", &params)["error"]["code"], -32602);
    }
    // One MiB plus a short, otherwise valid request. Even if the server
    // buffers the entire line while red this adds only about one MiB.
    client.send(&format!(
        "{}{}",
        " ".repeat(1024 * 1024),
        r#"{"jsonrpc":"2.0","id":9,"method":"ping"}"#
    ));
    assert!(client.read(TOOL_TIMEOUT)["error"]["code"].is_number());
    client.ping();
    client.finish();
}

#[test]
fn positional_params_are_refused_even_if_they_match_the_expected_field_order() {
    let machine = Machine::new();
    let mut client = Client::ready(&machine);
    let reply = client.rpc("tools/call", &json!(["vibe_resources", {}]));
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    client.ping();
    client.finish();
}

#[test]
fn the_argument_limit_is_checked_before_dispatch() {
    let machine = Machine::new();
    let mut client = Client::ready(&machine);
    // Empty strings keep the request well below the one MiB line limit.
    // At the limit these are ordinary invalid command arguments. One
    // more must give the agent the specific limit instead.
    let ordinary = client.refused("vibe_resources", &vec![""; 4096]);
    let over = client.refused("vibe_resources", &vec![""; 4097]);
    assert_ne!(ordinary, over);
    assert_eq!(over["error"]["reason"], "usage");
    let message = over["error"]["message"].as_str().unwrap();
    assert!(message.replace(',', "").contains("4096"), "{message}");
    client.ping();
    client.finish();
}

#[test]
fn manual_sign_in_directs_the_builder_to_the_terminal_before_contacting_the_installation() {
    let machine = Machine::new();
    let mut client = Client::ready(&machine);
    // Leave the listener unanswered: even a connection closed immediately
    // by the client will still be in its accept queue.
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let args = [
        "--domain",
        blackbox::DOMAIN,
        "--connect",
        &address,
        "--no-browser",
    ];
    client.send(
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":"vibe_sign_in","arguments":{"args":args}}})
        .to_string(),
    );
    let reply = client.read(Duration::from_secs(5));
    assert_eq!(reply["id"], 2);
    let body = command_json(&reply["result"], true);
    assert_eq!(body["error"]["reason"], "usage");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("terminal"),
        "{body}"
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    client.ping();
    client.finish();
}

#[test]
fn stand_in_sign_in_and_sign_out_share_the_shell_credential_without_disclosing_it() {
    let vm = vm();
    let machine = Machine::new();
    let mut client = Client::ready(&machine);
    let user = rita().in_groups(&[READERS]);
    let args = sign_in_args(vm.address(), &user);
    let signed_in = client.ok("vibe_sign_in", &refs(&args[1..]));
    // Only now can we check the first reply. Keep the credential for the
    // whole transcript check in finish(), including after sign-out.
    let secret = machine.kept_credential(&vm);
    assert!(
        windows_in(
            &[("sign-in".into(), client.process.stdout_so_far())],
            &secret
        )
        .is_empty()
    );
    client.secret = Some(secret);
    assert_eq!(signed_in["user"], user.id);
    assert_eq!(signed_in["groups"], json!([READERS]));
    assert_eq!(
        client.ok("vibe_whoami", &[]),
        machine.run(&["whoami", "--json"]).ok_json()
    );
    client.ok("vibe_sign_out", &[]);
    let shell = machine.run(&["whoami", "--json"]);
    shell.json_error(4, "not-signed-in");
    assert_eq!(client.refused("vibe_whoami", &[]), shell.json());
    client.finish();
}

#[test]
fn discovery_and_pulls_use_the_existing_sign_in_and_a_refusal_names_the_contact() {
    let stock = Stock::ready();
    let vm = &stock.scenario.vm;
    let reader = signed_in_as(vm, &rita().in_groups(&[READERS]));
    let mut client = Client::ready(&reader);
    client.secret = Some(reader.kept_credential(vm));
    let reply = client.rpc("tools/call", &json!({"name":"vibe_resources"}));
    assert_eq!(
        command_json(&reply["result"], false),
        reader.run(&["resources", "--json"]).ok_json()
    );
    let shell = pull_project(&reader, "shell");
    let agent = pull_project(&reader, "agent project");
    let expected = pull_into(&reader, &shell, STOCK);
    let args = [STOCK, "--project", agent.to_str().unwrap()];
    assert_eq!(client.ok("vibe_pull", &args), expected);
    for file in expected["files"].as_array().unwrap() {
        let path = file["path"].as_str().unwrap();
        assert_eq!(
            fs::read(agent.join(path)).unwrap(),
            fs::read(shell.join(path)).unwrap()
        );
    }
    client.refused("vibe_whoami", &["--credential", MARKER]);
    assert_eq!(
        client.ok("vibe_whoami", &[]),
        reader.run(&["whoami", "--json"]).ok_json()
    );
    client.finish();

    let denied = signed_in_as(vm, &nora().in_groups(&["elsewhere"]));
    let dir = pull_project(&denied, "denied");
    let dir_name = dir.to_str().unwrap();
    let run = denied.run(&["pull", STOCK, "--project", dir_name, "--json"]);
    assert_no_grant_message(&run.json_error(3, "no-grant"), "shell");
    let mut client = Client::ready(&denied);
    client.secret = Some(denied.kept_credential(vm));
    assert_eq!(
        client.refused("vibe_pull", &[STOCK, "--project", dir_name]),
        run.json()
    );
    assert!(!dir.join("resources").exists());
    assert_eq!(
        client.ok("vibe_resources", &[]),
        denied.run(&["resources", "--json"]).ok_json()
    );
    client.finish();
}

#[test]
fn check_and_local_request_match_the_shell_and_only_inline_bodies_are_allowed() {
    let vm = vm();
    let local = Local::new();
    let machine = &local.machine;
    machine.sign_in(&vm, &bea().in_groups(&[deploy::BUILDERS]));
    let project = local_project(machine, "mcp-echo", &[]);
    local.watch(&project.dir);
    let dir = project.dir.to_str().unwrap();
    let mut client = Client::local(&local);
    client.secret = Some(machine.kept_credential(&vm));
    assert_eq!(
        client.ok("vibe_check", &["--project", dir]),
        check(machine, &project.dir).ok_json()
    );
    let file = machine.root().join("private");
    fs::write(&file, MARKER).unwrap();
    let path = file.to_str().unwrap();
    let base = ["/echo", "--as", OUTSIDER, "--project", dir];
    for options in [
        vec!["--data-file", path],
        vec![&format!("--data-file={path}")],
    ] {
        let mut args = base.to_vec();
        args.extend(options);
        client.refused("vibe_request", &args);
    }
    let inline = "--data=--data-file=private; $(echo shell) --follow";
    let shell = local.request_ok(&project.dir, "/echo", OUTSIDER, &[inline]);
    let mut args = base.to_vec();
    args.push(inline);
    let requested = Requested::of(&successful_output(&client.ok("vibe_request", &args)));
    for field in ["application", "as", "method", "path", "status"] {
        assert_eq!(requested.body[field], shell.body[field]);
    }
    assert_eq!(requested.json()["body"], shell.json()["body"]);
    assert_eq!(
        requested.json()["body"],
        inline.strip_prefix("--data=").unwrap()
    );
    client.finish();
}

#[test]
fn contributor_drift_matches_the_shell_with_and_without_a_current_grant() {
    let scenario = Scenario::ready();
    scenario.grant(RESOURCE, deploy::BUILDERS, "read");
    let machine = deploy::signed_in(&scenario.vm);
    let name = "agent-drift";
    let project = deploy::deploy_project("mcp-drift", name);
    project.write(
        "manifest.ts",
        &blackbox::local::declaring(name, &[(RESOURCE, "read")]),
    );
    project.write("src/index.ts", deploy::READS_INCIDENTS_TS);
    pull_into(&machine, &project.dir, RESOURCE);
    commit_all(&project.dir, "Read incidents");
    deploy::deploy_ok(&machine, &project.dir);
    scenario
        .db
        .superuser()
        .batch("ALTER TABLE incidents ADD COLUMN district text");
    pull_into(&machine, &project.dir, RESOURCE);

    let mut client = Client::ready(&machine);
    client.secret = Some(machine.kept_credential(&scenario.vm));
    let admin = client.rpc(
        "tools/call",
        &json!({"name":"vibe_admin_drift","arguments":{}}),
    );
    assert_eq!(admin["error"]["code"], -32602, "{admin}");
    let report = || machine.run(&["drift", name, "--json"]).ok_json();
    let full = report();
    assert_eq!(full["entries"][0]["changes"][0]["column"], "district");
    assert_eq!(client.ok("vibe_drift", &[name]), full);

    blackbox::resources::revoke(&scenario.admin(), RESOURCE, deploy::BUILDERS).expect_status(200);
    let hidden = report();
    assert_eq!(hidden["entries"][0]["resource"], RESOURCE);
    assert_eq!(hidden["entries"][0]["changes"], Value::Null);
    assert_eq!(client.ok("vibe_drift", &[name]), hidden);
    client.finish();
}

#[test]
fn a_real_migration_timeout_preserves_the_serving_version_and_the_mcp_session() {
    let vm = vm();
    let machine = deploy::signed_in(&vm);
    let name = "agent-timeout";
    let project = deploy::deploy_project("mcp-timeout", name);
    let first = deploy::deploy_ok(&machine, &project.dir);
    assert_eq!(first.version, 1);
    // Separate statements stay within each statement's limit. Even if
    // the shared deadline is missing the seven pauses total 49 seconds.
    let sql = ["SELECT pg_sleep(7);"; 7].join("\n--> statement-breakpoint\n");
    deploy::hand_written(&machine, &project, "seven_pauses", &sql);
    commit_all(&project.dir, "Exceed the shared migration limit");
    let mut client = Client::ready(&machine);
    client.secret = Some(machine.kept_credential(&vm));
    let result = client.refused(
        "vibe_deploy",
        &[
            "--project",
            project.dir.to_str().unwrap(),
            "--allow-source-upload",
            "--confirm-source",
            &deploy::source_target(&machine, &project.dir, None, &[]),
        ],
    );
    let error = &result["error"];
    assert_eq!(error["reason"], "migration-timed-out", "{result}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("45")),
        "{result}"
    );
    assert!(
        vm.records().iter().any(|record| {
            record["event"] == "request"
                && record["method"] == "POST"
                && record["path"] == "/v1/applications/agent-timeout/versions"
                && record["status"] == 422
        }),
        "the installation must have answered the deployment with HTTP 422"
    );
    assert_eq!(versions_of(&vm, name), (1, json!(1)));
    assert_eq!(
        client.ok("vibe_show", &[name]),
        machine.run(&["show", name, "--json"]).ok_json()
    );
    client.finish();
}

#[test]
fn deploy_publishes_a_version_and_generation_consent_does_not_carry_over() {
    let vm = vm();
    let machine = deploy::signed_in(&vm);
    let mut client = Client::ready(&machine);
    client.secret = Some(machine.kept_credential(&vm));
    let name = "agent-notes";
    let project = notes_project(&machine, "mcp-notes", name);
    let dir = project.dir.to_str().unwrap();
    let args = ["--project", dir];
    let consent = "source-upload-confirmation-required";
    let ask = |client: &mut Client, command: &str, args: &[&str]| {
        let reply = client.refused(command, args);
        assert_eq!(reply["error"]["reason"], consent);
        let approval = reply["error"]["confirmation"].as_str().unwrap();
        assert!(!approval.is_empty());
        approval.to_owned()
    };
    let create = ask(&mut client, "vibe_deploy", &args);
    assert!(create.starts_with("create-"));
    assert_eq!(
        ask(
            &mut client,
            "vibe_deploy",
            &["--project", dir, "--allow-source-upload"]
        ),
        create
    );
    assert_eq!(
        ask(
            &mut client,
            "vibe_deploy",
            &["--project", dir, "--confirm-source", &create]
        ),
        create
    );
    let upload = [
        "--project",
        dir,
        "--allow-source-upload",
        "--confirm-source",
        &create,
    ];
    assert_eq!(
        vm.api_as(&blackbox::people::dana())
            .get_application(name)
            .status,
        404
    );
    let first = Deployed::of(&successful_output(&client.ok("vibe_deploy", &upload)));
    assert_eq!(first.application, name);
    assert_eq!(first.version, 1);
    assert_eq!(first.git_commit, deploy::head(&project.dir));
    let history = client.ok("vibe_pushes", &[name]);
    assert_eq!(history["pushes"][0]["git_commit"], first.git_commit);
    let existing = ask(&mut client, "vibe_deploy", &upload);
    assert!(!existing.starts_with("create-"));
    let push = ask(&mut client, "vibe_push", &[name, "--project", dir]);
    for extra in [
        &["--allow-source-upload"][..],
        &["--confirm-source", &push],
        &deploy::source_flags(&create),
    ] {
        let mut flags = vec![name, "--project", dir];
        flags.extend_from_slice(extra);
        assert_eq!(ask(&mut client, "vibe_push", &flags), push);
    }
    assert_eq!(client.ok("vibe_pushes", &[name]), history);
    assert_eq!(versions_of(&vm, name), (1, json!(1)));
    assert_eq!(
        client.ok("vibe_logs", &[name]),
        machine.run(&["logs", name, "--json"]).ok_json()
    );
    client.refused("vibe_logs", &[name, "--follow"]);
    client.ping();

    project.write("src/db/schema.ts", NOTES_SCHEMA_TS);
    let files = sql_files(&project.dir);
    let stopped = generate(&machine, &project.dir, &[]);
    stopped.json_error(3, "data-loss");
    assert_eq!(client.refused("vibe_generate", &args), stopped.json());
    assert_eq!(sql_files(&project.dir), files);
    let confirmed = ["--project", dir, "--allow-data-loss"];
    Generated::made(
        &successful_output(&client.ok("vibe_generate", &confirmed)),
        &project.dir,
    );
    commit_all(&project.dir, "drop title");
    let stopped = deploy::deploy(&machine, &project.dir, &[]);
    stopped.json_error(3, "data-loss");
    assert_eq!(client.refused("vibe_deploy", &args), stopped.json());
    assert_eq!(client.refused("vibe_deploy", &upload), stopped.json());
    let current = ask(&mut client, "vibe_deploy", &confirmed);
    assert_ne!(current, existing);
    let mut stale = confirmed.to_vec();
    stale.extend(deploy::source_flags(&existing));
    assert_eq!(ask(&mut client, "vibe_deploy", &stale), current);
    let mut stale_push = vec![name, "--project", dir];
    stale_push.extend(deploy::source_flags(&push));
    assert_ne!(ask(&mut client, "vibe_push", &stale_push), push);
    assert_eq!(client.ok("vibe_pushes", &[name]), history);
    assert_eq!(versions_of(&vm, name), (1, json!(1)));
    assert_eq!(
        deploy::own(&vm, name).column("SELECT title FROM notes WHERE id = 1"),
        ["kept title"]
    );
    let both = [
        "--project",
        dir,
        "--allow-data-loss",
        "--allow-source-upload",
        "--confirm-source",
        &current,
    ];
    let second = Deployed::of(&successful_output(&client.ok("vibe_deploy", &both)));
    assert_eq!(second.version, 2);
    assert_eq!(versions_of(&vm, name), (2, json!(2)));
    let next = commit_all(&project.dir, "Push without deploying");
    let approval = ask(&mut client, "vibe_push", &[name, "--project", dir]);
    let mut push = vec![name, "--project", dir];
    push.extend(deploy::source_flags(&approval));
    assert_eq!(client.ok("vibe_push", &push)["git_commit"], next);
    assert_eq!(
        client.ok("vibe_pushes", &[name])["pushes"][0]["git_commit"],
        next
    );
    assert_eq!(versions_of(&vm, name), (2, json!(2)));
    client.finish();
}

#[test]
fn one_dev_run_is_owned_by_the_session_until_eof() {
    let local = Local::new();
    let project = local_project(&local.machine, "agent-dev", &[]);
    let other = local_project(&local.machine, "second-dev", &[]);
    local.watch(&project.dir);
    local.watch(&other.dir);
    let mut client = Client::local(&local);
    let port = free_port();
    let event = client.ok(
        "vibe_dev",
        &[
            "--project",
            project.dir.to_str().unwrap(),
            "--port",
            &port.to_string(),
        ],
    );
    assert_eq!(event["event"], "listening");
    client.ping();
    assert!(port_open(port));
    let postgres = postmaster_of(&project.dir);
    let second = free_port();
    client.refused(
        "vibe_dev",
        &[
            "--project",
            other.dir.to_str().unwrap(),
            "--port",
            &second.to_string(),
        ],
    );
    assert!(port_open(port));
    assert!(!port_open(second));
    client.finish();
    assert_nothing_left(&local, postgres.as_ref(), port, "MCP disconnect");
}

#[test]
fn disconnect_during_check_stops_the_child_and_protocol_streams_stay_private() {
    let (_vm, machine) = blackbox::project::signed_in();
    let project = local_project(&machine, "agent-disconnect", &[]);
    // Even if cancellation is broken the stand-in sleeps only one minute.
    let bin = stand_ins(
        &machine.root().join("bin"),
        &[(
            "node",
            r#"
echo $$ > "$0.pid"
exec /bin/sleep 60"#,
        )],
    );
    let pid_file = bin.join("node.pid");
    let _cleanup = KillOnDrop(pid_file.clone());
    let path = format!("{}:{}", bin.display(), deploy::tool_path(&machine));
    let mut client = Client::start(&machine, &[("PATH", &path)]);
    client.initialize(LATEST);
    client.send(
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"vibe_check","arguments":{"args":["--project",project.dir]}
        }})
        .to_string(),
    );
    let pid = wait::until(
        "check to start node",
        Duration::from_secs(15),
        Duration::from_millis(20),
        || pids_in(&pid_file).first().copied(),
    );
    let streams: Vec<_> = (0..=2)
        .map(|fd| fs::read_link(format!("/proc/{}/fd/{fd}", client.process.pid())).unwrap())
        .collect();
    for entry in fs::read_dir(format!("/proc/{pid}/fd")).unwrap().flatten() {
        if let Ok(target) = fs::read_link(entry.path()) {
            assert!(!streams.contains(&target), "node inherited {target:?}");
        }
    }
    drop(client.input);
    let run = client.process.wait(Duration::from_secs(15));
    assert!(run.code.is_some(), "MCP did not exit on EOF during check");
    assert!(still_running_after(&[pid], Duration::from_secs(3)).is_empty());
}
