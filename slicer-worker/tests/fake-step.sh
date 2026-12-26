#!/bin/sh
# A stand-in for `step2stl` in the tests: `fake-step.sh <in> <out>`. A comment in the STEP file picks
# what it does: /* FAKE bad */, /* FAKE crash */ or /* FAKE sleep */. Anything else "converts" to the
# file's other FAKE line if it has one (what fake-orca then does), or to an STL-ish file.
case "$(cat "$1")" in
    *"FAKE bad"*) echo "chatter" >&2; echo "there's no solid or surface in this STEP file" >&2; exit 2 ;;
    *"FAKE crash"*) kill -SEGV $$ ;;
    *"FAKE sleep"*) sleep 60 ;;
esac
[ -z "$PRINTPIT_SLICER_TOKEN" ] || exit 3
line=$(grep '^FAKE ' "$1")
echo "${line:-solid from step}" > "$2"
