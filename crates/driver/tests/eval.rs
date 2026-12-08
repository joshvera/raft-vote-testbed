//! The evidence program's hook (`cargo xtask eval raft` in conformance-testbed): replays frozen
//! family witnesses and walks the default tier against the implementation as it stands.
//! Ignored: xtask runs it.

use std::path::{Path, PathBuf};

use harness::eval::{Plan, Subject};
use harness::{Input, Target};
use raft_driver::Cluster;
use raft_driver::generated::{Action, Driver, State, dispatch};
use serde_json::{Value, json};

const MODEL: &str = "three";
const SERVERS: [&str; 3] = ["s1", "s2", "s3"];

#[derive(Clone)]
struct Impl(Cluster);

impl Target for Impl {
    fn apply(&mut self, input: &Input) -> Result<harness::Applied, harness::DriverError> {
        let action = Action::from_step(&input.action, &input.args).map_err(harness::DriverError)?;
        Ok(
            match dispatch(&mut self.0, &action).map_err(|e| harness::DriverError(e.to_string()))? {
                raft_driver::generated::Applied::Took => harness::Applied::Took,
                raft_driver::generated::Applied::Refused(why) => harness::Applied::Refused(why),
                raft_driver::generated::Applied::Unsupported(why) => {
                    harness::Applied::Unsupported(why)
                }
            },
        )
    }

    fn observe(&self) -> Result<Value, harness::DriverError> {
        let observed = self
            .0
            .observe()
            .map_err(|e| harness::DriverError(e.to_string()))?;
        serde_json::to_value(observed).map_err(|e| harness::DriverError(e.to_string()))
    }
}

/// Every input in an observed state, as `tests/replay.rs` probes: each action for each server,
/// delivering each request sent so far.
fn every_input(observed: &Value) -> Vec<Input> {
    let input = |action: &str, args: Value| Input {
        action: format!("State::{action}"),
        args,
    };
    let mut all = vec![];
    for i in SERVERS {
        all.push(input("campaign", json!([i])));
        all.push(input("become_leader", json!([i])));
        all.push(input("client_request", json!([i])));
        for l in SERVERS {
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
    let cover = harness::cover(&spec, MODEL).expect("spock check --cover actions");
    let init: State = serde_json::from_value(cover.init).expect("an initial state");
    let make = || Impl(Cluster::init(&init).expect("start the implementation"));
    let subject = Subject {
        spec,
        model: MODEL,
        walk_model: MODEL,
        probes: &every_input,
        make: &make,
        cover_args: &[],
    };
    harness::eval::run(&subject, &Plan::read(&root()));
}
