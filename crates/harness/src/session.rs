//! How a replay asks `spock` about its run: one `spock trace --session` per thread, model and
//! binary, kept open across runs, or a `spock trace` process per question where the binary
//! has no sessions or `SPOCK_SESSION=0`. A port of conformance-testbed's harness sessions
//! (its PR 20) to this harness's text verdicts.
//!
//! A session is told the run's lines only when a question needs them, as a process per
//! question checks the run only then, so a run that has gone wrong is found at the same
//! question either way.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

use crate::{Asked, Input, Run, Verdict, ask, check, spock};

/// Asks `spock` about one replay's run.
pub(crate) struct Checker<'a> {
    spec: &'a Path,
    model: &'a str,
    session: Option<Session>,
    /// The run's lines the session has taken.
    pushed: usize,
}

/// The verdict a session's trace report gives.
fn verdict(answer: &Value) -> Result<Verdict, String> {
    match answer["outcome"]["kind"].as_str() {
        Some("took" | "matches") => Ok(Verdict::Pass),
        Some("diverges" | "invariant" | "step_property") => Ok(Verdict::Fail(answer.to_string())),
        _ => Err(format!("spock trace --session: {answer}")),
    }
}

impl<'a> Checker<'a> {
    pub(crate) fn new(spec: &'a Path, model: &'a str) -> Result<Checker<'a>, String> {
        let session = Session::take(spec, model)?;
        Ok(Checker {
            spec,
            model,
            session,
            pushed: 0,
        })
    }

    /// [`check`]'s verdict for `run` plus the line `input` took to `observed`.
    pub(crate) fn taken(
        &mut self,
        run: &Run,
        input: &Input,
        observed: &Value,
    ) -> Result<Verdict, String> {
        if self.session.is_none() {
            let mut probed = run.clone();
            probed.step(input, observed);
            return check(self.spec, self.model, &probed);
        }
        if let Some(failed) = self.sync(run)? {
            return Ok(failed);
        }
        let line = json!({ "action": input.action, "args": input.args, "state": observed });
        verdict(&self.session().ask(&json!({ "peek": line }))?)
    }

    /// [`ask`]'s answer: whether the model enables `input`, which the system refused, after
    /// `run`.
    pub(crate) fn refused(&mut self, run: &Run, input: &Input) -> Result<Asked, String> {
        if self.session.is_none() {
            let mut asked = run.clone();
            asked.step(input, &json!({}));
            return ask(self.spec, self.model, &asked);
        }
        if let Some(Verdict::Fail(why)) = self.sync(run)? {
            return Ok(Asked::PrefixFails(format!(
                "the run fails before the probe: {why}"
            )));
        }
        let answer = self
            .session()
            .ask(&json!({"enabled": {"action": input.action, "args": input.args}}))?;
        let outcome = &answer["outcome"];
        match (outcome["kind"].as_str(), outcome["holds"].as_str()) {
            (Some("enabled"), Some("none")) => Ok(Asked::Refuses),
            (Some("enabled"), Some(_)) => Ok(Asked::Enables),
            _ => Err(format!("spock trace --session: {answer}")),
        }
    }

    /// [`check`]'s verdict for the whole run.
    pub(crate) fn whole(&mut self, run: &Run) -> Result<Verdict, String> {
        if self.session.is_none() {
            return check(self.spec, self.model, run);
        }
        if let Some(failed) = self.sync(run)? {
            return Ok(failed);
        }
        verdict(&self.session().ask(&json!({"finish": true}))?)
    }

    /// Pushes the lines of `run` the session hasn't taken: a failure if one is refused.
    fn sync(&mut self, run: &Run) -> Result<Option<Verdict>, String> {
        while self.pushed < run.lines.len() {
            let line = run.lines[self.pushed].clone();
            let answer = self.session().ask(&json!({ "push": line }))?;
            if answer["outcome"]["kind"] != "took" {
                return verdict(&answer).map(Some);
            }
            self.pushed += 1;
        }
        Ok(None)
    }

    fn session(&mut self) -> &mut Session {
        self.session.as_mut().expect("a session")
    }
}

impl Drop for Checker<'_> {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            session.keep(self.spec, self.model);
        }
    }
}

type Key = (PathBuf, PathBuf, String);

thread_local! {
    static SESSIONS: RefCell<HashMap<Key, Option<Session>>> = RefCell::new(HashMap::new());
}

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Session {
    fn take(spec: &Path, model: &str) -> Result<Option<Session>, String> {
        if std::env::var_os("SPOCK_SESSION").is_some_and(|v| v == "0") {
            return Ok(None);
        }
        let key = (spock(), spec.to_path_buf(), model.to_string());
        match SESSIONS.with(|s| s.borrow_mut().remove(&key)) {
            Some(None) => {
                SESSIONS.with(|s| s.borrow_mut().insert(key, None));
                Ok(None)
            }
            Some(Some(mut session)) => match session.reset() {
                Ok(()) => Ok(Some(session)),
                Err(_) => Session::open(spec, model).map(Some),
            },
            None => match Session::open(spec, model) {
                Ok(session) => Ok(Some(session)),
                Err(_) if !Session::supported() => {
                    SESSIONS.with(|s| s.borrow_mut().insert(key, None));
                    Ok(None)
                }
                Err(e) => Err(e),
            },
        }
    }

    fn keep(self, spec: &Path, model: &str) {
        let key = (spock(), spec.to_path_buf(), model.to_string());
        SESSIONS.with(|s| s.borrow_mut().insert(key, Some(self)));
    }

    fn supported() -> bool {
        Command::new(spock())
            .args(["trace", "--help"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("--session"))
    }

    fn open(spec: &Path, model: &str) -> Result<Session, String> {
        let mut child = Command::new(spock())
            .args([
                "trace",
                "--session",
                "--require-all-fields",
                "--model",
                model,
            ])
            .arg(spec)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("running {}: {e}", spock().display()))?;
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().expect("piped"));
        let mut session = Session {
            child,
            stdin,
            stdout,
        };
        session.reset()?;
        Ok(session)
    }

    fn reset(&mut self) -> Result<(), String> {
        let answer = self.ask(&json!({"reset": true}))?;
        match answer["outcome"]["kind"].as_str() {
            Some("reset") => Ok(()),
            _ => Err(format!("spock trace --session: {answer}")),
        }
    }

    fn ask(&mut self, request: &Value) -> Result<Value, String> {
        let gone = |e: std::io::Error| format!("spock trace --session: {e}");
        let stdin = self.stdin.as_mut().expect("an open session");
        stdin
            .write_all(format!("{request}\n").as_bytes())
            .map_err(gone)?;
        let mut line = String::new();
        if self.stdout.read_line(&mut line).map_err(gone)? == 0 {
            return Err("spock trace --session exited".into());
        }
        serde_json::from_str(&line).map_err(|e| format!("spock trace --session: {e}: {line}"))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}
