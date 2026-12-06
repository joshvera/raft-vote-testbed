# raft-vote-testbed

A testbed for one question: do `||` guards hide bugs that per-`require` test generation
misses? The system is Raft leader election with etcd-raft's vote rules, where both of the
rules that decide a vote are disjunctions:

    canVote:    r.Vote == m.From || (r.Vote == None && r.lead == None)
    isUpToDate: m.LogTerm > lastTerm || (m.LogTerm == lastTerm && m.Index >= lastIndex)

The loop is the one from [conformance-testbed](https://github.com/joshvera/conformance-testbed):
the model gives behaviors, a driver replays only their inputs against a sans-IO
implementation and observes its real state, and `spock trace` checks the observed run.

- `specs/raft_vote.spock`: the model (3 servers, terms up to 3, logs up to 2 entries;
  766,279 states). A message from a later term first moves a server to that term
  (`observe_term`, etcd's `becomeFollower`), so a refused vote changes nothing.
- `crates/raft`: sans-IO Raft election, written as etcd-raft writes the vote rules.
- `crates/driver`: the network and the bounds; `generated.rs` is `spock types --lang rust`.
- `crates/harness`: runs the checker (results cached in `target/spock-cache`), replays,
  checks.
- `cargo xtask mutants`: seeds each bug and reports which tier catches it.

## Tiers

| tier | behaviors |
|---|---|
| actions | a shortest behavior ending in each action (`--cover actions`) |
| guards | + one per `require`, ending where it alone is false, then the input it refuses (`--cover requires`, which takes `a \|\| b` as one condition) |
| guards strict | the same, and a refused input the model enables fails |
| + condition rows | guards, plus `--cover conditions`: for each `require` with `\|\|`, and each quantifier body of several conditions, Robin's-Rule N+1 rows plus MUMCUT's points, each ending in an input the implementation must take (require true) or refuse (require false) |
| all probes strict | guards strict, with every input tried after every step: exhaustive along each path, a reference |

`--cover conditions` on this spec gives these N+1 rows for the two rules, all reachable (plus one MUMCUT row each and the quantifier-body rows, below):

    grant_vote require 4 (vote == Some(m.from) || (vote == None && lead == None)):
      row 1 TFT -> T  re-request from the candidate it voted for: grant
      row 2 FFT -> F  voted for someone else: refuse
      row 3 FTT -> T  no vote, no leader: grant
      row 4 FTF -> F  no vote, but follows a leader this term: refuse
    grant_vote require 5 (last_term > mine || (last_term == mine && last_index >= len)):
      row 1 TFT -> T  higher last term: grant
      row 2 FFT -> F  lower last term, log as long: refuse   (13 steps)
      row 3 FTT -> T  same last term, as long: grant
      row 4 FTF -> F  same last term, shorter: refuse

## Results

`SPOCK_BIN=../spock/target/release/spock cargo xtask mutants`:

| mutant | bug | actions | guards | guards strict | + condition rows | all probes strict |
|---|---|---|---|---|---|---|
| refuse-revote | refuses a retransmitted request from the candidate it already voted for | missed | missed | missed | **caught** (4.1 row 1) | caught |
| vote-despite-leader | grants a vote in a term where it already follows a leader | missed | missed | missed | **caught** (4.1 row 4) | missed |
| up-to-date-by-length | compares log length only, ignoring the last entry's term | missed | missed | missed | **caught** (5.2 row 2) | missed |
| up-to-date-by-term | compares the last entry's term only, ignoring length when terms tie | missed | missed | missed | **caught** (5.2 row 4) | missed |
| up-to-date-longer | with equal last terms, wants a strictly longer log (> for >=) | caught | caught | caught | caught | caught |
| higher-term-wins | a higher last term wins only with a log at least as long | missed | missed | missed | **caught** (5.2 row 5, MUMCUT) | missed |
| step-down-keeps-vote | moving to a later term keeps the old term's vote | missed | missed | missed | caught (on the way) | caught |
| count-stale-votes | a candidate counts votes granted to it in an earlier term | missed | missed | missed | **caught** (quantifier body row) | missed |
| stale-append-accepted | a node follows a leader from an earlier term | missed | caught | caught | caught | caught |

Totals: actions 1/9, guards 2/9, guards strict 2/9, **+ condition rows 9/9**, all probes
strict 4/9. The correct implementation passes every tier (no false alarms).

The four `||` bugs in the first rows each drop or rewrite one condition of a disjunction.
The per-require goal (the whole `||` false) is a state where the mutant refuses too, and the
action's own witness is the easy true case. Even probing every input after every step of
those behaviors misses three of them, because no guard witness passes through the states
that tell the conditions apart. The rows go to exactly those states.

Two bugs needed more than the N+1 MC/DC rows:

- **higher-term-wins** adds a condition to a term (a literal insertion fault): with
  `last_term > mine` true, `last_index >= len` doesn't decide the outcome, so MC/DC never
  asks for a higher term with a shorter log. MUMCUT's MUTP (Chen and Lau, 2001) does: a
  unique true point of each term with each condition outside it at both values. The rows
  now include MUMCUT's points, picked from the reachable rows (14 steps here).
- **count-stale-votes** sits in `become_leader`'s quorum check, `all s in q { s == i ||
  Granted { from: s, to: i, term: self.term[i] } in self.granted }`. The implementation
  matches votes field by field and drops the term. The rows now unfold a record in a set
  into one condition per field, and cover each quantifier body as a decision of its own,
  so one row asks for a vote with the right sender and candidate but another term (4
  steps).

`--cover conditions` reports the MUMCUT points no reachable state has; here two, both
`vote == Some(m.from)` with `vote == None` and the like, which can't hold together.

## Random prefixes (prototype)

`spock check --walk-seed N --walk-steps L` (the `random-prefix` branch of joshvera/spock)
makes each witness a seeded random walk of L steps, then a shortest suffix from the walk's
end to its goal. `cargo xtask walk SEEDS SETS L...` reports how many of seeds 1..=SEEDS
catch each mutant, non-strict:

| mutant | conditions L=4 | conditions L=12 | guards L=4 | guards L=12 | actions L=4 | actions L=12 |
|---|---|---|---|---|---|---|
| refuse-revote | 20/20 (1) | 20/20 (1) | 7/20 (2) | 12/20 (3) | 7/20 (2) | 12/20 (3) |
| vote-despite-leader | 20/20 (1) | 20/20 (1) | 0/20 | 2/20 (5) | 0/20 | 0/20 |
| up-to-date-by-length | 20/20 (1) | 20/20 (1) | 0/20 | 0/20 | 0/20 | 0/20 |
| up-to-date-by-term | 20/20 (1) | 20/20 (1) | 0/20 | 1/20 (5) | 0/20 | 0/20 |
| up-to-date-longer | 20/20 (1) | 20/20 (1) | 20/20 (1) | 20/20 (1) | 20/20 (1) | 20/20 (1) |
| higher-term-wins | 20/20 (1) | 20/20 (1) | 0/20 | 0/20 | 0/20 | 0/20 |
| step-down-keeps-vote | 20/20 (1) | 20/20 (1) | 15/20 (1) | 19/20 (1) | 14/20 (1) | 19/20 (1) |
| count-stale-votes | 20/20 (1) | 20/20 (1) | 1/20 (17) | 6/20 (11) | 0/20 | 0/20 |
| stale-append-accepted | 20/20 (1) | 20/20 (1) | 20/20 (1) | 20/20 (1) | 0/20 | 0/20 |

(20 seeds; the cell is the catching seeds and the first one. No false alarms on the correct
implementation in any column.) Without a walk, actions catch 1 of 9 and guards 2 of 9; with
walks of 12 steps and 20 seeds, actions catch 3 and guards 7, though `vote-despite-leader`,
`up-to-date-by-term` and `count-stale-votes` take many seeds. The two bugs that need a
13 to 14 step state (`up-to-date-by-length`, `higher-term-wins`) stay missed: a random walk
doesn't find the one state where a condition decides alone, which is what condition rows
search for. The rows catch all 9 on every seed, as without a walk.

The walk and its suffixes cost milliseconds (at most a few thousand states searched); each
seed here costs about 14 s per `--cover` mode because the prototype reruns the full check
per seed. A bounded model also has sinks: some walks end where only stutters are left, and
their goals fall back to the shortest witnesses.

## Running

Needs `spock` from the `cover-conditions` branch of
[joshvera/spock](https://github.com/joshvera/spock), on the `PATH` or as `$SPOCK_BIN`:

    SPOCK_BIN=../spock/target/release/spock cargo test
    SPOCK_BIN=../spock/target/release/spock cargo xtask mutants

The first run spends about a minute in the checker's searches; later runs reuse
`target/spock-cache` and take about 8 s for the tests, 2 min for the mutant table.
