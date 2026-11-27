#!/usr/bin/env bash
# Preview wlayer styles, typewriter input, and streaming append.
#
# Usage:
#   ./preview.sh                     # render all style presets
#   ./preview.sh glass paper         # only presets whose name contains glass/paper
#   ./preview.sh typewriter          # typewriter demo paced by wlayer
#   ./preview.sh typewriter push     # typewriter demo paced by the sender
#   ./preview.sh stream              # streaming append demo
#   ./preview.sh stream push         # sender-paced streaming (persistent connection)
#
# Output: preview/<NN-name>.png; preview/contact.png when ImageMagick is installed;
#         preview/typewriter-<mode>.png for the typewriter demo;
#         preview/stream-<mode>.png for the streaming demo.
# Dependencies: grim, hyprctl, python3; optional magick (contact sheet).
#
# Environment overrides:
#   WLAYER_BIN=target/release/wlayer
#   WLAYER_PREVIEW_DIR=preview
#   WLAYER_PREVIEW_TEXT="字幕样式预览 Subtitle overlay 0123"
#   WLAYER_PREVIEW_WIDTH=1600
#   WLAYER_PREVIEW_POSITION=top   # top or bottom
#   WLAYER_PREVIEW_MARGIN=140
#   WLAYER_PREVIEW_TYPE_SPEED=45      # ms per character (local typewriter demo)
#   WLAYER_PREVIEW_TYPE_DELAY=0.06    # seconds per chunk (push demo)
#   WLAYER_PREVIEW_TYPE_TEXT="..."    # text used by the typewriter demo
#   WLAYER_PREVIEW_STREAM_LINES=18    # lines in the streaming demo
#   WLAYER_PREVIEW_STREAM_DELAY=0.2   # seconds between streamed lines
set -euo pipefail

cd "$(dirname "$0")"

BIN=${WLAYER_BIN:-target/release/wlayer}
OUT=${WLAYER_PREVIEW_DIR:-preview}
TEXT=${WLAYER_PREVIEW_TEXT:-"字幕样式预览 Subtitle overlay 0123"}
WIDTH=${WLAYER_PREVIEW_WIDTH:-1600}
POSITION=${WLAYER_PREVIEW_POSITION:-top}
MARGIN=${WLAYER_PREVIEW_MARGIN:-140}
SOCK="/tmp/wlayer-preview-$$.sock"
CFG="/tmp/wlayer-preview-$$.toml"
LOG="/tmp/wlayer-preview-$$.log"

MODE=styles
case "${1:-}" in
    typewriter | type)
        MODE=typewriter
        shift
        ;;
    stream)
        MODE=stream
        shift
        ;;
esac

for cmd in grim hyprctl python3; do
    command -v "$cmd" >/dev/null || {
        echo "Missing dependency: $cmd" >&2
        exit 1
    }
done
[ -x "$BIN" ] || {
    echo "Not found: $BIN. Run cargo build --release first." >&2
    exit 1
}

mkdir -p "$OUT"
PIDS=()
cleanup() {
    for p in "${PIDS[@]}"; do
        kill "$p" 2>/dev/null || true
        wait "$p" 2>/dev/null || true
    done
    rm -f "$SOCK" "$CFG" "$LOG"
}
trap cleanup EXIT INT TERM

# name|effect|strength|bar_color|font_color|opacity|blur|radius
presets=(
    "01-none-dark|none|1.0|#16181d|#ffffff|0.62|true|18"
    "02-none-solid|none|1.0|#16181d|#ffffff|0.88|false|18"
    "03-none-light|none|1.0|#f2ebdd|#2a2a2a|0.92|false|18"
    "04-paper|paper|1.0|#f2ebdd|#333333|0.95|false|16"
    "05-paper-strong|paper|2.0|#efe4cf|#2a2622|0.97|false|16"
    "06-glass|glass|1.0|#20242c|#ffffff|0.65|true|18"
    "07-glass-strong|glass|2.0|#20242c|#ffffff|0.72|true|18"
    "08-glass-light|glass|1.0|#d9e2ea|#1b1f24|0.70|true|18"
    "09-no-radius|none|1.0|#16181d|#ffffff|0.80|false|0"
    "10-round|glass|1.0|#20242c|#ffffff|0.68|true|30"
)

matches() {
    local name=$1
    shift
    for pat in "$@"; do
        case "$name" in
            *"$pat"*) return 0 ;;
        esac
    done
    return 1
}

# Find this instance's layer geometry by pid, so another wlayer is never captured.
layer_rect() {
    hyprctl -j layers | python3 -c '
import json, sys
pid = int(sys.argv[1])
data = json.load(sys.stdin)
for out in data.values():
    for items in out.get("levels", {}).values():
        for it in items:
            if it.get("namespace") == "wlayer" and it.get("pid") == pid:
                print(it["x"], it["y"], it["w"], it["h"])
                sys.exit(0)
sys.exit(1)
' "$1"
}

run_typewriter() {
    local mode=${1:-local}
    local speed=${WLAYER_PREVIEW_TYPE_SPEED:-45}
    local delay=${WLAYER_PREVIEW_TYPE_DELAY:-0.06}
    local text=${WLAYER_PREVIEW_TYPE_TEXT:-"Typewriter preview: text appears one character at a time, wraps automatically at the width limit, and scrolls when it gets too tall. 打字机模式预览：文字逐字出现，超过宽度自动换行，超过高度自动滚动。"}

    if [ "$mode" != "local" ] && [ "$mode" != "push" ]; then
        echo "Unknown typewriter mode: $mode (use local or push)" >&2
        exit 1
    fi

    # Actual newlines would become separate protocol lines; keep the demo on one line.
    text=${text//$'\n'/ }

    cat >"$CFG" <<EOF
font_color = "#FFFFFF"
bar_color = "#20242c"
opacity = 0.7
blur = true
effect = "glass"
effect_strength = 1.0
radius = 18
width = "$WIDTH"
height = "auto"
max_height = "70%"
scrollbar = true
typewriter = true
type_speed = $speed
duration = 60000
fade_ms = 0
hold = true
position = "$POSITION"
margin = $MARGIN
EOF

    rm -f "$SOCK" "$LOG"
    WLAYER_CONFIG="$CFG" "$BIN" --quiet --socket "$SOCK" >"$LOG" 2>&1 &
    local pid=$!
    PIDS+=("$pid")
    for _ in {1..80}; do
        [ -S "$SOCK" ] && break
        sleep 0.05
    done

    echo "Typewriter demo ($mode)"
    echo "  ${text:0:56}..."
    case "$mode" in
        push)
            # One persistent connection, a few characters per chunk, paced by the sender.
            python3 - "$SOCK" "$text" "$delay" <<'PY'
import re, socket, sys, time
path, text, delay = sys.argv[1], sys.argv[2], float(sys.argv[3])
sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.connect(path)
sock.sendall(b":type 0\n")
for chunk in re.findall(r"\S{1,3}\s*", text):
    sock.sendall(chunk.encode("utf-8") + b"\n")
    time.sleep(delay)
sock.close()
PY
            ;;
        *)
            # Send the whole text once; wlayer reveals it at type_speed.
            "$BIN" send --socket "$SOCK" ":type $speed" >/dev/null
            "$BIN" send --socket "$SOCK" "$text" >/dev/null
            sleep $(( ${#text} * speed / 1000 + 2 ))
            ;;
    esac

    sleep 0.5
    local rect x y w h
    if rect=$(layer_rect "$pid" 2>/dev/null); then
        read -r x y w h <<<"$rect"
        grim -g "$x,$y ${w}x${h}" "$OUT/typewriter-$mode.png"
        echo "  captured $OUT/typewriter-$mode.png"
    else
        echo "  layer surface did not appear" >&2
        tail -n 3 "$LOG" >&2 || true
    fi

    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    rm -f "$SOCK"
}

# Streaming append demo: feed the overlay one line at a time through a pipe.
# `local` uses `wlayer send -` (stdin -> socket); `push` keeps a single socket
# connection open and writes chunks to it with a short pause between them.
run_stream() {
    local mode=${1:-local}
    local lines=${WLAYER_PREVIEW_STREAM_LINES:-18}
    local delay=${WLAYER_PREVIEW_STREAM_DELAY:-0.2}

    if [ "$mode" != "local" ] && [ "$mode" != "push" ]; then
        echo "Unknown stream mode: $mode (use local or push)" >&2
        exit 1
    fi

    cat >"$CFG" <<EOF
font_color = "#FFFFFF"
bar_color = "#20242c"
opacity = 0.7
blur = true
effect = "glass"
effect_strength = 1.0
radius = 18
width = "$WIDTH"
height = "auto"
max_height = "70%"
scrollbar = true
typewriter = true
type_speed = 0
duration = 60000
fade_ms = 0
hold = true
position = "$POSITION"
margin = $MARGIN
EOF

    rm -f "$SOCK" "$LOG"
    WLAYER_CONFIG="$CFG" "$BIN" --quiet --socket "$SOCK" >"$LOG" 2>&1 &
    local pid=$!
    PIDS+=("$pid")
    for _ in {1..80}; do
        [ -S "$SOCK" ] && break
        sleep 0.05
    done

    echo "Streaming demo ($mode): $lines lines, ${delay}s apart"
    case "$mode" in
        push)
            python3 - "$SOCK" "$lines" "$delay" <<'PY'
import socket, sys, time
path, count, delay = sys.argv[1], int(sys.argv[2]), float(sys.argv[3])
sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.connect(path)
sock.sendall(b":type 0\n")
for i in range(1, count + 1):
    sock.sendall(f":nl\nline {i:02d} — streaming append\n".encode())
    time.sleep(delay)
sock.close()
PY
            ;;
        *)
            # One `send -` invocation consumes the whole stdin stream, so feed it
            # from a subshell that paces the lines itself.
            {
                printf ':type 0\n'
                for i in $(seq 1 "$lines"); do
                    printf ':nl\nline %02d — streaming append\n' "$i"
                    sleep "$delay"
                done
            } | "$BIN" send --socket "$SOCK" - >/dev/null
            ;;
    esac

    sleep 0.5
    local rect x y w h
    if rect=$(layer_rect "$pid" 2>/dev/null); then
        read -r x y w h <<<"$rect"
        grim -g "$x,$y ${w}x${h}" "$OUT/stream-$mode.png"
        echo "  captured $OUT/stream-$mode.png"
    else
        echo "  layer surface did not appear" >&2
        tail -n 3 "$LOG" >&2 || true
    fi

    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    rm -f "$SOCK"
}

if [ "$MODE" = typewriter ]; then
    run_typewriter "${1:-local}"
    exit 0
fi

if [ "$MODE" = stream ]; then
    run_stream "${1:-local}"
    exit 0
fi

ran=0
for preset in "${presets[@]}"; do
    IFS='|' read -r name effect strength bar font opacity blur radius <<<"$preset"
    if [ "$#" -gt 0 ] && ! matches "$name" "$@"; then
        continue
    fi

    cat >"$CFG" <<EOF
font_color = "$font"
bar_color = "$bar"
opacity = $opacity
blur = $blur
effect = "$effect"
effect_strength = $strength
radius = $radius
width = "$WIDTH"
height = 120
position = "$POSITION"
margin = $MARGIN
duration = 60000
fade_ms = 0
hold = true
EOF

    rm -f "$SOCK"
    WLAYER_CONFIG="$CFG" "$BIN" --socket "$SOCK" >"$LOG" 2>&1 &
    pid=$!
    PIDS+=("$pid")

    for _ in {1..80}; do
        [ -S "$SOCK" ] && break
        sleep 0.05
    done
    if ! "$BIN" send --socket "$SOCK" "$TEXT" 2>/dev/null; then
        echo "[$name] failed to send subtitle" >&2
        tail -n 3 "$LOG" >&2 || true
        continue
    fi

    rect=""
    for _ in {1..80}; do
        if rect=$(layer_rect "$pid" 2>/dev/null); then
            break
        fi
        sleep 0.05
    done
    if [ -z "$rect" ]; then
        echo "[$name] layer surface did not appear" >&2
        tail -n 3 "$LOG" >&2 || true
        continue
    fi
    sleep 0.35

    read -r x y w h <<<"$rect"
    grim -g "$x,$y ${w}x${h}" "$OUT/$name.png"
    echo "[$name] $effect  strength $strength  ${w}x${h} -> $OUT/$name.png"
    ran=$((ran + 1))

    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    rm -f "$SOCK"
done

if [ "$ran" -eq 0 ]; then
    echo "No matching presets. Available names:"
    for preset in "${presets[@]}"; do
        echo "  ${preset%%|*}"
    done
    exit 1
fi

if command -v magick >/dev/null; then
    shopt -s nullglob
    pngs=("$OUT"/[0-9][0-9]-*.png)
    shopt -u nullglob
    if [ "${#pngs[@]}" -gt 0 ]; then
        magick montage -background '#141414' -tile 2x -geometry +8+8 \
            "${pngs[@]}" "$OUT/contact.png"
        echo "Contact sheet: $OUT/contact.png"
    fi
fi

echo "Done: $ran image(s)."
