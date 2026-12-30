#!/bin/sh
# Builds what a release holds, into `candidate`: the program for Linux as a wheel, and a file that locks it and its
# installer by hash. Then it installs them the way a server does. Needs the `release-build` group of pyproject.toml.
set -eu
nousergon-release-channel ensure-version-anchor
version=$(python -m setuptools_scm)
# The wheel is built from a copy of the commit, so this checkout and its uncommitted edits are never touched.
src=$(mktemp -d)
trap 'rm -rf "$src"' EXIT
git archive HEAD | tar -x -C "$src"
# Cargo writes 0.0.1.post2 as 0.0.1-post2.
sed -i "s/^version = \"0.0.0\"/version = \"$(echo "$version" | sed 's/\.post/-post/')\"/" "$src/Cargo.toml"
cargo update --quiet --workspace --manifest-path "$src/Cargo.toml"
maturin build --release --zig --compatibility manylinux_2_28 --target x86_64-unknown-linux-gnu \
    --manifest-path "$src/Cargo.toml" --out candidate
# The model program is inside the wheel's own. Its libraries are locked in the versions that it was tested with.
here=$PWD
(
    cd "$src"
    uv export --quiet --locked --project model --no-dev --no-hashes --no-emit-project -o tested
    uv pip compile --quiet --group release model/pyproject.toml --constraints tested --universal \
        --python-version 3.12 --generate-hashes --no-header -o "$here/candidate/host-deps.txt"
)
made=$(nousergon-release-channel record candidate "$(git rev-parse HEAD)")

url=$(echo "$made" | jq -r .wheel_url)
wheel=$here/candidate/$(echo "$made" | jq -r .wheel)
host=$(mktemp -d)
sed "s|$url|file://$wheel|" candidate/ne-crucible-host.lock > "$host/lock"
uv venv --quiet --python 3.12 "$host/venv"
uv pip install --quiet --python "$host/venv" --no-deps --require-hashes -r "$host/lock"
"$host/venv/bin/ne-crucible" --version
# Without a table the model program ends with 3, but only once all its libraries are loaded. It runs as `score` starts it.
said=$(env -i "$host/venv/bin/python" -I "$src/model/model.py" < /dev/null 2>&1) && exit 1
echo "$said" | grep -q table
