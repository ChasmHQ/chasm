#!/bin/bash
set -euo pipefail

usage() {
    printf '%s\n' \
        'Usage: bash package.sh [--version VERSION] [--no-archive]' \
        'Assemble the release desktop app and native debugger into one installation package.' \
        'Output: dist/chasm-<version>-<platform>/ and .tar.gz (use --no-archive to skip the archive).'
}
die() { printf 'Error: %s\n' "$*" >&2; exit 1; }

version=
no_archive=false
while (($#)); do
    case "$1" in
        --version) shift; [[ $# -gt 0 && -n $1 ]] || die '--version needs a value.'; version=$1 ;;
        --no-archive) no_archive=true ;;
        -h|--help) usage; exit 0 ;;
        *) die "Unknown option: $1 (see --help)." ;;
    esac
    shift
done

[[ -n ${BASH_SOURCE[0]:-} ]] || die 'Run package.sh from the Chasm checkout.'
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
assets=(examples/mainnet/synthetic-replay.json examples/web-debugger/source-replay.json
    examples/web-debugger/build-info.json examples/web-debugger/WorkshopVault.sol)
skill=(SKILL.md references/quickstart.md references/native-workspace.md)
skill_dir=$root/.agents/skills/chasm-bugbounty
native_dir=$root/native-debugger/target/release
worker_dir=$root/debugger

require_input() {
    [[ -f $1 ]] || die "Missing package input: $1. $2"
}
require_input "$root/target/release/chasm" 'Run cargo build --release --bin chasm --locked from the checkout first.'
require_input "$native_dir/chasm-native" 'Build native-debugger in release mode: cargo build --release -p chasm-revm-debugger --bins --locked.'
require_input "$native_dir/chasm-native-worker" 'Build native-debugger in release mode: cargo build --release -p chasm-revm-debugger --bins --locked.'
for asset in "${assets[@]}"; do
    require_input "$worker_dir/$asset" 'The offline debugger fixtures must be present in debugger/.'
done
for file in "${skill[@]}"; do
    require_input "$skill_dir/$file" 'The AI skill must be present in .agents/skills/chasm-bugbounty.'
done
for file in install.sh uninstall.sh README.md LICENSE native-debugger/LICENSE; do
    require_input "$root/$file" 'The package includes the installer, uninstaller, README and licenses from this checkout.'
done

if [[ -z $version ]]; then
    if command -v git >/dev/null 2>&1; then
        revision=$(git -C "$root" rev-parse --short HEAD 2>/dev/null) || die 'Could not read the checkout revision from git.'
        if [[ -n $(git -C "$root" status --porcelain --untracked-files=no 2>/dev/null) ]]; then
            version=$revision-dirty
        else
            version=$revision
        fi
    else
        version=local
    fi
fi
[[ $version =~ ^[A-Za-z0-9._-]+$ ]] || die 'Version must contain only letters, digits, dot, underscore or hyphen.'

case $(uname -s) in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    *) die "Unsupported platform: $(uname -s)" ;;
esac
case $(uname -m) in
    x86_64|amd64) arch=x64 ;;
    arm64|aarch64) arch=arm64 ;;
    *) arch=$(uname -m) ;;
esac
platform=$os-$arch
package_name=chasm-$version-$platform
dist=$root/dist
[[ ! -L $dist ]] || die "Refusing to package through a linked path: $dist"
package_dir=$dist/$package_name
[[ ! -L $package_dir ]] || die "Refusing to package through a linked path: $package_dir"
rm -rf -- "$package_dir"
mkdir -p "$package_dir/bin" "$package_dir/share/chasm/native-debugger/bin"

cp "$root/target/release/chasm" "$package_dir/bin/chasm"
cp "$native_dir/chasm-native" "$native_dir/chasm-native-worker" "$package_dir/share/chasm/native-debugger/bin/"
chmod 755 "$package_dir/bin/chasm" "$package_dir/share/chasm/native-debugger/bin/chasm-native" "$package_dir/share/chasm/native-debugger/bin/chasm-native-worker"
for asset in "${assets[@]}"; do
    mkdir -p "$package_dir/share/chasm/debugger/$(dirname -- "$asset")"
    cp "$worker_dir/$asset" "$package_dir/share/chasm/debugger/$asset"
done
mkdir -p "$package_dir/share/chasm/skills/chasm-bugbounty/references"
for file in "${skill[@]}"; do
    cp "$skill_dir/$file" "$package_dir/share/chasm/skills/chasm-bugbounty/$file"
done
for file in install.sh uninstall.sh README.md LICENSE; do
    cp "$root/$file" "$package_dir/$file"
done
cp "$root/native-debugger/LICENSE" "$package_dir/share/chasm/native-debugger/LICENSE"
chmod 755 "$package_dir/install.sh" "$package_dir/uninstall.sh"
printf '%s\n' chasm-install-package-v1 "platform=$platform" "revision=$version" > "$package_dir/chasm-package.txt"

hash_cmd=()
if command -v sha256sum >/dev/null 2>&1; then hash_cmd=(sha256sum)
elif command -v shasum >/dev/null 2>&1; then hash_cmd=(shasum -a 256)
fi
if ((${#hash_cmd[@]})); then
    checksum_files=(bin/chasm share/chasm/native-debugger/bin/chasm-native share/chasm/native-debugger/bin/chasm-native-worker)
    for asset in "${assets[@]}"; do checksum_files+=("share/chasm/debugger/$asset"); done
    for file in "${skill[@]}"; do checksum_files+=("share/chasm/skills/chasm-bugbounty/$file"); done
    (cd "$package_dir" && "${hash_cmd[@]}" "${checksum_files[@]}") > "$package_dir/SHA256SUMS.txt"
fi

printf 'Package directory: %s\n' "$package_dir"
if ! $no_archive; then
    archive=$dist/$package_name.tar.gz
    [[ ! -L $archive ]] || die "Refusing to package through a linked path: $archive"
    rm -f -- "$archive" "$archive.sha256"
    # Keep macOS from adding ._ metadata files to the archive.
    COPYFILE_DISABLE=1 tar -C "$dist" -czf "$archive" "$package_name"
    if ((${#hash_cmd[@]})); then
        (cd "$dist" && "${hash_cmd[@]}" "$package_name.tar.gz") > "$archive.sha256"
    fi
    printf 'Package archive:   %s\n' "$archive"
    if [[ -f $archive.sha256 ]]; then printf 'Archive SHA256:    %s\n' "$(cut -d ' ' -f 1 "$archive.sha256")"; fi
fi
