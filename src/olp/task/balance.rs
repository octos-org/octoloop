//! The operator may balance pending tasks across project members. Each
//! member's list retains the original priority, unlock and registration
//! order. Only the first item per list competes for the next turn.
use super::{Task, graph::Graph};
use serde::Serialize;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

#[derive(Default, Copy, Clone, Serialize)]
pub(super) struct Load {
    open_at_snapshot: usize,
    last_attempt_seq: Option<u64>,
    selected_this_round: usize,
    #[serde(skip)]
    last_turn: usize,
}

#[derive(Default)]
struct Member<'a> {
    load: Load,
    pending: VecDeque<(usize, &'a Task)>,
}

type Owner<'a> = Option<&'a str>;
type Rank<'a> = (Reverse<u16>, usize, usize, Option<u64>, usize, Owner<'a>);

impl<'a> Member<'a> {
    fn rank(&self, owner: Owner<'a>) -> Option<Rank<'a>> {
        let (order, task) = self.pending.front()?;
        let l = self.load;
        Some((
            Reverse(task.plan.priority),
            l.open_at_snapshot + l.selected_this_round,
            l.last_turn,
            l.last_attempt_seq,
            *order,
            owner,
        ))
    }
}

pub(super) struct Queue<'a> {
    members: BTreeMap<Owner<'a>, Member<'a>>,
    next: BTreeSet<Rank<'a>>,
}

impl<'a> Queue<'a> {
    pub(super) fn new(graph: &'a Graph, ranked: Vec<&'a Task>, balance: bool) -> Self {
        let mut members = BTreeMap::<_, Member>::new();
        if balance {
            for (id, (_, state)) in &graph.assignments {
                let group = graph.project.owner(&graph.plans[id]);
                let load = &mut members.entry(group).or_default().load;
                load.open_at_snapshot += usize::from(state.decision_seq.is_none());
                load.last_attempt_seq = load.last_attempt_seq.max(Some(state.attempt_seq));
            }
        }
        for (i, task) in ranked.into_iter().enumerate() {
            // Unlinked operator tasks share one bucket. The default is a
            // single FIFO in exactly the original order for all tasks.
            let owner = if balance {
                graph.project.owner(task)
            } else {
                None
            };
            members
                .entry(owner)
                .or_default()
                .pending
                .push_back((i, task));
        }
        let next = members.iter().filter_map(|(&k, m)| m.rank(k)).collect();
        Self { members, next }
    }

    pub(super) fn pop(&mut self) -> Option<(&'a Task, Owner<'a>, Load)> {
        let owner = self.next.pop_first()?.5;
        let member = self.members.get_mut(&owner)?;
        let (_, task) = member.pending.pop_front()?;
        if let Some(key) = member.rank(owner) {
            self.next.insert(key);
        }
        Some((task, owner, member.load))
    }

    /// Never charge an attempt rejected by a gate or skipped during preview.
    pub(super) fn selected(&mut self, owner: Owner<'a>, turn: usize) {
        let member = self.members.get_mut(&owner).expect("selected queue");
        if let Some(key) = member.rank(owner) {
            self.next.remove(&key);
            member.load.selected_this_round += 1;
            member.load.last_turn = turn;
            self.next
                .insert(member.rank(owner).expect("nonempty queue"));
        }
    }
}
