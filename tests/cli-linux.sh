#!/bin/sh
# Linux CI's command-line check (the Build workflow; Windows' is its "--insert" step): a real Slate with a file open
# (a data folder of its own) in an Xvfb display and a D-Bus session; two starts that hand it text where its cursor is,
# two that can't (exit code 1, saying why); stopped the way the system stops it (SIGTERM: the session is written
# first), its session keeps the unsaved text. Needs xvfb-run, dbus-run-session and dbus-send.
# Usage: sh tests/cli-linux.sh <the Slate built>
set -u
exe=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
dir=$(mktemp -d)
export SLATE_DATA_DIR="$dir/data" GTK_A11Y=none GSK_RENDERER=cairo
printf 'hello\n' > "$dir/notes.txt"
# (with a byte order mark, which isn't text to insert)
printf '\357\273\277<p>\n</p>\n' > "$dir/tpl.txt"
cat > "$dir/run.sh" << EOF
"$exe" "$dir/notes.txt" &
slate=\$!
# (up once it owns its name on the session bus)
up=no
for i in \$(seq 1 100); do
    if dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus \\
        org.freedesktop.DBus.NameHasOwner string:io.github.jamesccupps.Slate 2> /dev/null | grep -q true; then
        up=yes
        break
    fi
    sleep 0.2
done
[ \$up = yes ] || { echo "Slate didn't come up"; kill \$slate; exit 1; }
sleep 1
"$exe" --insert "$dir/tpl.txt" || { echo "slate --insert <file> ended with \$?"; exit 1; }
# (piped with its line break at the end, which is left out)
printf 'piped line\n' | "$exe" --insert - || { echo "slate --insert - ended with \$?"; exit 1; }
for bad in "$dir/none.txt" "$exe"; do
    said=\$("$exe" --insert "\$bad" 2>&1)
    code=\$?
    case "\$said" in
        "slate: can't insert"*) ;;
        *) echo "slate --insert \$bad said [\$said]"; exit 1 ;;
    esac
    [ \$code -eq 1 ] || { echo "slate --insert \$bad ended with \$code"; exit 1; }
    echo "\$said"
done
sleep 1
kill -TERM \$slate
wait \$slate
EOF
xvfb-run -a dbus-run-session -- sh "$dir/run.sh" || exit 1
printf '<p>\n</p>\npiped linehello\n' > "$dir/want.txt"
for kept in "$dir"/data/session/tab-*.txt; do
    if cmp -s "$kept" "$dir/want.txt"; then
        echo "kept: $(od -c "$kept" | head -3)"
        exit 0
    fi
done
echo "the session didn't keep the text inserted:"
for kept in "$dir"/data/session/tab-*.txt; do od -c "$kept"; done
exit 1
