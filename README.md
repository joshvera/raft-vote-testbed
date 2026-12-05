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
| + condition rows | guards, plus Robin's-Rule rows for each `require` with `\|\|` (`--cover conditions`): N+1 rows of condition values, each ending in an input the implementation must take (row true) or refuse (row false) |
| all probes strict | guards strict, with every input tried after every step: exhaustive along each path, a reference |

`--cover conditions` on this spec gives 4 rows for each of the two rules, all reachable:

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
| refuse-revote | refuses a retransmitted request from the candidate it already voted for | missed | missed | missed | **caught** (row 4:1) | caught |
| vote-despite-leader | grants a vote in a term where it already follows a leader | missed | missed | missed | **caught** (row 4:4) | missed |
| up-to-date-by-length | compares log length only, ignoring the last entry's term | missed | missed | missed | **caught** (row 5:2) | missed |
| up-to-date-by-term | compares the last entry's term only, ignoring length when terms tie | missed | missed | missed | **caught** (row 5:4) | missed |
| up-to-date-longer | with equal last terms, wants a strictly longer log (> for >=) | caught | caught | caught | caught | caught |
| higher-term-wins | a higher last term wins only with a log at least as long | missed | missed | missed | missed | missed |
| step-down-keeps-vote | moving to a later term keeps the old term's vote | missed | missed | missed | caught (rows 5:2, 5:4, on the way) | caught |
| count-stale-votes | a candidate counts votes granted to it in an earlier term | missed | missed | missed | missed | missed |
| stale-append-accepted | a node follows a leader from an earlier term | missed | caught | caught | caught | caught |

Totals: actions 1/9, guards 2/9, guards strict 2/9, **+ condition rows 7/9**, all probes
strict 4/9. The correct implementation passes every tier (no false alarms).

The four `||` bugs (rows 1 to 4) are the point: each drops or rewrites one condition of a
disjunction, and the per-require goal (the whole `||` false) is a state where the mutant
refuses too, while the action's own witness is the easy true case. Even probing every
input after every step of those behaviors misses three of them, because no guard witness
passes through the states that tell the conditions apart (a server with no vote that
follows a leader; a candidate with a lower last term but a log as long; a same-term
shorter log). The rows go to exactly those states.

The two misses are honest limits:

- **higher-term-wins** adds a condition to a row MC/DC never needs: with `last_term >
  mine` true, `last_index >= len` doesn't decide the outcome, so no unique-cause pair has
  a higher term with a shorter log. Catching it needs a row MC/DC doesn't ask for
  (multiple-condition coverage, or boundary values per condition).
- **count-stale-votes** sits in `become_leader`'s quorum check, `any q in QUORUMS { all s
  in q { s == i || Granted { from: s, to: i, term: self.term[i] } in self.granted } }`:
  an `||` under quantifiers, which `--cover conditions` takes as one condition. It isn't
  decomposed yet.

## Running

Needs `spock` from the `cover-conditions` branch of
[joshvera/spock](https://github.com/joshvera/spock), on the `PATH` or as `$SPOCK_BIN`:

    SPOCK_BIN=../spock/target/release/spock cargo test
    SPOCK_BIN=../spock/target/release/spock cargo xtask mutants

The first run spends about a minute in the checker's searches; later runs reuse
`target/spock-cache` and take about 8 s for the tests, 2 min for the mutant table.
