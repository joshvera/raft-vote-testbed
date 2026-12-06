//! Replays behaviors the checker generates against the implementation and checks what it
//! observed with `spock trace`. Needs `spock` on the PATH or `$SPOCK_BIN`, built from the
//! `cover-conditions` branch of joshvera/spock.
//!
//! Tiers, each adding to the last:
//! - actions: a shortest behavior ending in each action (`--cover actions`);
//! - guards: one per `require`, ending where it alone is false, then the input it refuses
//!   (`--cover requires`, which treats `a || b` as one condition);
//! - conditions: one per row of each `require` with `||` (`--cover conditions`), ending with
//!   the input taken (outcome true) or refused (outcome false);
//! - all probes, strict: the guards tier, with every input tried after every step and a
//!   refusal of an input the model enables failing. Exhaustive along each path, and a
//!   reference for what targeted rows can't see.

use std::collections::HashSet;
use std::path::PathBuf;

use harness::{Input, Target, Verdict, Witness};
use raft_driver::Cluster;
use raft_driver::generated::{Action, Driver, State, dispatch};
use serde_json::{Value, json};

const MODEL: &str = "three";
const SERVERS: [&str; 3] = ["s1", "s2", "s3"];

fn spec() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../specs/raft_vote.spock")
}

#[derive(Clone)]
struct Impl(Cluster);

impl Target for Impl {
    fn apply(&mut self, input: &Input) -> Result<(), String> {
        let action = Action::from_step(&input.action, &input.args)?;
        dispatch(&mut self.0, &action)
    }

    fn observe(&self) -> Value {
        serde_json::to_value(self.0.observe()).unwrap()
    }
}

fn none(_: &Value) -> Vec<Input> {
    vec![]
}

/// Every input in an observed state: each action for each server, delivering each request
/// sent so far. (A request never sent is the environment's to refuse, so it isn't a test.)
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

fn run(
    witnesses: &[Witness],
    init: &State,
    probes: &dyn Fn(&Value) -> Vec<Input>,
    strict: bool,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut failed = vec![];
    for w in witnesses {
        let target = Impl(Cluster::init(init).expect("start the implementation"));
        let verdict =
            harness::replay(&spec(), MODEL, target, w, probes, strict, &mut seen).expect("spock");
        eprintln!("{:<32} {} steps  {verdict}", w.action, w.inputs.len());
        if verdict != Verdict::Pass {
            failed.push(w.action.clone());
        }
    }
    failed
}

fn actions() -> (State, Vec<Witness>) {
    let cover = harness::cover(&spec(), MODEL).expect("spock check --cover actions");
    assert!(
        cover.unreachable.is_empty(),
        "unreachable: {:?}",
        cover.unreachable
    );
    let init: State = serde_json::from_value(cover.init.clone()).expect("an initial state");
    (init, cover.witnesses)
}

fn guards() -> (State, Vec<Witness>) {
    let (init, mut witnesses) = actions();
    witnesses.extend(harness::guards(&spec(), MODEL).expect("spock check --cover requires"));
    (init, witnesses)
}

fn conditions() -> (State, Vec<Witness>) {
    let (init, mut witnesses) = guards();
    let (rows, unreachable) =
        harness::conditions(&spec(), MODEL).expect("spock check --cover conditions");
    eprintln!("unreachable rows: {unreachable:?}");
    witnesses.extend(rows);
    (init, witnesses)
}

#[test]
fn every_action_witness_conforms() {
    let (init, witnesses) = actions();
    let failed = run(&witnesses, &init, &none, false);
    assert!(failed.is_empty(), "failed: {failed:?}");
}

#[test]
fn every_guard_witness_conforms() {
    let (init, witnesses) = guards();
    let failed = run(&witnesses, &init, &none, false);
    assert!(failed.is_empty(), "failed: {failed:?}");
}

#[test]
fn every_guard_witness_conforms_strictly() {
    let (init, witnesses) = guards();
    let failed = run(&witnesses, &init, &none, true);
    assert!(failed.is_empty(), "failed: {failed:?}");
}

#[test]
fn every_condition_row_conforms() {
    let (init, witnesses) = conditions();
    let failed = run(&witnesses, &init, &none, false);
    assert!(failed.is_empty(), "failed: {failed:?}");
}

#[test]
fn every_guard_witness_conforms_strictly_under_all_probes() {
    let (init, witnesses) = guards();
    let failed = run(&witnesses, &init, &every_input, true);
    assert!(failed.is_empty(), "failed: {failed:?}");
}

/// The random-prefix tier: for each seed, every witness of `WALK_SET` (`actions`, `guards`
/// or `conditions`, each adding to the last; default `guards`), each a seeded random walk of
/// `WALK_STEPS` steps (default 8) then a shortest suffix to its goal (`--walk-seed`).
/// Seeds 1..=`WALK_SEEDS` (default 10). Runs every seed, then fails naming the seeds that
/// failed.
#[test]
fn every_walk_witness_conforms() {
    let env = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let (seeds, steps) = (env("WALK_SEEDS", 10), env("WALK_STEPS", 8) as u32);
    let set = std::env::var("WALK_SET").unwrap_or_else(|_| "guards".into());
    let mut failing = vec![];
    for seed in 1..=seeds {
        let started = std::time::Instant::now();
        let extra = harness::walk_args(seed, steps);
        let cover =
            harness::cover_with(&spec(), MODEL, &extra).expect("spock check --cover actions");
        let init: State = serde_json::from_value(cover.init.clone()).expect("an initial state");
        let mut witnesses = cover.witnesses;
        if set != "actions" {
            witnesses.extend(
                harness::guards_with(&spec(), MODEL, &extra).expect("spock check --cover requires"),
            );
        }
        if set == "conditions" {
            let (rows, _) = harness::conditions_with(&spec(), MODEL, &extra)
                .expect("spock check --cover conditions");
            witnesses.extend(rows);
        }
        let generated = started.elapsed();
        let failed = run(&witnesses, &init, &none, false);
        eprintln!(
            "seed {seed}: {} witnesses, {} steps, generated in {:.2?}, total {:.2?}",
            witnesses.len(),
            witnesses.iter().map(|w| w.inputs.len()).sum::<usize>(),
            generated,
            started.elapsed()
        );
        if !failed.is_empty() {
            eprintln!("seed {seed} caught by {failed:?}");
            failing.push(seed);
        }
    }
    let list: Vec<String> = failing.iter().map(u64::to_string).collect();
    eprintln!("failing seeds: [{}] of {seeds}", list.join(","));
    assert!(failing.is_empty(), "steps {steps}: seeds {failing:?} failed");
}

#[test]
fn generated_code_is_current() {
    let out = std::process::Command::new(harness::spock())
        .args(["types", "--lang", "rust", "--model", MODEL])
        .arg(spec())
        .output()
        .expect("run spock types");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let checked_in = include_str!("../src/generated.rs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        checked_in,
        "regenerate src/generated.rs"
    );
}
