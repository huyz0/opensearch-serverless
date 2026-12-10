------------------------------ MODULE MCGap ------------------------------
(* A narrowed search for the known one-copy close (ebs-quorum-takeover D2) *)
(* with a three-entry log: one writer process, one successor, one peer     *)
(* set, no lost answers, retries, replays or forgets, and only the own     *)
(* copy's volume lost. Every behaviour here is one of QuorumLog's, so a    *)
(* violation found here is a behaviour of the full model.                  *)
EXTENDS MCQuorumLog

GapNext ==
    \/ Start(p1) \/ Write(p1) \/ Ack(p1) \/ Publish(p1)
    \/ Open(p1, 1, {r1, r2, r3})
    \/ \E r \in R : Append(p1, r, FALSE)
    \/ \E r \in R : Seal(c1, 1, r)
    \/ \E Q \in SUBSET R : Decide(c1, 1, Q)
    \/ \E t, h \in R : Skip(c1, 1, t, h) \/ \E s \in R : Recover(c1, 1, t, s, h)
    \/ \E t, s \in R : Jump(c1, 1, t, s)
    \/ Close(c1, 1)
    \/ Wipe(r1)

GapSpec == Init /\ [][GapNext]_vars
=============================================================================
