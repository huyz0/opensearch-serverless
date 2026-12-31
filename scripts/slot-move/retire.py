"""Retiring the copies a slot move left on its source
(docs/specs/serverless-clusters AC-37), for move.py's `--retire`."""

import re
import time

import plan
import record
from common import LONG, POLL, q, say


def retire(move, source):
    """Retires `source`'s sealed copies of the span once the move ended
    (AC-37); move.py's doc says how."""
    current = move.read_won()
    where = plan.state(current, move.lo, move.hi)
    if where != ("owned", move.to):
        raise plan.Refused(f"slots {move.lo}-{move.hi} are not [{move.to}]'s alone: "
                           f"{where}; retire once the move ended")
    if source == move.to or source not in move.clusters:
        raise plan.Refused(f"--from [{source}] is another --cluster than --to")
    move.settle_once()
    # The move's record, when its source keeps one: retiring, then retired.
    if any(record.same_span(move, e) for e in record.open_moves(move, source)):
        # A record left before the flip by a stopped run follows the map.
        step = record.take(move, source)["step"]
        for later in record.rest_of(step, "flipped"):
            record.mark(move, later)
        if step != "retiring":
            record.mark(move, "retiring")
    src = move.clusters[source]
    left = []
    for name, kind in move.names(source, current.epoch):
        if kind == "gone":
            continue
        if kind != "index":
            left.append(name)
            continue
        if not target_holds(move, name):
            left.append(name)
            continue
        path = f"/_serverless/slot_moves/_retire?index={q(name)}"

        def retired(path=path):
            status, answer = src.call("POST", path, timeout=LONG)
            if status == 200:
                return answer, None
            error = (answer or {}).get("error") or {}
            kind = error.get("type")
            if status == 409 and kind == "serverless_slot_retire_held_exception":
                held = re.search(r"retired from \[(\d+)\] ms", str(error.get("reason")))
                if held:
                    return int(held.group(1)), None
            if status == 409 and kind == "serverless_slot_unsealed_exception":
                return "unsealed", None
            return None, (status, answer)
        while True:
            answer = move.retry(f"[{source}] POST {path}", retired)
            if not isinstance(answer, int):
                break
            # The hold is waited out apart from --wait-seconds.
            wait = max(answer / 1000 - time.time() + 1, POLL)
            say(f"[{name}] is retired after the hold: {wait:.0f} s")
            time.sleep(wait)
        if answer == "unsealed":
            left.append(name)
            continue
        if not (answer or {}).get("retired"):
            say(f"[{name}] was not retired on [{source}]: gone already, or changed meanwhile")
            continue
        if answer.get("aliases_left"):
            say(f"[{name}]: {answer['aliases_left']} aliases still name it on [{source}]")
        say(f"retired [{name}] on [{source}]")
    if left:
        raise plan.Refused(f"[{source}] keeps {sorted(left)}: aliases, data streams, "
                           "indices no move sealed or the target does not hold; "
                           "an administrator decides")
    if move.record:
        record.mark(move, "retired")
    say(f"[{source}] holds no copy in slots {move.lo}-{move.hi}")


def target_holds(move, name):
    """Whether the target's catalog holds an index `name`."""
    path = f"/_cat/indices/{q(name)}?format=json&h=index"

    def read():
        status, answer = move.clusters[move.to].call("GET", path)
        if status == 200:
            return any(row.get("index") == name for row in answer or []), None
        if status == 404:
            return False, None
        return None, (status, answer)
    return move.retry(f"[{move.to}] GET {path}", read)
