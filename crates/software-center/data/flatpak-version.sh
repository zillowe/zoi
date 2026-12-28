# Has Flatpak go to another build of something that is for everyone, which it
# only does for root, and hold it there. Flatpak changes nothing that is held,
# so that is let go meanwhile, and held again also when this fails or is ended.
# Arguments: the program, the installation as an option, the ref, the commit,
# whether it is held now, whether it is to be held also after a failure (yes or
# no), and the patterns that hold it.
flatpak=$1 place=$2 ref=$3 commit=$4 held=$5 hold=$6
shift 6
unset LANGUAGE
export LC_ALL=C.UTF-8 FLATPAK_FANCY_OUTPUT=0
trap '[ "$hold" = no ] || "$flatpak" mask "$place" "$@" || exit 70' EXIT
trap 'exit 71' HUP INT TERM
# It goes on when nobody reads what it says any more.
trap '' PIPE
if [ "$held" = yes ]; then
  "$flatpak" mask "$place" --remove "$@" || exit
fi
# Without a terminal Flatpak answers its own questions with no, so this changes
# nothing. With -y it would put a successor in the place of one that ended.
plan=$("$flatpak" update "$place" "--commit=$commit" "$ref" < /dev/null 2>&1)
case $plan in
*'in favor of'*)
  echo 'error: This version goes by another name now, so it was not installed.' >&2
  exit 72
  ;;
esac
"$flatpak" update -y "$place" "--commit=$commit" "$ref" < /dev/null || exit
hold=yes
