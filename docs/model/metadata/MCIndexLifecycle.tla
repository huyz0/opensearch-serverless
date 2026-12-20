------------------------- MODULE MCIndexLifecycle -------------------------
(* Model values for IndexLifecycle: two incarnations of one name, in order. *)
EXTENDS IndexLifecycle, TLC
CONSTANTS u1, u2
MCUuidSeq == <<u1, u2>>
MCUuidSeq1 == <<u1>>
CONSTANTS w1, w2
MCSym == Permutations({w1, w2})
=============================================================================
