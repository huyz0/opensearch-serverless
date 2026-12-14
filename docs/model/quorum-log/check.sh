#!/usr/bin/env bash
# Runs TLC on one model of QuorumLog.tla (docs/model/quorum-log/README.md).
#   check.sh <restart|successors|gap|gap-safe|zones|zones-sealable|zones-wedge> [bug] [extra TLC args...]
# restart:    two writer processes of the node (restart in place, a zombie)
#             and one successor; 2 epochs of 2 entries.
# successors: one writer process and two successors closing at once;
#             2 epochs of 2 entries.
# gap:        one epoch of 3 entries, one writer and one successor, narrowed
#             actions (MCGap.tla). It stops at the known Replayable trace;
#             gap-safe checks every other invariant to the end.
# zones:      successors with degraded zones (a third peer pair, both in
#             az2) and az2 lost whole (r2 and r4 at once, as one loss).
# zones-sealable: the three-zone pairs only, az2 lost whole: Sealable and
#             the safety invariants hold.
# zones-wedge: zones checking Sealable alone: it stops at the known wedge
#             (a degraded epoch with its peer zone lost).
# bug:        "none" (the protocol, default) or a planted fault (README.md).
# MAX_EPOCH, MAX_ORD and MAX_WIPES change the bounds; INVARIANTS the list.
# Needs Java 11+ and tla2tools.jar (TLA2TOOLS, default /tmp/tla/tla2tools.jar).
set -euo pipefail
model=${1:?restart, successors, gap or gap-safe}; bug=${2:-none}; shift $(( $# >= 2 ? 2 : 1 ))
here=$(cd "$(dirname "$0")" && pwd)
jar=${TLA2TOOLS:-/tmp/tla/tla2tools.jar}
all="Agreement NoAckAboveL Durable PublishedRight PublishedUnique ForgetSafe TrimPublished Replayable"
module=MCQuorumLog; spec=Spec; sym="SYMMETRY MCSym"
epochs=${MAX_EPOCH:-2}; ords=${MAX_ORD:-2}
peers=MCPeerSets; zones=MCNoZoneLosses
case $model in
  restart)    procs="{p1, p2}"; closers="{c1}" ;;
  successors) procs="{p1}";     closers="{c1, c2}" ;;
  gap|gap-safe) procs="{p1}";     closers="{c1}"; module=MCGap; spec=GapSpec; sym=""
              epochs=1; ords=${MAX_ORD:-3}
              all="Agreement NoAckAboveL Durable PublishedRight PublishedUnique TrimPublished"
              [ "$model" = gap ] && all="$all Replayable" ;;
  zones)      procs="{p1}";     closers="{c1, c2}"; peers=MCPeerSetsDegraded; zones=MCZoneLosses ;;
  zones-sealable) procs="{p1}"; closers="{c1, c2}"; zones=MCZoneLosses; all="$all Sealable" ;;
  zones-wedge) procs="{p1}";    closers="{c1}"; peers=MCPeerSetsDegraded; zones=MCZoneLosses; all="Sealable" ;;
  *) echo "unknown model $model" >&2; exit 2 ;;
esac
work=$(mktemp -d)
cp "$here"/*.tla "$work"/
cat > "$work"/MC.cfg <<CFG
CONSTANTS
    r1 = r1
    r2 = r2
    r3 = r3
    r4 = r4
    p1 = p1
    p2 = p2
    c1 = c1
    c2 = c2
    NoProc = NoProc
    R <- MCR
    Own = r1
    PeerSets <- $peers
    ZoneLosses <- $zones
    Procs = $procs
    Closers = $closers
    MaxEpoch = $epochs
    MaxOrd = $ords
    MaxWipes = ${MAX_WIPES:-1}
    Bug = "$bug"
SPECIFICATION $spec
INVARIANTS ${INVARIANTS:-$all}
$sym
CHECK_DEADLOCK FALSE
CFG
cd "$work"
java -XX:+UseParallelGC -Xmx${TLC_HEAP:-6g} -cp "$jar" tlc2.TLC \
  -workers "${TLC_WORKERS:-auto}" -config MC.cfg "$@" $module.tla
