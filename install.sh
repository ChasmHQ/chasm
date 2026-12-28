#!/bin/bash
set -euo pipefail

usage() {
    printf '%s\n' \
        'Usage: bash install.sh [--with-debugger | --native-only] [--with-native-debugger] [--with-legacy-python-debugger] [--prefix PATH] [--dry-run]' \
        '  No mode: download the latest release package, check its SHA-256 and install it; from an extracted package, install that package.' \
        '  --with-debugger: install the desktop and locally built Rust debugger, without Python.' \
        '  --native-only: install only the desktop from this checkout.' \
        '  --with-native-debugger: also install the locally built Rust debugger with --native-only.' \
        '  --with-legacy-python-debugger: additionally install the Python worker (requires uv and Python 3.12).' \
        '  Installs go to ~/.local by default; --prefix chooses another user-writable folder.' \
        '  --dry-run: print inputs and destinations without installing or downloading anything.'
}
die() { printf 'Error: %s\n' "$*" >&2; exit 1; }

mode=release
prefix=
dry_run=false
mode_explicit=false
with_native_debugger=false
with_legacy_python_debugger=false
while (($#)); do
    case "$1" in
        --with-debugger|--native-only)
            [[ $mode == release ]] || die 'Choose one installation mode.'
            mode=${1#--}
            mode_explicit=true ;;
        --prefix) shift; [[ $# -gt 0 && -n $1 ]] || die '--prefix needs a path.'; prefix=$1 ;;
        --with-native-debugger) with_native_debugger=true ;;
        --with-legacy-python-debugger) with_legacy_python_debugger=true ;;
        --dry-run) dry_run=true ;;
        -h|--help) usage; exit 0 ;;
        *) die "Unknown option: $1 (see --help)." ;;
    esac
    shift
done

root=
if [[ -n ${BASH_SOURCE[0]:-} ]]; then
    root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
fi
is_package=false
if [[ -n $root && -f $root/chasm-package.txt ]] && [[ $(head -n 1 "$root/chasm-package.txt") == chasm-install-package-v1 ]]; then
    is_package=true
fi
if $is_package && [[ $mode_explicit == false ]]; then
    mode=with-debugger
fi

if $with_native_debugger && [[ $mode == release ]]; then
    die '--with-native-debugger requires a checkout install (--with-debugger or --native-only).'
fi
if $with_legacy_python_debugger && [[ $mode != with-debugger ]]; then
    die '--with-legacy-python-debugger requires --with-debugger.'
fi
install_native=$with_native_debugger
if [[ $mode == with-debugger ]]; then install_native=true; fi
if $is_package; then
    if $with_legacy_python_debugger; then
        die 'The installation package does not include the optional legacy Python worker. Use the checkout installer for that mode.'
    fi
    prefix=${prefix:-"$HOME/.local"}
    source_binary=$root/bin/chasm
    source_worker=$root/share/chasm/debugger
    source_native=$root/share/chasm/native-debugger/bin
    source_skill=$root/share/chasm/skills/chasm-bugbounty
elif [[ $mode == release ]]; then
    case $(uname -s)-$(uname -m) in
        Darwin-arm64) platform=macos-arm64 ;;
        Linux-x86_64) platform=linux-x64 ;;
        *) die "No release package for $(uname -s) $(uname -m). Build from source: https://github.com/ChasmHQ/chasm#build-from-source" ;;
    esac
    archive=chasm-$platform.tar.gz
    base=${CHASM_RELEASE_URL:-https://github.com/ChasmHQ/chasm/releases/latest/download}
    printf 'Release package: %s/%s\n' "$base" "$archive"
    if $dry_run; then
        printf 'Dry run: a real install would check its SHA-256 and install to %s\n' "${prefix:-$HOME/.local}"
        exit 0
    fi
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    curl --fail --location --silent --show-error "$base/$archive.sha256" -o "$tmp/$archive.sha256" &&
        curl --fail --location --progress-bar "$base/$archive" -o "$tmp/$archive" ||
        die 'Could not download the release package. If no release is published yet, build from source: https://github.com/ChasmHQ/chasm#build-from-source'
    if command -v sha256sum >/dev/null 2>&1; then actual=$(sha256sum "$tmp/$archive"); else actual=$(shasum -a 256 "$tmp/$archive"); fi
    expected=$(<"$tmp/$archive.sha256")
    [[ ${expected%% *} =~ ^[0-9a-f]{64}$ && ${actual%% *} == "${expected%% *}" ]] || die 'The downloaded package does not match its SHA-256. Nothing was installed.'
    mkdir "$tmp/package"
    tar -xzf "$tmp/$archive" -C "$tmp/package" --strip-components=1
    [[ -f $tmp/package/chasm-package.txt && -f $tmp/package/install.sh ]] || die 'The downloaded archive is not a Chasm installation package.'
    # Piped into bash, standard input is this script; the package installer asks on the terminal.
    if [[ ! -t 0 ]] && (: < /dev/tty) 2>/dev/null; then exec 0</dev/tty; fi
    bash "$tmp/package/install.sh" ${prefix:+--prefix "$prefix"}
    exit
else
    [[ -n ${BASH_SOURCE[0]:-} ]] || die 'Run the checkout installer from its file, not standard input.'
    root=${root:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)}
    prefix=${prefix:-"$HOME/.local"}
    source_binary=$root/target/release/chasm
    source_worker=$root/debugger
    source_native=$root/native-debugger/target/release
    source_skill=$root/.agents/skills/chasm-bugbounty
fi
[[ $prefix == /* ]] || die '--prefix must be an absolute path.'
bin_dir=${prefix%/}/bin
dest=$bin_dir/chasm
worker=${prefix%/}/share/chasm/debugger
native_worker=${prefix%/}/share/chasm/native-debugger
skills=${prefix%/}/share/chasm/skills
assets=(examples/mainnet/synthetic-replay.json examples/web-debugger/{source-replay.json,build-info.json,WorkshopVault.sol})
skill=(SKILL.md references/quickstart.md references/native-workspace.md)
if $is_package; then printf 'Installation package: %s\n' "$root"; fi
printf 'Binary: %s -> %s\n' "$source_binary" "$dest"
if $with_legacy_python_debugger; then
    printf 'Legacy Python worker: %s -> %s (private venv; dependencies may be downloaded)\n' "$source_worker" "$worker"
fi
if $install_native; then
    printf 'Native debugger: %s -> %s/bin (local binaries, no download)\n' "$source_native" "$native_worker"
    printf 'Offline debugger assets: %s -> %s\n' "$source_worker" "$worker"
    printf 'AI skill: %s -> %s/chasm-bugbounty\n' "$source_skill" "$skills"
else
    printf 'No debugger will be installed or updated.\n'
fi

check_prerequisites() {
    local missing='' foundry_missing='' legacy_missing='' tool
    printf 'Checking prerequisites...\n'
    if $with_legacy_python_debugger; then
        for tool in uv cargo; do
            if command -v "$tool" >/dev/null 2>&1; then
                printf '  [ok] %s is available in PATH.\n' "$tool"
            else
                printf '  [warn] %s is missing from PATH.\n' "$tool"
                legacy_missing="${legacy_missing:+$legacy_missing, }$tool"
            fi
        done
        if [[ -n $legacy_missing ]]; then
            if $dry_run; then
                printf '  Dry run: a real legacy install would stop because uv and cargo are required.\n'
            else
                die 'Install uv and Rust 1.91+ before setting up the worker.'
            fi
        fi
        printf '  [info] Legacy Python worker: Python 3.12 is required only for this optional mode.\n'
    else
        printf '  [ok] Python: not required for the native install (desktop and Rust debugger need no Python runtime).\n'
    fi
    for tool in forge anvil cast; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            foundry_missing="${foundry_missing:+$foundry_missing, }$tool"
        fi
    done
    if [[ -n $foundry_missing ]]; then
        printf '  [warn] Foundry: missing %s in PATH. Chasm requires Foundry: https://getfoundry.sh\n' "$foundry_missing"
        missing="Foundry ($foundry_missing)"
    else
        printf '  [ok] Foundry: forge, anvil and cast are available in PATH.\n'
    fi
    if command -v git >/dev/null 2>&1; then
        printf '  [ok] Git is available in PATH (needed to install Solidity libraries).\n'
    else
        printf '  [warn] Git is missing from PATH. Git is required to install Solidity libraries.\n'
        missing="${missing:+$missing, }Git"
    fi
    if [[ -n $missing ]]; then
        if $dry_run; then
            printf 'Dry run: a real install would ask to continue without: %s\n' "$missing"
        else
            read -r -p "Missing prerequisites: $missing. Continue installation anyway? (y/N) " answer || true
            [[ ${answer:-} == [yY] ]] || die 'Installation cancelled. Install what is missing, or answer y to continue without it.'
        fi
    fi
}

check_prerequisites
$dry_run && exit 0

# Do not create or replace an installation through a linked parent directory.
refuse_linked_ancestors() {
    local path=$1
    while [[ $path != / && $path != . ]]; do
        [[ ! -L $path ]] || die "Refusing to install through a symbolic link: $path"
        path=$(dirname -- "$path")
    done
}
refuse_linked_ancestors "$dest"
if $install_native; then
    refuse_linked_ancestors "$worker"
    refuse_linked_ancestors "$native_worker"
    refuse_linked_ancestors "$skills"
fi

if $install_native; then
    for folder in "$native_worker" "$worker" "$skills"; do
        [[ ! -e $folder && ! -L $folder ]] || die "Refusing to replace $folder. To update Chasm, run uninstall.sh first; it keeps workspaces and wallets."
    done
    for name in chasm-native chasm-native-worker; do
        [[ -x $source_native/$name ]] || die "Missing native debugger binary: $name"
    done
    for asset in "${assets[@]}"; do
        [[ -f $source_worker/$asset ]] || die "Missing debugger asset: $asset"
    done
    for file in "${skill[@]}"; do
        [[ -f $source_skill/$file ]] || die "Missing AI skill file: $file"
    done
fi
if [[ ! -x $source_binary ]]; then
    die 'No matching release executable. Run cargo build --release --locked in this checkout first.'
fi
if $with_legacy_python_debugger; then
    for file in uv.lock Cargo.lock pyproject.toml rust/python/Cargo.toml "${assets[@]}"; do
        [[ -f $source_worker/$file ]] || die "Missing checkout file: debugger/$file"
    done
fi

mkdir -p "$bin_dir"
[[ ! -L $dest && ! -d $dest ]] || die "Refusing to overwrite non-regular destination: $dest"
[[ -w $bin_dir ]] || die "Choose a user-writable --prefix (cannot write $bin_dir)."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp "$source_binary" "$tmp/chasm"
chmod 755 "$tmp/chasm"

if $install_native; then
    mkdir -p "$(dirname "$worker")"
    mkdir "$worker"
    printf 'chasm-desktop-worker-v1\n' > "$worker/.chasm-installed"
    printf 'If setup fails, inspect the staged worker directories before retrying.\n'
    for asset in "${assets[@]}"; do
        mkdir -p "$worker/$(dirname "$asset")"
        cp "$source_worker/$asset" "$worker/$asset"
    done
fi
if $with_legacy_python_debugger; then
    # A venv's entry points contain absolute paths. Build it at its final location.
    python=$worker/.venv/bin/python
    UV_PROJECT_ENVIRONMENT="$worker/.venv" uv sync --project "$source_worker" --python 3.12 --locked --no-dev --no-install-project
    # Match the build backend in debugger/uv.lock; keep its CLI outside the runtime venv.
    (cd "$source_worker" && uv tool run --from maturin==1.15.0 maturin build --release --locked --interpreter "$python" --out "$tmp")
    wheels=("$tmp"/*.whl)
    [[ ${#wheels[@]} == 1 && -f ${wheels[0]} ]] || die 'Expected one worker wheel from maturin.'
    uv pip install --no-index --no-deps --python "$python" "${wheels[0]}"
    "$python" -I -c 'from chasm_debugger import _revm, web_service'
fi
if $install_native; then
    mkdir "$native_worker"
    printf 'chasm-native-debugger-v1\n' > "$native_worker/.chasm-installed"
    mkdir "$native_worker/bin"
    cp "$source_native/chasm-native" "$source_native/chasm-native-worker" "$native_worker/bin/"
    mkdir "$skills"
    printf 'chasm-skills-v1\n' > "$skills/.chasm-installed"
    mkdir -p "$skills/chasm-bugbounty/references"
    for file in "${skill[@]}"; do cp "$source_skill/$file" "$skills/chasm-bugbounty/$file"; done
fi
mv -f "$tmp/chasm" "$dest"
if $install_native; then
    printf "For AI clients: copy %s/chasm-bugbounty into the client's skills folder, for example ~/.claude/skills.\n" "$skills"
fi
printf 'Installed %s. Run: "%s" .\n' "$dest" "$dest"
case ":$PATH:" in *":$bin_dir:"*) ;; *) printf 'To run by name, add %s to PATH.\n' "$bin_dir" ;; esac
