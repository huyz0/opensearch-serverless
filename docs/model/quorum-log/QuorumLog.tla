---------------------------- MODULE QuorumLog ----------------------------
(***************************************************************************)
(* The quorum write log of one writer node (ADR 0901), as built on         *)
(* feature/ebs-mode: an epoch's single fragment of three replicas (the     *)
(* node's own copy and two peers), write quorum = own copy + one peer,     *)
(* seal quorum = 2 of 3 with matching incarnations, recovery inside the    *)
(* sealed epoch, `closed(L)` by one register CAS, replay bounded by L,     *)
(* a roll that ends the epoch and opens the next on another set, trim      *)
(* riding appends, wiped replicas with new incarnations, and forgetting    *)
(* published closed epochs.                                                *)
(*                                                                         *)
(* Writer processes of the node (Procs) may run at once: a restart in      *)
(* place, a zombie that keeps appending. Closers are successors on other   *)
(* nodes and close any open epoch, a live one too. A process closes        *)
(* epochs (its own ended ones and its predecessor's) only between epochs,  *)
(* before it opens, as open_epoch does.                                    *)
(*                                                                         *)
(* Each step is one replica decision or one register CAS, atomic as the    *)
(* replica's lock and the register's conditional write make them. A lost   *)
(* answer is an append that landed but whose caller never heard.           *)
(*                                                                         *)
(* Bug names a planted fault (see the README); "none" is the protocol.     *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    R,          \* replicas (nodes holding a journal)
    Own,        \* the writer node's own replica
    PeerSets,   \* the peer pairs an open may choose (distinct zones)
    Procs,      \* writer processes of the node, one after another or at once
    Closers,    \* successors on other nodes
    MaxEpoch,
    MaxOrd,
    MaxWipes,   \* volumes lost (replica restarts on a new incarnation)
    ZoneLosses, \* sets of replicas lost together with their zone, one wipe each
    Bug,
    NoProc      \* model value for "no value"

ASSUME Own \in R /\ \A P \in PeerSets : P \subseteq R \ {Own} /\ Cardinality(P) = 2

Epochs == 1..MaxEpoch
Ords   == 1..MaxOrd
Agents == Procs \cup Closers
Sets   == { {Own} \cup P : P \in PeerSets }

Max(a, b) == IF a >= b THEN a ELSE b
Min(a, b) == IF a <= b THEN a ELSE b
SetMax(S) == IF S = {} THEN 0 ELSE CHOOSE x \in S : \A y \in S : y <= x
SetMin(S) == IF S = {} THEN 0 ELSE CHOOSE x \in S : \A y \in S : x <= y

\* Fixed bytes: entry (e, o) written by process p is always <<p, e, o>>.
Val(p, e, o) == <<p, e, o>>
NoVal == <<NoProc, 0, 0>>

EmptyEp == [held |-> FALSE, start |-> 0, last |-> 0, lac |-> 0, trim |-> 0,
            log |-> [o \in Ords |-> NoVal]]
FreshRep(i) == [inc |-> i, floor |-> 0, high |-> 0, dropped |-> {},
                ep |-> [e \in Epochs |-> EmptyEp]]
NoAns == [ok |-> FALSE, inc |-> 0, held |-> FALSE, start |-> 0, last |-> 0,
          lac |-> 0, trim |-> 0]
EmptyCl == [ans |-> [r \in R |-> NoAns], q |-> {}, L |-> 0, lacq |-> 0,
            done |-> [r \in R |-> 0], fin |-> FALSE]
NoReg == [st |-> "none", set |-> {}, inc |-> [r \in R |-> 0], L |-> 0, by |-> NoProc]

VARIABLES
    reg,        \* the ensemble register, per epoch
    rep,        \* replica state
    wp,         \* writer processes
    cl,         \* each agent's close attempt, per epoch
    acked,      \* history: entries a caller saw acknowledged
    published,  \* history: entries in published segments (writer publish or replay)
    wipes

vars == <<reg, rep, wp, cl, acked, published, wipes>>

Init ==
    /\ reg = [e \in Epochs |-> NoReg]
    /\ rep = [r \in R |-> FreshRep(1)]
    /\ wp = [p \in Procs |-> [ph |-> "off", e |-> 0, nxt |-> 0,
                              heard |-> [r \in R |-> 0], lac |-> 0, pub |-> 0]]
    /\ cl = [a \in Agents |-> [e \in Epochs |-> EmptyCl]]
    /\ acked = {}
    /\ published = {}
    /\ wipes = 0

Holds(r, e, o) == rep[r].ep[e].log[o] # NoVal
Matching(e, r) == r \in reg[e].set /\ rep[r].inc = reg[e].inc[r]

\* An epoch record after holding entry o (creating the run at `start`).
Hold(ep, o, v, start) ==
    IF ep.held
    THEN [ep EXCEPT !.last = Max(ep.last, o), !.log[o] = v]
    ELSE [ep EXCEPT !.held = TRUE, !.start = start, !.last = o, !.log[o] = v]

\* Raising lac and trim; entries below the trim are dropped.
Raise(ep, lac, trim) ==
    LET t == Max(ep.trim, trim) IN
    [ep EXCEPT !.lac = Max(ep.lac, lac), !.trim = t,
               !.log = [o \in Ords |-> IF o < t THEN NoVal ELSE ep.log[o]]]

-----------------------------------------------------------------------------
(* Writer processes *)

Start(p) ==
    /\ wp[p].ph = "off"
    /\ wp' = [wp EXCEPT ![p].ph = "on"]
    /\ UNCHANGED <<reg, rep, cl, acked, published, wipes>>

\* Open the next epoch: one CAS, only once every earlier epoch is closed
\* (open_epoch closes them first); incarnations read before the CAS.
Open(p, e, S) ==
    /\ wp[p].ph = "on"
    /\ reg[e].st = "none"
    /\ \A d \in 1..(e - 1) : reg[d].st # "none"
    /\ \A d \in 1..(e - 1) : reg[d].st \in {"closed", "gone"}
    /\ reg' = [reg EXCEPT ![e] = [st |-> "open", set |-> S,
                                  inc |-> [r \in R |-> rep[r].inc], L |-> 0, by |-> p]]
    /\ wp' = [wp EXCEPT ![p] = [ph |-> "live", e |-> e, nxt |-> 0,
                                heard |-> [r \in R |-> 0], lac |-> 0, pub |-> 0]]
    /\ UNCHANGED <<rep, cl, acked, published, wipes>>

\* Planted fault "adopt_live": a restarted process takes over its
\* predecessor's open epoch instead of closing it and opening the next.
Adopt(p, e) ==
    /\ Bug = "adopt_live"
    /\ wp[p].ph = "on"
    /\ reg[e].st = "open"
    /\ reg[e].by # p
    /\ wp' = [wp EXCEPT ![p] = [ph |-> "live", e |-> e, nxt |-> 0,
                                heard |-> [r \in R |-> 0], lac |-> 0, pub |-> 0]]
    /\ UNCHANGED <<reg, rep, cl, acked, published, wipes>>

\* A window's frame is written locally and becomes due at the next ordinal.
Write(p) ==
    /\ wp[p].ph = "live"
    /\ wp[p].nxt < MaxOrd
    /\ wp' = [wp EXCEPT ![p].nxt = @ + 1]
    /\ UNCHANGED <<reg, rep, cl, acked, published, wipes>>

TrimOf(w) == IF Bug = "trim_unpublished" THEN w.lac + 1 ELSE w.pub + 1

\* The replica's append decision (decide.rs `put`, recover = false).
AppendAccepted(r, e, o, v) ==
    LET ep == rep[r].ep[e] IN
    /\ rep[r].inc = reg[e].inc[r]
    /\ e \notin rep[r].dropped
    /\ e >= rep[r].high
    /\ e > rep[r].floor \/ (Bug = "own_skips_floor" /\ r = Own)
    /\ IF ep.held
       THEN \/ o < ep.trim
            \/ o >= ep.start /\ o <= ep.last /\ ep.log[o] = v
            \/ o = ep.last + 1
       ELSE o = 1

\* Send entry heard+1 to replica r with the writer's lac and trim. The newest
\* frame goes from memory; a peer's earlier entries are read back from the
\* own journal (plan.rs), so they go only while the own copy holds them (a
\* trimmed read drops the peer for the epoch). If the replica takes the
\* entry, the writer hears so unless the answer is lost.
Append(p, r, lost) ==
    LET w == wp[p]
        e == w.e
        o == w.heard[r] + 1
        lacS == Min(w.lac, o - 1)
        trimS == Min(TrimOf(w), lacS + 1)
        v == Val(p, e, o)
        ep == rep[r].ep[e]
        held == IF ep.held /\ (o < ep.trim \/ o <= ep.last) THEN ep ELSE Hold(ep, o, v, 1)
    IN
    /\ w.ph = "live"
    /\ r \in reg[e].set
    /\ o <= w.nxt
    /\ r = Own \/ o = w.nxt \/ (Matching(e, Own) /\ Holds(Own, e, o))
    /\ AppendAccepted(r, e, o, v)
    /\ rep' = [rep EXCEPT ![r].high = Max(@, e), ![r].ep[e] = Raise(held, lacS, trimS)]
    /\ wp' = IF lost THEN wp ELSE [wp EXCEPT ![p].heard[r] = o]
    /\ UNCHANGED <<reg, cl, acked, published, wipes>>

\* Acks complete in order: the own copy and one peer heard every entry up to it.
AckLevel(w) ==
    SetMax({o \in 1..w.nxt :
              IF Bug = "ack_own_only"
              THEN w.heard[Own] >= o
              ELSE w.heard[Own] >= o /\ \E r \in reg[w.e].set \ {Own} : w.heard[r] >= o})

Ack(p) ==
    LET w == wp[p] IN
    /\ w.ph = "live"
    /\ AckLevel(w) > w.lac
    /\ wp' = [wp EXCEPT ![p].lac = AckLevel(w)]
    /\ acked' = acked \cup {<<w.e, o, Val(p, w.e, o)>> : o \in 1..AckLevel(w)}
    /\ UNCHANGED <<reg, rep, cl, published, wipes>>

\* The publish-after-copies swap of the next acked entry; the trim follows
\* it on later appends.
Publish(p) ==
    LET w == wp[p] IN
    /\ w.ph = "live"
    /\ w.pub < w.lac
    /\ wp' = [wp EXCEPT ![p].pub = @ + 1]
    /\ published' = published \cup {<<w.e, w.pub + 1, Val(p, w.e, w.pub + 1)>>}
    /\ UNCHANGED <<reg, rep, cl, acked, wipes>>

\* A roll, or too many unknown appends, ends the live epoch; the process
\* closes it with its next open.
End(p) ==
    /\ wp[p].ph = "live"
    /\ wp' = [wp EXCEPT ![p].ph = "on"]
    /\ UNCHANGED <<reg, rep, cl, acked, published, wipes>>

-----------------------------------------------------------------------------
(* Closing an epoch: seal, decide L, recover, close (close.rs, recover.rs) *)

\* A successor closes any open epoch, a live one too; a process closes epochs
\* only between epochs, as open_epoch does (D4: never its own live epoch).
CanClose(a) == IF a \in Closers THEN TRUE ELSE wp[a].ph = "on"

Seal(a, e, r) ==
    LET ep == rep[r].ep[e] IN
    /\ CanClose(a)
    /\ reg[e].st = "open"
    /\ r \in reg[e].set
    /\ cl[a][e].q = {}
    /\ ~cl[a][e].ans[r].ok
    /\ rep' = IF Bug = "seal_no_floor" THEN rep ELSE [rep EXCEPT ![r].floor = Max(@, e)]
       \* (with seal_no_floor, recovery's "sealed epoch" check is also waived,
       \* so the fault removes only the fence)
    /\ cl' = [cl EXCEPT ![a][e].ans[r] =
                [ok |-> TRUE, inc |-> rep[r].inc, held |-> ep.held, start |-> ep.start,
                 last |-> IF ep.held THEN Max(ep.last, ep.trim - 1) ELSE 0,
                 lac |-> ep.lac, trim |-> ep.trim]]
    /\ UNCHANGED <<reg, wp, acked, published, wipes>>

Counted(a, e) ==
    {r \in reg[e].set : cl[a][e].ans[r].ok
                        /\ (cl[a][e].ans[r].inc = reg[e].inc[r] \/ Bug = "ignore_inc")}

QuorumSize == IF Bug = "seal_one" THEN 1 ELSE 2

Decide(a, e, Q) ==
    LET c == cl[a][e]
        lasts == {c.ans[r].last : r \in Q}
        L == IF Bug = "min_L" THEN SetMin(lasts) ELSE SetMax(lasts)
    IN
    /\ CanClose(a)
    /\ reg[e].st = "open"
    /\ c.q = {}
    /\ Q \subseteq Counted(a, e)
    /\ Cardinality(Q) >= QuorumSize
    /\ cl' = [cl EXCEPT ![a][e] =
                [c EXCEPT !.q = Q, !.L = L,
                          !.lacq = SetMax({c.ans[r].lac : r \in Q}),
                          !.done = [r \in R |->
                                      IF Bug = "no_recover" THEN L
                                      ELSE IF c.ans[r].held THEN c.ans[r].last ELSE 0]]]
    /\ UNCHANGED <<reg, rep, wp, acked, published, wipes>>

Base(an) == Max(an.start, an.trim)
Covers(an, o) == an.held /\ Base(an) <= o /\ o <= an.last

\* The answered replicas holding L; the code takes one of them by answer
\* order, so h ranges over all of them.
Holders(a, e) == {s \in cl[a][e].q : cl[a][e].ans[s].held /\ cl[a][e].ans[s].last = cl[a][e].L}

\* Where recovery into target t goes next: on from what it holds, or, holding
\* nothing, from the first entry holder h of L keeps.
NextOrd(a, e, t, h) ==
    LET c == cl[a][e] IN
    IF c.done[t] > 0 THEN c.done[t] + 1 ELSE Base(c.ans[h])

\* Copy entry NextOrd from a sealing replica whose answer covers it (the read
\* names that replica's incarnation) into target t (the recover names the
\* fragment's incarnation): identical bytes only, on a sealed epoch.
Recover(a, e, t, s, h) ==
    LET c == cl[a][e]
        o == NextOrd(a, e, t, h)
        v == rep[s].ep[e].log[o]
        tep == rep[t].ep[e]
    IN
    /\ CanClose(a)
    /\ c.q # {} /\ ~c.fin
    /\ t \in c.q /\ s \in c.q /\ h \in Holders(a, e)
    /\ c.done[t] < c.L
    /\ o <= c.L
    /\ Covers(c.ans[s], o)
    /\ rep[s].inc = c.ans[s].inc
    /\ Holds(s, e, o)
    /\ rep[t].inc = reg[e].inc[t]
    /\ e \notin rep[t].dropped
    /\ rep[t].floor >= e \/ Bug = "seal_no_floor"
    /\ IF tep.held
       THEN /\ o >= tep.trim /\ o >= tep.start
            /\ \/ o <= tep.last /\ tep.log[o] = v
               \/ o = tep.last + 1
       ELSE TRUE
    \* A target that held nothing starts at the holder's base and takes it as
    \* its trim too (ebs-quorum-wedge), so reads below it answer Trimmed.
    /\ rep' = [rep EXCEPT ![t].ep[e] = IF tep.held /\ o <= tep.last THEN tep
                                       ELSE IF tep.held THEN Hold(tep, o, v, o)
                                       ELSE Raise(Hold(tep, o, v, o), 0, o)]
    /\ cl' = [cl EXCEPT ![a][e].done[t] = o]
    /\ UNCHANGED <<reg, wp, acked, published, wipes>>

\* A target whose next entry no answer covers is filled by a jump
\* (ebs-quorum-wedge): a recover run from source s's base T, carrying trim T.
\* The target takes it only on a sealed epoch with first = trim, raises its
\* trim to T, drops what lies below and holds entry T. Planted fault
\* jump_trim_L jumps from L instead, past entries nobody published.
Jump(a, e, t, s) ==
    LET c == cl[a][e]
        o == c.done[t] + 1
        T == IF Bug = "jump_trim_L" THEN c.L ELSE Base(c.ans[s])
        v == rep[s].ep[e].log[T]
        tep == rep[t].ep[e]
    IN
    /\ Bug # "skip_target"
    /\ CanClose(a)
    /\ c.q # {} /\ ~c.fin
    /\ t \in c.q /\ s \in c.q
    /\ c.done[t] > 0 /\ c.done[t] < c.L
    /\ ~\E x \in c.q : Covers(c.ans[x], o)
    /\ T > o
    /\ Covers(c.ans[s], T)
    /\ rep[s].inc = c.ans[s].inc
    /\ Holds(s, e, T)
    /\ rep[t].inc = reg[e].inc[t]
    /\ e \notin rep[t].dropped
    /\ rep[t].floor >= e \/ Bug = "seal_no_floor"
    /\ tep.held => (tep.trim <= T /\ T > tep.last + 1)
    /\ rep' = [rep EXCEPT ![t].ep[e] = Raise(Hold(tep, T, v, T), 0, T)]
    /\ cl' = [cl EXCEPT ![a][e].done[t] = T]
    /\ UNCHANGED <<reg, wp, acked, published, wipes>>

\* Planted fault skip_target: the D2 skip the jump replaced. An entry at or
\* below the confirmed one that no answer covers skips the target.
Skip(a, e, t, h) ==
    LET c == cl[a][e]
        o == NextOrd(a, e, t, h)
    IN
    /\ Bug = "skip_target"
    /\ CanClose(a)
    /\ c.q # {} /\ ~c.fin
    /\ t \in c.q /\ h \in Holders(a, e)
    /\ c.done[t] < c.L
    /\ o <= c.lacq
    /\ ~\E s \in c.q : Covers(c.ans[s], o)
    /\ cl' = [cl EXCEPT ![a][e].done[t] = c.L]
    /\ UNCHANGED <<reg, rep, wp, acked, published, wipes>>

\* closed(L) by CAS; a closer that finds the epoch closed takes the register's L.
Close(a, e) ==
    LET c == cl[a][e] IN
    /\ CanClose(a)
    /\ c.q # {} /\ ~c.fin
    /\ \A t \in c.q : c.done[t] >= c.L
    /\ reg' = IF reg[e].st = "open"
              THEN [reg EXCEPT ![e].st = "closed", ![e].L = c.L]
              ELSE reg
    /\ cl' = [cl EXCEPT ![a][e].fin = TRUE]
    /\ UNCHANGED <<rep, wp, acked, published, wipes>>

\* A failed close (a read or recover refused, a crash) is retried from a fresh seal.
Reset(a, e) ==
    /\ cl[a][e] # EmptyCl
    /\ reg[e].st = "open"
    /\ cl' = [cl EXCEPT ![a][e] = EmptyCl]
    /\ UNCHANGED <<reg, rep, wp, acked, published, wipes>>

-----------------------------------------------------------------------------
(* Replay, forget, failures *)

Readable(e, o) == {r \in reg[e].set : Matching(e, r) /\ Holds(r, e, o)}
InPublished(e, o) == \E x \in published : x[1] = e /\ x[2] = o

\* Replay reads entry o (at most L) of a closed epoch from any replica of the
\* fragment whose incarnation matches, never past L. Whether a takeover can
\* read every entry it needs is Replayable's question.
Replay(e, o, r) ==
    /\ reg[e].st = "closed"
    /\ o <= reg[e].L
    /\ r \in Readable(e, o)
    /\ published' = published \cup {<<e, o, rep[r].ep[e].log[o]>>}
    /\ published' # published
    /\ UNCHANGED <<reg, rep, wp, cl, acked, wipes>>

\* A closed epoch whose every entry up to L is published leaves the register.
Forget(e) ==
    /\ reg[e].st = "closed"
    /\ \A o \in 1..reg[e].L : InPublished(e, o) \/ Bug = "forget_unpublished"
    /\ reg' = [reg EXCEPT ![e].st = "gone"]
    /\ UNCHANGED <<rep, wp, cl, acked, published, wipes>>

\* A replica drops a forgotten epoch and refuses it from then on.
ReplicaForget(r, e) ==
    /\ reg[e].st = "gone"
    /\ e \notin rep[r].dropped
    /\ rep' = [rep EXCEPT ![r].ep[e] = EmptyEp, ![r].dropped = @ \cup {e}]
    /\ UNCHANGED <<reg, wp, cl, acked, published, wipes>>

\* A volume lost: the replica comes back empty with a new incarnation.
Wipe(r) ==
    /\ wipes < MaxWipes
    /\ rep' = [rep EXCEPT ![r] = FreshRep(rep[r].inc + 1)]
    /\ wipes' = wipes + 1
    /\ UNCHANGED <<reg, wp, cl, acked, published>>

\* A zone lost: every replica in it comes back empty, counted as one loss.
WipeZone(Z) ==
    /\ wipes < MaxWipes
    /\ rep' = [r \in R |-> IF r \in Z THEN FreshRep(rep[r].inc + 1) ELSE rep[r]]
    /\ wipes' = wipes + 1
    /\ UNCHANGED <<reg, wp, cl, acked, published>>

Next ==
    \/ \E p \in Procs :
          \/ Start(p) \/ Write(p) \/ Ack(p) \/ Publish(p) \/ End(p)
          \/ \E e \in Epochs, S \in Sets : Open(p, e, S)
          \/ \E e \in Epochs : Adopt(p, e)
          \/ \E r \in R, lost \in BOOLEAN : Append(p, r, lost)
    \/ \E a \in Agents, e \in Epochs :
          \/ Close(a, e) \/ Reset(a, e)
          \/ \E r \in R : Seal(a, e, r)
          \/ \E Q \in SUBSET R : Decide(a, e, Q)
          \/ \E t, h \in R : Skip(a, e, t, h) \/ \E s \in R : Recover(a, e, t, s, h)
          \/ \E t, s \in R : Jump(a, e, t, s)
    \/ \E e \in Epochs :
          \/ Forget(e)
          \/ \E r \in R : ReplicaForget(r, e)
          \/ \E o \in Ords, r \in R : Replay(e, o, r)
    \/ \E r \in R : Wipe(r)
    \/ \E Z \in ZoneLosses : WipeZone(Z)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
(* Safety *)

\* Fixed bytes: two replicas never hold different bytes at one entry.
Agreement ==
    \A r1, r2 \in R, e \in Epochs, o \in Ords :
        (Holds(r1, e, o) /\ Holds(r2, e, o)) => rep[r1].ep[e].log[o] = rep[r2].ep[e].log[o]

\* No acknowledged entry lies above its epoch's closed L.
NoAckAboveL ==
    \A x \in acked : reg[x[1]].st \in {"closed", "gone"} => x[2] <= reg[x[1]].L

\* An acknowledged entry is published or on a replica of its fragment whose
\* incarnation matches (the log survives one lost volume: MaxWipes = 1).
Durable ==
    \A x \in acked :
        \/ x \in published
        \/ \E r \in reg[x[1]].set : Matching(x[1], r) /\ rep[r].ep[x[1]].log[x[2]] = x[3]

\* What is published at an entry is what was acknowledged there.
PublishedRight ==
    \A x \in published, y \in acked : (x[1] = y[1] /\ x[2] = y[2]) => x[3] = y[3]

\* A forgotten epoch lost no acknowledged entry.
ForgetSafe ==
    \A x \in acked : reg[x[1]].st = "gone" => x \in published

\* Availability, not loss of acked data: every entry up to a closed epoch's
\* L can still be replayed: published, or
\* served by a replica of the fragment (recovery left it on a write quorum,
\* so one lost volume does not stall the takeover).
Replayable ==
    \A e \in Epochs :
        reg[e].st = "closed" => \A o \in 1..reg[e].L : InPublished(e, o) \/ Readable(e, o) # {}

\* Availability: an open epoch keeps two replicas of its fragment whose
\* incarnations match, a seal quorum, so it can still be closed. With peers
\* in two zones one lost zone leaves two; a degraded epoch (both peers in
\* one zone) loses its quorum with that zone: the known wedge of
\* docs/specs/ebs-zone-loss-writes Z3, not a loss of acked data.
Sealable ==
    \A e \in Epochs :
        reg[e].st = "open" => Cardinality({r \in reg[e].set : Matching(e, r)}) >= 2

\* One value per entry across everything published.
PublishedUnique ==
    \A x, y \in published : (x[1] = y[1] /\ x[2] = y[2]) => x[3] = y[3]

\* A replica's trim is proof of publish (the takeover reads Trimmed so).
TrimPublished ==
    \A r \in R, e \in Epochs, o \in Ords :
        (rep[r].ep[e].held /\ o < rep[r].ep[e].trim) => InPublished(e, o)

Safety == Agreement /\ NoAckAboveL /\ Durable /\ PublishedRight /\ PublishedUnique
          /\ ForgetSafe /\ TrimPublished /\ Replayable

=============================================================================
