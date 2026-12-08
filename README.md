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
| guards | one per `require`, ending where it alone is false, then the input it refuses (`--cover guards`, which takes `a \|\| b` as one condition) |
| guards strict | the same, and a refused input the model enables fails |
| all probes strict | guards strict, with every input tried after every step: exhaustive along each path, a reference |

The `actions` tier (`--cover actions`: a shortest behavior ending in each action) left
Spock's trunk on Dec 8, 2026: in the eval's addendum (conformance-testbed `eval/RULE.md`
item 18) action goals failed the detection-delay bar without the hints target. The
`actions` column below ran before that; the family is on spock branch `exp/actions`.

The `+ condition rows` tier (`--cover conditions`: for each `require` with `||`, and each
quantifier body of several conditions, Robin's-Rule N+1 rows plus MUMCUT's points) left
Spock's trunk on Dec 8, 2026: the pre-registered eval 3c (conformance-testbed `RULE.md` v4),
with this spec as a deciding target, found the family failed its bar. The tier and the
results below are kept as they ran: branch `exp/conditions` here and in joshvera/spock.

`--cover conditions` on this spec gave these N+1 rows for the two rules, all reachable (plus one MUMCUT row each and the quantifier-body rows, below):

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

`SPOCK_BIN=../spock/target/release/spock cargo xtask mutants` at `exp/conditions` (on the
trunk the table is the same without the `+ condition rows` column):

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

## Running

Needs `spock` from the `test-generation` branch of
[joshvera/spock](https://github.com/joshvera/spock), on the `PATH` or as `$SPOCK_BIN`:

    SPOCK_BIN=../spock/target/release/spock cargo test
    SPOCK_BIN=../spock/target/release/spock cargo xtask mutants

The first run spends about a minute in the checker's searches; later runs reuse
`target/spock-cache` and take about 8 s for the tests, 2 min for the mutant table.
