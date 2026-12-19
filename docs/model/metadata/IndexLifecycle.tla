-------------------------- MODULE IndexLifecycle --------------------------
(***************************************************************************)
(* One index name through create, delete, create again, with the writers *)
(* that may miss a delete, and everything that removes what a deleted     *)
(* index leaves: the delete itself, the reclaim of its intent, the orphan  *)
(* sweep, and (local-nodes mode) each holder's own GC. Points in time pin *)
(* what they froze. Ported from crates/meta/src/lifecycle (create_index,  *)
(* delete_index_with, reclaim_inner, shards::purge), crates/meta/src/pit   *)
(* (capture), crates/janitor/src/orphans (slice, purge),                  *)
(* crates/cluster/src/heads/store.rs (acquire), the writer's publish      *)
(* (crates/writer/src/publish) and crates/node/src/node_gc.rs.            *)
(*                                                                        *)
(* Mode "s3": descriptors, heads and commit registers are registers in    *)
(* the bucket, a shard's segment blobs sit in its container in the bucket *)
(* beside its commit register. Mode "ebs": descriptors, heads and commit  *)
(* registers are on the state group (G2a, G2b, G2c), segment blobs on the *)
(* writer's node disk; the reclaim queue and the orphan sweep's listing   *)
(* stay on the bucket, which holds no container of an ebs index. Every    *)
(* register is linearizable in both: per-key CAS, create and delete.      *)
(*                                                                        *)
(* One shard. Uuids are minted per create, in order. A step is one        *)
(* register or blob operation, as the code makes them; a LIST is a        *)
(* snapshot taken in one step and acted on in later steps.                *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
    Mode,       \* "s3" or "ebs"
    Writers,    \* writer nodes
    Uuids,      \* incarnations, created in the order of UuidSeq
    UuidSeq,    \* a sequence of the Uuids
    MaxTerm,    \* bound on head terms
    MaxDeletes, \* bound on delete requests
    MaxTakes,   \* bound on heads written in all (a head swept away is taken
                \* again at term 1, so terms alone do not bound takes)
    MaxBlobs,   \* bound on blobs a writer writes in all
    Pits,       \* point-in-time ids ({} for none)
    MaxCatGen,  \* bound on descriptor changes
    Bug,        \* "none" or a planted fault (README.md)
    ReclaimLate, \* TRUE: a reclaim takes an intent only once the delete that
                \* filed it has stopped (the 120 s delay always holds);
                \* FALSE: at any time (a delete that stalls, or a removal
                \* answered with an error that lands later)
    SweepOn,    \* the orphan sweep runs (serverless.janitor.orphan_slice_budget
                \* above 0; the default, 0, turns it off)
    Fixes       \* proposed changes, a subset of
                \*   "register_sweep": the orphan sweep also walks the commit
                \*     registers the group holds (ebs), not only the bucket
                \*   "head_sweep": the sweep also removes a head naming an
                \*     incarnation that is not the live one

None == "none"
\* Absent registers and an idle writer, as records (TLC compares records
\* only with records).
NoHead == [u |-> None, owner |-> None, term |-> 0, gen |-> 0]
NoCommit == [on |-> FALSE, blobs |-> {}, term |-> 0]
NoHeld == [u |-> None, term |-> 0]
Term == 1..MaxTerm
\* A blob is named by the incarnation, the term it was written at and a
\* sequence number; the model only needs to tell them apart.
Blob == [u: Uuids, t: Term, k: 1..MaxBlobs]

VARIABLES
    cat,        \* the descriptor: the live uuid or None
    catGen,     \* its generation (a mapping change moves it)
    made,       \* how many uuids were created
    head,       \* the shard head (keyed by the name, not the uuid):
                \*   [u, owner, term, gen] or None
    headGen,    \* the next head generation
    commit,     \* commit register per uuid: [blobs, term] or None
    bucket,     \* blobs in the bucket, per uuid (s3)
    disk,       \* blobs on each writer's disk, per uuid (ebs)
    queue,      \* reclaim intents: [id, u, hadWriter]; the id tells apart the
                \* intents two deletes file (their keys differ by minute)
    cache,      \* each writer's view of the descriptor (may be stale)
    held,       \* each writer's shard: [u, term] or None
    pending,    \* blobs a writer wrote and has not published
    written,    \* how many blobs each writer wrote in all
    dpc, dr,    \* the delete: step and what it read
    rpc, rr,    \* the reclaim: step, the intent it took and what it read
    spc, sr,    \* the orphan sweep: step and what it listed and read
    ppc, pr,    \* the purges the three run: step and its state, per actor
    pits        \* point-in-time state per id

vars == <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
          cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

Actors == {"del", "rec", "sweep"}

\* Where an incarnation's blobs are.
Data(u) == IF Mode = "s3" THEN bucket[u]
           ELSE UNION { disk[w][u] : w \in Writers }

\* Whether a register for u's commit is in the bucket's container, where the
\* orphan sweep's listing sees it.
CommitListed(u) == Mode = "s3" /\ commit[u].on

\* Live points in time pin the incarnation they froze; one still capturing
\* pins the name, every incarnation (the marker is written first).
Pinned(u) ==
    \E p \in Pits :
        \/ pits[p].st = "marking"
        \/ pits[p].st = "capturing"
        \/ pits[p].st = "verify"
        \/ (pits[p].st = "live" /\ pits[p].u = u)

Init ==
    /\ cat = None /\ catGen = 0 /\ made = 0
    /\ head = NoHead /\ headGen = 1
    /\ commit = [u \in Uuids |-> NoCommit]
    /\ bucket = [u \in Uuids |-> {}]
    /\ disk = [w \in Writers |-> [u \in Uuids |-> {}]]
    /\ queue = {}
    /\ cache = [w \in Writers |-> None]
    /\ held = [w \in Writers |-> NoHeld]
    /\ pending = [w \in Writers |-> {}]
    /\ written = [w \in Writers |-> 0]
    /\ dpc = "idle" /\ dr = [run |-> 0, u |-> None, gen |-> 0, hgen |-> 0, hadWriter |-> FALSE]
    /\ rpc = "idle" /\ rr = [i |-> [id |-> 0, u |-> None, hadWriter |-> FALSE], reappeared |-> FALSE]
    /\ spc = "idle" /\ sr = [listed |-> {}, live |-> None, todo |-> {}]
    /\ ppc = [a \in Actors |-> "idle"]
    /\ pr = [a \in Actors |-> [u |-> None, listed |-> {}, reg |-> FALSE]]
    /\ pits = [p \in Pits |-> [st |-> "none", u |-> None, blobs |-> {}]]

(***************************************************************************)
(* The catalog.                                                            *)
(***************************************************************************)
Create ==
    /\ cat = None
    /\ made < Len(UuidSeq)
    /\ cat' = UuidSeq[made + 1]
    /\ made' = made + 1
    /\ catGen' = catGen + 1
    /\ UNCHANGED <<head, headGen, commit, bucket, disk, queue, cache, held,
                   pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

\* A mapping or settings change: the descriptor's generation moves.
Change ==
    /\ cat # None
    /\ catGen < MaxCatGen
    /\ catGen' = catGen + 1
    /\ UNCHANGED <<cat, made, head, headGen, commit, bucket, disk, queue, cache,
                   held, pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

(***************************************************************************)
(* Writers. A writer serves the incarnation its cache names; the cache is  *)
(* refreshed from the change stripes at some later time. A writer told of  *)
(* a delete (the local callback, or the stripes) lets go of the shard.     *)
(***************************************************************************)
Refresh(w) ==
    /\ cache[w] # cat
    /\ cache' = [cache EXCEPT ![w] = cat]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   held, pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

\* ShardHeadStore::acquire: an absent head is created at term 1; an unowned
\* head, one whose owner's lease has run out (any time, in the model), and
\* one of another incarnation are taken at the next term.
Acquire(w) ==
    /\ held[w] = NoHeld
    /\ cache[w] # None
    /\ LET u == cache[w]
           t == IF head = NoHead THEN 1 ELSE head.term + 1
       IN /\ t <= MaxTerm
          /\ headGen <= MaxTakes
          /\ IF head = NoHead THEN TRUE ELSE head.owner # w
          /\ head' = [u |-> u, owner |-> w, term |-> t, gen |-> headGen]
          /\ headGen' = headGen + 1
          /\ held' = [held EXCEPT ![w] = [u |-> u, term |-> t]]
    /\ UNCHANGED <<cat, catGen, made, commit, bucket, disk, queue, cache,
                   pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

\* A segment blob, to the bucket (s3) or the writer's own disk (ebs).
WriteBlob(w) ==
    /\ held[w] # NoHeld
    /\ written[w] < MaxBlobs
    /\ LET b == [u |-> held[w].u, t |-> held[w].term, k |-> written[w] + 1]
       IN /\ IF Mode = "s3"
             THEN /\ bucket' = [bucket EXCEPT ![b.u] = @ \cup {b}]
                  /\ UNCHANGED disk
             ELSE /\ disk' = [disk EXCEPT ![w][b.u] = @ \cup {b}]
                  /\ UNCHANGED bucket
          /\ pending' = [pending EXCEPT ![w] = @ \cup {b}]
          /\ written' = [written EXCEPT ![w] = @ + 1]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, queue, cache, held,
                   dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

\* The publish: a swap of the commit register over what the writer read,
\* naming what it named plus the pending blobs. A register at a higher
\* term fences it (PublishError::Stale). An absent register is created:
\* the writer cannot tell a purged register from one never written.
Publish(w) ==
    /\ held[w] # NoHeld
    /\ pending[w] # {}
    /\ LET u == held[w].u
           t == held[w].term
       IN IF commit[u].term > t
          THEN /\ held' = [held EXCEPT ![w] = NoHeld]
               /\ pending' = [pending EXCEPT ![w] = {}]
               /\ UNCHANGED commit
          ELSE /\ commit' = [commit EXCEPT ![u] =
                    [on |-> TRUE, blobs |-> @.blobs \cup pending[w], term |-> t]]
               /\ pending' = [pending EXCEPT ![w] = {}]
               /\ UNCHANGED held
    /\ UNCHANGED <<cat, catGen, made, head, headGen, bucket, disk, queue, cache,
                   written, dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

\* Told the index is gone (its cache shows another incarnation, or none),
\* or stopping: let go. Unpublished blobs stay where they were written.
LetGo(w) ==
    /\ held[w] # NoHeld
    /\ held' = [held EXCEPT ![w] = NoHeld]
    /\ pending' = [pending EXCEPT ![w] = {}]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, written, dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

\* ShardHeadStore::release (opener give_back): a writer that has published
\* everything it acknowledged clears the owner of a head that still names
\* it at its term for its incarnation, keeping term and uuid; the swap
\* writes a new generation. Then it stops holding the shard.
Release(w) ==
    /\ held[w] # NoHeld
    /\ pending[w] = {}
    /\ head # NoHead
    /\ head.owner = w /\ head.term = held[w].term /\ head.u = held[w].u
    /\ headGen <= MaxTakes
    /\ head' = [head EXCEPT !.owner = None, !.gen = headGen]
    /\ headGen' = headGen + 1
    /\ held' = [held EXCEPT ![w] = NoHeld]
    /\ UNCHANGED <<cat, catGen, made, commit, bucket, disk, queue, cache,
                   pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

(***************************************************************************)
(* The purge of one incarnation's shard, run by the delete, the reclaim   *)
(* or the sweep (actor a). shards::purge and orphans::purge: the pins are  *)
(* read first (the sweep reads them before its claim; the model reads     *)
(* them here); a commit register held elsewhere (ebs) is removed first;   *)
(* then the bucket's container is listed and what was listed deleted; in  *)
(* s3 the register is one of the container's keys and goes with it (the   *)
(* orphan purge deletes it last, after the listed blobs).                 *)
(***************************************************************************)
StartPurge(a, u) ==
    /\ ppc' = [ppc EXCEPT ![a] = "pins"]
    /\ pr' = [pr EXCEPT ![a] = [u |-> u, listed |-> {}, reg |-> FALSE]]

PurgePins(a) ==
    /\ ppc[a] = "pins"
    /\ IF Pinned(pr[a].u) /\ Bug # "purge_ignores_pins"
       THEN ppc' = [ppc EXCEPT ![a] = "done"]
       ELSE ppc' = [ppc EXCEPT ![a] = IF Mode = "ebs" THEN "register" ELSE "list"]
    /\ UNCHANGED <<pr, cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, pits>>

PurgeRegister(a) ==
    /\ ppc[a] = "register"
    /\ commit' = [commit EXCEPT ![pr[a].u] = NoCommit]
    /\ ppc' = [ppc EXCEPT ![a] = "list"]
    /\ UNCHANGED <<pr, cat, catGen, made, head, headGen, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, pits>>

PurgeList(a) ==
    /\ ppc[a] = "list"
    /\ pr' = [pr EXCEPT ![a].listed = bucket[pr[a].u],
                        ![a].reg = CommitListed(pr[a].u)]
    /\ ppc' = [ppc EXCEPT ![a] = "delete"]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, pits>>

PurgeDelete(a) ==
    /\ ppc[a] = "delete"
    /\ bucket' = [bucket EXCEPT ![pr[a].u] = @ \ pr[a].listed]
    /\ commit' = IF pr[a].reg THEN [commit EXCEPT ![pr[a].u] = NoCommit] ELSE commit
    /\ ppc' = [ppc EXCEPT ![a] = "done"]
    /\ UNCHANGED <<pr, cat, catGen, made, head, headGen, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, pits>>

Purging(a) == PurgePins(a) \/ PurgeRegister(a) \/ PurgeList(a) \/ PurgeDelete(a)

(***************************************************************************)
(* The delete (delete_index_with, conditional deletes).                    *)
(***************************************************************************)
DelRead ==
    /\ dpc = "idle"
    /\ cat # None
    /\ dr.run < MaxDeletes
    /\ LET mine == IF head = NoHead THEN FALSE ELSE head.u = cat
       IN dr' = [run |-> dr.run + 1, u |-> cat, gen |-> catGen,
                 hgen |-> IF mine THEN head.gen ELSE 0,
                 hadWriter |-> mine /\ head.owner # None]
    /\ dpc' = "intent"
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, rpc, rr, spc, sr, ppc, pr, pits>>

DelIntent ==
    /\ dpc = "intent"
    /\ queue' = queue \cup {[id |-> dr.run, u |-> dr.u, hadWriter |-> dr.hadWriter]}
    /\ dpc' = "remove"
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk,
                   cache, held, pending, written, dr, rpc, rr, spc, sr, ppc, pr, pits>>

\* The descriptor's conditional delete at the generation read; a lost one
\* ends the delete (a concurrent change won).
DelRemove ==
    /\ dpc = "remove"
    /\ IF catGen = dr.gen /\ cat = dr.u
       THEN /\ cat' = None
            /\ catGen' = catGen + 1
            /\ dpc' = "heads"
       ELSE /\ dpc' = "idle"
            /\ UNCHANGED <<cat, catGen>>
    /\ UNCHANGED <<made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dr, rpc, rr, spc, sr, ppc, pr, pits>>

\* The heads read are removed if unchanged; then a shard that had no
\* writer is purged at once, one that had waits for the reclaim.
DelHeads ==
    /\ dpc = "heads"
    /\ head' = IF head # NoHead /\ dr.hgen # 0 /\ head.gen = dr.hgen THEN NoHead ELSE head
    /\ IF dr.hadWriter
       THEN /\ dpc' = "idle"
            /\ UNCHANGED <<ppc, pr>>
       ELSE /\ dpc' = "purge"
            /\ StartPurge("del", dr.u)
    /\ UNCHANGED <<cat, catGen, made, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dr, rpc, rr, spc, sr, pits>>

DelPurged ==
    /\ dpc = "purge" /\ ppc["del"] = "done"
    /\ dpc' = "idle"
    /\ ppc' = [ppc EXCEPT !["del"] = "idle"]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dr, rpc, rr, spc, sr, pr, pits>>

\* A delete may stop after any step (a crash, an error): what it filed stays.
DelCrash ==
    /\ dpc \in {"intent", "remove", "heads"}
    /\ dpc' = "idle"
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dr, rpc, rr, spc, sr, ppc, pr, pits>>

(***************************************************************************)
(* The reclaim of an intent that fell due (reclaim_inner): nothing if the  *)
(* index is live under that uuid; else remove the heads still naming it,  *)
(* and purge when a shard had a writer or a head reappeared. The intent   *)
(* is deleted once that is done.                                           *)
(***************************************************************************)
RecTake ==
    /\ rpc = "idle"
    /\ \E i \in queue :
         /\ ReclaimLate => ~(dpc # "idle" /\ i.id = dr.run)
         /\ rr' = [i |-> i, reappeared |-> FALSE]
         /\ rpc' = "read"
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, spc, sr, ppc, pr, pits>>

RecRead ==
    /\ rpc = "read"
    /\ IF cat = rr.i.u /\ Bug # "reclaim_skips_check"
       THEN rpc' = "drop"
       ELSE rpc' = "heads"
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rr, spc, sr, ppc, pr, pits>>

RecHeads ==
    /\ rpc = "heads"
    /\ LET named == IF head = NoHead THEN FALSE ELSE head.u = rr.i.u
       IN /\ head' = IF named THEN NoHead ELSE head
          /\ IF rr.i.hadWriter \/ named
             THEN /\ rpc' = "purge"
                  /\ StartPurge("rec", rr.i.u)
             ELSE /\ rpc' = "drop"
                  /\ UNCHANGED <<ppc, pr>>
    /\ UNCHANGED <<cat, catGen, made, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rr, spc, sr, pits>>

RecPurged ==
    /\ rpc = "purge" /\ ppc["rec"] = "done"
    /\ rpc' = "drop"
    /\ ppc' = [ppc EXCEPT !["rec"] = "idle"]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rr, spc, sr, pr, pits>>

RecDrop ==
    /\ rpc = "drop"
    /\ queue' = queue \ {rr.i}
    /\ rpc' = "idle"
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk,
                   cache, held, pending, written, dpc, dr, rr, spc, sr, ppc, pr, pits>>

(***************************************************************************)
(* The orphan sweep (orphans::Sweeper::slice): list the containers under   *)
(* segments/ in the bucket, read the descriptor of their index, purge the *)
(* ones whose index is gone or has another uuid and no pin names. It sees *)
(* only what the bucket holds.                                             *)
(***************************************************************************)
Containers == { u \in Uuids : \/ bucket[u] # {}
                                \/ CommitListed(u)
                                \/ ("register_sweep" \in Fixes /\ commit[u].on) }

\* A head naming an incarnation that is not the live one.
DeadHead == head # NoHead /\ head.u # cat

SweepList ==
    /\ SweepOn
    /\ spc = "idle"
    /\ Containers # {} \/ ("head_sweep" \in Fixes /\ DeadHead)
    /\ sr' = [listed |-> Containers, live |-> None, todo |-> {}]
    /\ spc' = "read"
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, ppc, pr, pits>>

SweepRead ==
    /\ spc = "read"
    /\ sr' = [sr EXCEPT !.todo = { u \in sr.listed : u # cat }]
    /\ spc' = "purge"
    \* With head_sweep: the head range read beside the descriptors, a dead
    \* incarnation's head removed at the generation read.
    /\ head' = IF "head_sweep" \in Fixes /\ DeadHead THEN NoHead ELSE head
    /\ UNCHANGED <<cat, catGen, made, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, ppc, pr, pits>>

SweepNext ==
    /\ spc = "purge"
    /\ ppc["sweep"] \in {"idle", "done"}
    /\ IF sr.todo = {}
       THEN /\ spc' = "idle"
            /\ ppc' = [ppc EXCEPT !["sweep"] = "idle"]
            /\ UNCHANGED <<sr, pr>>
       ELSE \E u \in sr.todo :
              /\ sr' = [sr EXCEPT !.todo = @ \ {u}]
              /\ StartPurge("sweep", u)
              /\ UNCHANGED spc
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, pits>>

(***************************************************************************)
(* A holder's own GC (ebs, node_gc.rs): it looks up the descriptor of an  *)
(* incarnation it holds blobs of and lets go of them when it is gone. It  *)
(* holds only what is on its disk; heads and commit registers are not its *)
(* to remove.                                                              *)
(***************************************************************************)
NodeGc(w, u) ==
    /\ Mode = "ebs"
    /\ disk[w][u] # {}
    /\ cat # u
    /\ held[w].u # u
    /\ disk' = [disk EXCEPT ![w][u] = {}]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr, pits>>

(***************************************************************************)
(* Points in time (s3 only: an ebs index refuses a capture, OnNodeDisks). *)
(* The marker first, pinning the name; then the descriptor (the uuid); the *)
(* commit; then the incarnation checked again (verifyCaptureIncarnation): *)
(* Replaced when it moved. Release any time.                              *)
(***************************************************************************)
PitMark(p) ==
    /\ Mode = "s3"
    /\ pits[p].st = "none"
    /\ pits' = [pits EXCEPT ![p].st = "marking"]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr>>

PitRead(p) ==
    /\ pits[p].st = "marking"
    /\ IF cat = None
       THEN pits' = [pits EXCEPT ![p] = [st |-> "released", u |-> None, blobs |-> {}]]
       ELSE pits' = [pits EXCEPT ![p].st = "capturing", ![p].u = cat]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr>>

PitCommit(p) ==
    /\ pits[p].st = "capturing"
    /\ LET u == pits[p].u
       IN IF ~commit[u].on
          THEN pits' = [pits EXCEPT ![p] = [st |-> "released", u |-> None, blobs |-> {}]]
          ELSE pits' = [pits EXCEPT ![p].st = "verify", ![p].blobs = commit[u].blobs]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr>>

PitVerify(p) ==
    /\ pits[p].st = "verify"
    /\ IF cat = pits[p].u \/ Bug = "pit_skips_verify"
       THEN pits' = [pits EXCEPT ![p].st = "live"]
       ELSE pits' = [pits EXCEPT ![p] = [st |-> "released", u |-> None, blobs |-> {}]]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr>>

PitRelease(p) ==
    /\ pits[p].st = "live"
    /\ pits' = [pits EXCEPT ![p] = [st |-> "released", u |-> None, blobs |-> {}]]
    /\ UNCHANGED <<cat, catGen, made, head, headGen, commit, bucket, disk, queue,
                   cache, held, pending, written, dpc, dr, rpc, rr, spc, sr, ppc, pr>>

(***************************************************************************)
Cleaners ==
    \/ DelRead \/ DelIntent \/ DelRemove \/ DelHeads \/ DelPurged \/ DelCrash
    \/ RecTake \/ RecRead \/ RecHeads \/ RecPurged \/ RecDrop
    \/ SweepList \/ SweepRead \/ SweepNext
    \/ \E a \in Actors : Purging(a)
    \/ \E w \in Writers, u \in Uuids : NodeGc(w, u)

Next ==
    \/ Create \/ Change \/ Cleaners
    \/ \E w \in Writers :
         Refresh(w) \/ Acquire(w) \/ WriteBlob(w) \/ Publish(w) \/ LetGo(w)
         \/ Release(w)
    \/ \E p \in Pits : PitMark(p) \/ PitRead(p) \/ PitCommit(p) \/ PitVerify(p) \/ PitRelease(p)

Spec == Init /\ [][Next]_vars

\* For the liveness check: the cleaners keep running, writers and points in
\* time end (their budgets run out, and they let go and release), the
\* catalog stops changing.
Fairness ==
    /\ WF_vars(DelIntent \/ DelRemove \/ DelHeads \/ DelPurged)
    /\ WF_vars(RecTake \/ RecRead \/ RecHeads \/ RecPurged \/ RecDrop)
    /\ WF_vars(SweepList \/ SweepRead \/ SweepNext)
    /\ \A a \in Actors : WF_vars(Purging(a))
    /\ \A w \in Writers, u \in Uuids : WF_vars(NodeGc(w, u))
    /\ \A w \in Writers : WF_vars(LetGo(w))
    /\ \A p \in Pits : WF_vars(PitRelease(p) \/ PitRead(p) \/ PitCommit(p) \/ PitVerify(p))
LiveSpec == Spec /\ Fairness

(***************************************************************************)
(* Properties.                                                             *)
(***************************************************************************)
\* What the live incarnation's commit names exists.
LiveNamed ==
    IF cat = None THEN TRUE
    ELSE IF ~commit[cat].on THEN TRUE
    ELSE commit[cat].blobs \subseteq Data(cat)

\* What a live point in time froze exists.
PitNamed ==
    \A p \in Pits : pits[p].st = "live" => pits[p].blobs \subseteq Data(pits[p].u)

\* Nothing of a deleted incarnation stays for ever: once the writers and
\* points in time are done, its commit register, its blobs and any head
\* naming it are all removed.
HeadNames(u) == head.u = u
Dead(u) == \E i \in 1..made : UuidSeq[i] = u /\ cat # u
Cleaned ==
    <>[](\A u \in Uuids : Dead(u) =>
            /\ ~commit[u].on
            /\ Data(u) = {}
            /\ ~HeadNames(u))
\* The same, for the commit registers alone.
RegistersCleaned == <>[](\A u \in Uuids : Dead(u) => ~commit[u].on)
DataCleaned == <>[](\A u \in Uuids : Dead(u) => Data(u) = {})
HeadsCleaned == <>[](\A u \in Uuids : Dead(u) => ~HeadNames(u))
=============================================================================
