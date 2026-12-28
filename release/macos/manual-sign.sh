#!/usr/bin/env bash
# Local macOS manual signing helper for completing a Release when CI signing or macOS runner
# acquisition fails.
#
# Usage:
#   release/macos/manual-sign.sh prep-app <run_id> <arm64|x64>
#     Download `macos-compiled-<arch>` and `remote-servers*` from <run_id>, assemble a lossless
#     winc.app with `cargo xtask app --no-build`, and zip it into an Apple-Sign-ready .app.zip.
#
#   release/macos/manual-sign.sh wrap-dmg <signed-app.zip|signed.app>
#     Verify a signed & notarized .app from Apple Sign, build the custom ULFO DMG with
#     `cargo xtask dmg`, and wrap it in a flat .dmg.zip ready to upload back to Apple Sign.
#
#   release/macos/manual-sign.sh submit <run_id> <signed-dmg-or-zip>...
#     Extract (if .zip), run strict verify.sh + WINC_REMOTE_SERVERS manifest verification locally,
#     create or reuse the tag's Draft Release (pinned to <run_id>'s commit, no public tag), upload
#     the verified DMG(s), and dispatch `Release · Finalize`.
set -euo pipefail
shopt -s nullglob

cmd="${1:-}"
shift || true

script_dir="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$script_dir/../.." && pwd)"
repo="${GH_REPO:-DEEIX-AI/Winc}"
work_root="$root/target/manual-sign"

fail() { echo "manual-sign: $*" >&2; exit 1; }
need_cmd() { command -v "$1" >/dev/null 2>&1 || fail "missing required command: $1"; }

# Resolve a user-supplied file or directory path before `cd "$root"` so relative paths from any
# working directory stay valid.
resolve_path() {
  local p="$1"
  [[ -e "$p" ]] || fail "not found: $p"
  if [[ -d "$p" ]]; then
    (cd "$p" && pwd -P)
  else
    printf '%s/%s\n' "$(cd "$(dirname "$p")" && pwd -P)" "$(basename "$p")"
  fi
}

active_mount=""
tmps=()
cleanup() {
  local p
  if [[ -n "$active_mount" ]]; then
    hdiutil detach -quiet "$active_mount" || hdiutil detach -force -quiet "$active_mount" || true
    rmdir "$active_mount" 2>/dev/null || true
    active_mount=""
  fi
  for p in ${tmps[@]+"${tmps[@]}"}; do
    rm -rf "$p" || true
  done
}
trap cleanup EXIT

download_remote_servers() {
  local run_id="$1" dest="$2"
  if [[ -s "$dest/winc-server-Linux-x86_64" && -s "$dest/winc-server-Windows-x86_64" ]]; then
    return 0
  fi
  rm -rf "$dest"
  mkdir -p "$dest"
  gh run download "$run_id" --repo "$repo" -n remote-servers -D "$dest"
  gh run download "$run_id" --repo "$repo" -n remote-servers-windows -D "$dest"
}

case "$cmd" in
  prep-app)
    run_id="${1:?usage: manual-sign.sh prep-app <run_id> <arm64|x64>}"
    arch="${2:?usage: manual-sign.sh prep-app <run_id> <arm64|x64>}"
    case "$arch" in
      arm64) target=aarch64-apple-darwin ;;
      x64) target=x86_64-apple-darwin ;;
      *) fail "arch must be arm64 or x64 (got '$arch')" ;;
    esac
    need_cmd gh; need_cmd node; need_cmd cargo; need_cmd ditto
    cd "$root"

    run_dir="$work_root/$run_id"
    compiled="$run_dir/macos-compiled-$arch"
    servers="$run_dir/remote-servers"
    rm -rf "$compiled"
    mkdir -p "$compiled"
    gh run download "$run_id" --repo "$repo" -n "macos-compiled-$arch" -D "$compiled"
    download_remote_servers "$run_id" "$servers"

    mkdir -p "target/$target/release"
    cp "$compiled/winc" "$compiled/winc-pty" "target/$target/release/"
    chmod +x "target/$target/release/winc" "target/$target/release/winc-pty"

    eval "$(CONFIG="$compiled/build-config.json" node --input-type=module -e '
      import { readFileSync } from "node:fs";
      const c = JSON.parse(readFileSync(process.env.CONFIG, "utf8"));
      const q = (s) => JSON.stringify(String(s));
      console.log(`version=${q(c.version)}`);
      console.log(`export WINC_UPDATE_CHANNELS=${q(c.updateChannels)}`);
      console.log(`export WINC_UPDATE_PUBLIC_KEY=${q(c.updatePublicKey)}`);
    ')"
    local_version="$(node release/common/version.mjs)"
    [[ "$version" == "$local_version" ]] || fail "workspace VERSION ($local_version) != artifact version ($version); checkout the release commit first"
    export "$(node release/common/servers.mjs manifest --dir "$servers")"

    cargo xtask app --target "$target" --no-build

    stage="$(mktemp -d)"
    tmps+=("$stage")
    stem="Winc-$version-macos-$arch"
    ditto "target/$target/release/bundle/winc.app" "$stage/$stem.app"
    out_zip="$run_dir/$stem.app.zip"
    rm -f "$out_zip"
    ditto -c -k --keepParent "$stage/$stem.app" "$out_zip"
    echo "Ready to upload to Apple Sign: $out_zip"
    ;;

  wrap-dmg)
    raw_input="${1:?usage: manual-sign.sh wrap-dmg <signed-app.zip|signed.app>}"
    input="$(resolve_path "$raw_input")"
    need_cmd cargo; need_cmd ditto; need_cmd codesign; need_cmd xcrun; need_cmd lipo; need_cmd plutil; need_cmd zip
    cd "$root"

    if [[ -d "$input" && "$input" == *.app ]]; then
      app="$input"
    else
      extract="$(mktemp -d)"
      tmps+=("$extract")
      ditto -x -k "$input" "$extract"
      apps=("$extract"/*.app)
      ((${#apps[@]} == 1)) || apps=("$extract"/*/*.app)
      ((${#apps[@]} == 1)) && [[ -d "${apps[0]}" ]] || fail "expected one .app inside $input"
      app="${apps[0]}"
    fi

    codesign --verify --deep --strict "$app"
    team="$(codesign -dv "$app" 2>&1 | sed -n 's/^TeamIdentifier=//p' || true)"
    [[ "$team" =~ ^[A-Z0-9]{10}$ ]] || fail "$app is not signed with a Developer ID team (got '${team:-none}')"
    xcrun stapler validate "$app"

    version="$(plutil -extract CFBundleShortVersionString raw -o - "$app/Contents/Info.plist")"
    bin_arch="$(lipo -archs "$app/Contents/MacOS/winc")"
    case "$bin_arch" in
      arm64) arch=arm64 ;;
      x86_64) arch=x64 ;;
      *) fail "unexpected app arch: $bin_arch" ;;
    esac

    out_dir="$work_root/dmg"
    mkdir -p "$out_dir"
    stem="Winc-$version-macos-$arch"
    dmg="$out_dir/$stem.dmg"
    dmg_zip="$out_dir/$stem.dmg.zip"
    cargo xtask dmg --app "$app" --output "$dmg"
    rm -f "$dmg_zip"
    zip -q -j "$dmg_zip" "$dmg"
    echo "Ready to upload to Apple Sign: $dmg_zip"
    ;;

  submit)
    run_id="${1:?usage: manual-sign.sh submit <run_id> <signed-dmg-or-zip>...}"
    shift
    (($# >= 1)) || fail "provide at least one signed .dmg or .dmg.zip"
    need_cmd gh; need_cmd node; need_cmd ditto; need_cmd hdiutil; need_cmd codesign; need_cmd lipo; need_cmd plutil

    inputs=()
    for raw_item in "$@"; do
      resolved="$(resolve_path "$raw_item")"
      [[ -f "$resolved" ]] || fail "not a file: $raw_item"
      inputs+=("$resolved")
    done
    cd "$root"

    [[ "$run_id" =~ ^[0-9]+$ ]] || fail "run_id must be numeric (got '$run_id')"
    run_meta="$(gh api "repos/$repo/actions/runs/$run_id")"
    eval "$(RUN_META="$run_meta" node --input-type=module -e '
      const r = JSON.parse(process.env.RUN_META);
      if (r.path !== ".github/workflows/release.yml") throw new Error(`run ${r.id} is ${r.path}, expected .github/workflows/release.yml`);
      console.log(`run_sha=${JSON.stringify(r.head_sha)}`);
    ')"

    run_dir="$work_root/$run_id"
    servers="$run_dir/remote-servers"
    download_remote_servers "$run_id" "$servers"
    export "$(node release/common/servers.mjs manifest --dir "$servers")"

    stage="$run_dir/verified-dmg"
    rm -rf "$stage"
    mkdir -p "$stage"
    uploads=()
    release_version=""

    for item in "${inputs[@]}"; do
      if [[ "$item" == *.zip ]]; then
        ex="$(mktemp -d)"
        tmps+=("$ex")
        ditto -x -k "$item" "$ex"
        dmgs=()
        while IFS= read -r found; do
          [[ -n "$found" ]] && dmgs+=("$found")
        done < <(find "$ex" -path '*/__MACOSX' -prune -o -type f -name '*.dmg' ! -name '._*' -print)
        ((${#dmgs[@]} == 1)) && [[ -s "${dmgs[0]}" ]] || fail "expected one .dmg inside $item (found ${#dmgs[@]})"
        dmg="${dmgs[0]}"
      elif [[ "$item" == *.dmg ]]; then
        dmg="$item"
      else
        fail "expected .dmg or .dmg.zip (got $item)"
      fi

      active_mount="$(mktemp -d)"
      hdiutil attach -nobrowse -noautoopen -readonly -quiet -mountpoint "$active_mount" "$dmg"
      apps=("$active_mount"/*.app)
      ((${#apps[@]} == 1)) && [[ -d "${apps[0]}" ]] || fail "expected one .app inside $dmg"
      app="${apps[0]}"
      team="$(codesign -dv "$app" 2>&1 | sed -n 's/^TeamIdentifier=//p' || true)"
      [[ "$team" =~ ^[A-Z0-9]{10}$ ]] || fail "$dmg is not signed with a Developer ID team (got '${team:-none}')"
      version="$(plutil -extract CFBundleShortVersionString raw -o - "$app/Contents/Info.plist")"
      bin_arch="$(lipo -archs "$app/Contents/MacOS/winc")"
      case "$bin_arch" in
        arm64) arch=arm64 ;;
        x86_64) arch=x64 ;;
        *) fail "unexpected arch in $dmg: $bin_arch" ;;
      esac
      LC_ALL=C grep -aqF -- "$WINC_REMOTE_SERVERS" "$app/Contents/MacOS/winc" \
        || fail "$dmg does not match WINC_REMOTE_SERVERS from run $run_id"
      hdiutil detach -quiet "$active_mount"
      rmdir "$active_mount"
      active_mount=""

      if [[ -z "$release_version" ]]; then
        release_version="$version"
      elif [[ "$release_version" != "$version" ]]; then
        fail "mismatched versions across DMGs: $release_version vs $version"
      fi

      named="$stage/Winc-$version-macos-$arch.dmg"
      [[ ! -e "$named" ]] || fail "duplicate DMG for macos-$arch"
      cp "$dmg" "$named"
      APPLE_TEAM_ID="$team" bash "$script_dir/verify.sh" --arch "$bin_arch" "$named"
      uploads+=("$named")
    done

    tag="v$release_version"
    if gh api "repos/$repo/git/ref/tags/$tag" >/dev/null 2>&1; then
      fail "tag $tag already exists publicly on GitHub"
    fi

    draft_id="$(gh api "repos/$repo/releases?per_page=100" --paginate --slurp | TAG="$tag" node --input-type=module -e '
      import { readFileSync } from "node:fs";
      const releases = JSON.parse(readFileSync(0, "utf8")).flat();
      const matches = releases.filter((r) => r.tag_name === process.env.TAG);
      if (matches.length > 1) throw new Error(`multiple releases for ${process.env.TAG}`);
      if (matches[0] && !matches[0].draft) throw new Error(`${process.env.TAG} is already published`);
      if (matches[0]) process.stdout.write(String(matches[0].id));
    ')"

    prerelease=false
    [[ "$release_version" == *-* ]] && prerelease=true
    if [[ -z "$draft_id" ]]; then
      gh api --method POST "repos/$repo/releases" --input - <<JSON >/dev/null
{"tag_name":"$tag","target_commitish":"$run_sha","name":"$tag","draft":true,"prerelease":$prerelease,"body":""}
JSON
      echo "Created draft release $tag pinned to ${run_sha:0:12}."
    else
      echo "Using existing draft release $tag (id=$draft_id)."
    fi

    gh release upload "$tag" "${uploads[@]}" --repo "$repo" --clobber
    macos_runner="${MACOS_RUNNER:-avrea}"
    gh workflow run release-finalize.yml --repo "$repo" --ref refs/heads/main \
      -f run_id="$run_id" -f macos_runner="$macos_runner"
    ;;

  *)
    cat >&2 <<'EOF'
Usage:
  release/macos/manual-sign.sh prep-app <run_id> <arm64|x64>
  release/macos/manual-sign.sh wrap-dmg <signed-app.zip|signed.app>
  release/macos/manual-sign.sh submit   <run_id> <signed-dmg-or-zip>...
EOF
    exit 2
    ;;
esac
