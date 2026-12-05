//! Sans-IO Raft leader election, with the vote rules of etcd-raft: a node takes messages and
//! returns the messages it would send, and never does I/O or keeps time itself.
//!
//! A message from a later term is handled in two calls, as etcd-raft's `Step` does in one:
//! [`Node::observe_term`] moves the node to that term as a follower (`becomeFollower`), then
//! [`Node::handle_vote_request`] decides the vote in the node's own term.
//!
//! Replication is reduced to what elections read: a leader appends entries of its term, and
//! [`Node::handle_append`] adopts the leader's whole log.

use std::collections::BTreeSet;

pub type Term = i64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Follower,
    Candidate,
    Leader,
}

/// A RequestVote.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct VoteRequest<S> {
    pub from: S,
    pub term: Term,
    pub last_term: Term,
    pub last_index: i64,
}

/// A granted vote.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Vote<S> {
    pub from: S,
    pub to: S,
    pub term: Term,
}

/// An AppendEntries carrying the leader's whole log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Append<S> {
    pub from: S,
    pub term: Term,
    pub entries: Vec<Term>,
}

/// Why a node didn't take a message. A rejection changes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reject {
    StaleTerm,
    LaterTerm,
    OwnMessage,
    AlreadyVoted,
    LogBehind,
    NotCandidate,
    NoQuorum,
    NotLeader,
}

#[derive(Clone, Debug)]
pub struct Node<S> {
    pub id: S,
    term: Term,
    vote: Option<S>,
    lead: Option<S>,
    role: Role,
    log: Vec<Term>,
}

impl<S: Clone + Eq + Ord> Node<S> {
    pub fn new(id: S) -> Self {
        Node {
            id,
            term: 0,
            vote: None,
            lead: None,
            role: Role::Follower,
            log: vec![],
        }
    }

    pub fn term(&self) -> Term {
        self.term
    }

    pub fn vote(&self) -> Option<&S> {
        self.vote.as_ref()
    }

    pub fn lead(&self) -> Option<&S> {
        self.lead.as_ref()
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn log(&self) -> &[Term] {
        &self.log
    }

    fn last_term(&self) -> Term {
        self.log.last().copied().unwrap_or(0)
    }

    fn last_index(&self) -> i64 {
        self.log.len() as i64
    }

    /// etcd-raft's `raftLog.isUpToDate`: a candidate's log is at least as up to date as ours.
    fn is_up_to_date(&self, last_term: Term, last_index: i64) -> bool {
        last_term > self.last_term()
            || (last_term == self.last_term() && last_index >= self.last_index())
    }

    /// An election timeout: campaign in the next term.
    pub fn campaign(&mut self) -> Result<VoteRequest<S>, Reject> {
        if self.role == Role::Leader {
            return Err(Reject::NotCandidate);
        }
        self.term += 1;
        self.role = Role::Candidate;
        self.vote = Some(self.id.clone());
        self.lead = None;
        Ok(VoteRequest {
            from: self.id.clone(),
            term: self.term,
            last_term: self.last_term(),
            last_index: self.last_index(),
        })
    }

    /// A message from a later term: become a follower in it, with no vote and no leader.
    pub fn observe_term(&mut self, term: Term) -> Result<(), Reject> {
        if term <= self.term {
            return Err(Reject::StaleTerm);
        }
        self.term = term;
        self.role = Role::Follower;
        self.vote = None;
        self.lead = None;
        Ok(())
    }

    /// A RequestVote in this node's term: etcd-raft's `canVote` and `isUpToDate`.
    pub fn handle_vote_request(&mut self, m: &VoteRequest<S>) -> Result<Vote<S>, Reject> {
        if m.from == self.id {
            return Err(Reject::OwnMessage);
        }
        if m.term < self.term {
            return Err(Reject::StaleTerm);
        }
        if m.term > self.term {
            return Err(Reject::LaterTerm);
        }
        let can_vote =
            self.vote.as_ref() == Some(&m.from) || (self.vote.is_none() && self.lead.is_none());
        if !can_vote {
            return Err(Reject::AlreadyVoted);
        }
        if !self.is_up_to_date(m.last_term, m.last_index) {
            return Err(Reject::LogBehind);
        }
        self.vote = Some(m.from.clone());
        Ok(Vote {
            from: self.id.clone(),
            to: m.from.clone(),
            term: self.term,
        })
    }

    /// Become leader once a quorum (counting this node) voted for it in its term.
    pub fn tally(
        &mut self,
        votes: &BTreeSet<Vote<S>>,
        quorums: &[BTreeSet<S>],
    ) -> Result<(), Reject> {
        if self.role != Role::Candidate {
            return Err(Reject::NotCandidate);
        }
        let voted = |s: &S| {
            *s == self.id
                || votes
                    .iter()
                    .any(|v| v.from == *s && v.to == self.id && v.term == self.term)
        };
        if !quorums.iter().any(|q| q.iter().all(voted)) {
            return Err(Reject::NoQuorum);
        }
        self.role = Role::Leader;
        self.lead = Some(self.id.clone());
        Ok(())
    }

    /// A client request: the leader appends an entry of its term.
    pub fn propose(&mut self) -> Result<(), Reject> {
        if self.role != Role::Leader {
            return Err(Reject::NotLeader);
        }
        self.log.push(self.term);
        Ok(())
    }

    /// The leader's AppendEntries.
    pub fn append(&self) -> Result<Append<S>, Reject> {
        if self.role != Role::Leader {
            return Err(Reject::NotLeader);
        }
        Ok(Append {
            from: self.id.clone(),
            term: self.term,
            entries: self.log.clone(),
        })
    }

    /// An AppendEntries: follow its leader, in its term, with its log.
    pub fn handle_append(&mut self, m: &Append<S>) -> Result<(), Reject> {
        if m.from == self.id {
            return Err(Reject::OwnMessage);
        }
        if m.term < self.term {
            return Err(Reject::StaleTerm);
        }
        if m.term > self.term {
            self.term = m.term;
            self.vote = None;
        }
        self.role = Role::Follower;
        self.lead = Some(m.from.clone());
        self.log = m.entries.clone();
        Ok(())
    }
}

/// The majorities of `ids`.
pub fn majorities<S: Clone + Ord>(ids: &[S]) -> Vec<BTreeSet<S>> {
    let n = ids.len();
    (0u32..1 << n)
        .filter(|bits| bits.count_ones() as usize * 2 > n)
        .map(|bits| {
            (0..n)
                .filter(|i| bits >> i & 1 == 1)
                .map(|i| ids[i].clone())
                .collect()
        })
        .collect()
}
