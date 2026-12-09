//! The evidence program's hook (`cargo xtask eval raft` in conformance-testbed): replays frozen
//! family witnesses and walks the default tier against the implementation as it stands.
//! Ignored: xtask runs it.

use std::path::{Path, PathBuf};

use harness::eval::{Plan, Subject};
use harness::{Input, Target};
use raft_driver::Cluster;
use raft_driver::generated::{Action, Driver, State, dispatch};
use serde_json::{Value, json};

/// The model the tier runs on unless the plan names another (eval/sizes/PREREG.md in
/// conformance-testbed: `model` for the initial state, `walk_model` for walks and replays).
const MODEL: &str = "three";

#[derive(Clone)]
struct Impl(Cluster);

impl Target for Impl {
    fn apply(&mut self, input: &Input) -> Result<harness::Applied, harness::DriverError> {
        let action = Action::from_step(&input.action, &input.args).map_err(harness::DriverError)?;
        Ok(
            match dispatch(&mut self.0, &action).map_err(|e| harness::DriverError(e.0))? {
                raft_driver::generated::Applied::Took => harness::Applied::Took,
                raft_driver::generated::Applied::Refused(why) => harness::Applied::Refused(why),
                raft_driver::generated::Applied::Unsupported(why) => {
                    harness::Applied::Unsupported(why)
                }
            },
        )
    }

    fn observe(&self) -> Result<Value, harness::DriverError> {
        let observed = self.0.observe().map_err(|e| harness::DriverError(e.0))?;
        serde_json::to_value(observed).map_err(|e| harness::DriverError(e.to_string()))
    }
}

/// Every input in an observed state, as `tests/replay.rs` probes: each action for each of the
/// model's `servers`, delivering each request sent so far.
fn every_input(servers: &[String], observed: &Value) -> Vec<Input> {
    let input = |action: &str, args: Value| Input {
        action: format!("State::{action}"),
        args,
    };
    let mut all = vec![];
    for i in servers {
        all.push(input("campaign", json!([i])));
        all.push(input("become_leader", json!([i])));
        all.push(input("client_request", json!([i])));
        for l in servers {
            all.push(input("replicate", json!([l, i])));
        }
        for m in observed["requests"].as_array().into_iter().flatten() {
            all.push(input("observe_term", json!([i, m])));
            all.push(input("grant_vote", json!([i, m])));
        }
    }
    all
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
#[ignore = "cargo xtask eval runs it"]
fn eval() {
    let spec = root().join("specs/raft_vote.spock");
    let raw: Value = serde_json::from_str(
        &std::fs::read_to_string(root().join("eval-plan.json")).expect("read eval-plan.json"),
    )
    .expect("eval-plan.json is JSON");
    let init_model = raw["model"].as_str().unwrap_or(MODEL);
    let walk_model = raw["walk_model"].as_str().unwrap_or(MODEL);
    let cover = harness::cover(&spec, init_model).expect("spock check --cover actions");
    let servers: Vec<String> = cover.init["term"]
        .as_array()
        .expect("term is a map")
        .iter()
        .map(|kv| kv[0].as_str().expect("a server").to_string())
        .collect();
    let init: State = serde_json::from_value(cover.init).expect("an initial state");
    let make = || Impl(Cluster::init(&init).expect("start the implementation"));
    let probes = move |observed: &Value| every_input(&servers, observed);
    let subject = Subject {
        spec,
        model: walk_model,
        walk_model,
        probes: &probes,
        make: &make,
        cover_args: &[],
    };
    harness::eval::run(&subject, &Plan::read(&root()));
}
