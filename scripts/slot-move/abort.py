"""Calling a slot move off (docs/specs/serverless-clusters AC-35), for
move.py's `--abort`: move.py's doc says how."""

import carry
import plan
import record
from common import LONG, q, say


def abort_once(move):
    """One step of calling the move off; True once it ended."""
    while True:
        current = move.read()
        where = plan.state(current, move.lo, move.hi)
        move.check_progress(plan.abort_progress(where))
        if plan.abort_step(where) == "done":
            if where[1] == move.to:
                # The move ended at its flip: its record follows the map.
                record.finish(move, "flipped")
            elif move.record:
                record.bring(move, "called_off")
            else:
                record.finish(move, "called_off")
            say(f"slots {move.lo}-{move.hi} are [{where[1]}]'s; no move to call off")
            return True
        source, target = where[1], where[2]
        if target != move.to:
            raise plan.Refused(f"the slots move to [{target}], not [{move.to}]")
        if move.record is None:
            record.take(move, source)
            record.mark(move, "calling_off")
        if where[0] == "frozen":
            # Thawed first: no run can flip the span while copies go.
            move.write(plan.with_span(current, move.lo, move.hi, source, move.to), source)
            continue
        move.settle_once()
        names = move.names(source, current.epoch)
        indices = [name for name, kind in names if kind == "index"]
        # No alias on the target may name a dropped copy.
        carry.drop(move, names)
        drop(move, indices)
        unseal(move, source, indices)
        move.write(plan.with_span(current, move.lo, move.hi, source), source)


def drop(move, indices):
    tgt = move.clusters[move.to]
    for name in indices:
        path = f"/_serverless/slot_moves/_drop?index={q(name)}"

        def dropped(path=path):
            status, answer = tgt.call("POST", path, timeout=LONG)
            kind = ((answer or {}).get("error") or {}).get("type")
            # No copy of this move's under the name.
            if status == 200 or (status == 404 and kind == "resource_not_found_exception"):
                return True, None
            return None, (status, answer)
        move.retry(f"[{move.to}] POST {path}", dropped)
    say("dropped the target's copies")


def unseal(move, source, indices):
    src = move.clusters[source]
    for name in indices:
        move.ask(src, "POST", f"/_serverless/slot_moves/_seal?index={q(name)}&lift=true",
                 timeout=LONG)
    say("unsealed the source's indices")
