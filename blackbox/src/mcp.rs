//! JSON-RPC client for the tool's MCP session.

use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::deploy::{self, DEPLOY_TIMEOUT};
use crate::dev::STOP_WAIT;
use crate::local::Local;
use crate::tool::{Machine, Running, TOOL_TIMEOUT, windows_in};
use crate::wait;
use serde_json::{Value, json};

pub const LATEST: &str = "2025-11-25";
pub const MARKER: &str = "private-input-do-not-reflect";

pub struct Client {
    input: UnixStream,
    process: Running,
    replies: usize,
    /// Once known, check that the credential stays out of replies and the
    /// full transcript, including output produced before sign-in completed.
    pub secret: Option<String>,
}

impl Client {
    pub fn start(machine: &Machine, env: &[(&str, &str)]) -> Self {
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

    pub fn ready(machine: &Machine) -> Self {
        let mut client = Self::start(machine, &[("PATH", &deploy::tool_path(machine))]);
        client.initialize(LATEST);
        client
    }

    pub fn local(local: &Local) -> Self {
        Self::start_local(local, &local.env())
    }

    pub fn local_with_git(local: &Local) -> Self {
        let mut env = local.env();
        env.push(("PATH".into(), deploy::tool_path(&local.machine)));
        Self::start_local(local, &env)
    }

    fn start_local(local: &Local, env: &[(String, String)]) -> Self {
        let vars: Vec<_> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let mut client = Self::start(&local.machine, &vars);
        client.initialize(LATEST);
        client
    }

    pub fn send(&mut self, line: &str) {
        writeln!(self.input, "{line}").expect("MCP server closed stdin or stopped reading");
    }

    pub fn read(&mut self, timeout: Duration) -> Value {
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

    pub fn rpc(&mut self, method: &str, params: &Value) -> Value {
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

    pub fn initialize(&mut self, version: &str) {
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

    pub fn ping(&mut self) {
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

    pub fn ok(&mut self, name: &str, args: &[&str]) -> Value {
        command_json(&self.call(name, args), false)
    }

    pub fn refused(&mut self, name: &str, args: &[&str]) -> Value {
        command_json(&self.call(name, args), true)
    }

    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    pub fn stdout_so_far(&self) -> String {
        self.process.stdout_so_far()
    }

    pub fn close_input(self) -> Running {
        drop(self.input);
        self.process
    }

    pub fn finish(self) {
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

pub fn command_json(result: &Value, failed: bool) -> Value {
    assert_eq!(result["isError"], failed, "{result}");
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "text");
    let body: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert!(body.is_object());
    body
}
