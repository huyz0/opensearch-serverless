"""A slot move's record on its source (docs/specs/serverless-clusters
AC-39), for move.py: the run takes the move when it starts or resumes it,
and steps the record after each map epoch it writes.

The record lives on the source: `POST /_serverless/slot_moves/_record`
takes the move of a span to a target for this run (a resumed run, or one
calling the move off, takes it over from the run before it, which is then
refused at its next step), and `POST /_serverless/slot_moves/_record/_step`
moves it on. A step the source's node does not show in its map yet is
answered 409 and asked again.
"""

import uuid

import plan
from common import q, say

RECORD = "/_serverless/slot_moves/_record"
# Steps of a move past its flip and not yet retired: its sealed copies
# are still on its source.
PAST_FLIP = ("flipped", "retiring")


def new_run():
    """A run id, new for each run of the tool."""
    return uuid.uuid4().hex


def open_moves(move, cid):
    """The moves open from cluster `cid`, as its record lists them."""
    def read():
        status, answer = move.clusters[cid].call("GET", RECORD)
        if status == 200:
            moves = (answer or {}).get("moves", [])
            return [m for m in moves if m.get("step") not in ("retired", "called_off")], None
        return None, (status, answer)
    return move.retry(f"[{cid}] GET {RECORD}", read)


def same_span(move, entry):
    return (entry.get("lo"), entry.get("hi"), entry.get("target")) == (move.lo, move.hi, move.to)


def take(move, source):
    """Takes the move of the span from `source` for this run; any refusal
    but an unreached or unavailable node ends the run."""
    path = (f"{RECORD}?lo={move.lo}&hi={move.hi}&target={q(move.to)}&run={q(move.run_id)}")

    def taken():
        status, answer = move.clusters[source].call("POST", path)
        if status == 200:
            return answer, None
        if status in (0, 503):
            return None, (status, answer)
        raise plan.Refused(f"[{source}] POST {path}: {status} {answer}")
    entry = move.retry(f"[{source}] POST {path}", taken)
    move.record = (source, entry["id"])
    say(f"took slot move [{entry['id']}] on [{source}], at {entry['step']}")
    return entry


def mark(move, step):
    """Moves this run's record to `step`; a refusal naming another run, or
    a step that does not follow, ends the run."""
    source, record_id = move.record
    path = f"{RECORD}/_step?id={q(record_id)}&run={q(move.run_id)}&step={step}"

    def stepped():
        status, answer = move.clusters[source].call("POST", path)
        if status == 200:
            return answer, None
        reason = str(((answer or {}).get("error") or {}).get("reason"))
        if status == 409 and "does not show" in reason:
            return None, (status, answer)
        if status in (0, 503):
            return None, (status, answer)
        raise plan.Refused(f"[{source}] POST {path}: {status} {answer}")
    move.retry(f"[{source}] POST {path}", stepped)
    say(f"slot move [{record_id}] is {step}")


def rest_of(entry_step, last):
    """The steps a record at `entry_step` still goes through to `last`,
    "flipped" or "called_off"; none for a record past it."""
    if last == "flipped":
        return {"moving": ["frozen", "flipped"], "frozen": ["flipped"],
                "calling_off": ["flipped"]}.get(entry_step, [])
    return {"moving": ["calling_off", "called_off"], "frozen": ["calling_off", "called_off"],
            "calling_off": ["called_off"]}.get(entry_step, [])


def finish(move, last):
    """Brings a record this run did not take, left open by a run stopped
    after its last map write, to `last` ("flipped" or "called_off"): looked
    for on every cluster but the target."""
    for cid in move.clusters:
        if cid == move.to:
            continue
        for entry in open_moves(move, cid):
            # Taken only when it has steps to go: a record already at its
            # end is left to the run that drives it (a retire, say).
            if same_span(move, entry) and rest_of(entry["step"], last):
                entry = take(move, cid)
                for step in rest_of(entry["step"], last):
                    mark(move, step)


def bring(move, last):
    """Brings this run's own record to `last`, from wherever it stands (a
    run that flipped the span while this one's record lagged)."""
    source, record_id = move.record
    held = [m for m in open_moves(move, source) if m.get("id") == record_id]
    for step in rest_of(held[0]["step"], last) if held else [last]:
        mark(move, step)


def being_called_off(move, source):
    """Whether the source's record of the span is being called off."""
    return any(same_span(move, m) and m.get("step") == "calling_off"
               for m in open_moves(move, source))


def check_not_back(move):
    """Refuses a move into a cluster that still holds an earlier move of a
    slot of the span away from it, flipped and not retired: its sealed
    copies would stop the follows."""
    for entry in open_moves(move, move.to):
        if entry.get("step") not in PAST_FLIP or entry.get("lo") > move.hi or entry.get("hi") < move.lo:
            continue
        raise plan.Refused(f"[{move.to}] still holds slot move [{entry['id']}] from it "
                           f"({entry['step']}): retire it (--retire --from {move.to}) "
                           f"before moving slots back")
