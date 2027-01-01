#!/usr/bin/env bash
set -u

BASE_URL="${BASE_URL:-http://127.0.0.1:3000}"
LAST_JOB_ID=""
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ucp-api-test.XXXXXX")"
SERVER_PID=""

cleanup() {
    if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
        echo "Stopping test server (PID $SERVER_PID)..."
        kill "$SERVER_PID" 2>/dev/null || true
        wait "$SERVER_PID" 2>/dev/null || true
    fi
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT

require_token() {
    if [[ -z "${API_TOKEN:-}" ]]; then
        echo "Error: API_TOKEN environment variable is not set."
        echo "Example: API_TOKEN=your-token ./scripts/test.sh"
        return 1
    fi
    return 0
}

prompt_job_id() {
    local prompt="Job ID"
    if [[ -n "$LAST_JOB_ID" ]]; then
        prompt="Job ID [$LAST_JOB_ID]"
    fi
    local input=""
    read -r -p "$prompt: " input
    if [[ -z "$input" ]]; then
        input="$LAST_JOB_ID"
    fi
    if [[ -z "$input" ]]; then
        echo "Error: no job ID provided."
        return 1
    fi
    JOB_ID="$input"
    LAST_JOB_ID="$input"
    return 0
}

# Generate a valid uncompressed 24-bit BMP image using Python stdlib only.
generate_bmp() {
    local path="$1"
    local width="$2"
    local height="$3"
    local r="$4"
    local g="$5"
    local b="$6"
    python3 - "$path" "$width" "$height" "$r" "$g" "$b" <<'PY'
import struct, sys

path = sys.argv[1]
w = int(sys.argv[2])
h = int(sys.argv[3])
r, g, b = int(sys.argv[4]), int(sys.argv[5]), int(sys.argv[6])

row_raw = bytes([b, g, r]) * w
pad = (4 - (len(row_raw) % 4)) % 4
row = row_raw + (b"\x00" * pad)
pixel_data = row * h
file_size = 54 + len(pixel_data)

file_header = struct.pack("<2sIHHI", b"BM", file_size, 0, 0, 54)
dib_header = struct.pack(
    "<IIIHHIIIIII",
    40, w, h, 1, 24, 0, len(pixel_data), 2835, 2835, 0, 0
)
with open(path, "wb") as f:
    f.write(file_header)
    f.write(dib_header)
    f.write(pixel_data)
PY
}

show_response() {
    local raw="$1"
    local status="${raw##*$'\n'}"
    local body="${raw%$'\n'*}"
    echo "HTTP Status: $status"
    echo "Response: $body"
    echo ""
}

do_health() {
    echo "-> GET $BASE_URL/health"
    local out
    out="$(curl -sS -w "\n%{http_code}" "$BASE_URL/health")" || { echo "Request failed"; return; }
    show_response "$out"
}

do_create_job() {
    require_token || return
    local card_type copies
    read -r -p "Card type [standard]: " card_type
    card_type="${card_type:-standard}"
    read -r -p "Copies [1]: " copies
    copies="${copies:-1}"

    echo "-> POST $BASE_URL/jobs"
    local out
    out="$(curl -sS -w "\n%{http_code}" -X POST "$BASE_URL/jobs" \
        -H "Authorization: Bearer $API_TOKEN" \
        -H "Content-Type: application/json" \
        -d "{\"card_type\":\"$card_type\",\"copies\":$copies}")" || { echo "Request failed"; return; }
    show_response "$out"

    local body="${out%$'\n'*}"
    local parsed_id
    parsed_id="$(python3 -c 'import json,sys
try:
    d=json.load(sys.stdin)
    if isinstance(d, dict) and "id" in d:
        print(d["id"])
except Exception:
    pass' <<<"$body" 2>/dev/null || true)"
    if [[ -n "$parsed_id" ]]; then
        LAST_JOB_ID="$parsed_id"
        echo "Saved last job ID: $LAST_JOB_ID"
    fi
}

do_upload_images() {
    require_token || return
    prompt_job_id || return

    local front back
    read -r -p "Front image path (blank to generate 1016x648 BMP): " front
    if [[ -z "$front" ]]; then
        front="$TMP_DIR/front_1016x648.bmp"
        generate_bmp "$front" 1016 648 40 120 220 || { echo "Failed to generate front BMP"; return; }
        echo "Generated front image: $front"
    fi

    read -r -p "Back image path (blank to skip, 'gen' to generate 1016x648 BMP): " back
    local args=(-F "front=@$front")
    if [[ "$back" == "gen" ]]; then
        back="$TMP_DIR/back_1016x648.bmp"
        generate_bmp "$back" 1016 648 220 180 60 || { echo "Failed to generate back BMP"; return; }
        echo "Generated back image: $back"
        args+=(-F "back=@$back")
    elif [[ -n "$back" ]]; then
        args+=(-F "back=@$back")
    fi

    echo "-> POST $BASE_URL/jobs/$JOB_ID/images"
    local out
    out="$(curl -sS -w "\n%{http_code}" -X POST "$BASE_URL/jobs/$JOB_ID/images" \
        -H "Authorization: Bearer $API_TOKEN" \
        "${args[@]}")" || { echo "Request failed"; return; }
    show_response "$out"
}

do_print() {
    require_token || return
    prompt_job_id || return

    echo "WARNING: This calls POST /jobs/$JOB_ID/print. If the server is connected"
    echo "to a real printer, this will print a physical card!"
    local confirm=""
    read -r -p "Proceed with printing job $JOB_ID? [y/N]: " confirm
    if [[ "$confirm" != "y" && "$confirm" != "Y" ]]; then
        echo "Print cancelled."
        return
    fi

    echo "-> POST $BASE_URL/jobs/$JOB_ID/print"
    local out
    out="$(curl -sS -w "\n%{http_code}" -X POST "$BASE_URL/jobs/$JOB_ID/print" \
        -H "Authorization: Bearer $API_TOKEN")" || { echo "Request failed"; return; }
    show_response "$out"
}

do_job_status() {
    require_token || return
    prompt_job_id || return

    echo "-> GET $BASE_URL/jobs/$JOB_ID"
    local out
    out="$(curl -sS -w "\n%{http_code}" "$BASE_URL/jobs/$JOB_ID" \
        -H "Authorization: Bearer $API_TOKEN")" || { echo "Request failed"; return; }
    show_response "$out"
}

do_resolve() {
    require_token || return
    prompt_job_id || return

    local copies_printed
    read -r -p "Confirmed total copies_printed: " copies_printed
    echo "-> POST $BASE_URL/jobs/$JOB_ID/resolve"
    local out
    out="$(curl -sS -w "\n%{http_code}" -X POST "$BASE_URL/jobs/$JOB_ID/resolve" \
        -H "Authorization: Bearer $API_TOKEN" \
        -H "Content-Type: application/json" \
        -d "{\"copies_printed\":$copies_printed}")" || { echo "Request failed"; return; }
    show_response "$out"
}

do_auth_failure() {
    echo "-> POST $BASE_URL/jobs (NO Authorization header; expect 401)"
    local out
    out="$(curl -sS -w "\n%{http_code}" -X POST "$BASE_URL/jobs" \
        -H "Content-Type: application/json" \
        -d '{"card_type":"standard","copies":1}')" || { echo "Request failed"; return; }
    show_response "$out"
}

do_bad_input() {
    require_token || return
    echo "-> POST $BASE_URL/jobs (copies=0; expect 400)"
    local out
    out="$(curl -sS -w "\n%{http_code}" -X POST "$BASE_URL/jobs" \
        -H "Authorization: Bearer $API_TOKEN" \
        -H "Content-Type: application/json" \
        -d '{"card_type":"","copies":0}')" || { echo "Request failed"; return; }
    show_response "$out"
}

do_wrong_image_size() {
    require_token || return
    prompt_job_id || return

    local bad_img="$TMP_DIR/wrong_64x64.bmp"
    generate_bmp "$bad_img" 64 64 200 50 50 || { echo "Failed to generate bad BMP"; return; }
    echo "-> POST $BASE_URL/jobs/$JOB_ID/images (64x64 BMP; expect 422)"
    local out
    out="$(curl -sS -w "\n%{http_code}" -X POST "$BASE_URL/jobs/$JOB_ID/images" \
        -H "Authorization: Bearer $API_TOKEN" \
        -F "front=@$bad_img")" || { echo "Request failed"; return; }
    show_response "$out"
}

do_cargo_tests() {
    echo "-> cargo test --workspace"
    cargo test --workspace
}

do_start_fake_server() {
    require_token || return
    if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
        echo "A FakePrinter server started by this script is already running (PID $SERVER_PID)."
        return
    fi

    echo "Starting ucp-api with PRINTER_BACKEND=fake ..."
    PRINTER_BACKEND=fake API_TOKEN="$API_TOKEN" cargo run -p ucp-api &
    SERVER_PID=$!
    echo "Server started (PID $SERVER_PID). Wait a moment before calling endpoints."
}

print_menu() {
    echo "========================================"
    echo " ucp-api test menu ($BASE_URL)"
    echo " Last job ID: ${LAST_JOB_ID:-<none>}"
    echo "========================================"
    echo " 1) Health check"
    echo " 2) Create job"
    echo " 3) Upload images (front required, back optional)"
    echo " 4) Print job (warns & asks first)"
    echo " 5) Job status"
    echo " 6) Resolve NeedsReview job"
    echo " 7) Auth failure (no token -> 401)"
    echo " 8) Bad input (invalid job -> 400)"
    echo " 9) Wrong image size (64x64 -> 422)"
    echo "10) Run cargo test --workspace"
    echo "11) Start server with FakePrinter"
    echo " 0) Quit"
    echo "========================================"
}

while true; do
    print_menu
    read -r -p "Choose an option: " choice || break
    echo ""
    case "$choice" in
        1) do_health ;;
        2) do_create_job ;;
        3) do_upload_images ;;
        4) do_print ;;
        5) do_job_status ;;
        6) do_resolve ;;
        7) do_auth_failure ;;
        8) do_bad_input ;;
        9) do_wrong_image_size ;;
        10) do_cargo_tests ;;
        11) do_start_fake_server ;;
        0) echo "Bye."; break ;;
        *) echo "Invalid option: $choice" ;;
    esac
    echo ""
done
