#!/usr/bin/env bash
# Run inside `nix develop` as the build user. Launch the printed path from the
# graphical desktop user's terminal, without granting access to the build home.
set -euo pipefail

project_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
app_binary="${CARGO_TARGET_DIR:-$project_dir/target}/debug/waterrower-game"
if [[ ! -x "$app_binary" ]]; then
  echo "Build the app with cargo build --locked first." >&2
  exit 1
fi
if [[ -z "${LD_LIBRARY_PATH:-}" ]]; then
  echo "Run with: nix develop -c bash scripts/stage-desktop.sh" >&2
  exit 1
fi

stage_dir=$(mktemp -d /tmp/waterrower-desktop.XXXXXX)
"$app_binary" --version >&2
trap 'rm -rf -- "$stage_dir"' ERR
cp -- "$app_binary" "$stage_dir/waterrower-game"
chmod 755 "$stage_dir" "$stage_dir/waterrower-game"
{
  printf '#!/usr/bin/env bash\nset -euo pipefail\n'
  printf 'export LD_LIBRARY_PATH=%q\n' "$LD_LIBRARY_PATH"
  printf 'exec "$(dirname -- "${BASH_SOURCE[0]}")/waterrower-game" gui "$@"\n'
} > "$stage_dir/run"
chmod 755 "$stage_dir/run"
printf '%s\n' "$stage_dir/run"
