//! A port of conformance-testbed's `harness::eval` to this harness (state-dependent probes,
//! text failures), writing the same records, so its `cargo xtask eval` drives both.
//!
//! The evidence program's per-run work (plan Phase 3a): what `cargo xtask eval` asks a driver's
//! `tests/eval.rs` to do, in one process, on the implementation as it stands (clean, or with
//! one mutant applied by xtask in a scratch copy).
//!
//! Two modes, both reading an [`Plan`] that xtask writes to `eval-plan.json` at the workspace
//! root:
//!
//! - `measure` (clean tree): generates every family's witnesses with `spock check --cover`,
//!   timing the search, writes them to `witnesses/FAMILY.json`, replays them, and walks the
//!   default tier. The times set each family's budget; any failure here is a false alarm.
//! - `mutant`: replays the frozen witnesses of each family, then walks the default tier, seed
//!   by seed, stopping a seed at its first failing walk.
//!
//! Every record is appended to the plan's `out` file as one JSON line as soon as it is known,
//! so a run that xtask kills for taking too long still says how far it got.
//!
//! The rule these records feed is pre-registered in `eval/RULE.md`; nothing here decides.

use std::collections::HashSet;
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Input, Target, Verdict, Witness};

/// A family of generated tests: one `spock check --cover` mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    Actions,
    Guards,
    Writes,
    Conditions,
}

impl Family {
    pub const ALL: [Family; 4] = [
        Family::Actions,
        Family::Guards,
        Family::Writes,
        Family::Conditions,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Family::Actions => "actions",
            Family::Guards => "guards",
            Family::Writes => "writes",
            Family::Conditions => "conditions",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Measure,
    Mutant,
    /// Times replays on the clean tree (run 3c's replay times, eval/RULE.md v4, item 14):
    /// each frozen family and each corpus, one after another, `repeat` times. No walks.
    Time,
}

/// A saved corpus of walks replayed as tests (run 3c's R, eval/RULE.md v4, item 14): walk
/// seeds of the walk model, each walked with `steps` and `weights` and replayed strictly.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Corpus {
    pub name: String,
    pub walks: Vec<u64>,
    pub steps: u32,
    #[serde(default)]
    pub weights: Vec<(String, u32)>,
}

/// What one eval process does. Written by `cargo xtask eval`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub mode: Mode,
    /// The JSONL file records are appended to.
    pub out: PathBuf,
    /// Where `measure` writes each family's witnesses and `mutant` reads them.
    pub witnesses: PathBuf,
    pub families: Vec<Family>,
    /// The default tier's seeds.
    pub seeds: Vec<u64>,
    /// The default tier's walks per seed at the base budget.
    pub walks: u32,
    /// Extra walks per seed each family buys the default (its cost over one walk's), in the
    /// `mutant` mode; a seed stops at its first failing walk, or after `walks` plus the most
    /// extra walks of any family that failed on this mutant.
    #[serde(default)]
    pub extra: Vec<(Family, u32)>,
    /// The most steps of one walk.
    pub steps: u32,
    /// How many seeds `measure` walks at once, each on its own thread (default 1). Above 1
    /// only on a machine with that many idle cores, so each walk's time is still its own.
    #[serde(default)]
    pub measure_threads: Option<usize>,
    /// In `mutant` mode, generate each family's witnesses from the spec as it is (a wrong
    /// model, for a spec mutant) instead of reading the clean run's.
    #[serde(default)]
    pub regenerate: bool,
    /// Walk weights, `(action, weight)`, passed to `spock walk --weight` (run 3c's W60).
    #[serde(default)]
    pub weights: Vec<(String, u32)>,
    /// Walks per seed in `mutant` mode, overriding `walks` plus the killers' extra walks.
    #[serde(default)]
    pub walk_limit: Option<u32>,
    /// Whether `mutant` mode also runs the plain walks tier (no probes, not strict).
    #[serde(default = "yes")]
    pub plain: bool,
    /// Run 3c's S60 arm: the walk model's actions in declaration order; each walk then draws
    /// its own mask, weights and length from its walk seed ([`swarm`]).
    #[serde(default)]
    pub swarm: Vec<String>,
    /// Corpora `mutant` mode replays (once, after the families) and `time` mode times.
    #[serde(default)]
    pub corpora: Vec<Corpus>,
    /// How many times `time` mode replays each family and corpus.
    #[serde(default)]
    pub repeat: Option<u32>,
}

fn yes() -> bool {
    true
}

impl Plan {
    /// The plan at `root/eval-plan.json`.
    pub fn read(root: &Path) -> Plan {
        let path = root.join("eval-plan.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}; run `cargo xtask eval`", path.display()));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }
}

/// What the eval knows of a driver: its spec and models, its inputs, and how to start it.
pub struct Subject<'a, T: Target> {
    pub spec: PathBuf,
    /// The model `--cover` searches and family witnesses replay against.
    pub model: &'a str,
    /// The model the default tier walks and its walks replay against.
    pub walk_model: &'a str,
    /// The inputs strict probing tries in a state, from its observation.
    pub probes: &'a (dyn Fn(&Value) -> Vec<Input> + Sync),
    pub make: &'a (dyn Fn() -> T + Sync),
    /// Extra `spock check` arguments per family (a `--max-distinct` for a big model).
    pub cover_args: &'a [(Family, &'a [&'a str])],
}

/// One generated test, as frozen on disk.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frozen {
    /// Which goal it reaches, as the family names it.
    pub id: String,
    /// What the rule counts it under: the family, or for writes the operator (`op`).
    pub group: String,
    pub inputs: Vec<Input>,
    pub probe: Option<Input>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrozenFamily {
    pub family: Family,
    pub model: String,
    /// Wall time of the `spock check --cover` search that generated it.
    pub gen_seconds: f64,
    pub witnesses: Vec<Frozen>,
}

impl<'de> Deserialize<'de> for Input {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Input, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            action: String,
            args: Value,
        }
        let Raw { action, args } = Raw::deserialize(d)?;
        Ok(Input { action, args })
    }
}

/// How one replay ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Pass,
    /// The observed run is not a behavior of the model, or a probe failed.
    Fail {
        signature: String,
        at: usize,
    },
    /// The implementation or its driver panicked: a test would fail too.
    Panic {
        message: String,
    },
    /// `spock` or the harness failed; says nothing of the implementation.
    Error {
        message: String,
    },
}

impl Outcome {
    pub fn kills(&self) -> bool {
        matches!(self, Outcome::Fail { .. } | Outcome::Panic { .. })
    }
}

struct Sink(std::fs::File);

impl Sink {
    fn open(path: &Path) -> Sink {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("create the records' directory");
        }
        Sink(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap_or_else(|e| panic!("open {}: {e}", path.display())),
        )
    }

    fn emit(&mut self, record: Value) {
        writeln!(self.0, "{record}").expect("write a record");
        self.0.flush().expect("flush a record");
    }
}

/// Replays `w`, catching a panic as a kill.
fn replay_one<T: Target>(
    s: &Subject<T>,
    model: &str,
    w: &Witness,
    seen: &mut HashSet<String>,
) -> Outcome {
    replay_with(s, model, w, seen, true)
}

/// [`replay_one`]; `probing: false` replays the inputs alone, not strictly (the walks tier).
fn replay_with<T: Target>(
    s: &Subject<T>,
    model: &str,
    w: &Witness,
    seen: &mut HashSet<String>,
    probing: bool,
) -> Outcome {
    let target = match std::panic::catch_unwind(AssertUnwindSafe(|| (s.make)())) {
        Ok(t) => t,
        Err(p) => return panic_outcome(p),
    };
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if probing {
            crate::replay(&s.spec, model, target, w, s.probes, true, seen)
        } else {
            crate::replay(&s.spec, model, target, w, &|_: &Value| vec![], false, seen)
        }
    }));
    match result {
        Ok(Ok(Verdict::Pass)) => Outcome::Pass,
        Ok(Ok(Verdict::Fail(why))) => Outcome::Fail {
            // This harness's failures are text; the rule needs only that it failed.
            signature: why.chars().take(300).collect(),
            at: 0,
        },
        // The driver could not run a step: says nothing of the implementation.
        Ok(Ok(Verdict::Unsupported(why))) => Outcome::Error {
            message: format!("unsupported: {why}"),
        },
        Ok(Err(message)) => Outcome::Error { message },
        Err(p) => panic_outcome(p),
    }
}

fn panic_outcome(p: Box<dyn std::any::Any + Send>) -> Outcome {
    let message = p
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_else(|| "a panic".into());
    Outcome::Panic { message }
}

fn input(step: &Value) -> Option<Input> {
    Some(Input {
        action: step["action"].as_str()?.to_string(),
        args: step["args"].clone(),
    })
}

fn steps_of(trace: &Value) -> Vec<Input> {
    trace
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(input)
        .collect()
}

/// A case file as a witness: the inputs it expects taken, then, when its last input is one it
/// expects refused, that input as the probe. A hidden step (`drivable: false`, an input
/// expected either way) no driver can be told to take, so it is an error.
fn case_witness(id: String, group: String, case: &Value) -> Result<Frozen, String> {
    if case["drivable"] == false {
        return Err(format!("case {id} goes through a hidden step"));
    }
    let all = case["inputs"]
        .as_array()
        .ok_or_else(|| format!("case {id} has no inputs"))?;
    let mut inputs = Vec::new();
    let mut probe = None;
    for (i, step) in all.iter().enumerate() {
        let input = Input {
            action: step["action"]
                .as_str()
                .ok_or_else(|| format!("input {i} of case {id} has no action"))?
                .to_string(),
            args: step["args"].clone(),
        };
        match step["expect"].as_str() {
            Some("taken") => inputs.push(input),
            Some("refused") if i + 1 == all.len() => probe = Some(input),
            other => return Err(format!("input {i} of case {id} expects {other:?}")),
        }
    }
    Ok(Frozen {
        id,
        group,
        inputs,
        probe,
    })
}

/// Runs `spock check --cover FAMILY --cases DIR` into a fresh DIR, timing it, and freezes
/// each reached goal of that family as a witness named `ACTION#ID` by its goal's id. Writes
/// are grouped by their wrong version (`writes:old value kept`, ...), the operator the rule
/// counts. Other goals (unreachable, or cut off by a budget the hook set) have no case.
fn generate<T: Target>(s: &Subject<T>, family: Family) -> Result<FrozenFamily, String> {
    let extra: Vec<&str> = s
        .cover_args
        .iter()
        .filter(|(f, _)| *f == family)
        .flat_map(|(_, a)| a.iter().copied())
        .collect();
    let dir = std::env::temp_dir().join(format!(
        "spock-eval-{}-{}-{}",
        std::process::id(),
        s.model,
        family.name()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let started = Instant::now();
    let out = Command::new(crate::spock())
        .args(["check", "--cover", family.name(), "--model", s.model])
        .args(&extra)
        .arg("--cases")
        .arg(&dir)
        .arg(&s.spec)
        .output()
        .map_err(|e| format!("running spock check: {e}"))?;
    let gen_seconds = started.elapsed().as_secs_f64();
    // 0, or 20 when a budget the hook set stopped the search.
    if !matches!(out.status.code(), Some(0 | 20)) {
        return Err(format!(
            "spock check --cover {} --cases exited {:?}: {}",
            family.name(),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let read = |path: &Path| -> Result<Value, String> {
        let text = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        serde_json::from_slice(&text).map_err(|e| format!("reading {}: {e}", path.display()))
    };
    let manifest = read(&dir.join("goals.json"))?;
    let goals = manifest["goals"]
        .as_array()
        .ok_or("goals.json has no goals")?;
    let kind = match family {
        Family::Actions => "action",
        Family::Guards => "guard",
        Family::Writes => "write",
        Family::Conditions => "condition",
    };
    let mut witnesses = Vec::new();
    for goal in goals.iter().filter(|g| g["family"] == kind) {
        let Some(case) = goal["case"].as_str() else {
            continue;
        };
        let id = format!(
            "{}#{}",
            goal["action"].as_str().unwrap_or_default(),
            goal["id"].as_str().unwrap_or_default()
        );
        let group = match family {
            Family::Writes => format!(
                "writes:{}",
                goal["describes"]["with"].as_str().unwrap_or("unknown")
            ),
            _ => family.name().to_string(),
        };
        witnesses.push(case_witness(id, group, &read(&dir.join(case))?)?);
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(FrozenFamily {
        family,
        model: s.model.to_string(),
        gen_seconds,
        witnesses,
    })
}

fn family_path(dir: &Path, family: Family) -> PathBuf {
    dir.join(format!("{}.json", family.name()))
}

/// Replays a family's witnesses; true when one of them kills.
fn replay_family<T: Target>(
    s: &Subject<T>,
    frozen: &FrozenFamily,
    mutant: bool,
    sink: &mut Sink,
) -> bool {
    // This harness marks a probe seen before checking it, so a probe that failed for one group
    // must not be skipped by the next: one set per group.
    let mut seen: std::collections::HashMap<String, HashSet<String>> = Default::default();
    let mut killed = false;
    // A group that killed needs no more of its witnesses on a mutant; the clean run times them
    // all.
    let mut done: HashSet<&str> = HashSet::new();
    for w in &frozen.witnesses {
        if mutant && done.contains(w.group.as_str()) {
            continue;
        }
        let witness = Witness {
            action: w.id.clone(),
            inputs: w.inputs.clone(),
            probe: w.probe.clone(),
        };
        let started = Instant::now();
        let seen = seen.entry(w.group.clone()).or_default();
        let outcome = replay_one(s, &frozen.model, &witness, seen);
        killed |= outcome.kills();
        if outcome.kills() {
            done.insert(&w.group);
        }
        eprintln!("{:<12} {:<40} {:?}", frozen.family.name(), w.id, outcome);
        sink.emit(json!({
            "kind": "witness",
            "family": frozen.family,
            "group": w.group,
            "id": w.id,
            "length": w.inputs.len(),
            "seconds": started.elapsed().as_secs_f64(),
            "result": outcome,
        }));
    }
    killed
}

/// `mutant` mode's families: every witness of every family on every core. A group that killed
/// needs no more of its witnesses. Returns the families that killed.
fn replay_families_parallel<T: Target>(
    s: &Subject<T>,
    families: &[FrozenFamily],
    sink: &std::sync::Mutex<Sink>,
) -> Vec<Family> {
    let work: Vec<(&FrozenFamily, &Frozen)> = families
        .iter()
        .flat_map(|f| f.witnesses.iter().map(move |w| (f, w)))
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let killed: std::sync::Mutex<HashSet<String>> = Default::default();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                // Per group: a harness that marks a probe seen before checking it must not let
                // one group's failing probe pass for another.
                let mut seen: std::collections::HashMap<String, HashSet<String>> =
                    Default::default();
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((f, w)) = work.get(i) else { break };
                    if killed.lock().unwrap().contains(&w.group) {
                        continue;
                    }
                    let witness = Witness {
                        action: w.id.clone(),
                        inputs: w.inputs.clone(),
                        probe: w.probe.clone(),
                    };
                    let started = Instant::now();
                    let outcome = replay_one(
                        s,
                        &f.model,
                        &witness,
                        seen.entry(w.group.clone()).or_default(),
                    );
                    if outcome.kills() {
                        let mut k = killed.lock().unwrap();
                        k.insert(w.group.clone());
                        k.insert(f.family.name().to_string());
                    }
                    sink.lock().unwrap().emit(json!({
                        "kind": "witness",
                        "family": f.family,
                        "group": w.group,
                        "id": w.id,
                        "length": w.inputs.len(),
                        "seconds": started.elapsed().as_secs_f64(),
                        "result": outcome,
                    }));
                }
            });
        }
    });
    let killed = killed.into_inner().unwrap();
    families
        .iter()
        .map(|f| f.family)
        .filter(|f| killed.contains(f.name()))
        .collect()
}

/// `spock walk --json`: a seeded random walk through `model`, as inputs.
pub fn walk(spec: &Path, model: &str, seed: u64, steps: u32) -> Result<Vec<Input>, String> {
    walk_weighted(spec, model, seed, steps, &[])
}

/// `walk` with `spock walk --weight ACTION=N` for each of `weights`.
pub fn walk_weighted(
    spec: &Path,
    model: &str,
    seed: u64,
    steps: u32,
    weights: &[(String, u32)],
) -> Result<Vec<Input>, String> {
    let out = Command::new(crate::spock())
        .args([
            "walk",
            "--json",
            "--model",
            model,
            "--seed",
            &seed.to_string(),
        ])
        .args(["--steps", &steps.to_string()])
        .args(
            weights
                .iter()
                .flat_map(|(a, n)| ["--weight".to_string(), format!("{a}={n}")]),
        )
        .arg(spec)
        .output()
        .map_err(|e| format!("running spock walk: {e}"))?;
    let report: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
        format!(
            "spock walk printed no JSON ({e}): {}",
            String::from_utf8_lossy(&out.stderr)
        )
    })?;
    Ok(steps_of(&report["trace"]))
}

/// The seed `spock walk` gets for walk `k` of default seed `seed`.
pub fn walk_seed(seed: u64, k: u32) -> u64 {
    seed * 1_000_000 + u64::from(k)
}

/// The most walks one seed may take (conformance-testbed's harness, run 3c).
pub const MAX_WALKS: u32 = 999;

/// SplitMix64, as conformance-testbed's harness (run 3c).
pub struct SplitMix64(pub u64);

impl SplitMix64 {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn draw(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// One S60 walk's weights and length, from its walk seed (conformance-testbed's
/// `harness::eval::swarm`, eval/RULE.md v4 item 4).
pub fn swarm(actions: &[String], walk_seed: u64) -> (Vec<(String, u32)>, u32) {
    let mut rng = SplitMix64(walk_seed);
    let mask: Vec<bool> = loop {
        let m: Vec<bool> = actions.iter().map(|_| rng.draw() < 0.5).collect();
        if m.iter().any(|&b| b) {
            break m;
        }
    };
    let weights = actions
        .iter()
        .zip(&mask)
        .map(|(a, &in_)| {
            let w = if in_ {
                16f64.powf(rng.draw()).round() as u32
            } else {
                0
            };
            (a.clone(), w)
        })
        .collect();
    let steps = 30 + (271.0 * rng.draw()).floor() as u32;
    (weights, steps)
}

/// The inputs of one walk of `plan`'s arm.
fn walk_inputs<T: Target>(
    s: &Subject<T>,
    plan: &Plan,
    walk_seed: u64,
) -> Result<Vec<Input>, String> {
    if plan.swarm.is_empty() {
        walk_weighted(&s.spec, s.walk_model, walk_seed, plan.steps, &plan.weights)
    } else {
        let (weights, steps) = swarm(&plan.swarm, walk_seed);
        walk_weighted(&s.spec, s.walk_model, walk_seed, steps, &weights)
    }
}

/// Walks seed `seed` up to `limit` walks, stopping at the first that kills.
fn walk_seed_run<T: Target>(
    s: &Subject<T>,
    plan: &Plan,
    seed: u64,
    limit: u32,
    sink: &std::sync::Mutex<Sink>,
) {
    // Probes already checked from a state: a pass there is a pass in any walk of this seed.
    let mut seen = HashSet::new();
    for k in 0..limit.min(MAX_WALKS) {
        let started = Instant::now();
        let walk_seed = walk_seed(seed, k);
        let outcome = match walk_inputs(s, plan, walk_seed) {
            Err(message) => Outcome::Error { message },
            Ok(inputs) => {
                let w = Witness {
                    action: format!("walk {walk_seed}"),
                    inputs,
                    probe: None,
                };
                replay_one(s, s.walk_model, &w, &mut seen)
            }
        };
        eprintln!("seed {seed} walk {k:<3} {outcome:?}");
        let stop = outcome.kills() || matches!(outcome, Outcome::Error { .. });
        sink.lock().unwrap().emit(json!({
            "kind": "walk",
            "seed": seed,
            "index": k,
            "walk_seed": walk_seed,
            "seconds": started.elapsed().as_secs_f64(),
            "result": outcome,
        }));
        if stop {
            return;
        }
    }
}

/// The walks tier (reported only): seed `seed`'s first `plan.walks` walks, inputs alone, no
/// probes, not strict; stops at the first that kills.
fn plain_seed_run<T: Target>(
    s: &Subject<T>,
    plan: &Plan,
    seed: u64,
    sink: &std::sync::Mutex<Sink>,
) {
    for k in 0..plan.walks {
        let walk_seed = walk_seed(seed, k);
        let outcome = match walk_inputs(s, plan, walk_seed) {
            Err(message) => Outcome::Error { message },
            Ok(inputs) => {
                let w = Witness {
                    action: format!("walk {walk_seed}"),
                    inputs,
                    probe: None,
                };
                replay_with(s, s.walk_model, &w, &mut HashSet::new(), false)
            }
        };
        let stop = outcome.kills() || matches!(outcome, Outcome::Error { .. });
        sink.lock().unwrap().emit(json!({
            "kind": "plain_walk",
            "seed": seed,
            "index": k,
            "walk_seed": walk_seed,
            "result": outcome,
        }));
        if stop {
            return;
        }
    }
}

/// One corpus walk's inputs, as a witness named by its walk seed.
fn corpus_walk<T: Target>(s: &Subject<T>, c: &Corpus, seed: u64) -> Result<Witness, String> {
    let inputs = walk_weighted(&s.spec, s.walk_model, seed, c.steps, &c.weights)?;
    Ok(Witness {
        action: format!("walk {seed}"),
        inputs,
        probe: None,
    })
}

/// A corpus walk: its walk seed, steps and weights.
type CorpusWalk = (u64, u32, Vec<(String, u32)>);

/// `mutant` mode's corpora: each distinct walk of any corpus replayed once, on every core; a
/// corpus kills when one of its walks does. One `corpus` record per corpus.
fn replay_corpora<T: Target>(s: &Subject<T>, plan: &Plan, sink: &std::sync::Mutex<Sink>) {
    let walks: Vec<(u64, &Corpus)> = {
        let mut seen = HashSet::new();
        plan.corpora
            .iter()
            .flat_map(|c| c.walks.iter().map(move |&w| (w, c)))
            .filter(|(w, c)| seen.insert((*w, c.steps, c.weights.clone())))
            .collect()
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    let outcomes: std::sync::Mutex<std::collections::HashMap<CorpusWalk, Outcome>> =
        Default::default();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&(seed, c)) = walks.get(i) else {
                        break;
                    };
                    let started = Instant::now();
                    let outcome = match corpus_walk(s, c, seed) {
                        Ok(w) => replay_one(s, s.walk_model, &w, &mut HashSet::new()),
                        Err(message) => Outcome::Error { message },
                    };
                    sink.lock().unwrap().emit(json!({
                        "kind": "corpus_walk",
                        "walk_seed": seed,
                        "steps": c.steps,
                        "seconds": started.elapsed().as_secs_f64(),
                        "result": outcome,
                    }));
                    outcomes
                        .lock()
                        .unwrap()
                        .insert((seed, c.steps, c.weights.clone()), outcome);
                }
            });
        }
    });
    let outcomes = outcomes.into_inner().unwrap();
    for c in &plan.corpora {
        let results: Vec<&Outcome> = c
            .walks
            .iter()
            .map(|&w| &outcomes[&(w, c.steps, c.weights.clone())])
            .collect();
        sink.lock().unwrap().emit(json!({
            "kind": "corpus",
            "name": c.name,
            "walks": c.walks,
            "killed": results.iter().any(|o| o.kills()),
            "error": results.iter().any(|o| matches!(o, Outcome::Error { .. })),
        }));
    }
}

/// `time` mode: each frozen family and each corpus replayed in full, one witness at a time,
/// `repeat` times. A corpus's walks are walked before its clock starts: a saved corpus is
/// replayed from its saved inputs.
fn time_replays<T: Target>(s: &Subject<T>, plan: &Plan, sink: &mut Sink) {
    let repeat = plan.repeat.unwrap_or(1);
    let families: Vec<FrozenFamily> = plan
        .families
        .iter()
        .filter_map(|&f| {
            let text = std::fs::read_to_string(family_path(&plan.witnesses, f)).ok()?;
            serde_json::from_str(&text).ok()
        })
        .collect();
    let corpora: Vec<(&Corpus, Result<Vec<Witness>, String>)> = plan
        .corpora
        .iter()
        .map(|c| {
            let walks = c.walks.iter().map(|&w| corpus_walk(s, c, w)).collect();
            (c, walks)
        })
        .collect();
    for round in 0..repeat {
        for f in &families {
            let started = Instant::now();
            let killed = replay_family(s, f, false, sink);
            sink.emit(json!({
                "kind": "family_done",
                "round": round,
                "family": f.family,
                "killed": killed,
                "seconds": started.elapsed().as_secs_f64(),
            }));
        }
        for (c, walks) in &corpora {
            let walks = match walks {
                Ok(w) => w,
                Err(message) => {
                    sink.emit(json!({"kind": "corpus_done", "round": round, "name": c.name, "error": message}));
                    continue;
                }
            };
            let started = Instant::now();
            let mut seen = HashSet::new();
            let killed = walks
                .iter()
                .map(|w| replay_one(s, s.walk_model, w, &mut seen))
                .fold(false, |k, o| k | o.kills());
            sink.emit(json!({
                "kind": "corpus_done",
                "round": round,
                "name": c.name,
                "walks": c.walks.len(),
                "killed": killed,
                "seconds": started.elapsed().as_secs_f64(),
            }));
        }
    }
    sink.emit(json!({"kind": "done"}));
}

/// The eval process's whole job, per its plan.
pub fn run<T: Target>(s: &Subject<T>, plan: &Plan) {
    let mut sink = Sink::open(&plan.out);
    std::fs::create_dir_all(&plan.witnesses).expect("create the witnesses directory");
    if plan.mode == Mode::Time {
        return time_replays(s, plan, &mut sink);
    }
    let mut killers = vec![];
    if plan.mode == Mode::Mutant {
        let families: Vec<FrozenFamily> = plan
            .families
            .iter()
            .filter_map(|&family| {
                // A family the clean run couldn't generate has no witnesses to replay; its
                // `family` record in measure says why.
                if plan.regenerate {
                    return match generate(s, family) {
                        Ok(f) => {
                            sink.emit(json!({
                                "kind": "family",
                                "family": family,
                                "model": f.model,
                                "gen_seconds": f.gen_seconds,
                                "witnesses": f.witnesses.len(),
                            }));
                            Some(f)
                        }
                        Err(message) => {
                            sink.emit(
                                json!({"kind": "family", "family": family, "error": message}),
                            );
                            None
                        }
                    };
                }
                let path = family_path(&plan.witnesses, family);
                let text = std::fs::read_to_string(&path).ok()?;
                Some(
                    serde_json::from_str(&text)
                        .unwrap_or_else(|e| panic!("{}: {e}", path.display())),
                )
            })
            .collect();
        let locked = std::sync::Mutex::new(sink);
        killers = replay_families_parallel(s, &families, &locked);
        replay_corpora(s, plan, &locked);
        sink = locked.into_inner().unwrap();
    }
    for &family in plan.families.iter().filter(|_| plan.mode == Mode::Measure) {
        let frozen = match plan.mode {
            Mode::Measure => match generate(s, family) {
                Ok(f) => {
                    std::fs::write(
                        family_path(&plan.witnesses, family),
                        serde_json::to_string_pretty(&f).unwrap(),
                    )
                    .expect("write the family's witnesses");
                    sink.emit(json!({
                        "kind": "family",
                        "family": family,
                        "model": f.model,
                        "gen_seconds": f.gen_seconds,
                        "witnesses": f.witnesses.len(),
                    }));
                    f
                }
                Err(message) => {
                    sink.emit(json!({"kind": "family", "family": family, "error": message}));
                    continue;
                }
            },
            Mode::Mutant | Mode::Time => unreachable!("only measure generates here"),
        };
        let started = Instant::now();
        let killed = replay_family(s, &frozen, false, &mut sink);
        sink.emit(json!({
            "kind": "family_done",
            "family": family,
            "killed": killed,
            "seconds": started.elapsed().as_secs_f64(),
        }));
        if killed {
            killers.push(family);
        }
    }
    let extra = plan
        .extra
        .iter()
        .filter(|(f, _)| killers.contains(f))
        .map(|(_, n)| *n)
        .max()
        .unwrap_or(0);
    let limit = plan.walk_limit.unwrap_or(plan.walks + extra);
    // Seeds are independent. `measure` walks them one at a time, so each walk's time is its
    // own; `mutant` only needs verdicts, so it walks them on every core.
    let threads = match plan.mode {
        Mode::Measure => plan.measure_threads.unwrap_or(1).max(1),
        Mode::Mutant | Mode::Time => std::thread::available_parallelism().map_or(1, |n| n.get()),
    };
    let sink = std::sync::Mutex::new(sink);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&seed) = plan.seeds.get(i) else {
                        break;
                    };
                    walk_seed_run(s, plan, seed, limit, &sink);
                    if plan.mode == Mode::Mutant && plan.plain {
                        plain_seed_run(s, plan, seed, &sink);
                    }
                }
            });
        }
    });
    sink.lock()
        .unwrap()
        .emit(json!({"kind": "done", "walk_limit": limit}));
}
