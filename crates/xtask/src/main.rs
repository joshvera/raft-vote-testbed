//! `cargo xtask mutants`: seeds each known Raft election bug into `crates/raft`, runs the replay
//! test, and prints which bugs the model-generated tests catch. Each file is restored after
//! its run, also when the run fails.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

struct Mutant {
    name: &'static str,
    bug: &'static str,
    file: &'static str,
    from: &'static str,
    to: &'static str,
}

const RAFT: &str = "crates/raft/src/lib.rs";

const MUTANTS: &[Mutant] = &[
    // Bugs in the `||` guards: each drops or weakens one condition of a decision.
    Mutant {
        name: "refuse-revote",
        bug: "refuses a retransmitted request from the candidate it already voted for",
        file: RAFT,
        from: "self.vote.as_ref() == Some(&m.from) || (self.vote.is_none() && self.lead.is_none());",
        to: "self.vote.is_none() && self.lead.is_none();",
    },
    Mutant {
        name: "vote-despite-leader",
        bug: "grants a vote in a term where it already follows a leader",
        file: RAFT,
        from: "|| (self.vote.is_none() && self.lead.is_none());",
        to: "|| self.vote.is_none();",
    },
    Mutant {
        name: "up-to-date-by-length",
        bug: "compares log length only, ignoring the last entry's term",
        file: RAFT,
        from: "last_term > self.last_term()\n            || (last_term == self.last_term() && last_index >= self.last_index())",
        to: "last_index >= self.last_index()",
    },
    Mutant {
        name: "up-to-date-by-term",
        bug: "compares the last entry's term only, ignoring length when terms tie",
        file: RAFT,
        from: "last_term > self.last_term()\n            || (last_term == self.last_term() && last_index >= self.last_index())",
        to: "last_term >= self.last_term()",
    },
    Mutant {
        name: "up-to-date-longer",
        bug: "with equal last terms, wants a strictly longer log (> for >=)",
        file: RAFT,
        from: "last_index >= self.last_index())",
        to: "last_index > self.last_index())",
    },
    Mutant {
        name: "higher-term-wins",
        bug: "a higher last term wins only with a log at least as long",
        file: RAFT,
        from: "last_term > self.last_term()\n",
        to: "(last_term > self.last_term() && last_index >= self.last_index())\n",
    },
    // Bugs elsewhere, for comparison.
    Mutant {
        name: "step-down-keeps-vote",
        bug: "moving to a later term keeps the old term's vote",
        file: RAFT,
        from: "self.role = Role::Follower;\n        self.vote = None;",
        to: "self.role = Role::Follower;",
    },
    Mutant {
        name: "count-stale-votes",
        bug: "a candidate counts votes granted to it in an earlier term",
        file: RAFT,
        from: "v.from == *s && v.to == self.id && v.term == self.term",
        to: "v.from == *s && v.to == self.id",
    },
    Mutant {
        name: "stale-append-accepted",
        bug: "a node follows a leader from an earlier term",
        file: RAFT,
        from: "if m.term < self.term {\n            return Err(Reject::StaleTerm);\n        }\n        if m.term > self.term {\n            self.term = m.term;",
        to: "if m.term > self.term {\n            self.term = m.term;",
    },
];

/// Puts a file back when dropped.
struct Restore {
    path: PathBuf,
    original: String,
}

impl Drop for Restore {
    fn drop(&mut self) {
        std::fs::write(&self.path, &self.original).expect("restore the mutated file");
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The replay tests, one per tier of generated behaviors.
const TIERS: &[(&str, &str)] = &[
    ("actions", "every_action_witness_conforms"),
    ("guards", "every_guard_witness_conforms"),
    ("guards strict", "every_guard_witness_conforms_strictly"),
    ("+ condition rows", "every_condition_row_conforms"),
    (
        "all probes strict",
        "every_guard_witness_conforms_strictly_under_all_probes",
    ),
];

/// Runs one replay test; true when it passes, so the mutant survives, and the witnesses
/// that failed.
fn replay(test: &str) -> (bool, String) {
    let out = Command::new(env!("CARGO"))
        .args(["test", "--quiet", "-p", "raft-driver", "--test", "replay"])
        .args(["--", "--exact", "--nocapture", test])
        .current_dir(root())
        .output()
        .expect("run cargo test");
    let log = String::from_utf8_lossy(&out.stderr);
    let caught_by: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("FAIL"))
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert!(
        out.status.success() || log.contains(" steps "),
        "the replay test didn't run:\n{log}"
    );
    (out.status.success(), caught_by.join(", "))
}

/// `cargo xtask walk SEEDS SETS STEPS...`: for each mutant, witness set (`actions`,
/// `guards`, `conditions`, comma-separated) and walk length, how many of seeds 1..=SEEDS
/// catch it with random-prefix witnesses, non-strict, and the first that does.
fn walk(seeds: u64, sets: &[String], lengths: &[u32]) -> ExitCode {
    let failing = |steps: u32, set: &str| -> Vec<u64> {
        let out = Command::new(env!("CARGO"))
            .args(["test", "--quiet", "-p", "raft-driver", "--test", "replay"])
            .args(["--", "--exact", "--nocapture", "every_walk_witness_conforms"])
            .env("WALK_SEEDS", seeds.to_string())
            .env("WALK_STEPS", steps.to_string())
            .env("WALK_SET", set)
            .current_dir(root())
            .output()
            .expect("run cargo test");
        let log = String::from_utf8_lossy(&out.stderr);
        let line = log
            .lines()
            .find_map(|l| l.strip_prefix("failing seeds: ["))
            .unwrap_or_else(|| panic!("the walk tier didn't run:\n{log}"));
        line.split(']')
            .next()
            .unwrap_or_default()
            .split(',')
            .filter_map(|s| s.parse().ok())
            .collect()
    };
    let configs: Vec<(u32, &str)> = sets
        .iter()
        .flat_map(|set| lengths.iter().map(move |&l| (l, set.as_str())))
        .collect();
    for &(steps, set) in &configs {
        let f = failing(steps, set);
        if !f.is_empty() {
            eprintln!("steps {steps} set {set}: seeds {f:?} fail without mutants");
            return ExitCode::FAILURE;
        }
        eprintln!("steps {steps} set {set}: no false alarms");
    }
    let heads: Vec<String> = configs.iter().map(|(l, s)| format!("{s} L={l}")).collect();
    println!("seeds of 1..={seeds} that catch each mutant (first catching seed)");
    println!("| mutant | {} |", heads.join(" | "));
    println!("|---|{}", "---|".repeat(configs.len()));
    for m in MUTANTS {
        let path = root().join(m.file);
        let original = std::fs::read_to_string(&path).expect("read the file to mutate");
        let _restore = Restore {
            path: path.clone(),
            original: original.clone(),
        };
        std::fs::write(&path, original.replace(m.from, m.to)).expect("write the mutant");
        let cells: Vec<String> = configs
            .iter()
            .map(|&(steps, set)| {
                let f = failing(steps, set);
                match f.first() {
                    Some(first) => format!("{}/{seeds} ({first})", f.len()),
                    None => format!("0/{seeds}"),
                }
            })
            .collect();
        println!("| {} | {} |", m.name, cells.join(" | "));
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("mutants") => {}
        Some("walk") => {
            let seeds = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(20);
            let sets: Vec<String> = args
                .get(2)
                .map_or("guards", String::as_str)
                .split(',')
                .map(str::to_string)
                .collect();
            let lengths: Vec<u32> = args[3.min(args.len())..]
                .iter()
                .filter_map(|s| s.parse().ok())
                .collect();
            return walk(seeds, &sets, if lengths.is_empty() { &[8] } else { &lengths });
        }
        _ => {
            eprintln!("usage: cargo xtask mutants | cargo xtask walk [SEEDS] [SETS] [STEPS...]");
            return ExitCode::from(2);
        }
    }
    for (_, test) in TIERS {
        if !replay(test).0 {
            eprintln!("{test} fails without mutants; fix that first");
            return ExitCode::FAILURE;
        }
    }
    let names: Vec<&str> = TIERS.iter().map(|(name, _)| *name).collect();
    println!("| mutant | bug | {} |", names.join(" | "));
    println!("|---|---|{}", "---|".repeat(TIERS.len()));
    let mut caught = vec![0; TIERS.len()];
    for m in MUTANTS {
        let path = root().join(m.file);
        let original = std::fs::read_to_string(&path).expect("read the file to mutate");
        assert_eq!(
            original.matches(m.from).count(),
            1,
            "{}: `{}` must occur once",
            m.name,
            m.from
        );
        let _restore = Restore {
            path: path.clone(),
            original: original.clone(),
        };
        std::fs::write(&path, original.replace(m.from, m.to)).expect("write the mutant");
        let mut cells = vec![];
        for (i, (_, test)) in TIERS.iter().enumerate() {
            let (survived, by) = replay(test);
            caught[i] += usize::from(!survived);
            cells.push(if survived {
                "missed".to_string()
            } else {
                format!("caught by {by}")
            });
        }
        println!("| {} | {} | {} |", m.name, m.bug, cells.join(" | "));
    }
    println!();
    for ((name, _), n) in TIERS.iter().zip(caught) {
        println!("{name}: {n} of {} mutants caught", MUTANTS.len());
    }
    ExitCode::SUCCESS
}
