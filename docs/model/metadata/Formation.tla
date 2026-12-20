---------------------------- MODULE Formation ----------------------------
(***************************************************************************)
(* Where a cluster keeps each metadata family, and the boot check that    *)
(* refuses a node set otherwise (ADR 0908 amendments G2a, G2b, G2c;       *)
(* crates/node/src/boot/formation.rs, crates/meta/src/cluster_config.rs   *)
(* set_once_each).                                                        *)
(*                                                                        *)
(* Families: the catalog (descriptors), the members (leases and the       *)
(* members index) and the shards (heads and commit registers). Each node  *)
(* is set to `blob` or `group` for each, and runs a binary of some        *)
(* version that knows only some of the records:                           *)
(*   1  main before G2a: no record, everything on the bucket              *)
(*   2  G2a: the catalog record                                           *)
(*   3  G2b: catalog and members records, in one set_once_each            *)
(*   4  G2c (feature/ebs-mode 841f4bfe): all three records                *)
(* A family a binary does not know is on the bucket for it.               *)
(*                                                                        *)
(* The record is keys inside one register (the cluster config). A boot    *)
(* reads it, makes the bucket checks a version makes for each family it  *)
(* would put on the group with no record, then runs set_once_each: CAS    *)
(* the missing keys from the read; on a lost CAS read again and retry,    *)
(* WITHOUT making the bucket checks again (as the code does). Then the    *)
(* recorded values are compared with the node's own, and the node runs    *)
(* or refuses.                                                            *)
(*                                                                        *)
(* A running node writes its families where it keeps them: it enrols     *)
(* (members index), creates indices (catalog), takes heads and publishes  *)
(* (shards). Nodes stop and restart, and between runs an operator may     *)
(* change a node's settings or binary (a rolling upgrade, a mistake).     *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Nodes,          \* node ids
    Versions,       \* binaries a node may run, a subset of 1..4
    MaxGen,         \* bound on register writes (state constraint)
    Rule,           \* "code": as built (and G2c as designed)
                    \* "absent_is_blob": a key missing from a register that
                    \*   holds an earlier record reads as `blob`
                    \* "fold": as absent_is_blob, and a family a binary does
                    \*   not know, recorded on the group, changes the value
                    \*   of a key it does know (the catalog's), so the
                    \*   older binary's comparison refuses
    HeadsInCheck,   \* G2c's bucket check finds heads (as built: bucket_shards
                    \* lists one key under shards/); FALSE: only commit
                    \* registers, as the ADR 0908 G2c amendment words it
    OtherWrites,    \* PUT _cluster/settings may move the register's generation
    StopTheWorld,   \* a node boots only while every node that is not down
                    \* runs its binary (no mixed versions at once)
    OldBootsLate    \* an older binary may start after a newer one recorded
                    \* a key it does not know (FALSE: upgrades only go
                    \* forward, every old binary is gone by then)

Families == <<"catalog", "members", "shards">>
Fam == {"catalog", "members", "shards"}
Homes == {"blob", "group"}
\* What a store can hold: each family, and commit registers apart from the
\* heads (a shard is taken before anything is published).
Data == Fam \cup {"commits"}
None == "none"

\* The family a version knows the record of, by position: version v knows
\* the first v-1 families.
Knows(v, f) ==
    \/ (f = "catalog" /\ v >= 2)
    \/ (f = "members" /\ v >= 3)
    \/ (f = "shards" /\ v >= 4)

\* Allowed settings: members on the group needs the catalog there, shards on
\* the group need the members there (ADR 0908 G2b, G2c).
Configs == { c \in [Fam -> Homes] :
                /\ (c["members"] = "group" => c["catalog"] = "group")
                /\ (c["shards"] = "group" => c["members"] = "group") }

VARIABLES
    reg,        \* the register: [rec: Fam -> Homes \cup {None}, gen: Nat]
    bucket,     \* Data -> BOOLEAN: the bucket holds data of the family
    group,      \* Data -> BOOLEAN: the group holds data of the family
    pc,         \* node -> "down" | "check" | "cas" | "up" | "refused"
    ver,        \* node -> version of its binary
    cfg,        \* node -> its settings
    seen        \* node -> the register as its boot last read it

vars == <<reg, bucket, group, pc, ver, cfg, seen>>

\* Where node n keeps family f: its setting where its binary knows the
\* family's switch, the bucket otherwise. Versions 1 and 2 have no
\* membership switch, and version 3 no shards switch.
Home(n, f) ==
    IF f = "catalog" THEN (IF ver[n] >= 2 THEN cfg[n]["catalog"] ELSE "blob")
    ELSE IF f = "members" THEN (IF ver[n] >= 3 THEN cfg[n]["members"] ELSE "blob")
    ELSE (IF ver[n] >= 4 THEN cfg[n]["shards"] ELSE "blob")

\* How the boot reads the record of family f from a register value r.
Recorded(r, f) ==
    IF Rule \in {"absent_is_blob", "fold"}
       /\ r.rec[f] = None
       /\ \E g \in Fam : r.rec[g] # None
    THEN "blob"
    ELSE r.rec[f]

Init ==
    /\ reg = [rec |-> [f \in Fam |-> None], gen |-> 0]
    /\ bucket = [f \in Data |-> FALSE]
    /\ group = [f \in Data |-> FALSE]
    /\ pc = [n \in Nodes |-> "down"]
    /\ ver \in [Nodes -> Versions]
    /\ cfg \in [Nodes -> Configs]
    /\ seen = [n \in Nodes |-> reg]

(* A stopped node may come back with other settings or another binary.   *)
Reconfigure(n) ==
    /\ pc[n] \in {"down", "refused"}
    /\ \E v \in Versions, c \in Configs :
          /\ ver' = [ver EXCEPT ![n] = v]
          /\ cfg' = [cfg EXCEPT ![n] = c]
    /\ pc' = [pc EXCEPT ![n] = "down"]
    /\ UNCHANGED <<reg, bucket, group, seen>>

(* The start's read of the cluster config register (persisted.rs).        *)
Boot(n) ==
    /\ pc[n] = "down"
    /\ OldBootsLate \/ \A f \in Fam : reg.rec[f] # None => Knows(ver[n], f)
    /\ StopTheWorld => \A m \in Nodes : pc[m] \in {"down", "refused"} \/ ver[m] = ver[n]
    /\ seen' = [seen EXCEPT ![n] = reg]
    /\ pc' = [pc EXCEPT ![n] = IF ver[n] = 1 THEN "up" ELSE "check"]
    /\ UNCHANGED <<reg, bucket, group, ver, cfg>>

(* The bucket checks, made once, against the boot's read: a family the    *)
(* node would put on the group, with no record of it, refuses when the     *)
(* bucket holds its data. Version 2 checks the catalog (LIST one key),     *)
(* version 3 the members index too (HEAD), version 4 the commit registers  *)
(* (LIST one key), or with HeadsInCheck any head (as built).               *)
BucketHolds(f) ==
    IF f = "shards" /\ ~HeadsInCheck THEN bucket["commits"] ELSE bucket[f]

Check(n) ==
    /\ pc[n] = "check"
    /\ LET stranded == { f \in Fam :
                            /\ Knows(ver[n], f)
                            /\ cfg[n][f] = "group"
                            /\ Recorded(seen[n], f) = None
                            /\ BucketHolds(f) }
       IN pc' = [pc EXCEPT ![n] = IF stranded = {} THEN "cas" ELSE "refused"]
    /\ UNCHANGED <<reg, bucket, group, ver, cfg, seen>>

(* set_once_each: the keys this binary knows and the read lacks.          *)
Missing(n) == { f \in Fam : Knows(ver[n], f) /\ Recorded(seen[n], f) = None }

Agrees(n, r) ==
    /\ \A f \in Fam : Knows(ver[n], f) => Recorded(r, f) = Home(n, f)
    /\ Rule = "fold" =>
         \A f \in Fam : ~Knows(ver[n], f) => Recorded(r, f) \in {None, "blob"}

(* Nothing missing: compare and run or refuse.                            *)
Settle(n) ==
    /\ pc[n] = "cas"
    /\ Missing(n) = {}
    /\ pc' = [pc EXCEPT ![n] = IF Agrees(n, seen[n]) THEN "up" ELSE "refused"]
    /\ UNCHANGED <<reg, bucket, group, ver, cfg, seen>>

(* One CAS from the read; an applied write is the new read.               *)
CasApplied(n) ==
    /\ pc[n] = "cas"
    /\ Missing(n) # {}
    /\ reg.gen = seen[n].gen
    /\ LET r == [rec |-> [f \in Fam |-> IF f \in Missing(n) THEN Home(n, f)
                                         ELSE reg.rec[f]],
                 gen |-> reg.gen + 1]
       IN /\ reg' = r
          /\ seen' = [seen EXCEPT ![n] = r]
    /\ UNCHANGED <<pc, bucket, group, ver, cfg>>

(* A lost CAS, or one whose answer was lost (applied or not): read again. *)
CasLost(n) ==
    /\ pc[n] = "cas"
    /\ Missing(n) # {}
    /\ \/ /\ reg.gen # seen[n].gen
          /\ UNCHANGED reg
       \/ /\ reg.gen = seen[n].gen
          /\ reg' = [rec |-> [f \in Fam |-> IF f \in Missing(n) THEN Home(n, f)
                                            ELSE reg.rec[f]],
                     gen |-> reg.gen + 1]
    /\ seen' = [seen EXCEPT ![n] = reg']
    /\ UNCHANGED <<pc, bucket, group, ver, cfg>>

(* A running node writes one family's data where it keeps it. A version  *)
(* 2 or later node keeps every record key it read: a settings update      *)
(* merges.                                                                *)
Write(n, f) ==
    /\ pc[n] = "up"
    \* a node serves only once enrolled: its members data exists
    /\ f # "members" => IF Home(n, "members") = "blob" THEN bucket["members"]
                         ELSE group["members"]
    \* a head is taken only for an index the catalog holds
    /\ f = "shards" => IF Home(n, "catalog") = "blob" THEN bucket["catalog"]
                       ELSE group["catalog"]
    /\ IF Home(n, f) = "blob"
       THEN /\ bucket' = [bucket EXCEPT ![f] = TRUE]
            /\ UNCHANGED group
       ELSE /\ group' = [group EXCEPT ![f] = TRUE]
            /\ UNCHANGED bucket
    /\ UNCHANGED <<reg, pc, ver, cfg, seen>>

\* A publish: a commit register beside a head the node took.
Publish(n) ==
    /\ pc[n] = "up"
    /\ IF Home(n, "shards") = "blob"
       THEN /\ bucket["shards"]
            /\ bucket' = [bucket EXCEPT !["commits"] = TRUE]
            /\ UNCHANGED group
       ELSE /\ group["shards"]
            /\ group' = [group EXCEPT !["commits"] = TRUE]
            /\ UNCHANGED bucket
    /\ UNCHANGED <<reg, pc, ver, cfg, seen>>

(* PUT _cluster/settings from a running node: the generation moves, the   *)
(* records stay.                                                          *)
SettingsUpdate(n) ==
    /\ OtherWrites
    /\ pc[n] = "up"
    /\ reg' = [reg EXCEPT !.gen = reg.gen + 1]
    /\ UNCHANGED <<bucket, group, pc, ver, cfg, seen>>

Stop(n) ==
    /\ pc[n] \in {"check", "cas", "up"}
    /\ pc' = [pc EXCEPT ![n] = "down"]
    /\ UNCHANGED <<reg, bucket, group, ver, cfg, seen>>

Next ==
    \E n \in Nodes :
        \/ Reconfigure(n) \/ Boot(n) \/ Check(n) \/ Settle(n)
        \/ CasApplied(n) \/ CasLost(n) \/ SettingsUpdate(n) \/ Stop(n)
        \/ Publish(n) \/ \E f \in Fam : Write(n, f)

Spec == Init /\ [][Next]_vars

GenBound == reg.gen <= MaxGen

(***************************************************************************)
(* Properties.                                                             *)
(***************************************************************************)
TypeOK ==
    /\ reg.rec \in [Fam -> Homes \cup {None}]
    /\ pc \in [Nodes -> {"down", "check", "cas", "up", "refused"}]

\* Two running nodes never keep one family in two places: each would take
\* shard heads, leases or names in its own store, and no CAS separates them.
OneHome ==
    \A n, m \in Nodes : (pc[n] = "up" /\ pc[m] = "up") =>
        \A f \in Fam : Home(n, f) = Home(m, f)

\* A running node keeping a family on the group never leaves that family's
\* data behind in the bucket: an old head names writers whose logs a
\* successor must replay, an old catalog's containers look orphaned to the
\* sweep, an old lease names epochs.
NoStranded ==
    \A n \in Nodes : pc[n] = "up" =>
        \A f \in Fam : Home(n, f) = "group" => ~bucket[f]

\* The record, once written, never changes (no update moves it).
RecordStable == [][\A f \in Fam : reg.rec[f] # None => reg'.rec[f] = reg.rec[f]]_vars
=============================================================================
