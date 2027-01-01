"""What move.py and retire.py share: call timings and output."""

import urllib.parse

# Seconds between two asks of a call answering 409 or 503.
POLL = 2.0
# Seconds a seal, land, follow start or retire may take to answer.
LONG = 900


def q(value):
    """`value` quoted as one path segment or query value."""
    return urllib.parse.quote(value, safe="")


def say(text):
    print(text, flush=True)


class Lost(Exception):
    """Another run's map stands where this run's write was refused."""
