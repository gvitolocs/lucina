//! Fortuna's start as a tree of loaders, in stages (docs/boot-stages.md).
//!
//! The kernel registers its loaders as nodes of [`tree::NODES`]. A node starts only when its parents are done, nothing
//! it must not overlap is running, the shell is idle (or its tab was just opened, or its deadline passed), and its
//! estimated step fits what is left of the turn's time budget. A step that runs reports its cost, and the largest cost
//! seen replaces the estimate. Work nodes are stepped by the shell (`More` runs again on a later turn); event nodes
//! (the first frame, Wi-Fi associated, Lucina's first answer) are completed by the code that sees the event.
//!
//! Opening a tab ([`Sched::visit`]) bumps that tab's nodes and the unfinished nodes they depend on to the front,
//! whatever their stage, and lets them run in a busy turn. The rules are in [`rules`]; this file is the bookkeeping
//! around them and has no clock, no I/O and no allocation.

#![no_std]

#[cfg(test)]
extern crate std;

pub mod rules;
pub mod tree;

#[cfg(test)]
mod tests;

pub use rules::Mask;

/// The mask of node `i`.
pub const fn bit(i: usize) -> Mask {
    1 << i
}

/// The most nodes a tree holds (one bit each).
pub const MAX_NODES: usize = 32;
/// Not tied to a tab.
pub const NO_TAB: u8 = 255;
/// Never (a deadline or a minimum time).
pub const NEVER: u32 = u32::MAX;

/// How a node's work is done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// The shell runs it, one step at a time.
    Work,
    /// Something happens: the code that sees it calls [`Sched::complete`]. Running from the moment its parents are done.
    Event,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Pending,
    Running,
    Done,
}

/// What a step reports.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// Not finished: run it again on a later turn.
    More,
    /// Finished.
    Done,
}

/// One node of the tree.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub name: &'static str,
    /// 0 what the first page needs, 1 what makes it interactive, 2 the next likely pages, 3 background services.
    pub stage: u8,
    pub kind: Kind,
    /// Nodes that must be done before this one starts.
    pub parents: Mask,
    /// Nodes that, while running, hold this one back (unless its tab was opened).
    pub not_while: Mask,
    /// The tab whose opening bumps this node, or [`NO_TAB`].
    pub tab: u8,
    /// The estimated cost of one step in microseconds (the largest measured one replaces it).
    pub est_us: u32,
    /// Not before this many ms after power-on.
    pub min_ms: u32,
    /// The owner must not have touched the shell for this long before the node starts.
    pub settle_ms: u32,
    /// After this many ms since power-on the node starts without waiting for idleness.
    pub deadline_ms: u32,
}

/// What a node cost, for the log and the plan's table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stat {
    pub started_ms: u32,
    pub finished_ms: u32,
    pub steps: u32,
    pub total_us: u32,
    pub max_step_us: u32,
}

/// The scheduler over `N` nodes.
pub struct Sched<'a> {
    specs: &'a [Spec],
    state: [State; MAX_NODES],
    bumped: Mask,
    max_us: [u32; MAX_NODES],
    stats: [Stat; MAX_NODES],
    // the turn
    now_ms: u32,
    idle: bool,
    idle_ms: u32,
    budget_us: u32,
    spent_us: u32,
    idle_since: Option<u32>,
}

/// Why a tree is refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    TooMany,
    /// A parent (or a `not_while` node) that does not exist or does not come before the node: the tree must be listed
    /// parents first, so it cannot have a cycle.
    Order(usize),
}

impl<'a> Sched<'a> {
    pub fn new(specs: &'a [Spec]) -> Result<Sched<'a>, Refused> {
        if specs.len() > MAX_NODES {
            return Err(Refused::TooMany);
        }
        let all: Mask = if specs.len() == MAX_NODES {
            u32::MAX
        } else {
            (1u32 << specs.len()) - 1
        };
        for (i, s) in specs.iter().enumerate() {
            let before: Mask = (1u32 << i) - 1;
            if s.parents & !before != 0 || s.not_while & !all != 0 {
                return Err(Refused::Order(i));
            }
        }
        let mut s = Sched {
            specs,
            state: [State::Pending; MAX_NODES],
            bumped: 0,
            max_us: [0; MAX_NODES],
            stats: [Stat::default(); MAX_NODES],
            now_ms: 0,
            idle: false,
            idle_ms: 0,
            budget_us: 0,
            spent_us: 0,
            idle_since: None,
        };
        s.arm(0);
        Ok(s)
    }

    pub fn len(&self) -> usize {
        self.specs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    pub fn spec(&self, i: usize) -> &Spec {
        &self.specs[i]
    }

    pub fn state(&self, i: usize) -> State {
        self.state[i]
    }

    pub fn is_done(&self, i: usize) -> bool {
        self.state[i] == State::Done
    }

    pub fn stat(&self, i: usize) -> Stat {
        self.stats[i]
    }

    pub fn is_bumped(&self, i: usize) -> bool {
        self.bumped & (1 << i) != 0
    }

    fn mask(&self, st: State) -> Mask {
        let mut m = 0;
        for i in 0..self.specs.len() {
            if self.state[i] == st {
                m |= 1 << i;
            }
        }
        m
    }

    pub fn done_mask(&self) -> Mask {
        self.mask(State::Done)
    }

    pub fn running_mask(&self) -> Mask {
        self.mask(State::Running)
    }

    /// Event nodes whose parents are done are running (waiting for their event); `from` is where to start looking.
    fn arm(&mut self, from: usize) {
        let done = self.done_mask();
        for i in from..self.specs.len() {
            let s = &self.specs[i];
            if s.kind == Kind::Event
                && self.state[i] == State::Pending
                && rules::ready(done, s.parents)
            {
                self.state[i] = State::Running;
                self.stats[i].started_ms = self.now_ms;
            }
        }
    }

    /// A new turn: the time; whether the shell is idle (no input and nothing of its own to redraw: a node may start);
    /// whether the owner touched it (input; only this restarts the quiet time a node's `settle_ms` counts, so a redraw
    /// that a loader itself caused does not hold the next loader back); and the budget for loading.
    pub fn begin_turn(&mut self, now_ms: u32, idle: bool, touched: bool, budget_us: u32) {
        self.now_ms = now_ms;
        self.idle = idle;
        if touched {
            self.idle_since = None;
            self.idle_ms = 0;
        } else {
            let since = *self.idle_since.get_or_insert(now_ms);
            self.idle_ms = now_ms.wrapping_sub(since);
        }
        self.budget_us = budget_us;
        self.spent_us = 0;
        self.arm(0);
    }

    /// The owner opened `tab`: its nodes and the unfinished nodes they depend on go to the front.
    pub fn visit(&mut self, tab: u8) {
        let mut want: Mask = 0;
        for (i, s) in self.specs.iter().enumerate() {
            if s.tab == tab && self.state[i] != State::Done {
                want |= 1 << i;
            }
        }
        // parents come before their children in the list: walk it backwards and pull each wanted node's parents in
        for i in (0..self.specs.len()).rev() {
            if want & (1 << i) != 0 {
                want |= self.specs[i].parents;
            }
        }
        for i in 0..self.specs.len() {
            if self.state[i] == State::Done {
                want &= !(1 << i);
            }
        }
        self.bumped |= want;
    }

    /// The step cost the budget check uses: the declared estimate, or the largest measured one if that is more.
    pub fn cost_us(&self, i: usize) -> u32 {
        self.specs[i].est_us.max(self.max_us[i])
    }

    /// Microseconds of this turn's budget spent so far.
    pub fn spent_us(&self) -> u32 {
        self.spent_us
    }

    /// The next node to step, if any: `gate(i)` is the kernel's own condition for node `i` (the card is quiet, ...).
    /// Work nodes only: events are completed by whoever sees them. Call [`Sched::report`] after the step.
    pub fn next(&mut self, gate: impl Fn(usize) -> bool) -> Option<usize> {
        let done = self.done_mask();
        let running = self.running_mask();
        let mut best: Option<(u32, usize)> = None;
        for i in 0..self.specs.len() {
            let s = &self.specs[i];
            if s.kind != Kind::Work {
                continue;
            }
            let bumped = self.is_bumped(i);
            match self.state[i] {
                State::Done => continue,
                State::Pending => {
                    if !rules::ready(done, s.parents)
                        || self.now_ms < s.min_ms
                        || (rules::held_back(running, s.not_while) && !bumped)
                        || !rules::may_begin(
                            self.idle,
                            self.idle_ms,
                            s.settle_ms,
                            bumped,
                            self.now_ms,
                            s.deadline_ms,
                        )
                    {
                        continue;
                    }
                }
                // a started node carries on in later turns, idle or not: its steps are small
                State::Running => {}
            }
            if !gate(i) {
                continue;
            }
            let r = rules::rank(bumped, s.stage, i as u8);
            if best.is_none_or(|(b, _)| r < b) {
                best = Some((r, i));
            }
        }
        let (_, i) = best?;
        if !rules::may_start(self.spent_us, self.cost_us(i), self.budget_us) {
            return None;
        }
        if self.state[i] == State::Pending {
            self.state[i] = State::Running;
            self.stats[i].started_ms = self.now_ms;
        }
        Some(i)
    }

    /// A step of node `i` ran for `spent_us`.
    pub fn report(&mut self, i: usize, spent_us: u32, outcome: Outcome) {
        self.spent_us = self.spent_us.saturating_add(spent_us);
        let st = &mut self.stats[i];
        st.steps += 1;
        st.total_us = st.total_us.saturating_add(spent_us);
        st.max_step_us = st.max_step_us.max(spent_us);
        self.max_us[i] = self.max_us[i].max(spent_us);
        if outcome == Outcome::Done {
            self.finish(i);
        }
    }

    /// An event happened (or a node was finished from outside): the node is done.
    pub fn complete(&mut self, i: usize) {
        if self.state[i] != State::Done {
            if self.state[i] == State::Pending {
                self.stats[i].started_ms = self.now_ms;
            }
            self.finish(i);
        }
    }

    fn finish(&mut self, i: usize) {
        self.state[i] = State::Done;
        self.stats[i].finished_ms = self.now_ms;
        self.bumped &= !(1 << i);
        self.arm(i + 1);
    }
}
