#!/bin/bash
# berth-gh's binary override. Keep stdin available for review comments.
exec "$(dirname "$0")/slot.sh" exec -- gh "$@"
