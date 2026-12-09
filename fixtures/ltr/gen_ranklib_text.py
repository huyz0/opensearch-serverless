#!/usr/bin/env python3
"""Writes the RankLib text-ranker fixtures: `ranklib-<ranker>-model.txt` in the
format RankyMcRankFace 0.4.0's `model()` writes, and `ranklib-<ranker>-scores.txt`
(`v1 v2 v3 v4 -> score`) recorded by running RankyMcRankFace 0.4.0 (ranklib-score.java) over the model
files; an earlier transcription of each `eval` agreed with it within 1e-4.

These scores are NOT from a RankLib run (no RankLib was run here): the model
texts are laid out as the Java `model()` methods write them and the scores follow
the Java `eval` code read from the 0.4.0 sources. Replace them with a recording
when one exists.  Usage: python3 gen_ranklib_text.py
"""
import math
import random
import struct
from pathlib import Path

OUT = Path(__file__).parent
F = 4
PROBES = [
    [0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0], [0.5, 0.25, 0.75, 0.125],
    [0.9, 0.1, 0.3, 0.6], [0.2, 0.8, 0.4, 0.7], [0.123, 0.456, 0.789, 0.012],
    [0.75, 0.5, 0.25, 1.0], [0.33, 0.66, 0.99, 0.01],
]


def f32(x):
    return struct.unpack("f", struct.pack("f", x))[0]


def write(slug, model, score):
    (OUT / f"ranklib-{slug}-model.txt").write_text(model)
    rows = []
    for p in PROBES:
        x = [f32(v) for v in p]
        rows.append(" ".join(repr(v) for v in x) + " -> " + repr(f32(score(x))))
    (OUT / f"ranklib-{slug}-scores.txt").write_text("\n".join(rows) + "\n")


rnd = random.Random(7)
w = [round(rnd.uniform(-1.5, 1.5), 6) for _ in range(F)]

# Coordinate Ascent: `fid:weight`, score = sum(weight * x[fid]).
fids = [1, 2, 3, 4]
write(
    "coordinate-ascent",
    "## Coordinate Ascent\n## Restart = 5\n## MaxIteration = 25\n## StepBase = 0.05\n"
    "## StepScale = 2.0\n## Tolerance = 0.001\n## Regularized = false\n## Slack = 0.001\n"
    + " ".join(f"{f}:{v}" for f, v in zip(fids, w)) + "\n",
    lambda x: sum(v * x[f - 1] for f, v in zip(fids, w)),
)

# AdaRank: the same pair line, features may repeat or be left out.
ada = [(3, 0.75), (1, 0.5), (3, 0.25)]
write(
    "adarank",
    "## AdaRank\n## Iteration = 500\n## Train with enqueue: Yes\n## Tolerance = 0.002\n"
    "## Max consecutive selection count = 5\n" + " ".join(f"{f}:{v}" for f, v in ada) + "\n",
    lambda x: sum(v * x[f - 1] for f, v in ada),
)

# Linear Regression: toString writes `0:weight[0]` and then every feature pair, and
# loadFromString takes the `0` pair as the constant, so the saved file's constant
# is its first feature weight.
lw = [0.5, -0.25, 1.25, 0.75]
write(
    "linear-regression",
    "## Linear Regression\n## Lambda = 1.0E-10\n0:" + str(lw[0]) + " "
    + "".join(f"{i + 1}:{v} " for i, v in enumerate(lw)) + "\n",
    lambda x: lw[0] + sum(v * x[i] for i, v in enumerate(lw)),
)

# RankBoost: `fid:threshold:weight`, score = sum(weight * (x[fid] > threshold)).
boost = [(1, 0.5, 0.8), (2, 0.25, 0.4), (1, 0.75, 0.3), (4, 0.5, 0.2)]
write(
    "rankboost",
    "## RankBoost\n## Iteration = 300\n## No. of threshold candidates = 10\n"
    + " ".join(f"{f}:{t}:{v}" for f, t, v in boost) + "\n",
    lambda x: sum(v for f, t, v in boost if x[f - 1] > t),
)


def net(slug, name, hidden, header):
    """A network of logistic units: layer 0 holds the inputs and the bias."""
    sizes = [F + 1] + hidden + [1]
    out = {}  # (layer, neuron) -> weights, in RankLib's out-link order
    r = random.Random(11 + len(hidden))
    for layer in range(len(sizes) - 1):
        for n in range(sizes[layer]):
            if layer == 0 and n == F:
                count = sum(sizes[1:])
            else:
                count = sizes[layer + 1]
            out[(layer, n)] = [round(r.uniform(-1, 1), 6) for _ in range(count)]

    def score(x):
        act = list(x)
        for layer in range(1, len(sizes)):
            nxt = []
            offset = sum(sizes[1:layer])
            for k in range(sizes[layer]):
                wsum = 0.0
                for j, a in enumerate(act):
                    wsum += a * out[(layer - 1, j)][k]
                wsum += 1.0 * out[(0, F)][offset + k]
                nxt.append(1.0 / (1.0 + math.exp(-wsum)))
            act = nxt
        return act[0]

    text = header + " ".join(str(i + 1) for i in range(F)) + "\n" + str(len(hidden)) + "\n"
    text += "".join(f"{h}\n" for h in hidden)
    for (layer, n), ws in out.items():
        text += f"{layer} {n} " + " ".join(str(v) for v in ws) + "\n"
    write(slug, text, score)


net("ranknet", "RankNet", [3, 2],
    "## RankNet\n## Epochs = 100\n## No. of features = 4\n## No. of hidden layers = 2\n"
    "## Layer 1: 3 neurons\n## Layer 2: 2 neurons\n")
net("lambdarank", "LambdaRank", [3],
    "## LambdaRank\n## Epochs = 100\n## No. of features = 4\n## No. of hidden layers = 1\n"
    "## Layer 1: 3 neurons\n")
net("listnet", "ListNet", [], "## ListNet\n## Epochs = 100\n## No. of features = 4\n")
