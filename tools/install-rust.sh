#!/bin/sh
# Run from the crate root, once at a time per home.
set -eu
: "${HOME:?HOME is required}"
if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
    echo 'Rust preparation needs Linux x86_64' >&2
    exit 1
fi
for file in Cargo.toml Cargo.lock rust-toolchain.toml; do
    if [ ! -f "$file" ] || [ ! -r "$file" ] || [ ! -s "$file" ]; then
        echo "Missing or unreadable $file" >&2
        exit 1
    fi
done

# Tool diagnostics can include credentials or the contents of a rejected file.
run() {
    "$@" >/dev/null 2>&1 || {
        echo "Rust preparation failed at ${1##*/}" >&2
        exit 1
    }
}

target=x86_64-unknown-linux-gnu
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export PATH="$CARGO_HOME/bin:$PATH"
unset RUSTUP_TOOLCHAIN
tmp=$(mktemp -d "$HOME/.install-rust.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
    run curl -fsSL "https://static.rust-lang.org/rustup/archive/1.29.4/$target/rustup-init" -o "$tmp/rustup-init"
    (cd "$tmp" && echo "dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13  rustup-init" | run sha256sum -c -)
    chmod +x "$tmp/rustup-init"
    run "$tmp/rustup-init" -q -y --no-modify-path --default-toolchain none
fi
run "$CARGO_HOME/bin/rustup" toolchain install --no-self-update --no-update

run python3.12 -I -m venv "$HOME/zig"
run "$HOME/zig/bin/python" -I -m pip install --disable-pip-version-check --require-hashes -r /dev/stdin <<'EOF'
ziglang==0.17.1 --hash=sha256:ea6cc5d87b033cf0aedfbc8f9549a908cae6c50ac31f1698188fa48a74524b54
EOF

cat > "$tmp/cc" <<'EOF'
#!/bin/sh
# Rotate the arguments once, keeping the ones Zig understands.
for arg do
    shift
    case "$arg" in
        --target=*) ;;
        *) set -- "$@" "$arg" ;;
    esac
done
exec "$HOME/zig/bin/python" -I -m ziglang cc "$@"
EOF
chmod +x "$tmp/cc"
mv -fT "$tmp/cc" "$HOME/cc"

run "$CARGO_HOME/bin/cargo" fetch --locked --target "$target"
