#!/bin/zsh
setopt errexit nounset pipefail
unsetopt bg_nice
root=${1:A}
binary=${2:A}
theme=$3
[[ "$theme" == light || "$theme" == dark ]]
run_name=$4
window_script=${5:A}
count=${6:-200}
duration=${7:-30}
scenario=${8:-P1}
here=${0:A:h}
state="$root/$run_name-state"
mkdir -p "$root"
mkdir "$state"
mkdir "$state/vault" "$state/application"
mkdir -p "$state/application/Library/Application Support/Aero"
print -r -- "theme = \"$theme\"" > "$state/application/Library/Application Support/Aero/state.toml"
python3 "$here/fixture.py" "$state/vault" --scenario "$scenario"
note="$state/vault/$scenario.md"
cp "$note" "$state/original.md"
cd "$state/application"
env -u HOME -u USERPROFILE "$binary" "$state/vault" </dev/null > "$root/$run_name-app.log" 2>&1 &
aero_pid=$!
rss_pid=''
cleanup() {
    [[ -z "$rss_pid" ]] || kill "$rss_pid" 2>/dev/null || true
    if kill -0 "$aero_pid" 2>/dev/null; then
        vmmap -summary "$aero_pid" > "$root/$run_name-memory.txt" 2>&1 || true
    fi
    kill "$aero_pid" 2>/dev/null || true
    wait "$aero_pid" 2>/dev/null || true
}
trap cleanup EXIT
print "$aero_pid" > "$state/pid"
ps -o pid=,nice=,comm= -p "$aero_pid" > "$root/$run_name-process.txt"
for attempt in {1..40}; do
    kill -0 "$aero_pid" 2>/dev/null || exit 1
    p1_window="$(osascript -l JavaScript "$window_script" "$aero_pid")"
    if [[ -n "$p1_window" ]]; then break; fi
    sleep 0.25
done
[[ -n "$p1_window" ]]
export AERO_P1_NOTE="$note"
export AERO_P1_SETUP_IMAGE="$root/$run_name-window.png"
(
    while kill -0 "$aero_pid" 2>/dev/null; do
        print "$(date +%s),$(ps -o rss= -p "$aero_pid" | tr -d ' ')"
        sleep 1
    done
) > "$root/$run_name-rss.csv" &
rss_pid=$!
swift -O -module-cache-path "$root/swift-cache" "$here/window-perf.swift" sample "$aero_pid" "$theme" 660 188 630 176 58 26 "$count" "$duration" "$root/$run_name.json" 2>&1 | tee "$root/$run_name-measure.log"
cmp "$state/original.md" "$note"
