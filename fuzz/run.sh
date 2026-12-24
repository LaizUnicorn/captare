#!/usr/bin/env bash
# Runs fuzz targets (Linux; README.md here says what is needed).
#
#   fuzz/run.sh                    every target, 60 seconds each
#   fuzz/run.sh hevc 600           one target, 600 seconds
#   fuzz/run.sh check              only the committed inputs, nothing new
#
# Inputs that reach new code are collected in fuzz/corpus (not committed); one that finds a
# bug is written to fuzz/artifacts.
set -euo pipefail
cd "$(dirname "$0")/.."
target=${1:-all} seconds=${2:-60}

export CC=${CC:-clang} CXX=${CXX:-clang++}
# The sanitizers can't see what assembly does: the plain C code is tested instead.
export CAPTARE_CODECS_NO_ASM=${CAPTARE_CODECS_NO_ASM:-1}

# The committed inputs a target starts from.
seeds() {
  case $1 in
    demux | streams | pictures | sound) echo fuzz/seeds/media ;;
    jpeg2000) echo crates/captare-media/src/jpeg2000/testdata ;;
    heif) echo crates/captare-media/src/still-probes ;;
    *) echo "fuzz/seeds/$1" ;;
  esac
}

if [ "$target" = all ] || [ "$target" = check ]; then
  mapfile -t targets < <(cargo +nightly fuzz list)
else
  targets=("$target")
fi

failed=()
for t in "${targets[@]}"; do
  mkdir -p "fuzz/corpus/$t"
  # 60 seconds for one input is a hang (a large picture takes some); memory without bounds ends at 2.5 GB.
  args=(-timeout=60 -rss_limit_mb=2560 -malloc_limit_mb=1024 -print_final_stats=1)
  dirs=("$(seeds "$t")")
  if [ -d "fuzz/found/$t" ]; then dirs+=("fuzz/found/$t"); fi
  if [ "$target" = check ]; then
    args+=(-runs=0)
  else
    args+=("-max_total_time=$seconds" -max_len=65536)
    dirs=("fuzz/corpus/$t" "${dirs[@]}")
  fi
  case $t in sxcu | syntax | json_path | xml_path | xml_listing) args+=(-dict=fuzz/text.dict) ;; esac
  echo "::group::$t"
  cargo +nightly fuzz run ${FUZZ_ARGS:-} "$t" "${dirs[@]}" -- "${args[@]}" || failed+=("$t")
  echo "::endgroup::"
done
if [ ${#failed[@]} -gt 0 ]; then
  echo "Failed: ${failed[*]} (inputs in fuzz/artifacts)"
  exit 1
fi
