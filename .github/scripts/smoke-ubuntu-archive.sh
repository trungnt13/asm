#!/usr/bin/env bash
set -euo pipefail

dist=${1:?absolute archive directory is required}
target=${2:?exact release target is required}
version=${3:?expected Cargo version is required}
[[ "$dist" == /* && -d "$dist" ]] || { echo "Expected an absolute archive directory: $dist" >&2; exit 1; }

case "$target" in
  x86_64-unknown-linux-musl) expected_version="asm (PGO) $version" ;;
  x86_64-unknown-linux-musl-v3) expected_version="asm (x86-64-v3, PGO) $version" ;;
  *) echo "Unsupported Linux target: $target" >&2; exit 1 ;;
esac

# The caller validates all archive members before either container extracts them.
# shellcheck disable=SC2016
smoke='
    target=$1 version=$2 expected_version=$3 image=$4 commit=$5
    check_binary() {
      help_output=$("$1" --help)
      printf "%s\n" "$help_output" | grep -q "^Usage:"
      if [ "$#" -eq 2 ]; then
        reported=$("$1" --version)
        [ "$reported" = "$2" ] || { echo "Wrong version for $1: $reported; expected $2" >&2; exit 1; }
      fi
    }
    extract() {
      directory=$(mktemp -d)
      tar -xzf "/dist/$1-$target.tar.gz" -C "$directory"
    }
    for variant in codex codex-app-server; do
      if [ "$variant" = codex ]; then
        extract asm-package
        check_binary "$directory/bin/codex" "$expected_version"
        voice="$directory/codex-resources/voice/bin/codex-voice-host"
        if [ "$image" = ubuntu:22.04 ]; then
          ldd "$voice"
          [ "$("$voice" --build-commit)" = "$commit" ]
          echo "voice=gnu-helper-started"
        else
          [ ! -e /lib64/ld-linux-x86-64.so.2 ]
          [ -x "$voice" ]
          if "$voice" --build-commit 2>/dev/null; then
            echo "GNU voice unexpectedly ran without the glibc loader" >&2
            exit 1
          fi
          echo "voice=unavailable-without-glibc"
        fi
      else
        extract asm-app-server-package
        check_binary "$directory/bin/codex-app-server" "codex-app-server $version"
      fi
      check_binary "$directory/bin/codex-code-mode-host"
      check_binary "$directory/bin/codex-exec-server" "codex-exec-server $version"
      "$directory/codex-resources/bwrap" --help > "$directory/bwrap-help"
      for option in --argv0 --perms --as-pid-1; do
        grep -q -- "$option" "$directory/bwrap-help"
      done
      "$directory/codex-path/rg" --version
      rm -rf "$directory"
    done
    for archive in asm asm-app-server asm-code-mode-host asm-exec-server; do
      extract "$archive"
      case "$archive" in
        asm) check_binary "$directory/bin/codex" "$expected_version" ;;
        asm-app-server) check_binary "$directory/codex-app-server" "codex-app-server $version" ;;
        asm-code-mode-host) check_binary "$directory/codex-code-mode-host" ;;
        asm-exec-server) check_binary "$directory/codex-exec-server" "codex-exec-server $version" ;;
      esac
      rm -rf "$directory"
    done
    echo "image=$image version=$expected_version bundles=ok individual_binaries=ok resources=ok"
  '
mount="type=bind,source=${dist},target=/dist,readonly"
commit=$(git -C "$(dirname "$0")/../.." rev-parse HEAD)
for image in ubuntu:22.04 alpine:3.22; do
  docker run --rm --platform linux/amd64 --network none --mount "$mount" \
    "$image" sh -eu -c "$smoke" smoke-linux-archives "$target" "$version" "$expected_version" "$image" "$commit"
done
