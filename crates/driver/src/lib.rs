//! A driver for the `raft` crate against `specs/raft_vote.spock`'s models of 1 to 5 servers
//! (`three` is the one the tests use).
//!
//! `generated.rs` is `spock types specs/raft_vote.spock --model five --lang rust` (a test
//! checks it is current), so its types name every server any model has. The driver plays the network: it holds every vote request and vote
//! ever sent and delivers the one each step names. It observes the nodes by asking them, never
//! from the model. It also enforces the model's bounds, which are the test's, not Raft's: no
//! term past `MAX_TERM` and no log past `MAX_LOG`.

#[rustfmt::skip]
pub mod generated;

use std::collections::BTreeSet;

use generated::{Applied, DriverError, Granted, Observation, Role, Server, State, VoteReq};

/// A node's answer as a step's: an `Err` from the `raft` crate is the node refusing.
fn answer<T, E: std::fmt::Debug>(who: &Server, r: Result<T, E>) -> Result<T, Applied> {
    r.map_err(|e| Applied::Refused(format!("{who:?}: {e:?}")))
}

/// Returns the refusal from a step, or goes on with the value.
macro_rules! took {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(refused) => return Ok(refused),
        }
    };
}

pub const MAX_TERM: i64 = 3;
pub const MAX_LOG: usize = 2;

#[derive(Clone)]
pub struct Cluster {
    nodes: Vec<raft::Node<Server>>,
    quorums: Vec<BTreeSet<Server>>,
    requests: BTreeSet<VoteReq>,
    granted: BTreeSet<raft::Vote<Server>>,
}

impl Cluster {
    /// A node the model names; any other is the driver's error.
    fn node(&mut self, s: &Server) -> Result<&mut raft::Node<Server>, DriverError> {
        self.nodes
            .iter_mut()
            .find(|n| &n.id == s)
            .ok_or_else(|| DriverError(format!("no node {s:?}")))
    }

    /// The request `m` as the network delivers it, or its refusal: one never sent.
    fn sent(&self, m: &VoteReq) -> Result<raft::VoteRequest<Server>, Applied> {
        if !self.requests.contains(m) {
            return Err(Applied::Refused(format!(
                "no vote request {m:?} to deliver"
            )));
        }
        Ok(raft::VoteRequest {
            from: m.from.clone(),
            term: m.term,
            last_term: m.last_term,
            last_index: m.last_index,
        })
    }
}

impl generated::Driver for Cluster {
    fn init(state: &State) -> Result<Self, DriverError> {
        let ids: Vec<Server> = state.term.0.keys().cloned().collect();
        Ok(Cluster {
            nodes: ids.iter().cloned().map(raft::Node::new).collect(),
            quorums: raft::majorities(&ids),
            requests: BTreeSet::new(),
            granted: BTreeSet::new(),
        })
    }

    fn campaign(&mut self, i: Server) -> Result<Applied, DriverError> {
        let node = self.node(&i)?;
        if node.term() >= MAX_TERM {
            return Ok(Applied::Refused(format!(
                "{i:?} is at the model's last term"
            )));
        }
        let m = took!(answer(&i, node.campaign()));
        self.requests.insert(VoteReq {
            from: m.from,
            term: m.term,
            last_term: m.last_term,
            last_index: m.last_index,
        });
        Ok(Applied::Took)
    }

    fn observe_term(&mut self, i: Server, m: VoteReq) -> Result<Applied, DriverError> {
        let m = took!(self.sent(&m));
        took!(answer(&i, self.node(&i)?.observe_term(m.term)));
        Ok(Applied::Took)
    }

    fn grant_vote(&mut self, i: Server, m: VoteReq) -> Result<Applied, DriverError> {
        let m = took!(self.sent(&m));
        let vote = took!(answer(&i, self.node(&i)?.handle_vote_request(&m)));
        self.granted.insert(vote);
        Ok(Applied::Took)
    }

    fn become_leader(&mut self, i: Server) -> Result<Applied, DriverError> {
        let (granted, quorums) = (self.granted.clone(), self.quorums.clone());
        took!(answer(&i, self.node(&i)?.tally(&granted, &quorums)));
        Ok(Applied::Took)
    }

    fn client_request(&mut self, i: Server) -> Result<Applied, DriverError> {
        let node = self.node(&i)?;
        if node.log().len() >= MAX_LOG {
            return Ok(Applied::Refused(format!(
                "{i:?}'s log is at the model's bound"
            )));
        }
        took!(answer(&i, node.propose()));
        Ok(Applied::Took)
    }

    fn replicate(&mut self, l: Server, i: Server) -> Result<Applied, DriverError> {
        let m = took!(answer(&l, self.node(&l)?.append()));
        took!(answer(&i, self.node(&i)?.handle_append(&m)));
        Ok(Applied::Took)
    }

    fn observe(&self) -> Result<Observation, DriverError> {
        Ok(Observation {
            term: Some(
                self.nodes
                    .iter()
                    .map(|n| (n.id.clone(), n.term()))
                    .collect(),
            ),
            vote: Some(
                self.nodes
                    .iter()
                    .map(|n| (n.id.clone(), n.vote().cloned().into()))
                    .collect(),
            ),
            lead: Some(
                self.nodes
                    .iter()
                    .map(|n| (n.id.clone(), n.lead().cloned().into()))
                    .collect(),
            ),
            role: Some(
                self.nodes
                    .iter()
                    .map(|n| {
                        let r = match n.role() {
                            raft::Role::Follower => Role::Follower,
                            raft::Role::Candidate => Role::Candidate,
                            raft::Role::Leader => Role::Leader,
                        };
                        (n.id.clone(), r)
                    })
                    .collect(),
            ),
            log: Some(
                self.nodes
                    .iter()
                    .map(|n| (n.id.clone(), n.log().to_vec()))
                    .collect(),
            ),
            requests: Some(self.requests.clone()),
            granted: Some(
                self.granted
                    .iter()
                    .map(|v| Granted {
                        from: v.from.clone(),
                        to: v.to.clone(),
                        term: v.term,
                    })
                    .collect(),
            ),
        })
    }
}
