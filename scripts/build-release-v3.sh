#!/usr/bin/env bash
set -euo pipefail

tag=${1:?expected a release tag}
output=${2:?expected a local output directory}
v8_dir=${3:?expected a directory with the fork V8 assets and release.json}
python=${PYTHON:-python3}
target=x86_64-unknown-linux-musl
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

experiment=${ASM_V3_EXPERIMENT:-}
cargo_config=()
musl_link_flags=1
layout=0
case "$experiment" in
  '') ;;
  size) cargo_config=(--config "$root/scripts/linux-v3-size.toml") ;;
  layout) layout=1 ;;
  relr) musl_link_flags=relr ;;
  combined)
    cargo_config=(--config "$root/scripts/linux-v3-size.toml")
    musl_link_flags=relr
    layout=1
    ;;
  *) echo 'ASM_V3_EXPERIMENT must be empty, size, layout, relr, or combined.' >&2; exit 1 ;;
esac

if [[ "$(uname -s):$(uname -m)" != Linux:x86_64 || "$(getconf GNU_LIBC_VERSION)" != "glibc 2.35" ]]; then
  echo 'Build on x86-64 Ubuntu 22.04 (glibc 2.35), natively or in a local container.' >&2
  exit 1
fi
if ! LC_ALL=C /lib64/ld-linux-x86-64.so.2 --help | grep -F 'x86-64-v3 (supported, searched)' >/dev/null; then
  echo 'The build machine must expose the full x86-64-v3 feature set.' >&2
  exit 1
fi
sha=$(git rev-parse --verify "refs/tags/${tag}^{commit}")
if [[ "$(git rev-parse HEAD)" != "$sha" || -n "$(git status --porcelain --untracked-files=no)" ]]; then
  echo "Build from the clean checkout of $tag ($sha)." >&2
  exit 1
fi
version=$("$python" -I -c 'import tomllib; print(tomllib.load(open("codex-rs/Cargo.toml", "rb"))["workspace"]["package"]["version"])')
if [[ "$tag" != "v$version" ]]; then
  echo "Release tag $tag does not match Cargo version $version." >&2
  exit 1
fi

[[ "$output" = /* && "$v8_dir" = /* ]] || { echo 'Use absolute output and V8 paths.' >&2; exit 1; }
mkdir -p -- "$output"
output=$(cd -- "$output" && pwd -P)
exec 9>"$output/build.lock"
flock -n 9
release_target="$target-v3"
for path in "$output"/asm*"-$release_target.tar.gz"{,.provenance}; do
  if [[ -e "$path" || -L "$path" ]]; then
    echo "Preserving existing release output: $path" >&2
    exit 1
  fi
done

# Cargo also loads config from the checkout's ancestors and CARGO_HOME.
cargo_home="$output/cargo-home"
for config in "$cargo_home"/config{,.toml}; do
  if [[ -e "$config" || -L "$config" ]]; then
    echo "Remove local Cargo configuration from the release build: $config" >&2
    exit 1
  fi
done
directory="$root/codex-rs"
while :; do
  for config in "$directory"/.cargo/config{,.toml}; do
    if [[ -e "$config" || -L "$config" ]]; then
      if [[ "$config" != "$root/"* ]] || ! git ls-files --error-unmatch -- "$config" >/dev/null 2>&1; then
        echo "Release build cannot use untracked Cargo configuration: $config" >&2
        exit 1
      fi
    fi
  done
  [[ "$directory" == / ]] && break
  directory=$(dirname -- "$directory")
done

python=$(command -v "$python")
rustup=$(command -v rustup)
zig=$(command -v zig) || { echo 'Install Zig 0.14.0 for musl v3.' >&2; exit 1; }
if [[ "$("$zig" version)" != 0.14.0 ]]; then
  echo 'Install Zig 0.14.0 for musl v3.' >&2
  exit 1
fi
toolchain=$("$python" -I -c 'import tomllib; print(tomllib.load(open("codex-rs/rust-toolchain.toml", "rb"))["toolchain"]["channel"])')
build_env=(
  env -i "HOME=$HOME" "PATH=$(dirname -- "$rustup"):$(dirname -- "$zig"):/usr/bin:/bin"
  "RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}" "RUSTUP_TOOLCHAIN=$toolchain"
  "CARGO_HOME=$cargo_home" "CARGO_TARGET_DIR=$output/target" CARGO_NET_GIT_FETCH_WITH_CLI=true
  CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_BUILD_JOBS=1
  CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off
  "RUSTFLAGS=-Ctarget-cpu=x86-64-v3 -Clink-arg=-Wl,--no-dynamic-linker"
  "STABLE_GIT_COMMIT=$sha"
  "CODEX_BWRAP_SOURCE_DIR=$root/codex-rs/vendor/bubblewrap"
  "RUSTY_V8_ARCHIVE=$v8_dir/librusty_v8_ptrcomp_sandbox_release_${target}.a.gz"
  "RUSTY_V8_SRC_BINDING_PATH=$v8_dir/src_binding_ptrcomp_sandbox_release_${target}.rs"
  AWS_LC_SYS_NO_JITTER_ENTROPY=1 AWS_LC_SYS_NO_JITTER_ENTROPY_x86_64_unknown_linux_musl=1
)

installed_targets=$("${build_env[@]}" "$rustup" target list --installed --toolchain "$toolchain")
if ! grep -Fxq "$target" <<< "$installed_targets"; then
  echo "Install the musl Rust standard library: rustup target add --toolchain $toolchain $target" >&2
  exit 1
fi
v8_version=$("${build_env[@]}" "$python" .github/scripts/rusty_v8_bazel.py resolved-v8-crate-version)
"${build_env[@]}" "$python" .github/scripts/verify-fork-v8.py "$v8_dir/release.json" "$v8_dir" "$target" "$v8_version"

musl_settings="$output/musl.env"
: > "$musl_settings"
"${build_env[@]}" TARGET="$target" GITHUB_ENV="$musl_settings" RUNNER_TEMP="$output/tools" \
  CODEX_MUSL_SKIP_APT=1 CODEX_MUSL_RELEASE_LINK_FLAGS="$musl_link_flags" bash .github/scripts/install-musl-build-tools.sh
pgo_setup_env=()
while IFS= read -r setting; do
  case "$setting" in
    # Zig spells the x86-64-v3 CPU name with underscores.
    CFLAGS=*|CXXFLAGS=*) setting+=" -march=x86_64_v3" ;;
    RUSTFLAGS=*)
      if [[ "$layout" == 1 ]]; then
        # Leave Bubblewrap's non-PGO link untouched. Encode the script path as one argument.
        read -ra flags <<< "${setting#RUSTFLAGS=}"
        flags+=(-Clink-arg=-Xlinker "-Clink-arg=--script=$root/scripts/linux-v3-text-layout.ld")
        printf -v encoded_flags '%s\x1f' "${flags[@]}"
        pgo_setup_env=("CARGO_ENCODED_RUSTFLAGS=${encoded_flags%$'\x1f'}")
      fi
      ;;
  esac
  build_env+=("$setting")
done < "$musl_settings"

cd codex-rs
echo "Building $tag at $sha: $target, x86-64-v3, Fat LTO, 1 codegen unit, PGO (${experiment:-release})"
: > "$output/pgo.env"
"${build_env[@]}" "${pgo_setup_env[@]}" "$python" ../scripts/pgo/setup.py --target "$target" --lto fat --output "$output/pgo" --env-file "$output/pgo.env"
"${build_env[@]}" "$python" ../scripts/local-cargo.py build --locked --release --target "$target" --bin bwrap 2>&1 | tee "$output/bwrap.log"
release_dir="$output/target/$target/release"
digest=$(sha256sum "$release_dir/bwrap")
mapfile -t pgo_env < "$output/pgo.env"
"${build_env[@]}" "${pgo_env[@]}" ASM_BUILD_VARIANT=x86-64-v3-pgo "CODEX_BWRAP_SHA256=${digest%% *}" \
  "$python" ../scripts/local-cargo.py build --locked --release --target "$target" "${cargo_config[@]}" \
  --bin codex --bin codex-app-server --bin codex-code-mode-host --bin codex-exec-server --timings 2>&1 | tee "$output/build.log"

if [[ -n "$experiment" ]]; then
  for executable in codex codex-app-server codex-code-mode-host codex-exec-server bwrap; do
    printf '\n== %s ==\n' "$executable"
    elf=$(LC_ALL=C readelf -hlSWd "$release_dir/$executable") || exit 1
    printf '%s\n' "$elf"
    if [[ "$elf" != *'(Position-Independent Executable file)'* || "$elf" != *GNU_RELRO* ||
          "$elf" == *' INTERP '* || "$elf" == *'(NEEDED)'* ]]; then
      echo "$executable is not a static PIE with GNU RELRO." >&2
      exit 1
    fi
    if [[ "$musl_link_flags" == relr && ( "$elf" != *'(RELR)'* || "$elf" != *'(RELRSZ)'* ) ]]; then
      echo "$executable does not use packed relative relocations." >&2
      exit 1
    fi
    if [[ "$layout" == 1 && ( "$executable" == codex || "$executable" == codex-app-server ) &&
          ( "$elf" != *' .text.hot '* || "$elf" != *' .text.unlikely '* ) ]]; then
      echo "$executable is missing hot/cold text sections." >&2
      exit 1
    fi
  done | tee "$output/elf-audit.log"
fi

mkdir -p "$output/staging"
attempt=$(mktemp -d "$output/staging/attempt.XXXXXX")
cd "$root"
TMPDIR="${RUNNER_TEMP:-$attempt}" "$python" .github/scripts/package-asm-release.py "$release_target" "$release_dir" "$attempt"
TMPDIR="${RUNNER_TEMP:-$attempt}" "$python" .github/scripts/smoke-codex-archive.py "$attempt" "$release_target" | tee "$attempt/smoke.log"
printf 'Source: %s (%s)\n' "$tag" "$sha"
if [[ -n "$experiment" ]]; then
  printf 'Private experiment (%s); not for publication: %s\n' "$experiment" "$attempt"
  sha256sum "$attempt"/*.tar.gz
  exit 0
fi
for archive in "$attempt"/*.tar.gz; do
  name=${archive##*/}
  digest=$(sha256sum "$archive")
  printf '%s\n%s\n' "$sha" "${digest%% *}" > "$archive.provenance"
  mv -- "$archive.provenance" "$output/$name.provenance"
  mv -- "$archive" "$output/$name"
  printf '%s  %s\n' "${digest%% *}" "$output/$name"
done
