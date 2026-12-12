#!/bin/sh
# Container end-to-end test.
#
# 1. Notices: DroppedNeedle's licence and the notices for the crates and web UI
#    packages it is built from are in the image, libopus's among the crates'
#    and svelte, read from the source maps, among the packages.
# 2. ffmpeg: the image's build is LGPL only, with its notices and libmp3lame's
#    source beside it, and every format the scan accepts transcodes to every
#    output, with and without a seek, using the argument shape of build_cmd in
#    transcode.rs.
# 3. Smoke: fresh boot, healthy, clean SIGTERM shutdown. Prints cold and
#    warm boot time, idle RSS and shutdown time. Then the image's own health
#    check reaches healthy under a base path, and the server runs as the
#    runtime user only: no group a --group-add gives, no root group.
# 4. PUID: a boot with PUID=568 hands the config and cache folders, and the
#    imports and plugins folders Docker created owned by root, to uid 568 and
#    the server writes as it; a boot with PUID back at 1000 hands them back.
# 5. Journeys: on an internal network with no route out, runs every browser
#    journey in frontend/tests/journeys at once, each against a fresh server
#    and mock slskd and MusicBrainz (e2e-mocks.Dockerfile) of its own, after
#    checking that nothing outside resolves or routes from that server.
#
# Everything runs against containers this script starts under its own names,
# never against an address passed in. They are removed on exit, pass or fail,
# as are the two volumes and the imports and plugins folders the PUID check
# makes. The folders mounted are the audio fixtures, read-only, for the ffmpeg
# check and, as the library at /music, a throwaway copy of two of them for each
# journey, removed on exit. The journeys need the frontend dependencies and
# Playwright's Chromium (make frontend-install frontend-browser-install).
#
# DN_E2E_IMAGE and DN_E2E_MOCKS_IMAGE name images already built; each one set
# skips that build.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
IMAGE="${DN_E2E_IMAGE:-droppedneedle-v3:e2e}"
MOCKS_IMAGE="${DN_E2E_MOCKS_IMAGE:-droppedneedle-v3:e2e-mocks}"
NAME="dn-e2e-smoke"
APP="dn-e2e-app"
MOCKS="dn-e2e-mocks"
NET="dn-e2e-sealed"
CONFIG_VOLUME="dn-e2e-config"
CACHE_VOLUME="dn-e2e-cache"
FFMPEG="dn-e2e-ffmpeg"
FIXTURES="$ROOT/server/tests/fixtures/library"
WORK=""
OUT=""
PUID_WORK=""

cleanup() {
  docker rm -f "$NAME" "$FFMPEG" >/dev/null 2>&1 || true
  CLEAN_IDX=0
  for _ in "$ROOT"/frontend/tests/journeys/*.spec.ts; do
    CLEAN_IDX=$((CLEAN_IDX + 1))
    docker rm -f "$APP-$CLEAN_IDX" "$MOCKS-$CLEAN_IDX" >/dev/null 2>&1 || true
  done
  docker network rm "$NET" >/dev/null 2>&1 || true
  docker volume rm "$CONFIG_VOLUME" "$CACHE_VOLUME" >/dev/null 2>&1 || true
  if [ -n "$WORK" ]; then rm -rf "$WORK" || true; fi
  if [ -n "$OUT" ]; then rm -rf "$OUT" || true; fi
  if [ -n "$PUID_WORK" ]; then
    # The server writes into the plugins folder as the runtime uid, so the
    # folders are emptied as root, in the image.
    docker run --rm -v "$PUID_WORK:/work" --entrypoint rm "$IMAGE" -rf /work/imports /work/plugins >/dev/null 2>&1 || true
    rm -rf "$PUID_WORK" || true
  fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

fail() {
  echo "E2E FAILED: $1" >&2
  exit 1
}

elapsed() {
  awk "BEGIN { printf \"%.2f\", $2 - $1 }"
}

# Boot the container and wait for /health, printing "port boot_seconds". Any
# arguments go to docker run ahead of the image.
boot_and_wait() {
  docker run -d --name "$NAME" -p 127.0.0.1::8688 -e RUST_LOG=info "$@" "$IMAGE" >/dev/null || fail "docker run failed"
  START=$(date +%s.%N)
  PORT=""
  for _ in $(seq 1 60); do
    PORT=$(docker port "$NAME" 8688 2>/dev/null | head -1 | sed 's/.*://') || true
    if [ -n "$PORT" ] && curl -sf "http://127.0.0.1:$PORT/health" >/dev/null 2>&1; then
      break
    fi
    PORT=""
    sleep 0.5
  done
  [ -n "$PORT" ] || fail "never became healthy"
  echo "$PORT $(elapsed "$START" "$(date +%s.%N)")"
}

# Run curl inside a journey container and print its exit code.
curl_inside() {
  docker exec "$1" curl -s -o /dev/null -m 3 "$2" && echo 0 || echo $?
}

# Print some bytes of a file from an offset, as lowercase hex.
hex_at() {
  od -An -tx1 -j "$2" -N "$3" "$1" | tr -d ' \n'
}

# Fail unless a file is what its muxer writes and holds audio, not only headers:
# an MP3 frame sync (after the ID3 tag, when there is one); an Ogg page opening an
# Opus stream and a page after the two header pages; MPEG-TS packets that all
# start with the sync byte, one of them on ffmpeg's first audio PID (0x100).
check_output() {
  case "$1" in
    mp3)
      AT=0
      if [ "$(hex_at "$2" 0 3)" = "494433" ]; then
        # shellcheck disable=SC2046
        set -- "$1" "$2" "$3" $(od -An -tu1 -j 6 -N 4 "$2")
        AT=$((10 + ($4 << 21) + ($5 << 14) + ($6 << 7) + $7))
      fi
      case "$(hex_at "$2" "$AT" 2)" in
        ff[ef]?) ;;
        *) fail "$3: no MPEG frame sync at byte $AT" ;;
      esac
      ;;
    ogg)
      [ "$(hex_at "$2" 0 4)" = "4f676753" ] || fail "$3: no OggS"
      [ "$(hex_at "$2" 28 8)" = "4f70757348656164" ] || fail "$3: no OpusHead"
      PAGES=$(LC_ALL=C grep -ao OggS "$2" | wc -l)
      [ "$PAGES" -ge 3 ] || fail "$3: only $PAGES Ogg pages"
      ;;
    flac)
      [ "$(hex_at "$2" 0 4)" = "664c6143" ] || fail "$3: no fLaC"
      od -An -tx1 -v "$2" | tr -d ' \n' | grep -Eq 'fff[89]' || fail "$3: no FLAC frame sync"
      ;;
    mpegts)
      SIZE=$(wc -c <"$2")
      [ "$SIZE" -gt 0 ] && [ $((SIZE % 188)) -eq 0 ] || fail "$3: $SIZE bytes is not whole MPEG-TS packets"
      AT=0
      AUDIO=""
      while [ "$AT" -lt "$SIZE" ]; do
        [ "$(hex_at "$2" "$AT" 1)" = "47" ] || fail "$3: no MPEG-TS sync byte at $AT"
        case "$(hex_at "$2" $((AT + 1)) 2)" in
          ?100) AUDIO=1 ;;
        esac
        AT=$((AT + 188))
      done
      [ -n "$AUDIO" ] || fail "$3: no MPEG-TS audio packet"
      ;;
  esac
}

# One transcode with the argument shape of build_cmd: input, encoder, bitrate,
# muxer, then optionally -ss and its value. Anything ffmpeg logs at this level
# fails it too, since a stream it could not decode can still exit 0. An empty
# bitrate sends none, as build_cmd does for FLAC, which gets a block size instead.
transcode() {
  INPUT=$1 ENCODER=$2 RATE=$3 MUXER=$4
  shift 4
  BLOCK=""
  [ "$ENCODER" != flac ] || BLOCK="-frame_size 4096"
  LABEL="$INPUT to $MUXER${1:+ with $*}"
  # shellcheck disable=SC2086
  docker exec "$FFMPEG" ffmpeg -hide_banner -loglevel error -nostdin "$@" -i "/fixtures/$INPUT" \
    -vn -map 0:a:0 -c:a "$ENCODER" ${RATE:+-b:a "$RATE"} $BLOCK -f "$MUXER" pipe:1 >"$OUT/out" 2>"$OUT/err" \
    || fail "$LABEL: ffmpeg failed: $(cat "$OUT/err")"
  [ ! -s "$OUT/err" ] || fail "$LABEL: ffmpeg logged: $(cat "$OUT/err")"
  check_output "$MUXER" "$OUT/out" "$LABEL"
}

# All the checks in one container, which prints what is wrong.
check_notices() {
  # shellcheck disable=SC2016
  PROBLEM=$(docker run --rm --network none --entrypoint sh "$IMAGE" -c '
    cd /usr/share/doc/droppedneedle || { echo "no /usr/share/doc/droppedneedle"; exit 1; }
    for FILE in LICENSE NOTICES-server.txt NOTICES-web-ui.txt; do
      test -s "$FILE" || { echo "no $FILE in /usr/share/doc/droppedneedle"; exit 1; }
    done
    grep -q Xiph.Org NOTICES-server.txt \
      || { echo "NOTICES-server.txt has no libopus notice"; exit 1; }
    grep -q "^  svelte [0-9]" NOTICES-web-ui.txt \
      || { echo "NOTICES-web-ui.txt does not list svelte, which only the source maps name"; exit 1; }
  ' 2>&1) || fail "${PROBLEM:-the notices check did not run}"
  echo "notices: LICENSE, NOTICES-server.txt and NOTICES-web-ui.txt"
}

check_ffmpeg() {
  docker run -d --name "$FFMPEG" --network none --user 1000:1000 --entrypoint sleep \
    -v "$FIXTURES:/fixtures:ro" "$IMAGE" 600 >/dev/null || fail "ffmpeg container did not start"
  OUT=$(mktemp -d)

  FOUND=$(docker exec "$FFMPEG" sh -c 'command -v ffmpeg') || fail "no ffmpeg on PATH"
  [ "$FOUND" = "/usr/local/bin/ffmpeg" ] || fail "ffmpeg on PATH is $FOUND"

  # The licence: the configure line and what the program itself says.
  CONFIGURATION=$(docker exec "$FFMPEG" ffmpeg -version | grep '^configuration:') \
    || fail "ffmpeg -version has no configuration line"
  echo "$CONFIGURATION"
  case "$CONFIGURATION" in
    *--enable-gpl* | *--enable-nonfree*) fail "ffmpeg is not LGPL only" ;;
  esac
  docker exec "$FFMPEG" ffmpeg -hide_banner -L | grep -q 'GNU Lesser General Public' \
    || fail "ffmpeg -L does not name the LGPL"

  # The notices that ship with it.
  for FILE in COPYING.LGPLv2.1 CREDITS LICENSE.md; do
    docker exec "$FFMPEG" test -s "/usr/share/doc/ffmpeg/$FILE" || fail "no $FILE beside ffmpeg"
  done
  docker exec "$FFMPEG" grep -qF -- "$CONFIGURATION" /usr/share/doc/ffmpeg/BUILD \
    || fail "BUILD does not hold the configure line ffmpeg reports"
  VERSION=$(docker exec "$FFMPEG" ffmpeg -version | sed -n 's/^ffmpeg version \([^ ]*\).*/\1/p')
  docker exec "$FFMPEG" test -s "/usr/share/doc/ffmpeg/ffmpeg-$VERSION.tar.xz" \
    || fail "no source tarball for ffmpeg $VERSION"

  # libmp3lame's Debian source for the version the image links. Debian's file
  # names drop the epoch.
  SOURCE=$(docker exec "$FFMPEG" dpkg-query -W -f='${source:Package}' libmp3lame0) \
    || fail "libmp3lame0 is not installed"
  LAME=$(docker exec "$FFMPEG" dpkg-query -W -f='${source:Version}' libmp3lame0)
  LAME=${LAME#*:}
  for FILE in "${SOURCE}_$LAME.dsc" "${SOURCE}_${LAME%-*}.orig.tar.[gx]z" "${SOURCE}_$LAME.debian.tar.[gx]z"; do
    docker exec "$FFMPEG" sh -c "test -s /usr/share/doc/ffmpeg/lame/$FILE" \
      || fail "no $FILE in /usr/share/doc/ffmpeg/lame"
  done

  # 0.232 s into the AAC file leaves 9 samples of its block, too few for
  # the FLAC encoder to take as its own block size.
  COUNT=0
  for INPUT in \
    management_full.flac \
    management_two_icons.flac \
    management_full.mp3 \
    management_full.ogg \
    management_full.opus \
    management_full.m4a \
    alac_short.m4a \
    management_full.aac \
    management_full.wav; do
    for SEEK in "" "-ss 0.232"; do
      # shellcheck disable=SC2086
      transcode "$INPUT" libmp3lame 192k mp3 $SEEK
      # shellcheck disable=SC2086
      transcode "$INPUT" libopus 128k ogg $SEEK
      # shellcheck disable=SC2086
      transcode "$INPUT" aac 256k mpegts $SEEK
      # shellcheck disable=SC2086
      transcode "$INPUT" flac "" flac $SEEK
      COUNT=$((COUNT + 4))
    done
  done
  echo "ffmpeg: $COUNT transcodes passed"
  docker rm -f "$FFMPEG" >/dev/null 2>&1 || true
}

echo "--- build ---"
if [ -z "${DN_E2E_IMAGE:-}" ]; then
  docker build -f "$ROOT/Dockerfile" -t "$IMAGE" "$ROOT" || fail "docker build failed"
fi
if [ -z "${DN_E2E_MOCKS_IMAGE:-}" ]; then
  docker build -f "$ROOT/server/scripts/e2e-mocks.Dockerfile" -t "$MOCKS_IMAGE" "$ROOT" || fail "mocks build failed"
fi

cleanup

echo "image size: $(docker image inspect --format '{{.Size}}' "$IMAGE") bytes"

echo "--- notices ---"
check_notices

echo "--- ffmpeg ---"
check_ffmpeg

echo "--- cold boot ---"
read -r PORT COLD_BOOT <<EOF
$(boot_and_wait)
EOF
BODY=$(curl -s "http://127.0.0.1:$PORT/health")
echo "health body: $BODY"
echo "$BODY" | grep -q '"status":"ok"' || fail "unexpected health body: $BODY"
RID=$(curl -sI "http://127.0.0.1:$PORT/health" | grep -i '^x-request-id:' | tr -d '\r' | awk '{print $2}')
[ -n "$RID" ] || fail "missing x-request-id header"
echo "request id header: $RID"
RSS=$(docker stats --no-stream --format '{{.MemUsage}}' "$NAME")
echo "cold boot to healthy: ${COLD_BOOT}s"
echo "idle RSS: $RSS"

echo "--- warm boot ---"
docker stop -t 10 "$NAME" >/dev/null || fail "warm-boot stop failed"
docker rm -f "$NAME" >/dev/null || fail "warm-boot rm failed"
read -r PORT WARM_BOOT <<EOF
$(boot_and_wait)
EOF
echo "warm boot to healthy: ${WARM_BOOT}s"

echo "--- SIGTERM shutdown ---"
START=$(date +%s.%N)
docker stop -t 10 "$NAME" >/dev/null || fail "SIGTERM stop failed"
echo "SIGTERM shutdown: $(elapsed "$START" "$(date +%s.%N)")s"
EXIT_CODE=$(docker inspect "$NAME" --format '{{.State.ExitCode}}')
[ "$EXIT_CODE" = "0" ] || fail "exit code $EXIT_CODE, expected 0"
docker logs "$NAME" 2>&1 | grep -q "shutdown complete" || fail "missing 'shutdown complete' log line"
echo "exit code 0, graceful-shutdown log line present"
# A container log is not a terminal, so it holds no colour codes.
if docker logs "$NAME" 2>&1 | LC_ALL=C grep -q "$(printf '\033')"; then
  fail "the container log holds escape codes"
fi
echo "no escape codes in the container log"
docker rm -f "$NAME" >/dev/null 2>&1 || true

echo "--- health check and runtime user ---"
# The image's own health check reaches healthy under a base path, and the
# server runs as uid and gid 1000 in every field, with neither the group a
# --group-add gives nor root's, and the HOME gosu gave it.
docker run -d --name "$NAME" -e RUST_LOG=info -e BASE_PATH=/music \
  --health-interval=2s --group-add 44 "$IMAGE" >/dev/null || fail "docker run failed"
STATUS=""
for _ in $(seq 1 90); do
  STATUS=$(docker inspect "$NAME" --format '{{.State.Health.Status}}')
  [ "$STATUS" = "healthy" ] && break
  sleep 1
done
[ "$STATUS" = "healthy" ] || fail "health check status is '$STATUS', expected healthy"
# The server is the droppedneedle process tini started; the health check
# runs the same binary under another parent.
SERVER_PID=$(docker exec "$NAME" sh -c '
  for status in /proc/[0-9]*/status; do
    dir=${status%/status}
    [ "$(cat "$dir/comm" 2>/dev/null)" = droppedneedle ] || continue
    [ "$(awk "/^PPid:/ {print \$2}" "$status")" = 1 ] && echo "${dir#/proc/}"
  done')
[ -n "$SERVER_PID" ] || fail "no server process under tini"
PROC_STATUS=$(docker exec "$NAME" cat "/proc/$SERVER_PID/status")
echo "$PROC_STATUS" | awk '/^Uid:|^Gid:/ { for (i = 2; i <= 5; i++) if ($i != 1000) bad = 1 } END { exit bad }' \
  || fail "server ids are not 1000 in every field: $(echo "$PROC_STATUS" | grep -E '^(Uid|Gid):')"
echo "$PROC_STATUS" | awk '/^Groups:/ { for (i = 2; i <= NF; i++) if ($i == 0 || $i == 44) bad = 1 } END { exit bad }' \
  || fail "server keeps a supplementary group: $(echo "$PROC_STATUS" | grep '^Groups:')"
SERVER_HOME=$(docker exec -u 1000:1000 "$NAME" sh -c "tr '\\0' '\\n' < /proc/$SERVER_PID/environ" | sed -n 's/^HOME=//p')
[ "$SERVER_HOME" = "/nonexistent" ] || fail "server HOME is '$SERVER_HOME', expected /nonexistent"
echo "healthy under BASE_PATH=/music; server runs as 1000:1000, no group 0 or 44, HOME=/nonexistent"
docker rm -f "$NAME" >/dev/null 2>&1 || true

# Fail unless the database the server wrote, and everything else in the config
# and cache volumes, belongs to the given uid, and so do the imports and plugins
# folders.
data_owned_by() {
  [ "$(docker exec "$NAME" stat -c %u /app/cache/library.db)" = "$1" ] \
    || fail "PUID=$1: library.db is not owned by uid $1"
  OTHERS=$(docker exec "$NAME" find /app/config /app/cache ! -user "$1")
  [ -z "$OTHERS" ] || fail "PUID=$1: not handed over: $OTHERS"
  for FOLDER in /app/imports /app/plugins; do
    [ "$(docker exec "$NAME" stat -c %u "$FOLDER")" = "$1" ] \
      || fail "PUID=$1: $FOLDER is not owned by uid $1"
  done
}

echo "--- PUID ---"
# Docker creates a missing host folder owned by root, as a fresh install's
# imports and plugins folders are.
PUID_WORK=$(mktemp -d)
IMPORTS="$PUID_WORK/imports"
PLUGINS="$PUID_WORK/plugins"
boot_and_wait -e PUID=568 -e PGID=568 \
  -v "$CONFIG_VOLUME:/app/config" -v "$CACHE_VOLUME:/app/cache" \
  -v "$IMPORTS:/app/imports" -v "$PLUGINS:/app/plugins" >/dev/null
data_owned_by 568
docker stop -t 10 "$NAME" >/dev/null || fail "PUID=568 stop failed"
docker rm -f "$NAME" >/dev/null || fail "PUID=568 rm failed"
boot_and_wait -v "$CONFIG_VOLUME:/app/config" -v "$CACHE_VOLUME:/app/cache" \
  -v "$IMPORTS:/app/imports" -v "$PLUGINS:/app/plugins" >/dev/null
data_owned_by 1000
echo "PUID=568 took the data folders over, PUID=1000 took them back"
docker rm -f "$NAME" >/dev/null 2>&1 || true
docker volume rm "$CONFIG_VOLUME" "$CACHE_VOLUME" >/dev/null 2>&1 || true

echo "--- journeys ---"
docker network create --internal "$NET" >/dev/null || fail "network create failed"

# Start a journey's own mocks and wait until both answer. The mock slskd keeps
# its searches and transfers, so no two journeys share one.
start_mocks() {
  docker run -d --name "$1" --network "$NET" "$MOCKS_IMAGE" \
    --slskd 0.0.0.0:5030 --musicbrainz 0.0.0.0:5000 >/dev/null || fail "mocks $1 did not start"
  MOCKS_IP=$(docker inspect "$1" --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}')
  [ -n "$MOCKS_IP" ] || fail "mocks container $1 has no address"
  MOCKS_UP=""
  for _ in $(seq 1 60); do
    if curl -sf "http://$MOCKS_IP:5000/ws/2/artist?query=test" >/dev/null 2>&1 \
      && curl -sf -H "X-API-Key: e2e" "http://$MOCKS_IP:5030/api/v0/application" >/dev/null 2>&1; then
      MOCKS_UP=1
      break
    fi
    sleep 0.5
  done
  [ -n "$MOCKS_UP" ] || fail "mocks $1 never answered at $MOCKS_IP"
}

# Start a fresh server on the sealed network with the given library folder at
# /music, wait for it, and check the seal from inside it: a documentation
# address fails at once with no route (curl 7), not after a timeout (curl 28),
# and the documentation domain does not resolve (curl 6). A published port
# does not listen on an internal network, so the browser on the host reaches
# the app by its address on the bridge.
start_app() {
  docker run -d --name "$1" --network "$NET" -e TZ=UTC -e RUST_LOG=info \
    -v "$2:/music" "$IMAGE" >/dev/null || fail "journey container $1 did not start"
  APP_IP=$(docker inspect "$1" --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}')
  [ -n "$APP_IP" ] || fail "journey container $1 has no address"
  BASE_URL="http://$APP_IP:8688"
  HEALTHY=""
  for _ in $(seq 1 60); do
    if curl -sf "$BASE_URL/health" >/dev/null 2>&1; then
      HEALTHY=1
      break
    fi
    sleep 0.5
  done
  [ -n "$HEALTHY" ] || fail "journey container $1 never became healthy at $BASE_URL"
  ROUTE_RC=$(curl_inside "$1" "http://192.0.2.1/")
  [ "$ROUTE_RC" = "7" ] || fail "the journey network has a route out (curl exit $ROUTE_RC)"
  NAME_RC=$(curl_inside "$1" "http://example.com/")
  [ "$NAME_RC" = "6" ] || fail "outside names resolve on the journey network (curl exit $NAME_RC)"
}

# One journey with its own mocks, server and library folder. Playwright writes
# into a folder of the journey's own, so the runs at once keep their traces.
run_journey() {
  JOURNEY=$2
  start_mocks "$MOCKS-$1"
  start_app "$APP-$1" "$WORK/music-$1"
  echo "$JOURNEY: sealed server at $BASE_URL"
  START=$(date +%s.%N)
  if ! DN_E2E_BASE_URL="$BASE_URL" \
    DN_E2E_MOCK_MUSICBRAINZ="http://$MOCKS-$1:5000/ws/2" \
    DN_E2E_MOCK_SLSKD="http://$MOCKS-$1:5030" \
    pnpm --dir "$ROOT/frontend" exec playwright test -c tests/journeys \
    --output="test-results/journeys/${JOURNEY%.spec.ts}" "$JOURNEY"; then
    echo "--- app log (last 80 lines) ---"
    docker logs --tail 80 "$APP-$1" 2>&1 || true
    echo "--- mocks log ---"
    docker logs "$MOCKS-$1" 2>&1 || true
    fail "$JOURNEY failed; its trace is in frontend/test-results/journeys/${JOURNEY%.spec.ts}"
  fi
  echo "$JOURNEY: $(elapsed "$START" "$(date +%s.%N)")s"
}

# Each journey gets a library folder of its own: the same two fixtures,
# writable by the server's user, so a write would show in the check below.
WORK=$(mktemp -d)
mkdir "$WORK/logs"
ALL_START=$(date +%s.%N)
PIDS=""
IDX=0
for SPEC in "$ROOT"/frontend/tests/journeys/*.spec.ts; do
  IDX=$((IDX + 1))
  ALBUM="$WORK/music-$IDX/Radiohead/OK Computer"
  mkdir -p "$ALBUM"
  cp "$FIXTURES/flac_full_01.flac" "$ALBUM/01 Airbag.flac"
  cp "$FIXTURES/flac_full_02.flac" "$ALBUM/02 Paranoid Android.flac"
  chmod -R a+rwX "$WORK/music-$IDX"
  (run_journey "$IDX" "$(basename "$SPEC")") >"$WORK/logs/$IDX" 2>&1 &
  PIDS="$PIDS $!"
done

# Wait for every journey, then print each one's output in a fixed order.
# shellcheck disable=SC2086
set -- $PIDS
FAILED=""
IDX=0
for SPEC in "$ROOT"/frontend/tests/journeys/*.spec.ts; do
  IDX=$((IDX + 1))
  JOURNEY=$(basename "$SPEC")
  wait "$1" || FAILED="$FAILED $JOURNEY"
  shift
  echo "=== $JOURNEY ==="
  cat "$WORK/logs/$IDX"
done
[ -z "$FAILED" ] || fail "journeys failed:$FAILED"
echo "journeys: $(elapsed "$ALL_START" "$(date +%s.%N)")s"

# Scanning writes no music file.
IDX=0
for SPEC in "$ROOT"/frontend/tests/journeys/*.spec.ts; do
  IDX=$((IDX + 1))
  ALBUM="$WORK/music-$IDX/Radiohead/OK Computer"
  if ! cmp -s "$FIXTURES/flac_full_01.flac" "$ALBUM/01 Airbag.flac" \
    || ! cmp -s "$FIXTURES/flac_full_02.flac" "$ALBUM/02 Paranoid Android.flac"; then
    fail "a file in the library folder of $(basename "$SPEC") changed"
  fi
  ENTRIES=$(find "$WORK/music-$IDX" -mindepth 1 | wc -l)
  [ "$ENTRIES" -eq 4 ] \
    || fail "the library folder of $(basename "$SPEC") holds $ENTRIES entries, not the 4 it started with"
done
echo "library folders unchanged"

echo "E2E PASSED"
