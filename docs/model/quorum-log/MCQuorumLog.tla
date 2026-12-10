---------------------------- MODULE MCQuorumLog ----------------------------
(* Bounds for TLC: four replicas in three zones (r1 the writer's own in   *)
(* az1, r2 and r4 in az2, r3 in az3), so an open or a roll chooses one of *)
(* two peer pairs.                                                         *)
EXTENDS QuorumLog, TLC

CONSTANTS r1, r2, r3, r4, p1, p2, c1, c2

MCR == {r1, r2, r3, r4}
MCPeerSets == {{r2, r3}, {r4, r3}}
MCSym == Permutations(Procs) \cup Permutations(Closers)
=============================================================================
