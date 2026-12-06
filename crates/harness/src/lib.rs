//! The closed loop: `spock check --cover actions` gives a shortest behavior for each action,
//! a driver replays only its inputs (action and arguments) against the implementation and
//! observes the implementation's real state after each step, and `spock trace` checks the
//! observed run against the model. Predicted states are never copied into the observation.

pub mod eval;

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::Value;

/// The `spock` binary: `$SPOCK_BIN`, or `spock` on the `PATH`.
pub fn spock() -> PathBuf {
    std::env::var_os("SPOCK_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| "spock".into())
}

/// Runs `spock check ARGS --model MODEL SPEC` and parses its JSON. The output depends only on
/// the spec, the arguments and the binary, so it is kept under `target/spock-cache` and reused
/// while all three are unchanged: mutating the implementation doesn't rerun the searches.
fn check_json(spec: &Path, model: &str, args: &[&str]) -> Result<Value, String> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::fs::read(spec)
        .map_err(|e| format!("reading {}: {e}", spec.display()))?
        .hash(&mut h);
    let bin = spock();
    let stamp = std::fs::metadata(which(&bin))
        .and_then(|m| m.modified())
        .map(|t| format!("{t:?}"))
        .unwrap_or_default();
    (model, args, bin.display().to_string(), stamp).hash(&mut h);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/spock-cache");
    let path = dir.join(format!("{:016x}.json", h.finish()));
    if let Ok(text) = std::fs::read(&path) {
        if let Ok(v) = serde_json::from_slice(&text) {
            return Ok(v);
        }
    }
    let out = Command::new(&bin)
        .arg("check")
        .args(args)
        .args(["--json", "--model", model])
        .arg(spec)
        .output()
        .map_err(|e| format!("running {}: {e}", bin.display()))?;
    let report: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
        format!(
            "spock check printed no JSON ({e}): {}",
            String::from_utf8_lossy(&out.stderr)
        )
    })?;
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&path, &out.stdout);
    Ok(report)
}

/// `bin`'s path, looked up on the PATH when it has no directory.
fn which(bin: &Path) -> PathBuf {
    if bin.components().count() > 1 {
        return bin.to_path_buf();
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join(bin))
        .find(|p| p.is_file())
        .unwrap_or_else(|| bin.to_path_buf())
}

/// One step a test drives: an action's name and its arguments after `self`, as the
/// checker's JSON writes them.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Input {
    pub action: String,
    pub args: Value,
}

/// A shortest behavior of the model that ends with a step of `action`, as inputs only.
#[derive(Clone, Debug)]
pub struct Witness {
    pub action: String,
    pub inputs: Vec<Input>,
    /// An input the model disables after the last step, which the replay also tries there.
    pub probe: Option<Input>,
}

/// What the checker gave: a witness per reachable action, and the actions no behavior takes.
#[derive(Clone, Debug)]
pub struct Cover {
    /// The model's initial state, which only configures a driver (which acceptors, say);
    /// tests still observe the implementation's own initial state.
    pub init: Value,
    pub witnesses: Vec<Witness>,
    pub unreachable: Vec<String>,
    /// The model's hidden actions, or `None` from a `spock` too old to report them.
    pub hidden: Option<Vec<String>>,
}

/// Runs `spock check --cover actions --json` and keeps each witness's inputs, dropping the
/// states the model predicts.
pub fn cover(spec: &Path, model: &str) -> Result<Cover, String> {
    let report = check_json(spec, model, &["--cover", "actions"])?;
    let coverage = report
        .get("coverage")
        .ok_or_else(|| format!("no coverage in {report}"))?;
    let witnesses = coverage["actions"]
        .as_array()
        .ok_or("coverage.actions is not an array")?
        .iter()
        .map(|w| Witness {
            action: w["action"].as_str().unwrap_or_default().to_string(),
            inputs: w["trace"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|step| {
                    let action = step["action"].as_str()?.to_string();
                    Some(Input {
                        action,
                        args: step["args"].clone(),
                    })
                })
                .collect(),
            probe: None,
        })
        .collect();
    let unreachable = coverage["unreachable"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str().map(str::to_string))
        .collect();
    let init = coverage["actions"][0]["trace"][0]["state"].clone();
    Ok(Cover {
        init,
        witnesses,
        unreachable,
        hidden: coverage
            .get("hidden")
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|n| n.as_str().map(str::to_string))
                    .collect()
            }),
    })
}

/// Runs a seek model (one whose invariant is a trap, a coverage goal) and keeps the inputs
/// of its counterexample: a shortest behavior reaching the goal.
pub fn seek(spec: &Path, model: &str) -> Result<Witness, String> {
    let out = Command::new(spock())
        .args(["check", "--json", "--model", model])
        .arg(spec)
        .output()
        .map_err(|e| format!("running {}: {e}", spock().display()))?;
    let report: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
        format!(
            "spock check printed no JSON ({e}): {}",
            String::from_utf8_lossy(&out.stderr)
        )
    })?;
    let trace = report["trace"]
        .as_array()
        .ok_or_else(|| format!("{model} reached no goal: {}", report["outcome"]))?;
    Ok(Witness {
        action: model.to_string(),
        inputs: trace
            .iter()
            .filter_map(|step| {
                let action = step["action"].as_str()?.to_string();
                Some(Input {
                    action,
                    args: step["args"].clone(),
                })
            })
            .collect(),
        probe: None,
    })
}

/// Runs `spock check --cover guards --json`: for each guard of an action `next` calls, a
/// behavior to a state where that guard alone is false, and the input it then disables.
/// Guards no call of `next` can make false alone are left out.
pub fn guards(spec: &Path, model: &str) -> Result<Vec<Witness>, String> {
    let report = check_json(spec, model, &["--cover", "guards"])?;
    let input = |step: &Value| {
        Some(Input {
            action: step["action"].as_str()?.to_string(),
            args: step["args"].clone(),
        })
    };
    Ok(report["coverage"]["guards"]
        .as_array()
        .ok_or_else(|| format!("no coverage.guards in {report}"))?
        .iter()
        .filter(|g| g["status"] == "reached")
        .map(|g| Witness {
            action: format!(
                "{}#{}{}",
                g["action"].as_str().unwrap_or_default(),
                g["require"],
                g["part"]
                    .as_u64()
                    .map(|p| format!(".{p}"))
                    .unwrap_or_default()
            ),
            inputs: g["trace"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(input)
                .collect(),
            probe: input(&g["probe"]),
        })
        .collect())
}

/// Runs `spock check --cover conditions --json`: for each `require` with `||`, and each
/// quantifier body of several conditions inside a require, rows of its conditions' values
/// (Robin's Rule's N+1, replacements for unreachable ones, and MUMCUT's extra points), each
/// with a behavior to a state where the conditions take them. A row whose outcome is true ends
/// with its input as a step, which the implementation must take; one whose outcome is false
/// ends with its input as the probe, which it must refuse. Unreachable rows are left out, and
/// returned by name.
pub fn conditions(spec: &Path, model: &str) -> Result<(Vec<Witness>, Vec<String>), String> {
    let report = check_json(spec, model, &["--cover", "conditions"])?;
    let input = |step: &Value| {
        Some(Input {
            action: step["action"].as_str()?.to_string(),
            args: step["args"].clone(),
        })
    };
    let mut witnesses = vec![];
    let mut unreachable = vec![];
    for (di, d) in report["coverage"]["conditions"]
        .as_array()
        .ok_or_else(|| format!("no coverage.conditions in {report}"))?
        .iter()
        .enumerate()
    {
        for (r, row) in d["rows"].as_array().into_iter().flatten().enumerate() {
            let values: String = row["values"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| match v.as_bool() {
                    Some(true) => 'T',
                    Some(false) => 'F',
                    None => '-',
                })
                .collect();
            let name = format!(
                "{}#{}.{}:{}{}{}",
                d["action"].as_str().unwrap_or_default(),
                d["require"],
                di + 1,
                r + 1,
                values,
                if row["outcome"] == Value::Bool(true) {
                    "+"
                } else {
                    "-"
                }
            );
            if row["unreachable"] == Value::Bool(true) {
                unreachable.push(name);
                continue;
            }
            let mut inputs: Vec<Input> = row["trace"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(input)
                .collect();
            let probe = input(&row["probe"]);
            let probe = if row["outcome"] == Value::Bool(true) {
                inputs.extend(probe);
                None
            } else {
                probe
            };
            witnesses.push(Witness {
                action: name,
                inputs,
                probe,
            });
        }
    }
    Ok((witnesses, unreachable))
}

/// A run's observations: the initial one, then one after each step.
#[derive(Clone, Debug, Default)]
pub struct Run {
    lines: Vec<Value>,
}

impl Run {
    pub fn new<O: Serialize>(init: &O) -> Run {
        Run {
            lines: vec![serde_json::json!({ "action": null, "args": [], "state": init })],
        }
    }

    pub fn step<O: Serialize>(&mut self, input: &Input, observed: &O) {
        self.lines.push(serde_json::json!({
            "action": input.action, "args": input.args, "state": observed,
        }));
    }

    /// The run as JSON lines, as `spock trace` reads them.
    pub fn jsonl(&self) -> String {
        self.lines.iter().map(|l| format!("{l}\n")).collect()
    }
}

/// What a driver did with an input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    /// The system took the input, and its effects show in `observe` now.
    Took,
    /// The system refused the input and changed nothing. The reason is for people only.
    Refused(String),
    /// The driver can't give this input to the system: a witness that needs it is skipped,
    /// a probe of it is skipped, never judged.
    Unsupported(String),
}

/// The driver itself failed: never a verdict on the system. It aborts the run: `replay`
/// returns it as its error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverError(pub String);

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "driver error: {}", self.0)
    }
}

impl From<DriverError> for String {
    fn from(e: DriverError) -> String {
        e.to_string()
    }
}

/// The outcome of one witness against the implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The model has a behavior matching every observation.
    Pass,
    /// The driver can't give the system one of the witness's inputs: not judged.
    Unsupported(String),
    /// The implementation refused a step the model takes, or its observed run is not a
    /// behavior of the model.
    Fail(String),
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Verdict::Pass => write!(f, "pass"),
            Verdict::Unsupported(why) => write!(f, "skipped: {why}"),
            Verdict::Fail(why) => write!(f, "FAIL: {why}"),
        }
    }
}

/// How a test drives an implementation: apply one input, and observe its state as the
/// trace's JSON. A refusal is `Ok(Applied::Refused)`; an `Err` is the driver's own failure
/// and aborts the run.
pub trait Target: Clone {
    fn apply(&mut self, input: &Input) -> Result<Applied, DriverError>;
    fn observe(&self) -> Result<Value, DriverError>;
}

/// Strict mode reads a trace line that names a refused input and still matches as "the model
/// enables this input here". That holds only when every step is observed: with hidden actions
/// a match means "enabled in some state the run could be in", too weak to fail a test on. So
/// strict mode refuses to run on a model with hidden actions, or when `spock` can't say.
pub fn strict_allowed(spec: &Path, model: &str) -> Result<(), String> {
    // The model's hidden actions don't depend on the search, so stop it at once: a model
    // too big to search in full (or one past its types' bounds) still answers.
    let report = check_json(spec, model, &["--cover", "actions", "--max-distinct", "1"])?;
    let hidden = report
        .get("coverage")
        .and_then(|c| c.get("hidden"))
        .and_then(Value::as_array);
    match hidden.map(|names| {
        names
            .iter()
            .filter_map(|n| n.as_str().map(str::to_string))
            .collect::<Vec<_>>()
    }) {
        None => Err(format!(
            "strict mode needs `spock check --cover actions` to list the model's hidden \
             actions, and {} doesn't; use a newer test-generation build",
            spock().display()
        )),
        Some(hidden) if !hidden.is_empty() => Err(format!(
            "strict mode is exact only for fully observed runs, and model {model} hides {}",
            hidden.join(", ")
        )),
        Some(_) => Ok(()),
    }
}

/// Replays `witness` against `target`. With `probes`, also tries the inputs `probes` gives
/// for each state the run reaches (from its observation): one the implementation refuses is fine (the model refuses it, or
/// the implementation is merely incomplete) as long as it changes nothing, and one it takes must be a step the model takes,
/// with that action and arguments. `seen` skips probes already checked from the same
/// observed state. With `strict`, a refused probe fails when the model enables it there.
pub fn replay<T: Target>(
    spec: &Path,
    model: &str,
    mut target: T,
    witness: &Witness,
    probes: &dyn Fn(&Value) -> Vec<Input>,
    strict: bool,
    seen: &mut std::collections::HashSet<String>,
) -> Result<Verdict, String> {
    if strict {
        strict_allowed(spec, model)?;
    }
    let mut run = Run::new(&target.observe()?);
    let mut probe = |target: &T, run: &Run, probes: &[Input]| -> Result<Option<Verdict>, String> {
        let before = target.observe()?;
        for input in probes {
            let key = format!("{}|{}|{}", before, input.action, input.args);
            if !seen.insert(key) {
                continue;
            }
            let mut t = target.clone();
            match t.apply(input)? {
                Applied::Took => {}
                Applied::Unsupported(_) => continue,
                Applied::Refused(_) => {
                    // A refusal must have no effect, as Jepsen asks of a failed operation.
                    if t.observe()? != before {
                        return Ok(Some(Verdict::Fail(format!(
                            "refused {} {} after step {} but changed its state",
                            input.action,
                            input.args,
                            run.lines.len() - 1
                        ))));
                    }
                    // Strict: the model must not enable what the implementation refused. A
                    // line with the action and arguments and no state asks just that, as
                    // `spock trace` reads a field left out as unknown.
                    if strict {
                        let mut asked = run.clone();
                        asked.step(input, &serde_json::json!({}));
                        match ask(spec, model, &asked)? {
                            Asked::Refuses => {}
                            Asked::Enables => {
                                return Ok(Some(Verdict::Fail(format!(
                                    "refused {} {} after step {}, which the model enables",
                                    input.action,
                                    input.args,
                                    run.lines.len() - 1
                                ))));
                            }
                            // The run before the probe already fails: that is the failure,
                            // not the probe's.
                            Asked::PrefixFails(why) => return Ok(Some(Verdict::Fail(why))),
                        }
                    }
                    continue;
                }
            }
            let mut probed = run.clone();
            probed.step(input, &t.observe()?);
            if let Verdict::Fail(why) = check(spec, model, &probed)? {
                let at = run.lines.len() - 1;
                return Ok(Some(Verdict::Fail(format!(
                    "took {} {} after step {at}, which the model refuses: {why}",
                    input.action, input.args
                ))));
            }
        }
        Ok(None)
    };
    if let Some(fail) = probe(&target, &run, &probes(&target.observe()?))? {
        return Ok(fail);
    }
    for input in &witness.inputs {
        match target.apply(input)? {
            Applied::Took => {}
            Applied::Refused(why) => {
                return Ok(Verdict::Fail(format!(
                    "refused {} {}: {why}",
                    input.action, input.args
                )));
            }
            Applied::Unsupported(why) => {
                return Ok(Verdict::Unsupported(format!(
                    "{} {}: {why}",
                    input.action, input.args
                )));
            }
        }
        run.step(input, &target.observe()?);
        if let Some(fail) = probe(&target, &run, &probes(&target.observe()?))? {
            return Ok(fail);
        }
    }
    if let Some(fail) = probe(&target, &run, witness.probe.as_slice())? {
        return Ok(fail);
    }
    check(spec, model, &run)
}

/// What the model says of a refused input, asked as a run's last line with no state.
enum Asked {
    /// A step matches the line, even one that then breaks an invariant.
    Enables,
    /// No step matches it.
    Refuses,
    /// The run fails before that line.
    PrefixFails(String),
}

fn ask(spec: &Path, model: &str, asked: &Run) -> Result<Asked, String> {
    let mut child = Command::new(spock())
        .args(["trace", "--require-all-fields", "--json", "--model", model])
        .arg(spec)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("running {}: {e}", spock().display()))?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(asked.jsonl().as_bytes())
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let report: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
        format!(
            "spock trace exited {:?} with no JSON ({e}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        )
    })?;
    let outcome = &report["outcome"];
    let last = asked.lines.len() as u64;
    match (
        out.status.code(),
        outcome["kind"].as_str(),
        outcome["line"].as_u64(),
    ) {
        (Some(0), Some("matches"), _) => Ok(Asked::Enables),
        (Some(12 | 13), Some("invariant" | "step_property"), Some(line)) if line == last => {
            Ok(Asked::Enables)
        }
        (Some(14), Some("diverges"), Some(line)) if line == last => Ok(Asked::Refuses),
        (Some(12..=14), _, Some(line)) if line < last => Ok(Asked::PrefixFails(format!(
            "the run fails at line {line}, before the probe: {outcome}"
        ))),
        (code, _, _) => Err(format!("spock trace exited {code:?}: {outcome}")),
    }
}

/// Runs `spock trace --require-all-fields` on `run`.
pub fn check(spec: &Path, model: &str, run: &Run) -> Result<Verdict, String> {
    let mut child = Command::new(spock())
        .args(["trace", "--require-all-fields", "--model", model])
        .arg(spec)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("running {}: {e}", spock().display()))?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(run.jsonl().as_bytes())
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    match out.status.code() {
        Some(0) => Ok(Verdict::Pass),
        Some(12..=16) => Ok(Verdict::Fail(
            String::from_utf8_lossy(&out.stdout).trim().to_string()
                + &String::from_utf8_lossy(&out.stderr),
        )),
        code => Err(format!(
            "spock trace exited {code:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )),
    }
}
