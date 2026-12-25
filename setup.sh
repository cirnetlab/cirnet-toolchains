#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
umask 077

fail() { printf '%s\n' "$*" >&2; exit 1; }
[[ $(id -u) != 0 ]] || fail "Run Toolchains as an ordinary user."
case "$(uname -s):$(uname -m)" in
    Linux:x86_64)
        grep -Fxq 'ID=ubuntu' /etc/os-release && grep -Eq '^VERSION_ID="(24\.04|26\.04)"$' /etc/os-release ||
            fail "Use Ubuntu 24.04 or 26.04 LTS x64."
        platform=linux-x64
        host=x86_64-unknown-linux-gnu
        ;;
    Darwin:arm64)
        platform=macos-arm64
        host=aarch64-apple-darwin
        ;;
    *) fail "Use Ubuntu x64 or native macOS ARM64." ;;
esac

checkout=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
[[ $data == /* ]] || data="$HOME/.local/share"
default_root="$data/cirnetlab/toolchains/linux-x64"
if [[ $platform == macos-arm64 ]]; then
    default_root="$HOME/Library/Application Support/CIRNETLAB/Toolchains/macos-arm64"
fi
root=${CIRNET_TOOLCHAINS_ROOT:-"$default_root"}
options=(workspace-setup --anchor "$checkout")
auto=false preview=false offline=false
prebuilt= expected=
while (($#)); do
    case $1 in
        --auto) auto=true; shift ;;
        --preview) preview=true; options+=("$1"); shift ;;
        --offline) offline=true; options+=("$1"); shift ;;
        --workspace-root|--testing-root|--development-root|--managed-root|--existing-root|--repository|--preview-id|--root|--prebuilt|--sha256)
            (($# >= 2)) || fail "Missing value for $1"
            case $1 in
                --root) root=$2 ;;
                --prebuilt) prebuilt=$2 ;;
                --sha256) expected=$2 ;;
                *) options+=("$1" "$2") ;;
            esac
            shift 2 ;;
        *) fail "Unknown setup option: $1" ;;
    esac
done
$auto || fail "Usage: bash ./setup.sh --auto [--preview|--preview-id HASH] [--offline]"
[[ $root == /* ]] || fail "Use an absolute Toolchains state path."
[[ ! -L $root ]] || fail "The Toolchains state directory must not redirect."
export CIRNET_TOOLCHAINS_ROOT="$root"

hash_stream() {
    if [[ $platform == macos-arm64 ]]; then /usr/bin/shasum -a 256; else sha256sum; fi
}
hash_file() { hash_stream < "$1" | cut -d' ' -f1; }
if [[ $platform == macos-arm64 ]]; then
    owner() { /usr/bin/stat -f %u "$1"; }
    # Perl takes BSD flock on the same open file description inherited from the shell.
    lock_bootstrap() { /usr/bin/perl -e 'flock(STDIN, 2) or die "Could not acquire bootstrap lock: $!"' <&9; }
    activate_file() { /usr/bin/perl -e 'rename($ARGV[0], $ARGV[1]) or die "Could not activate client file: $!"' -- "$1" "$2"; }
else
    owner() { stat -c %u -- "$1"; }
    lock_bootstrap() { flock -x 9; }
    activate_file() { mv -fT -- "$1" "$2"; }
fi
selection="$root/client.json"
client=
if [[ -f $selection ]]; then
    digest=$(sed -nE 's/^[[:space:]]*"sha256"[[:space:]]*:[[:space:]]*"([a-f0-9]{64})".*/\1/p' "$selection")
    if [[ $digest =~ ^[a-f0-9]{64}$ ]]; then
        candidate="$root/clients/$digest/cirnet-toolchains"
        if [[ -x $candidate && $(hash_file "$candidate") == "$digest" ]]; then client=$candidate; fi
    fi
fi
if $preview; then
    [[ -z $prebuilt && -z $expected && -n $client ]] || fail "Initialize a verified Toolchains client before preview."
    exec "$client" "${options[@]}"
fi

mkdir -p -- "$root/bootstrap"
[[ $(owner "$root") == "$(id -u)" ]] || fail "The Toolchains state directory must belong to the current user."
[[ ! -L "$root/bootstrap.lock" ]] || fail "The bootstrap lock must not redirect."
exec 9>"$root/bootstrap.lock"
lock_bootstrap
stage=$(mktemp -d "$root/bootstrap/stage.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT

source_digest() (
    cd "$checkout"
    if [[ $platform == macos-arm64 ]]; then
        # Match build.rs byte for byte. BSD wc pads counts and BSD sed can
        # change a missing final newline. Read each source file only once.
        { printf '%s\0' Cargo.toml Cargo.lock build.rs rust-toolchain.toml; find src registry -type f -print0; } |
            /usr/bin/perl -0e '
                use strict;
                use warnings;
                for my $name (sort <STDIN>) {
                    chomp $name;
                    open my $file, "<:raw", $name or die "Cannot read $name: $!";
                    local $/;
                    my $bytes = <$file>;
                    close $file or die "Cannot close $name: $!";
                    $bytes =~ s/\r\n/\n/g;
                    print $name, "\n", length($bytes), "\n", $bytes;
                }
            ' | hash_stream | cut -d' ' -f1
        return
    fi
    { printf '%s\n' Cargo.toml Cargo.lock build.rs rust-toolchain.toml; find src registry -type f -print; } |
        sort | while IFS= read -r file; do
            size=$(sed 's/\r$//' "$file" | wc -c)
            printf '%s\n%s\n' "$file" "$size"
            sed 's/\r$//' "$file"
        done | hash_stream | cut -d' ' -f1
)
source_hash=$(source_digest)
compatible() {
    local identity
    identity=$("$1" --identity) || return
    [[ $identity == *'"protocol":1'* && $identity == *"\"platform\":\"$platform\""* &&
       $identity == *"\"source_sha256\":\"$source_hash\""* &&
       $identity == *'"workspace_preview"'* && $identity == *'"tiered_storage"'* &&
       $identity == *'"generation_repair"'* && $identity == *'"automatic_workspace"'* ]]
}

if [[ -n $prebuilt || -n $expected ]]; then
    [[ -n $prebuilt && $expected =~ ^[a-f0-9]{64}$ ]] || fail "Supply --prebuilt with its reviewed --sha256."
    if [[ $prebuilt == https://* ]]; then
        ! $offline || fail "Offline bootstrap needs a local prebuilt executable."
        /usr/bin/curl -qfsSL --proto '=https' --proto-redir '=https' --max-filesize 104857600 --max-time 300 -o "$stage/client" -- "$prebuilt"
    else
        cp -- "$prebuilt" "$stage/client"
    fi
    [[ $(hash_file "$stage/client") == "$expected" ]] || fail "Prebuilt client SHA-256 mismatch."
    chmod 700 "$stage/client"
    client="$stage/client"
    kind=prebuilt
elif [[ -z $client ]] || ! compatible "$client"; then
    if [[ $platform == macos-arm64 ]]; then
        /usr/bin/xcode-select -p >/dev/null 2>&1 && /usr/bin/xcrun --find clang >/dev/null 2>&1 ||
            fail "Install Xcode Command Line Tools or supply a verified prebuilt client."
    else
        [[ -x /usr/bin/cc ]] || fail "Ask the owner to provision build-essential, or supply a verified prebuilt client."
    fi
    pin="$checkout/registry/bootstrap-$platform.json"
    version=$(sed -nE 's/.*"rust_version": "([0-9.]+)".*/\1/p' "$pin")
    url=$(sed -nE 's/.*"url": "(https:[^"]+)".*/\1/p' "$pin")
    sha=$(sed -nE 's/.*"sha256": "([a-f0-9]{64})".*/\1/p' "$pin")
    [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && $url == https://static.rust-lang.org/* && $sha =~ ^[a-f0-9]{64}$ ]] ||
        fail "Invalid bootstrap registry for this platform."
    cargo="$root/bootstrap/rustup/toolchains/$version-$host/bin/cargo"
    if [[ ! -x $cargo ]]; then
        cargo=$(command -v cargo || true)
        if [[ $cargo != /* || $("$cargo" --version 2>/dev/null || true) != "cargo $version "* ]]; then
            ! $offline || fail "Offline bootstrap requires the pinned Cargo or a verified prebuilt client."
            /usr/bin/curl -qfsSL --proto '=https' --proto-redir '=https' --max-filesize 52428800 --max-time 300 -o "$stage/rustup-init" -- "$url"
            [[ $(hash_file "$stage/rustup-init") == "$sha" ]] || fail "Rustup SHA-256 mismatch."
            chmod 700 "$stage/rustup-init"
            RUSTUP_HOME="$root/bootstrap/rustup" CARGO_HOME="$root/bootstrap/cargo" \
                "$stage/rustup-init" -y --no-modify-path --profile minimal --default-host "$host" --default-toolchain "$version"
            cargo="$root/bootstrap/rustup/toolchains/$version-$host/bin/cargo"
        fi
    fi
    flags=(build --locked --release)
    if $offline; then flags+=(--offline); fi
    (cd "$checkout"; export RUSTUP_AUTO_INSTALL=0 CARGO_TARGET_DIR="$root/bootstrap/target"
     export PATH="$(dirname -- "$cargo"):$PATH"; "$cargo" "${flags[@]}")
    client="$root/bootstrap/target/release/cirnet-toolchains"
    kind=source
fi
compatible "$client" || fail "Client source identity or protocol does not match this checkout (expected $platform, protocol 1, source $source_hash)."
if [[ -n ${kind:-} ]]; then
    digest=$(hash_file "$client")
    install_path="$root/clients/$digest"
    mkdir -p -- "$install_path"
    install -m 700 -- "$client" "$stage/verified-client"
    [[ $(hash_file "$stage/verified-client") == "$digest" ]] || fail "Client bytes changed during installation."
    activate_file "$stage/verified-client" "$install_path/cirnet-toolchains"
    client="$install_path/cirnet-toolchains"
    "$client" --bootstrap-ready 9>&- || fail "Replacement service is not ready. Previous client selection retained."
    printf '{\n "schema": 1,\n "kind": "%s",\n "sha256": "%s",\n "source_sha256": "%s"\n}\n' \
        "$kind" "$digest" "$source_hash" > "$stage/selection"
    activate_file "$stage/selection" "$selection"
fi
if [[ $platform == linux-x64 ]]; then flock -u 9; fi
exec 9>&-
"$client" "${options[@]}" --configure
