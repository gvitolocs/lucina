use std::vec::Vec;

use crate::rules::{held_back, may_begin, may_start, rank, ready};
use crate::tree::*;
use crate::*;

// ---- the rules ----------------------------------------------------------------------------------------------------

#[test]
fn ready_means_every_parent_is_done() {
    assert!(ready(0, 0));
    assert!(ready(0b101, 0b001));
    assert!(ready(0b101, 0b101));
    assert!(!ready(0b101, 0b010));
    assert!(!ready(0b101, 0b111));
    assert!(ready(u32::MAX, u32::MAX));
}

#[test]
fn held_back_while_any_listed_node_runs() {
    assert!(!held_back(0b0110, 0));
    assert!(held_back(0b0110, 0b0100));
    assert!(!held_back(0b0110, 0b1001));
}

#[test]
fn the_first_step_of_a_turn_always_runs_and_later_ones_must_fit() {
    assert!(
        may_start(0, 9_000, 4_000),
        "a step bigger than the budget still runs, alone"
    );
    assert!(may_start(0, 0, 0));
    assert!(may_start(1_000, 3_000, 4_000));
    assert!(!may_start(1_000, 3_001, 4_000));
    assert!(!may_start(4_000, 1, 4_000));
    assert!(may_start(4_000, 0, 4_000));
    assert!(
        !may_start(5_000, 0, 4_000),
        "an overspent turn takes nothing more"
    );
    assert!(!may_start(u32::MAX, u32::MAX, 4_000), "no overflow");
}

#[test]
fn idleness_is_waived_by_a_tab_or_a_deadline() {
    assert!(may_begin(true, 400, 400, false, 0, NEVER));
    assert!(!may_begin(true, 399, 400, false, 0, NEVER));
    assert!(!may_begin(false, 9_999, 400, false, 0, NEVER));
    assert!(
        may_begin(false, 0, 400, true, 0, NEVER),
        "an opened tab does not wait"
    );
    assert!(
        may_begin(false, 0, 400, false, 6_000, 6_000),
        "the deadline does not wait for idleness"
    );
    assert!(!may_begin(false, 0, 400, false, 5_999, 6_000));
}

#[test]
fn rank_puts_bumped_first_then_the_lower_stage_then_the_lower_index() {
    for stage in 0..4u8 {
        for other in 0..4u8 {
            assert!(
                rank(true, stage, 31) < rank(false, other, 0),
                "bumped before the rest"
            );
        }
    }
    assert!(rank(false, 1, 31) < rank(false, 2, 0));
    assert!(rank(false, 2, 3) < rank(false, 2, 4));
    assert!(rank(true, 3, 0) < rank(true, 3, 1));
}

// ---- the tree -----------------------------------------------------------------------------------------------------

#[test]
fn the_tree_is_accepted_and_lists_parents_first_in_stage_order() {
    let s = Sched::new(&NODES).expect("the tree");
    assert_eq!(s.len(), NODES.len());
    for (i, n) in NODES.iter().enumerate() {
        for (p, parent) in NODES.iter().enumerate() {
            if n.parents & (1 << p) != 0 {
                assert!(p < i, "{} lists a later parent {}", n.name, parent.name);
                assert!(
                    parent.stage <= n.stage,
                    "{} (stage {}) waits for {} (stage {})",
                    n.name,
                    n.stage,
                    parent.name,
                    parent.stage
                );
            }
        }
    }
    // the ids name their nodes
    assert_eq!(NODES[FIRST_FRAME].name, "first-frame");
    assert_eq!(NODES[WIFI_UP].name, "wifi-up");
    assert_eq!(NODES[FREE_SPACE].name, "free-space");
}

#[test]
fn the_tab_numbers_are_the_looks() {
    use fortuna_look::layout as l;
    assert_eq!(TAB_HOME as usize, l::TAB_HOME);
    assert_eq!(TAB_GAMES as usize, l::TAB_GAMES);
    assert_eq!(TAB_FILES as usize, l::TAB_FILES);
    assert_eq!(TAB_LUCINA as usize, l::TAB_LUCINA);
    assert_eq!(TAB_SYSTEM as usize, l::TAB_SYSTEM);
}

#[test]
fn wifi_and_ftp_are_in_stage_3_and_wait_for_the_pages_loads() {
    let n = &NODES;
    assert_eq!(n[FTP_START].stage, 3);
    assert!(
        n[FTP_START].parents & bit(INTERACTIVE) != 0
            && n[FTP_START].parents & bit(INDEX_CACHE) != 0
    );
    assert!(
        n[FTP_START].settle_ms >= 400,
        "FTP starts after the shell has been idle"
    );
    // Wi-Fi's own node waits for the FTP thread, which starts it
    assert_eq!(n[WIFI_UP].parents, bit(FTP_START));
    // the index walk and the free-space count come after Wi-Fi is up
    assert!(n[INDEX_WALK].parents & bit(WIFI_UP) != 0);
    assert!(n[FREE_SPACE].parents & bit(WIFI_UP) != 0 && n[FREE_SPACE].min_ms >= 45_000);
    // the card work of stage 2 does not overlap Wi-Fi coming up
    for i in [FILES_ROOT, GAMES_BANNERS] {
        assert_eq!(n[i].stage, 2);
        assert!(
            n[i].not_while & bit(WIFI_UP) != 0,
            "{} may run while Wi-Fi comes up",
            n[i].name
        );
    }
}

#[test]
fn a_bad_tree_is_refused() {
    let a = Spec {
        name: "a",
        stage: 0,
        kind: Kind::Work,
        parents: 0,
        not_while: 0,
        tab: NO_TAB,
        est_us: 0,
        min_ms: 0,
        settle_ms: 0,
        deadline_ms: NEVER,
    };
    let later = Spec { parents: 0b10, ..a };
    assert!(matches!(Sched::new(&[later, a]), Err(Refused::Order(0))));
    let self_parent = Spec { parents: 0b1, ..a };
    assert!(matches!(Sched::new(&[self_parent]), Err(Refused::Order(0))));
    let missing = Spec {
        not_while: 0b100,
        ..a
    };
    assert!(matches!(Sched::new(&[a, missing]), Err(Refused::Order(1))));
    let many = [a; MAX_NODES + 1];
    assert!(matches!(Sched::new(&many), Err(Refused::TooMany)));
    assert!(Sched::new(&[a; MAX_NODES]).is_ok());
}

// ---- running it ---------------------------------------------------------------------------------------------------

/// A boot in simulated time: a turn every 16 ms; every step costs what `cost` says; events come at the times given.
struct Boot<'a> {
    s: Sched<'a>,
    now: u32,
    /// (time, node) of every step, in order.
    steps: Vec<(u32, usize)>,
    /// The spent time of every turn that ran a step, and how many steps it ran.
    turns: Vec<(u32, usize)>,
    /// Steps a node needs before it reports Done.
    more: [u32; MAX_NODES],
    cost: [u32; MAX_NODES],
    started: [Option<u32>; MAX_NODES],
}

impl<'a> Boot<'a> {
    fn new(nodes: &'a [Spec]) -> Boot<'a> {
        let mut cost = [0u32; MAX_NODES];
        for (i, n) in nodes.iter().enumerate() {
            cost[i] = n.est_us;
        }
        Boot {
            s: Sched::new(nodes).unwrap(),
            now: 0,
            steps: Vec::new(),
            turns: Vec::new(),
            more: [0; MAX_NODES],
            cost,
            started: [None; MAX_NODES],
        }
    }

    /// One 16 ms turn. `idle`: the owner is not touching it. `budget`: the turn's loading budget.
    fn turn(&mut self, idle: bool, budget: u32) {
        self.s.begin_turn(self.now, idle, !idle, budget);
        let mut ran = 0;
        loop {
            let done_before = self.s.done_mask();
            let Some(i) = self.s.next(|_| true) else {
                break;
            };
            // never before its parents are done
            assert!(
                rules::ready(done_before, self.s.spec(i).parents),
                "{} started before its parents",
                self.s.spec(i).name
            );
            self.started[i].get_or_insert(self.now);
            self.steps.push((self.now, i));
            let left = self.more[i];
            let outcome = if left > 0 {
                self.more[i] -= 1;
                Outcome::More
            } else {
                Outcome::Done
            };
            self.s.report(i, self.cost[i], outcome);
            ran += 1;
        }
        if ran > 0 {
            self.turns.push((self.s.spent_us(), ran));
        }
        self.now += 16;
    }

    fn run_until(&mut self, ms: u32, idle: bool) {
        while self.now < ms {
            self.turn(idle, TURN_BUDGET_US);
        }
    }

    fn first(&self, i: usize) -> u32 {
        self.started[i].unwrap_or_else(|| panic!("{} never started", NODES[i].name))
    }
}

#[test]
fn an_idle_boot_runs_the_stages_in_order_and_wifi_last() {
    let mut b = Boot::new(&NODES);
    b.more[INDEX_WALK] = 20;
    b.run_until(96, true);
    b.s.complete(FIRST_FRAME);
    b.run_until(160, true);
    b.s.complete(INTERACTIVE);
    b.run_until(3_000, true);
    assert!(b.s.is_done(FTP_START));
    b.s.complete(WIFI_UP);
    b.run_until(5_000, true);
    b.s.complete(TLS_SESSION);
    b.run_until(60_000, true);
    for (i, n) in NODES.iter().enumerate() {
        if n.kind == Kind::Work {
            assert!(b.s.is_done(i), "{} never finished", n.name);
        }
    }
    // stage 1 before stage 2 before Wi-Fi and FTP
    assert!(b.first(INDEX_CACHE) <= b.first(BANNER_LAST));
    assert!(b.first(BANNER_LAST) < b.first(FILES_ROOT));
    assert!(b.first(INDEX_CACHE) < b.first(GAMES_BANNERS));
    assert!(b.first(FILES_ROOT) < b.first(FTP_START));
    assert!(b.first(GAMES_BANNERS) < b.first(FTP_START));
    assert!(b.first(FTP_START) <= b.first(LUCINA_START));
    assert!(b.first(INDEX_WALK) < b.first(CACHE_WRITE));
    // FTP waits for the shell to have been idle for its settle time
    assert!(
        b.first(FTP_START) >= NODES[FTP_START].settle_ms,
        "FTP started at {} ms",
        b.first(FTP_START)
    );
    // the free-space count waits out its minimum time
    assert!(b.first(FREE_SPACE) >= 45_000);
    // the stats say what ran
    assert_eq!(b.s.stat(INDEX_WALK).steps, 21);
    assert_eq!(b.s.stat(INDEX_WALK).max_step_us, NODES[INDEX_WALK].est_us);
}

#[test]
fn no_turn_runs_over_its_budget_except_a_single_big_step() {
    let mut b = Boot::new(&NODES);
    b.more[INDEX_WALK] = 50;
    b.cost[INDEX_CACHE] = 9_000; // a step bigger than the budget: it runs alone
    b.run_until(96, true);
    b.s.complete(FIRST_FRAME);
    b.run_until(160, true);
    b.s.complete(INTERACTIVE);
    b.run_until(3_000, true);
    b.s.complete(WIFI_UP);
    b.run_until(60_000, true);
    assert!(!b.turns.is_empty());
    for (spent, ran) in &b.turns {
        assert!(
            *ran == 1 || *spent <= TURN_BUDGET_US,
            "a turn ran {ran} steps and spent {spent} us"
        );
    }
    // the unsplittable step did run, alone
    assert!(b
        .turns
        .iter()
        .any(|(spent, ran)| *ran == 1 && *spent == 9_000));
}

#[test]
fn a_busy_owner_holds_loading_back_until_the_deadlines() {
    let mut b = Boot::new(&NODES);
    b.run_until(96, false);
    b.s.complete(FIRST_FRAME);
    b.run_until(160, false);
    b.s.complete(INTERACTIVE);
    b.run_until(2_990, false);
    assert!(
        b.steps.is_empty(),
        "nothing starts in a busy shell before a deadline: {:?}",
        b.steps
    );
    b.run_until(3_100, false);
    assert!(
        b.s.is_done(INDEX_CACHE),
        "the stage 1 deadline lets the cache load"
    );
    assert!(!b.s.is_done(FTP_START));
    b.run_until(5_990, false);
    assert!(
        !b.s.is_done(FTP_START) && b.started[FILES_ROOT].is_none(),
        "stage 2 has no deadline"
    );
    b.run_until(6_100, false);
    assert!(
        b.s.is_done(FTP_START),
        "Wi-Fi's deadline: a busy owner cannot keep it off for ever"
    );
}

#[test]
fn opening_a_tab_runs_its_nodes_at_once_ahead_of_everything() {
    let mut b = Boot::new(&NODES);
    b.s.begin_turn(0, true, false, TURN_BUDGET_US);
    b.s.complete(FIRST_FRAME);
    b.s.complete(INTERACTIVE);
    // a busy turn, 20 ms in: only an opened tab may start something now
    b.s.begin_turn(20, false, true, TURN_BUDGET_US);
    assert_eq!(b.s.next(|_| true), None, "busy and before every deadline");
    b.s.visit(TAB_FILES);
    assert!(b.s.is_bumped(FILES_ROOT));
    assert!(
        !b.s.is_bumped(INDEX_CACHE),
        "files-root does not depend on the cache"
    );
    assert_eq!(
        b.s.next(|_| true),
        Some(FILES_ROOT),
        "ahead of the lower-stage index-cache"
    );
    b.s.report(FILES_ROOT, 3_000, Outcome::Done);
    assert!(!b.s.is_bumped(FILES_ROOT), "bumped only until done");
    assert_eq!(b.s.next(|_| true), None, "the rest waits for an idle shell");
}

#[test]
fn opening_a_tab_pulls_in_the_unfinished_nodes_it_depends_on() {
    let mut s = Sched::new(&NODES).unwrap();
    s.begin_turn(0, false, true, TURN_BUDGET_US);
    s.complete(FIRST_FRAME);
    s.complete(INTERACTIVE);
    s.visit(TAB_GAMES);
    assert!(s.is_bumped(GAMES_BANNERS));
    assert!(
        s.is_bumped(INDEX_CACHE),
        "games-banners needs the cache first"
    );
    assert_eq!(s.next(|_| true), Some(INDEX_CACHE));
    s.report(INDEX_CACHE, 2_000, Outcome::Done);
    assert_eq!(
        s.next(|_| true),
        Some(GAMES_BANNERS),
        "bumped, so ahead of banner-last (stage 1)"
    );
}

#[test]
fn card_work_does_not_start_while_wifi_comes_up_unless_the_tab_is_opened() {
    let mut b = Boot::new(&NODES);
    b.s.begin_turn(0, true, false, TURN_BUDGET_US);
    b.s.complete(FIRST_FRAME);
    b.s.complete(INTERACTIVE);
    // Wi-Fi's node is running once FTP has started
    b.s.complete(INDEX_CACHE);
    b.s.complete(FTP_START);
    assert_eq!(b.s.state(WIFI_UP), State::Running);
    b.now = 5_000;
    b.s.begin_turn(5_000, true, false, TURN_BUDGET_US);
    b.s.begin_turn(5_300, true, false, TURN_BUDGET_US);
    let n = b.s.next(|_| true);
    assert_ne!(n, Some(FILES_ROOT), "no listing while Wi-Fi comes up");
    assert_ne!(n, Some(GAMES_BANNERS));
    b.s.visit(TAB_FILES);
    assert_eq!(
        b.s.next(|_| true),
        Some(FILES_ROOT),
        "the owner asked for it"
    );
    b.s.report(FILES_ROOT, 1_000, Outcome::Done);
    b.s.complete(WIFI_UP);
    b.s.begin_turn(5_316, true, false, TURN_BUDGET_US);
    let mut seen = Vec::new();
    while let Some(i) = b.s.next(|_| true) {
        seen.push(i);
        b.s.report(i, 100, Outcome::Done);
    }
    assert!(
        seen.contains(&GAMES_BANNERS),
        "once Wi-Fi is up the rest runs: {seen:?}"
    );
}

#[test]
fn the_kernels_own_gate_holds_a_node_back() {
    let mut s = Sched::new(&NODES).unwrap();
    s.begin_turn(0, true, false, TURN_BUDGET_US);
    s.complete(FIRST_FRAME);
    assert_eq!(
        s.next(|i| i != INDEX_CACHE),
        None,
        "the card is not quiet: nothing else is ready either"
    );
    assert_eq!(s.next(|_| true), Some(INDEX_CACHE));
}

#[test]
fn a_measured_cost_replaces_a_smaller_estimate() {
    let mut s = Sched::new(&NODES).unwrap();
    s.begin_turn(0, true, false, TURN_BUDGET_US);
    s.complete(FIRST_FRAME);
    assert_eq!(s.cost_us(INDEX_CACHE), 6_000);
    assert_eq!(s.next(|_| true), Some(INDEX_CACHE));
    s.report(INDEX_CACHE, 11_000, Outcome::More);
    assert_eq!(s.cost_us(INDEX_CACHE), 11_000);
    s.report(INDEX_CACHE, 500, Outcome::More);
    assert_eq!(s.cost_us(INDEX_CACHE), 11_000, "the largest stays");
    assert_eq!(s.stat(INDEX_CACHE).steps, 2);
    assert_eq!(s.stat(INDEX_CACHE).total_us, 11_500);
}

#[test]
fn events_arm_their_children_and_complete_once() {
    let mut s = Sched::new(&NODES).unwrap();
    assert_eq!(
        s.state(FIRST_FRAME),
        State::Running,
        "no parents: waiting for its event"
    );
    assert_eq!(s.state(INTERACTIVE), State::Pending);
    s.begin_turn(7, true, false, TURN_BUDGET_US);
    s.complete(FIRST_FRAME);
    assert_eq!(s.state(INTERACTIVE), State::Running);
    assert_eq!(s.stat(FIRST_FRAME).finished_ms, 7);
    s.complete(FIRST_FRAME);
    assert_eq!(
        s.stat(FIRST_FRAME).finished_ms,
        7,
        "a second report changes nothing"
    );
    // an event is never handed to the shell as work
    s.begin_turn(8, true, false, TURN_BUDGET_US);
    assert_ne!(s.next(|_| true), Some(INTERACTIVE));
}

#[test]
fn a_started_node_carries_on_in_a_busy_turn() {
    let mut s = Sched::new(&NODES).unwrap();
    s.begin_turn(0, true, false, TURN_BUDGET_US);
    s.complete(FIRST_FRAME);
    s.complete(INTERACTIVE);
    for i in [
        INDEX_CACHE,
        BANNER_LAST,
        FILES_ROOT,
        GAMES_BANNERS,
        FTP_START,
        LUCINA_START,
    ] {
        s.complete(i);
    }
    s.begin_turn(100, true, false, TURN_BUDGET_US);
    s.complete(WIFI_UP);
    s.begin_turn(200, true, false, TURN_BUDGET_US);
    assert_eq!(s.next(|_| true), Some(INDEX_WALK));
    s.report(INDEX_WALK, 1_000, Outcome::More);
    // the owner touches the screen: the walk's next small step still runs (it is a background job of small steps)
    s.begin_turn(216, false, true, TURN_BUDGET_US);
    assert_eq!(s.next(|_| true), Some(INDEX_WALK));
}

#[test]
fn a_redraw_a_loader_caused_does_not_restart_the_settle_time() {
    // an idle boot where every other pass redraws (a loader's result): the quiet time keeps counting, because only
    // the owner's input restarts it
    let mut s = Sched::new(&NODES).unwrap();
    s.begin_turn(0, true, false, TURN_BUDGET_US);
    s.complete(FIRST_FRAME);
    s.complete(INTERACTIVE);
    for i in [INDEX_CACHE, BANNER_LAST, FILES_ROOT, GAMES_BANNERS] {
        s.complete(i);
    }
    let mut started = None;
    for k in 1..60u32 {
        let now = k * 16;
        s.begin_turn(now, k % 2 == 0, false, TURN_BUDGET_US);
        if let Some(i) = s.next(|_| true) {
            assert_eq!(i, FTP_START);
            started = Some(now);
            break;
        }
    }
    let t = started.expect("FTP starts");
    assert!(
        (NODES[FTP_START].settle_ms..NODES[FTP_START].settle_ms + 40).contains(&t),
        "started at {t}"
    );
    // the owner's touch does restart it
    let mut s = Sched::new(&NODES).unwrap();
    s.begin_turn(0, true, false, TURN_BUDGET_US);
    s.complete(FIRST_FRAME);
    s.complete(INTERACTIVE);
    for i in [INDEX_CACHE, BANNER_LAST, FILES_ROOT, GAMES_BANNERS] {
        s.complete(i);
    }
    s.begin_turn(380, true, false, TURN_BUDGET_US);
    s.begin_turn(396, false, true, TURN_BUDGET_US);
    s.begin_turn(412, true, false, TURN_BUDGET_US);
    assert_eq!(s.next(|_| true), None, "touched 16 ms ago");
}
