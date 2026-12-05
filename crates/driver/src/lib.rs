//! A driver for the `raft` crate against `specs/raft_vote.spock`'s model `three`.
//!
//! `generated.rs` is `spock types specs/raft_vote.spock --model three --lang rust` (a test
//! checks it is current). The driver plays the network: it holds every vote request and vote
//! ever sent and delivers the one each step names. It observes the nodes by asking them, never
//! from the model. It also enforces the model's bounds, which are the test's, not Raft's: no
//! term past `MAX_TERM` and no log past `MAX_LOG`.

#[rustfmt::skip]
pub mod generated;

use std::collections::BTreeSet;

use generated::{Granted, Observation, Role, Server, State, VoteReq};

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
    fn node(&mut self, s: &Server) -> Result<&mut raft::Node<Server>, String> {
        self.nodes
            .iter_mut()
            .find(|n| &n.id == s)
            .ok_or_else(|| format!("no node {s:?}"))
    }

    fn sent(&self, m: &VoteReq) -> Result<raft::VoteRequest<Server>, String> {
        if !self.requests.contains(m) {
            return Err(format!("no vote request {m:?} to deliver"));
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
    type Error = String;

    fn init(state: &State) -> Result<Self, String> {
        let ids: Vec<Server> = state.term.0.keys().cloned().collect();
        Ok(Cluster {
            nodes: ids.iter().cloned().map(raft::Node::new).collect(),
            quorums: raft::majorities(&ids),
            requests: BTreeSet::new(),
            granted: BTreeSet::new(),
        })
    }

    fn campaign(&mut self, i: Server) -> Result<(), String> {
        let node = self.node(&i)?;
        if node.term() >= MAX_TERM {
            return Err(format!("{i:?} is at the model's last term"));
        }
        let m = node.campaign().map_err(|e| format!("{i:?}: {e:?}"))?;
        self.requests.insert(VoteReq {
            from: m.from,
            term: m.term,
            last_term: m.last_term,
            last_index: m.last_index,
        });
        Ok(())
    }

    fn observe_term(&mut self, i: Server, m: VoteReq) -> Result<(), String> {
        let m = self.sent(&m)?;
        self.node(&i)?
            .observe_term(m.term)
            .map_err(|e| format!("{i:?}: {e:?}"))
    }

    fn grant_vote(&mut self, i: Server, m: VoteReq) -> Result<(), String> {
        let m = self.sent(&m)?;
        let vote = self
            .node(&i)?
            .handle_vote_request(&m)
            .map_err(|e| format!("{i:?}: {e:?}"))?;
        self.granted.insert(vote);
        Ok(())
    }

    fn become_leader(&mut self, i: Server) -> Result<(), String> {
        let (granted, quorums) = (self.granted.clone(), self.quorums.clone());
        self.node(&i)?
            .tally(&granted, &quorums)
            .map_err(|e| format!("{i:?}: {e:?}"))
    }

    fn client_request(&mut self, i: Server) -> Result<(), String> {
        let node = self.node(&i)?;
        if node.log().len() >= MAX_LOG {
            return Err(format!("{i:?}'s log is at the model's bound"));
        }
        node.propose().map_err(|e| format!("{i:?}: {e:?}"))
    }

    fn replicate(&mut self, l: Server, i: Server) -> Result<(), String> {
        let m = self
            .node(&l)?
            .append()
            .map_err(|e| format!("{l:?}: {e:?}"))?;
        self.node(&i)?
            .handle_append(&m)
            .map_err(|e| format!("{i:?}: {e:?}"))
    }

    fn observe(&self) -> Observation {
        Observation {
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
        }
    }
}
