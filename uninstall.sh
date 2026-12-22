#!/bin/bash
set -euo pipefail

die() { printf 'Error: %s\n' "$*" >&2; exit 1; }
prefix=
worker_only=false
dry_run=false
while (($#)); do
    case "$1" in
        --prefix) shift; [[ $# -gt 0 && -n $1 ]] || die '--prefix needs a path.'; prefix=$1 ;;
        --worker-only) worker_only=true ;;
        --dry-run) dry_run=true ;;
        -h|--help)
            printf '%s\n' 'Usage: bash uninstall.sh [--prefix PATH] [--worker-only] [--dry-run]' \
                'Default: the prefix that has Chasm, ~/.local (package or checkout install) or /usr/local (published binary).' \
                'Only installer-managed worker directories are removed. User data is kept.'
            exit 0 ;;
        *) die "Unknown option: $1 (see --help)." ;;
    esac
    shift
done
if [[ -z $prefix ]]; then
    prefix=/usr/local
    if [[ -e $HOME/.local/bin/chasm ]]; then
        [[ ! -e /usr/local/bin/chasm ]] || die 'Chasm is installed in both ~/.local and /usr/local. Choose one with --prefix.'
        prefix=$HOME/.local
    fi
fi
[[ $prefix == /* ]] || die '--prefix must be an absolute path.'
bin=${prefix%/}/bin/chasm
worker=${prefix%/}/share/chasm/debugger
native_worker=${prefix%/}/share/chasm/native-debugger
$worker_only || printf 'Binary: %s\n' "$bin"
printf 'Managed worker: %s\n' "$worker"
printf 'Managed native debugger: %s\n' "$native_worker"
$dry_run && exit 0

# Checking only the leaf is insufficient: a linked parent can redirect removal.
refuse_linked_ancestors() {
    local path=$1
    while [[ $path != / && $path != . ]]; do
        [[ ! -L $path ]] || die "Refusing to uninstall through a symbolic link: $path"
        path=$(dirname -- "$path")
    done
}
refuse_linked_ancestors "$worker"
refuse_linked_ancestors "$native_worker"
if ! $worker_only; then refuse_linked_ancestors "$bin"; fi

if [[ -e $worker || -L $worker ]]; then
    marker=$worker/.chasm-installed
    if [[ ! -L $worker && -d $worker && ! -L $marker && -f $marker && $(<"$marker") == chasm-desktop-worker-v1 ]]; then
        rm -rf "$worker"
        printf 'Removed the worker.\n'
    else
        printf 'Left unrecognized directory or link untouched: %s\n' "$worker" >&2
        if $worker_only; then exit 1; fi
    fi
else
    printf 'No worker installed at this prefix.\n'
fi
if [[ -e $native_worker || -L $native_worker ]]; then
    marker=$native_worker/.chasm-installed
    if [[ ! -L $native_worker && -d $native_worker && ! -L $marker && -f $marker && $(<"$marker") == chasm-native-debugger-v1 ]]; then
        rm -rf "$native_worker"
        printf 'Removed the native debugger.\n'
    else
        printf 'Left unrecognized directory or link untouched: %s\n' "$native_worker" >&2
        if $worker_only; then exit 1; fi
    fi
fi
if ! $worker_only; then
    [[ -f $bin && ! -L $bin ]] || die "No regular Chasm binary at $bin. For a checkout install, pass its --prefix."
    if [[ -w $(dirname "$bin") ]]; then rm -f "$bin"; else sudo rm -f "$bin"; fi
    printf 'Removed %s.\n' "$bin"
fi
printf 'Workspace data and wallets were not touched.\n'
