#!/bin/sh
set -eu

releases="$1"
version="$2"
sha256="$3"
binary="$4"

fail() {
	echo "::error title=revgate::$1"
	exit 1
}

if [ -n "$binary" ]; then
	if [ -n "$sha256" ]; then
		fail "the sha256 input checks a downloaded release and cannot check the binary input"
	fi
	case "$binary" in
	*"$(printf '\r')"* | *'
'*) fail "the binary input holds a line break" ;;
	/*) ;;
	*) binary="$PWD/$binary" ;;
	esac
	if [ ! -f "$binary" ] || [ ! -x "$binary" ]; then
		fail "the binary input is not an executable file"
	fi
	echo "binary=$binary" >>"$GITHUB_OUTPUT"
	exit 0
fi

case "$version" in
'' | *[!0-9.]*) fail "the version input must be three numbers, such as 0.6.0" ;;
esac
if ! printf '%s\n' "$version" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+'; then
	fail "the version input must be three numbers, such as 0.6.0"
fi
case "$sha256" in
*[!0-9a-f]*) fail "the sha256 input must be 64 lowercase hexadecimal digits" ;;
esac
if [ -n "$sha256" ] && [ "${#sha256}" -ne 64 ]; then
	fail "the sha256 input must be 64 lowercase hexadecimal digits"
fi

platform="$(uname -s) $(uname -m)"
case "$platform" in
"Linux x86_64") target=x86_64-unknown-linux-gnu ;;
"Linux aarch64") target=aarch64-unknown-linux-gnu ;;
"Darwin arm64") target=aarch64-apple-darwin ;;
*) fail "revgate has no release archive for $platform. The action runs on Linux x86_64, Linux arm64, and macOS arm64." ;;
esac

case "$version $target" in
"0.5.0 x86_64-unknown-linux-gnu") pinned=3bf92d256f4149172139275bef92127c79dc434ce1680f8008a5b692b94fb478 ;;
"0.5.0 aarch64-unknown-linux-gnu") pinned=ca27a460c110027207f241c552874022434818e32215bc5dd9507c56cf44e838 ;;
"0.5.0 aarch64-apple-darwin") pinned=f8d3e703cfc215e0197da2ba839f8e12410cd826283df67df29fc960d671b684 ;;
"0.11.2 aarch64-apple-darwin") pinned=dd0adc27a155b3c68434e71c945effa2cde46d6ed34acceefbce301ba06006dc ;;
"0.11.2 aarch64-unknown-linux-gnu") pinned=f009d0564b93d9909094cb0b4c027a431908368e9ad0fa8275295465d56fa772 ;;
"0.11.2 x86_64-unknown-linux-gnu") pinned=f0255172a89304ccc590e9e3ba15544978c658cccf9085bcabaa2608dafe7cb1 ;;
"0.11.1 aarch64-apple-darwin") pinned=0ca03237db682cd11e65ac8034032e28c65959003c1200afccd86d1ad11d72f5 ;;
"0.11.1 aarch64-unknown-linux-gnu") pinned=a1ee45b6a838abd410621095542e432c3178049dba4b0282f0e33b0a5666cb44 ;;
"0.11.1 x86_64-unknown-linux-gnu") pinned=06b62b20710dfd1ed4832c3ef5a01648226f219bde30be228253d197957fdfb6 ;;
"0.11.0 aarch64-apple-darwin") pinned=07542af391be3ab5af2ccf923f81234d1753257a8eb8c3c9a277ea19575d9cd2 ;;
"0.11.0 aarch64-unknown-linux-gnu") pinned=ef77b06481980a074da40440da79423dc9a52071d6c23381293788c758aef29c ;;
"0.11.0 x86_64-unknown-linux-gnu") pinned=b7a0358df81f48f5d2ae2c7d64b17f74c46fe1965e116e19799e98957fa76d08 ;;
"0.9.0 aarch64-apple-darwin") pinned=f158663adb9384c2a0d90fe14500f9a6f273ed54ca0d3359950187d32b964105 ;;
"0.9.0 aarch64-unknown-linux-gnu") pinned=27c205f28e03ffdc631d80238c4f9833b0145f182e52f7bf287dc72b0b0b6152 ;;
"0.9.0 x86_64-unknown-linux-gnu") pinned=0e7afe8a25f34a4310e025c6a191cd6fe5088c46fadecf99966870deb82c9e8b ;;
"0.8.0 aarch64-apple-darwin") pinned=b1aeb14235695c563b2036c6509784f70dc0985d14f531e45938e199874eb83d ;;
"0.8.0 aarch64-unknown-linux-gnu") pinned=43612a5ffb3a768d81d667cee01c8b9ca6badc7f8f70c30265b8972f7827d633 ;;
"0.8.0 x86_64-unknown-linux-gnu") pinned=d2499b2cfefcd4c861e83f32a9e8b586df345f3d79ab7f1840f577538bf4e993 ;;
"0.7.0 aarch64-apple-darwin") pinned=3c8dc695f32281065b04a008dd02b6dbf26eb78860362069dce9e4661dba6275 ;;
"0.7.0 aarch64-unknown-linux-gnu") pinned=e6fbb551771e3b1097c514781f4d969b9788bff9b6925358af0f3bbc9e7a04c7 ;;
"0.7.0 x86_64-unknown-linux-gnu") pinned=87919d14d7602b92af3b157d5bb335eaf1e59bbef71d58fda8aa28c74a1b00fb ;;
"0.6.0 x86_64-unknown-linux-gnu") pinned=9d2a7ea21ec8d82a545d8467d36af12a7a68b3db2a89893da98d36b18bd4aa5d ;;
"0.6.0 aarch64-unknown-linux-gnu") pinned=7f390a5c824c1a31b2f5d76338a60c60400eae00f49eebf720d735298c9ea22b ;;
"0.6.0 aarch64-apple-darwin") pinned=73cee05c9a95f6c0728f7b0a89e6fdefe16d183edf15d37a3194a0bdada4dd02 ;;
"0.4.0 x86_64-unknown-linux-gnu") pinned=66ef81d8e94613b15c8eef42556c3cb59cdd5004c298b6de1b29ab46db1115c6 ;;
"0.4.0 aarch64-unknown-linux-gnu") pinned=aeb6e4a845f691b782ac0dd6e864ec5489391f596cd902d30738323f22cb53eb ;;
"0.4.0 aarch64-apple-darwin") pinned=7b1e404421387dbb301225dc173760b0ce1929512cde0d40205c89fb8c2bd158 ;;
"0.3.0 x86_64-unknown-linux-gnu") pinned=9749dc740cfa74481bb0b2f820ffde7869a91265c78fb3e7791acd09d004e38a ;;
"0.3.0 aarch64-unknown-linux-gnu") pinned=3762db74b91c0e4909e06055d9af9feccf88b6fd4f98157a48b12b73938aeea8 ;;
"0.3.0 aarch64-apple-darwin") pinned=ba40d78fa844923b61e2c007001d2526dad5984221f621b10e11610995d93a72 ;;
*) pinned= ;;
esac

if [ -z "$sha256" ]; then
	if [ -z "$pinned" ]; then
		fail "this action pins no SHA-256 for revgate $version on $target. Give the sha256 input, or use a commit of the action that pins $version."
	fi
	sha256="$pinned"
elif [ -n "$pinned" ] && [ "$sha256" != "$pinned" ]; then
	fail "the sha256 input differs from the SHA-256 that this action pins for revgate $version on $target"
fi

name="revgate-$version-$target"
url="$releases/v$version/$name.tar.gz"
dir="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/revgate.XXXXXX")"
archive="$dir/$name.tar.gz"
if ! curl --fail --silent --show-error --location --proto-redir '=https' --retry 3 --output "$archive" "$url"; then
	rm -rf "$dir"
	fail "downloading $url failed"
fi
if command -v sha256sum >/dev/null 2>&1; then
	actual="$(sha256sum "$archive")"
else
	actual="$(shasum -a 256 "$archive")"
fi
actual="${actual%% *}"
if [ "$actual" != "$sha256" ]; then
	rm -rf "$dir"
	fail "$url has the SHA-256 $actual, not $sha256"
fi
tar -xzf "$archive" -C "$dir" "$name/revgate"
rm -f "$archive"
installed="$dir/$name/revgate"
reported="$("$installed" --version 2>&1 || true)"
if [ "$reported" != "revgate $version" ]; then
	echo "$reported"
	rm -rf "$dir"
	fail "the binary in $url did not run and print revgate $version. On Linux it needs glibc 2.34 or later."
fi
echo "revgate $version for $target, SHA-256 $sha256"
echo "binary=$installed" >>"$GITHUB_OUTPUT"
