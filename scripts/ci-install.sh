#!/bin/sh
set -eu

case "${1:-}" in
cargo-deny)
	url=https://github.com/EmbarkStudios/cargo-deny/releases/download/0.20.2/cargo-deny-0.20.2-x86_64-unknown-linux-musl.tar.gz
	sha256=9f12ed4c49936e09b48bf862b595cde2fe64fcbd9d74dfacac6131ca824c8d5f
	member=cargo-deny-0.20.2-x86_64-unknown-linux-musl/cargo-deny
	;;
cargo-mutants)
	url=https://github.com/sourcefrog/cargo-mutants/releases/download/v27.1.0/cargo-mutants-x86_64-unknown-linux-gnu.tar.gz
	sha256=dfe6dc37d0342c891d2829b5a695aa57c2d0edecef7e7d0399a30cc6e206411e
	member=cargo-mutants
	;;
actionlint)
	url=https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz
	sha256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
	member=actionlint
	;;
zizmor)
	url=https://github.com/zizmorcore/zizmor/releases/download/v1.33.1/zizmor-x86_64-unknown-linux-gnu.tar.gz
	sha256=3e6a301c7a820a2501915f5a9de8c0486da82bdec7965f068477538a98743d43
	member=zizmor
	;;
*)
	echo "usage: scripts/ci-install.sh actionlint|cargo-deny|cargo-mutants|zizmor" >&2
	exit 2
	;;
esac

if [ "$(uname -sm)" != "Linux x86_64" ]; then
	echo "ci-install: the pinned archives are for Linux x86_64, this is $(uname -sm)" >&2
	exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
curl --fail --silent --show-error --location --output "$work/archive.tar.gz" "$url"
echo "$sha256  $work/archive.tar.gz" | sha256sum --check --quiet
tar -xzf "$work/archive.tar.gz" -C "$work" "$member"
install -d "$HOME/.cargo/bin"
install "$work/$member" "$HOME/.cargo/bin/$1"
echo "ci-install: installed $1 from $url"
