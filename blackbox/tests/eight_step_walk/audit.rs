//! The walk's credential audit: every diagnostic, answer, project file,
//! machine file, platform-database clear column and the program's log is
//! searched for connection and tool secrets, and failure messages name only
//! what kind was found and where, never a secret value or the text holding it.

use std::collections::BTreeSet;
use std::path::Path;

use blackbox::Response;
use blackbox::local;
use blackbox::postgres::Platform;
use blackbox::sessions::Installation;
use blackbox::shared_database;
use blackbox::tool::{self, Machine, Run};

pub struct Audit {
    /// Connection and platform secrets, labelled; no tool credentials here
    /// (those legitimately live on their own person's machine).
    markers: Vec<(String, String)>,
    /// `(owner, credential)` for each person's tool credential.
    tool_credentials: Vec<(String, String)>,
    /// Every command output and checked answer, labelled.
    diagnostics: Vec<(String, String)>,
    port: u16,
}

impl Audit {
    pub fn new(port: u16) -> Self {
        Self {
            markers: Vec::new(),
            tool_credentials: Vec::new(),
            diagnostics: Vec::new(),
            port,
        }
    }

    pub fn add_connection_marker(&mut self, what: &str, value: String) {
        self.markers.push((what.to_owned(), value));
    }

    pub fn add_tool_credential(&mut self, owner: &str, value: String) {
        self.tool_credentials.push((owner.to_owned(), value));
    }

    fn all_markers(&self) -> Vec<(String, String)> {
        let mut all = self.markers.clone();
        for (owner, value) in &self.tool_credentials {
            all.push((format!("{owner}'s tool credential"), value.clone()));
        }
        all
    }

    pub fn assert_texts_clear(&self, texts: &[(String, String)], context: &str) {
        let markers = self.all_markers();
        let found: Vec<String> = texts
            .iter()
            .flat_map(|(whence, text)| find_sensitive_in(&markers, self.port, whence, text))
            .collect();
        assert!(
            found.is_empty(),
            "{context}: expected no credential, role, database name, host or port in diagnostics, but found: {}",
            found.join("; ")
        );
    }

    pub fn assert_diagnostics_clear(&self, context: &str) {
        self.assert_texts_clear(&self.diagnostics, context);
    }

    fn audit_run(&mut self, run: &Run, context: &str) {
        let texts = vec![
            (format!("{context} standard output"), run.stdout.clone()),
            (format!("{context} standard error"), run.stderr.clone()),
        ];
        self.assert_texts_clear(&texts, context);
        self.diagnostics.extend(texts);
    }

    /// Audits a command's standard output and error before storing them; a
    /// failure message names only labels, never the output.
    pub fn keep_run(&mut self, run: &Run, context: &str) {
        self.audit_run(run, context);
    }

    pub fn keep_text(&mut self, label: &str, text: &str, context: &str) {
        let texts = vec![(label.to_owned(), text.to_owned())];
        self.assert_texts_clear(&texts, context);
        self.diagnostics.extend(texts);
    }

    pub fn keep_response(&mut self, response: &Response, context: &str) {
        let texts = vec![(context.to_owned(), response.text())];
        self.assert_texts_clear(&texts, context);
        self.diagnostics.extend(texts);
    }

    /// Audits one `vibe admin operation-log --json` page's raw output before
    /// any parsing or value-printing assertion can show it.
    pub fn audit_operation_log_page(&mut self, run: &Run, context: &str) {
        self.audit_run(run, context);
    }

    pub fn assert_machine_clear(&self, machine: &Machine, context: &str) {
        let mut found = Vec::new();
        for (what, value) in &self.markers {
            if value.is_empty() {
                continue;
            }
            let files = machine.files_holding(value);
            if !files.is_empty() {
                found.push(format!("{what} on the machine in {files:?}"));
            }
        }
        assert!(
            found.is_empty(),
            "{context}: expected no credential, role, database name or host kept on the machine, but found: {}",
            found.join("; ")
        );
    }

    pub fn assert_project_clear(&self, dir: &Path, context: &str) {
        let mut found = Vec::new();
        for (what, value) in self.all_markers() {
            if value.is_empty() {
                continue;
            }
            let files = local::files_holding(dir, value.as_bytes());
            if !files.is_empty() {
                found.push(format!("{what} in {files:?}"));
            }
        }
        assert!(
            found.is_empty(),
            "{context}: expected no credential, role, database name or host in project files, but found: {}",
            found.join("; ")
        );
    }

    pub fn assert_platform_db_clear(&self, platform: &Platform, context: &str) {
        let mut secrets: Vec<(String, String)> = self
            .markers
            .iter()
            .filter(|(what, _)| {
                what == "the setup credential"
                    || what == "the OIDC client secret"
                    || what == "the installation key"
                    || what == "a password"
            })
            .cloned()
            .collect();
        for (owner, value) in &self.tool_credentials {
            secrets.push((format!("{owner}'s tool credential"), value.clone()));
        }
        for (what, value) in secrets {
            let holding = tool::platform_tables_holding(platform, &value);
            assert!(
                holding.is_empty(),
                "{context}: expected the platform database not to hold {what} in clear, but these tables hold it: {holding:?}"
            );
        }
    }

    pub fn assert_program_log_clear(&self, at: &Installation, context: &str) {
        let mut values: Vec<String> = self
            .markers
            .iter()
            .map(|(_, value)| value.clone())
            .collect();
        values.extend(self.tool_credentials.iter().map(|(_, value)| value.clone()));
        values.extend(at.provider.issued());
        at.assert_none_in_log(&values, context);
    }

    /// The final audit: every diagnostic, machine, project file, platform
    /// database clear column and the program's log, plus separate and
    /// non-empty tool credentials for each person.
    pub fn assert_final(
        &self,
        at: &Installation,
        project: &Path,
        machines: &[(&str, &Machine)],
        context: &str,
    ) {
        self.assert_diagnostics_clear(context);
        for (_, machine) in machines {
            self.assert_machine_clear(machine, context);
        }
        self.assert_project_clear(project, context);

        assert_eq!(
            self.tool_credentials.len(),
            machines.len(),
            "{context}: expected one tool credential for each person"
        );
        let values: Vec<&str> = self
            .tool_credentials
            .iter()
            .map(|(_, value)| value.as_str())
            .collect();
        assert!(
            values.iter().all(|value| !value.is_empty()),
            "{context}: expected non-empty tool credentials"
        );
        let unique: BTreeSet<&str> = values.iter().copied().collect();
        assert_eq!(
            unique.len(),
            values.len(),
            "{context}: expected each person their own distinct tool credential"
        );
        for (owner, credential) in &self.tool_credentials {
            let label = format!("{owner}'s tool credential");
            let own = machines
                .iter()
                .find_map(|(who, machine)| (*who == owner).then_some(*machine))
                .unwrap_or_else(|| panic!("{context}: expected a machine for {owner}"));
            assert!(
                !own.files_holding(credential).is_empty(),
                "{context}: expected {owner}'s own machine to keep {label}"
            );
            for (other, machine) in machines {
                if *other != owner {
                    let files = machine.files_holding(credential);
                    assert!(
                        files.is_empty(),
                        "{context}: expected {label} not on {other}'s machine, found {files:?}"
                    );
                }
            }
            let project_files = local::files_holding(project, credential.as_bytes());
            assert!(
                project_files.is_empty(),
                "{context}: expected {label} not in project files, found {project_files:?}"
            );
            for (whence, text) in &self.diagnostics {
                assert!(
                    !text.contains(credential.as_str()),
                    "{context}: expected {label} not in {whence}"
                );
            }
        }

        let issued = at.provider.issued();
        for token in &issued {
            for (whence, text) in &self.diagnostics {
                assert!(
                    !text.contains(token.as_str()),
                    "{context}: expected a provider code or token not in {whence}"
                );
            }
        }
        self.assert_program_log_clear(at, context);
        self.assert_platform_db_clear(at.vm.platform(), context);
    }
}

/// Finds sensitive marker occurrences in `text`, naming only what kind and
/// where; never includes the marker's value.
fn find_sensitive_in(
    markers: &[(String, String)],
    port: u16,
    whence: &str,
    text: &str,
) -> Vec<String> {
    let mut found = Vec::new();
    for (what, value) in markers {
        if !value.is_empty() && text.contains(value.as_str()) {
            found.push(format!("{what} in {whence}"));
        }
    }
    if shared_database::find_port(text, port) {
        found.push(format!("the shared database's port in {whence}"));
    }
    found
}
