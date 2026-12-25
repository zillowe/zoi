# Runs Zoi as root for the Software Center, which cannot send a signal to a
# program of root's: a line on the standard input cancels it instead.
#
# $1 is zoi and $2 whether the lists of software are synced first; what
# follows are the arguments of zoi.
zoi=$1
sync=$2
shift 2
exec 3<&0

run() {
  "$zoi" "$@" </dev/null 3<&- &
  pid=$!
  # A closed standard input cancels nothing: the window may just be gone.
  { read -r _ <&3 && { trap '' TERM; kill -TERM "$pid"; exit 42; }; } 2>/dev/null &
  reader=$!
  wait "$pid"
  status=$?
  kill "$reader" 2>/dev/null
  wait "$reader" 2>/dev/null
  cancelled=$?
  return "$status"
}

if [ "$sync" = yes ]; then
  run --progress-fd 1 --yes sync --scope system --no-outdated || exit
  # It came when the sync had just ended.
  [ "$cancelled" = 42 ] && exit 143
fi
run "$@"
