#!/usr/bin/env bash
# Runs TLC on one model of the metadata specs (docs/model/metadata/README.md).
#   check.sh <model> [extra TLC args...]
# Models are the MC_*.cfg files beside this script: check.sh formation-g2b
# runs MC_formation-g2b.cfg. TLA2TOOLS names the jar (default
# /tmp/tla/tla2tools.jar); TLC_WORKERS and TLC_HEAP tune the run.
set -euo pipefail
model=${1:?a model: one of the MC_*.cfg names}; shift
here=$(cd "$(dirname "$0")" && pwd)
jar=${TLA2TOOLS:-/tmp/tla/tla2tools.jar}
cfg="$here/MC_$model.cfg"
[ -f "$cfg" ] || { echo "no model $model ($cfg)" >&2; exit 2; }
module=$(sed -n 's/^\\\* module: *//p' "$cfg")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$here"/*.tla "$cfg" "$work"/
cd "$work"
java -XX:+UseParallelGC -Xmx${TLC_HEAP:-6g} -cp "$jar" tlc2.TLC \
  -workers "${TLC_WORKERS:-auto}" -deadlock -config "MC_$model.cfg" "$@" "$module.tla"
