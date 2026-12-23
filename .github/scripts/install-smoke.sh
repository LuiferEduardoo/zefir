#!/bin/sh
# Smoke test of deploy/install.sh on a real distribution (CI runs it inside
# debian:12 and ubuntu:24.04 containers): a fake release served from a
# file:// mirror, every run staged (DESTDIR) or a dry run, so nothing on the
# system changes. It checks what the Rust tests cannot: the distribution's
# own /etc/os-release, /bin/sh and tools (no curl needed for a file://
# mirror), and the Docker decision on a host without Docker.
#
#   sh .github/scripts/install-smoke.sh [path/to/install.sh]
#
# POSIX sh (shellcheck -s sh).

set -eu

script=$(cd "$(dirname "$0")/../.." && pwd)/deploy/install.sh
if [ "$#" -gt 0 ]; then
	script=$1
fi
version=$(sed -n 's/^DEFAULT_VERSION="\(.*\)"$/\1/p' "$script")
[ -n "$version" ] || {
	echo "cannot read DEFAULT_VERSION from $script" >&2
	exit 1
}
case "$(uname -m)" in
aarch64 | arm64) target=aarch64-unknown-linux-musl ;;
*) target=x86_64-unknown-linux-musl ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
release="$work/releases/v$version"
mkdir -p "$release"

# The fake release: the agent prints a word, `zefir` prints its arguments.
printf '#!/bin/sh\necho fake\n' >"$release/zefir-agent-$version-$target"
printf '#!/bin/sh\necho fake\n' >"$release/zefir-control-$version-$target"
printf '#!/bin/sh\necho "zefir $*"\n' >"$release/zefir-$version-$target"
(cd "$release" && sha256sum zefir-agent-* zefir-control-* zefir-"$version"-* >SHA256SUMS)

failures=0
pass() {
	printf 'ok   %s\n' "$1"
}
fail() {
	printf 'FAIL %s\n' "$1"
	failures=$((failures + 1))
}

# run NAME EXPECTED_STATUS ARGS...: runs install.sh staged in a fresh root,
# without a terminal, and keeps its output in $out (stdout and stderr).
run() {
	name=$1
	expected=$2
	shift 2
	root="$work/root-$name"
	rm -rf "$root"
	mkdir -p "$root"
	status=0
	out=$(env -u ZEFIR_DOMAIN -u ZEFIR_ACME_EMAIL -u ZEFIR_INTERACTIVE \
		DESTDIR="$root" ZEFIR_RELEASE_URL="file://$work/releases" \
		ZEFIR_TTY="$work/no-tty" "$@" </dev/null 2>&1) || status=$?
	if [ "$status" -eq "$expected" ]; then
		pass "$name exits with $expected"
	else
		fail "$name exits with $status, expected $expected"
		printf '%s\n' "$out" | sed 's/^/     | /'
	fi
}

# expect TEXT: the last run's output contains TEXT.
expect() {
	case "$out" in
	*"$1"*) pass "  says: $1" ;;
	*)
		fail "  missing: $1"
		printf '%s\n' "$out" | sed 's/^/     | /'
		;;
	esac
}

# staged FILE: the last run installed FILE under its root.
staged() {
	if [ -x "$root$1" ]; then
		pass "  installed $1"
	else
		fail "  did not install $1"
	fi
}

# empty_root: the last run changed nothing.
empty_root() {
	if [ -z "$(ls -A "$root")" ]; then
		pass "  changed nothing"
	else
		fail "  changed files: $(ls -A "$root")"
	fi
}

# shellcheck source=/dev/null
. /etc/os-release
echo "install.sh $version on ${PRETTY_NAME:-unknown}, $(readlink -f /bin/sh), target $target"

# The distribution of this container is a tested one.
run dry-run 0 sh "$script" --domain cp.example.com --dry-run
expect "${PRETTY_NAME}: supported"
expect "verified zefir-control-$version-$target"
expect "verified zefir-$version-$target"
expect "would run: /usr/local/bin/zefir install --mode all-in-one --domain cp.example.com --yes"
empty_root

# No Docker in the container: it would be installed first.
if command -v docker >/dev/null 2>&1; then
	echo "skip Docker decision: docker is installed here"
else
	expect "Docker is not installed: installing it with https://get.docker.com"
	expect "would run: sh get-docker.sh"
	expect "would run: systemctl enable --now docker"
	run no-install-docker 1 sh "$script" --domain cp.example.com --no-install-docker --dry-run
	expect "Docker is not installed: install it"
	empty_root
fi

# Staged: the binaries, then the hand-over to the unattended installer.
run staged 0 sh "$script" --domain cp.example.com --acme-email ops@example.com
staged /usr/local/bin/zefir
staged /usr/local/bin/zefir-control
staged /usr/local/bin/zefir-agent
expect "zefir install --mode all-in-one --domain cp.example.com --acme-email ops@example.com --yes"

# The environment is the same as the flags.
run environment 0 env ZEFIR_DOMAIN=cp.example.com sh "$script" --dry-run
expect "would run: /usr/local/bin/zefir install --mode all-in-one --domain cp.example.com --yes"

# Piped without a domain or a terminal: the command to run, nothing else.
run headless 1 sh -c "sh <'$script'"
expect "the domain is missing"
expect "| sudo sh -s -- --domain zefir.example.com --acme-email you@example.com"
empty_root

# An agent with an enrollment (the command a Control Plane prints).
run agent 0 env ZEFIR_ENROLL_TOKEN=zfe_smoke sh "$script" \
	--cp https://cp.example.com:8444 --ca-sha256 ab12 --name edge-1
staged /usr/local/bin/zefir-agent
staged /usr/local/bin/zefir
expect "installed /etc/systemd/system/zefir-updater.path"
expect "installed /etc/systemd/system/zefir-updater.service"
expect "would run: systemctl restart zefir-agent"
expect "would run: systemctl enable --now zefir-updater.path"
case "$out" in
*zfe_smoke*) fail "  the enrollment token was printed" ;;
*) pass "  the token is not printed" ;;
esac

# A corrupted download installs nothing.
cp "$release/SHA256SUMS" "$work/SHA256SUMS.good"
sed "s/^[0-9a-f]\{8\}/00000000/" "$work/SHA256SUMS.good" >"$release/SHA256SUMS"
run checksum 1 sh "$script" --domain cp.example.com
expect "checksum mismatch"
empty_root
cp "$work/SHA256SUMS.good" "$release/SHA256SUMS"

if [ "$failures" -gt 0 ]; then
	echo "$failures check(s) failed"
	exit 1
fi
echo "every check passed"
