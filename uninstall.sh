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
skills=${prefix%/}/share/chasm/skills
$worker_only || printf 'Binary: %s\n' "$bin"
printf 'Managed worker: %s\n' "$worker"
printf 'Managed native debugger: %s\n' "$native_worker"
$worker_only || printf 'Managed AI skill: %s\n' "$skills"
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
if ! $worker_only; then
    refuse_linked_ancestors "$bin"
    refuse_linked_ancestors "$skills"
fi

# Removes a folder only when the installer's own marker is in it.
remove_managed() {
    local folder=$1 marker=$1/.chasm-installed
    [[ -e $folder || -L $folder ]] || return 0
    if [[ ! -L $folder && -d $folder && ! -L $marker && -f $marker && $(<"$marker") == "$2" ]]; then
        rm -rf "$folder"
        printf 'Removed the %s.\n' "$3"
    else
        printf 'Left unrecognized directory or link untouched: %s\n' "$folder" >&2
        if $worker_only; then exit 1; fi
    fi
}
remove_managed "$worker" chasm-desktop-worker-v1 worker
remove_managed "$native_worker" chasm-native-debugger-v1 'native debugger'
$worker_only || remove_managed "$skills" chasm-skills-v1 'AI skill'
if ! $worker_only; then
    [[ -f $bin && ! -L $bin ]] || die "No regular Chasm binary at $bin. For a checkout install, pass its --prefix."
    if [[ -w $(dirname "$bin") ]]; then rm -f "$bin"; else sudo rm -f "$bin"; fi
    printf 'Removed %s.\n' "$bin"
fi
printf 'Workspace data and wallets were not touched.\n'
