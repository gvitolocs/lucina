// The integer rules under the boot scheduler: when a node's parents are done, when a node is held back, how a turn's
// time budget is spent, which ready node goes first, and when idleness may be waived. Nodes are bits of a `u32` mask
// (bit i is node i). lib.rs calls these functions and keeps no copy of the rules. Verus checks this very file: `//@`
// lines hold the proof, see scripts/verify-shipped.sh (D-011); verification/fortuna-boot/mutants.sh plants bugs that
// Verus must refuse.
//
// Proved: `ready` and `held_back` are exactly "every parent bit is in done" and "some bit is in both", bit by bit over
// the 32 nodes; `may_start` is exactly "first step of the turn, or it fits what is left", with no overflow; `may_begin`
// is exactly its three reasons; `rank` never overflows and orders nodes by (not bumped, stage, index), lexicographic
// and with no two nodes sharing a rank, for every u8 stage and index ([`lemma_rank_order`]).
// Not proved: the scheduler's bookkeeping in lib.rs (which node is picked from the ranks, the turn and idle clocks) and
// `Sched::new`'s check of the tree (at most 32 nodes, every parent an earlier node, `not_while` inside the tree); the host
// tests in src/tests.rs cover them.

//@ use vstd::arithmetic::power2::{pow2, lemma2_to64};

/// A set of nodes: bit `i` is node `i`.
pub type Mask = u32;

/// The ready node with the smallest rank goes first: the bumped ones (a tab the owner opened) before the others, then
/// the lower stage, then the lower index.
pub const STAGE_SHIFT: u32 = 8;
pub const BUMP_SHIFT: u32 = 16;

// Node i is in the set m.
//@ pub open spec fn bit(m: Mask, i: u32) -> bool { (m >> i) & 1u32 == 1u32 }

// Every node of a is in b.
//@ pub open spec fn within(a: Mask, b: Mask) -> bool { forall|i: u32| i < 32 && #[trigger] bit(a, i) ==> bit(b, i) }

// Some node is in both a and b.
//@ pub open spec fn meet(a: Mask, b: Mask) -> bool { exists|i: u32| i < 32 && #[trigger] bit(a, i) && bit(b, i) }

//@ // `a & !b` is empty exactly when no bit of `a` is missing from `b` (bit_vector reads the 32 bits; the spec reads `bit`).
//@ proof fn lemma_within(a: Mask, b: Mask)
//@     ensures (a & !b == 0u32) == within(a, b),
//@ {
//@     assert((a & !b == 0u32) <==> (forall|i: u32| i < 32 && #[trigger] ((a >> i) & 1u32) == 1u32 ==> ((b >> i) & 1u32) == 1u32)) by (bit_vector);
//@     assert(within(a, b) <==> (forall|i: u32| i < 32 && #[trigger] ((a >> i) & 1u32) == 1u32 ==> ((b >> i) & 1u32) == 1u32)) by {
//@         if within(a, b) {
//@             assert forall|i: u32| i < 32 && #[trigger] ((a >> i) & 1u32) == 1u32 implies ((b >> i) & 1u32) == 1u32 by {
//@                 assert(bit(a, i));
//@             }
//@         }
//@     }
//@ }

//@ // `a & b` is not empty exactly when some bit is in both.
//@ proof fn lemma_meet(a: Mask, b: Mask)
//@     ensures (a & b != 0u32) == meet(a, b),
//@ {
//@     assert((a & b == 0u32) <==> (forall|i: u32| i < 32 && #[trigger] ((a >> i) & 1u32) == 1u32 ==> ((b >> i) & 1u32) != 1u32)) by (bit_vector);
//@     if meet(a, b) {
//@         let i = choose|i: u32| i < 32 && #[trigger] bit(a, i) && bit(b, i);
//@         assert(((a >> i) & 1u32) == 1u32 && ((b >> i) & 1u32) == 1u32);
//@     } else {
//@         assert forall|i: u32| i < 32 && #[trigger] ((a >> i) & 1u32) == 1u32 implies ((b >> i) & 1u32) != 1u32 by {
//@             assert(!(i < 32 && bit(a, i) && bit(b, i)));
//@         }
//@     }
//@ }

/// Every parent of a node is in `done`.
pub fn ready(done: Mask, parents: Mask) -> bool //@ret
//@ ensures ret == within(parents, done),
{
    //@ proof { lemma_within(parents, done); }
    parents & !done == 0
}

/// A node that may not start while another runs: some node of `not_while` is in `running`.
pub fn held_back(running: Mask, not_while: Mask) -> bool //@ret
//@ ensures ret == meet(running, not_while),
{
    //@ proof { lemma_meet(running, not_while); }
    running & not_while != 0
}

/// A step of estimated cost `est_us` may start in a turn that has spent `spent_us` of `budget_us`: the first step of a
/// turn always may (a step larger than the budget would never run otherwise), a later one only if it fits.
pub fn may_start(spent_us: u32, est_us: u32, budget_us: u32) -> bool //@ret
//@ ensures ret == (spent_us == 0 || spent_us as int + est_us as int <= budget_us as int),
{
    spent_us == 0 || (spent_us <= budget_us && est_us <= budget_us - spent_us)
}

/// A node may start now: the shell was idle for at least `settle_ms`, or its tab was opened (`bumped`), or its
/// deadline has passed (a busy owner must not hold the start of Wi-Fi back for ever).
pub fn may_begin(
    idle: bool,
    idle_ms: u32,
    settle_ms: u32,
    bumped: bool,
    now_ms: u32,
    deadline_ms: u32,
) -> bool //@ret
//@ ensures ret == (bumped || (idle && idle_ms >= settle_ms) || now_ms >= deadline_ms),
{
    bumped || (idle && idle_ms >= settle_ms) || now_ms >= deadline_ms
}

// The value `rank` computes, with the shifts as powers of two.
//@ pub open spec fn rank_value(bumped: bool, stage: u8, index: u8) -> int {
//@     (if bumped { 0 } else { pow2(BUMP_SHIFT as nat) as int }) + stage as int * pow2(STAGE_SHIFT as nat) as int + index as int
//@ }

// Node 1 goes before node 2: bumped before not bumped whatever the stage, then the lower stage, then the lower index.
//@ pub open spec fn goes_first(b1: bool, s1: u8, i1: u8, b2: bool, s2: u8, i2: u8) -> bool {
//@     (b1 && !b2) || (b1 == b2 && (s1 < s2 || (s1 == s2 && i1 < i2)))
//@ }

// The ranks order nodes exactly as `goes_first`, and two nodes share a rank only when they are the same node.
//@ pub proof fn lemma_rank_order(b1: bool, s1: u8, i1: u8, b2: bool, s2: u8, i2: u8)
//@     ensures
//@         (rank_value(b1, s1, i1) < rank_value(b2, s2, i2)) == goes_first(b1, s1, i1, b2, s2, i2),
//@         (rank_value(b1, s1, i1) == rank_value(b2, s2, i2)) == (b1 == b2 && s1 == s2 && i1 == i2),
//@ {
//@     lemma2_to64();
//@ }

/// The rank of a node: smaller goes first.
pub fn rank(bumped: bool, stage: u8, index: u8) -> u32 //@ret
//@ ensures ret as int == rank_value(bumped, stage, index),
{
    //@ proof { lemma2_to64(); }
    //@ assert((1u32 << 16u32) == 65536u32) by (bit_vector);
    //@ assert(((stage as u32) << 8u32) == (stage as u32) * 256u32) by (bit_vector) requires (stage as u32) < 256u32;
    (if bumped { 0u32 } else { 1u32 << BUMP_SHIFT })
        + ((stage as u32) << STAGE_SHIFT)
        + index as u32
}
