"""Retiring the copies a slot move left on its source
(docs/specs/serverless-clusters AC-37), for move.py's `--retire`."""

import re
import time

import plan
import record
from common import LONG, POLL, q, say


# The run ids the source's own retire job drives a move by (AC-40).
JOB_RUN = "auto-"


def retire(move, source):
    """Retires `source`'s sealed copies of the span once the move ended
    (AC-37); move.py's doc says how. A move the source's retire job drives,
    or takes over meanwhile, is left to it: the run waits for its record
    to end (AC-40)."""
    try:
        retire_here(move, source)
    except plan.Refused as e:
        # The job took the move over, or ended it, under this run.
        taken = f"driven by run [{JOB_RUN}" in str(e) or "is open from this cluster" in str(e)
        if not taken or not move.record:
            raise
        wait_for_job(move, source, move.record[1])


def wait_for_job(move, source, record_id):
    """Waits until the source's retire job ended move `record_id`, and
    names what it left."""
    say(f"slot move [{record_id}] is retired by [{source}]'s retire job; waiting for it")
    path = f"{record.RECORD}?id={q(record_id)}"

    def ended():
        status, answer = move.clusters[source].call("GET", path)
        entry = answer or {}
        walked = entry.get("step") == "retiring" and (entry.get("retire") or {}).get("walked")
        if status == 200 and (entry.get("step") == "retired" or walked):
            return entry, None
        return None, (409 if status == 200 else status, answer)
    entry = move.retry(f"[{source}] GET {path}", ended)
    done = entry.get("retire") or {}
    if entry.get("step") == "retiring":
        raise plan.Refused(f"[{source}] keeps {done.get('sealed_left')} indices sealed for "
                           f"another move, among {done.get('left_names')}; the move stays "
                           "open: run --retire again with --take-from-job to retire them")
    if done.get("left"):
        raise plan.Refused(f"[{source}] keeps {done['left']} names, among them "
                           f"{done.get('left_names')}: aliases, data streams, indices "
                           "this move did not seal; an administrator decides, then "
                           f"acknowledges the move: POST {record.RECORD}/_acknowledge?id={entry.get('id')}")
    say(f"[{source}] holds no copy in slots {move.lo}-{move.hi}")


def retire_here(move, source):
    """Retires the copies by this run's own calls."""
    current = move.read_won()
    where = plan.state(current, move.lo, move.hi)
    if where != ("owned", move.to):
        raise plan.Refused(f"slots {move.lo}-{move.hi} are not [{move.to}]'s alone: "
                           f"{where}; retire once the move ended")
    if source == move.to or source not in move.clusters:
        raise plan.Refused(f"--from [{source}] is another --cluster than --to")
    move.settle_once()
    # The move's record, when its source keeps one: retiring, then retired.
    held = [e for e in record.open_moves(move, source) if record.same_span(move, e)]
    if held and str(held[0].get("run", "")).startswith(JOB_RUN) and not move.take_from_job:
        wait_for_job(move, source, held[0]["id"])
        return
    if held:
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
