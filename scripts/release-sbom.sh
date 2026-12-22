#!/bin/sh
set -eu
case "$(uname -sm)" in
"Darwin arm64")
    target=darwin_arm64
    digest=24818be31c9473ad791e80802412e0942da8a2747facb53432b0c3053a699053 ;;
"Linux x86_64")
    target=linux_amd64
    digest=8bf6b1b9f1cd0b9eaca595f8f4b45f5d2815850a5b0f78d31fac0023772d24e8 ;;
"Linux aarch64")
    target=linux_arm64
    digest=3d9c44f7ce58599d3bd81461dfec1db79d0df5590485376831b079896448b1e2 ;;
*) exit 2 ;;
esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl --fail --silent --show-error --location --retry 3 --proto '=https' \
    "https://github.com/anchore/syft/releases/download/v1.58.0/syft_1.58.0_$target.tar.gz" -o "$work/tool.tar.gz"
printf '%s  %s\n' "$digest" "$work/tool.tar.gz" | shasum -a 256 -c -
tar -xzf "$work/tool.tar.gz" -C "$work" syft
SYFT_CHECK_FOR_APP_UPDATE=false "$work/syft" scan file:Cargo.lock -o spdx-json > "$1"
jq -e '.spdxVersion == "SPDX-2.3" and any(.packages[]; .name == "serde")' "$1"
export LC_ALL=C
awk -F '"' '/^name = / { package=$2 } /^version = "/ {print package "\t" $2}' Cargo.lock | sort > "$work/expected"
jq -r '.packages[] | select(.name != "Cargo.lock") | [.name, .versionInfo] | @tsv' "$1" | sort > "$work/actual"
diff -u "$work/expected" "$work/actual"
