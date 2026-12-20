---------------------------- MODULE MCQuorumLog ----------------------------
(* Bounds for TLC: four replicas in three zones (r1 the writer's own in   *)
(* az1, r2 and r4 in az2, r3 in az3), so an open or a roll chooses one of *)
(* two peer pairs (three with degraded zones), and az2 may be lost whole.  *)
EXTENDS QuorumLog, TLC

CONSTANTS r1, r2, r3, r4, p1, p2, c1, c2

MCR == {r1, r2, r3, r4}
MCPeerSets == {{r2, r3}, {r4, r3}}
\* With degraded zones (ebs-zone-loss-writes Z1): also both peers in az2.
MCPeerSetsDegraded == MCPeerSets \cup {{r2, r4}}
\* Losing az2 loses r2 and r4 together (the other zones hold one replica).
MCZoneLosses == {{r2, r4}}
MCNoZoneLosses == {}
MCSym == Permutations(Procs) \cup Permutations(Closers)
=============================================================================
