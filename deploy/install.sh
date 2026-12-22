#!/bin/sh
# Zefir agent installer: installs `zefir-agent` on a Linux server with systemd,
# enrolls it with a Control Plane and starts it. See docs/multi-server.md.
#
#   curl -fsSL https://zefir.example.com/install.sh \
#     | ZEFIR_ENROLL_TOKEN=zfe_... sh -s -- --cp https://cp.example.com:8444 --ca-sha256 3b1f...
#
# Run it as root. It is idempotent: re-running it upgrades the binary and the
# systemd unit, keeps /etc/zefir/agent.toml and skips enrollment when the node
# is already enrolled (unless --force).
#
# The release binary is verified against the release's SHA256SUMS before it is
# installed; a missing or mismatching checksum aborts before anything changes.
# Release layout (override the base with ZEFIR_RELEASE_URL for a mirror):
#
#   <base>/v<version>/zefir-agent-<version>-<arch>-unknown-linux-musl
#   <base>/v<version>/SHA256SUMS
#
# When its standard input is a terminal it also installs `zefir` and
# `zefir-control` (same release, same verification) and hands over to the
# interactive installer, `zefir install` (see docs/installation.md); piped
# (`curl ... | sh`) or with ZEFIR_INTERACTIVE=0 it runs non-interactively.
#
# POSIX sh only (checked with `shellcheck -s sh` in CI and run under dash in
# the tests).

set -eu

# The version this script installs by default: the workspace version, kept in
# sync by a test in zefir-control (the Control Plane serves this script, so a
# node gets the agent matching its Control Plane).
DEFAULT_VERSION="0.1.0"
DEFAULT_RELEASE_URL="https://github.com/LuiferEduardoo/zefir/releases/download"

BIN_PATH=/usr/local/bin/zefir-agent
CLI_PATH=/usr/local/bin/zefir
CONTROL_PATH=/usr/local/bin/zefir-control
CONFIG_DIR=/etc/zefir
CONFIG_PATH=/etc/zefir/agent.toml
DATA_DIR=/var/lib/zefir
UNIT_PATH=/etc/systemd/system/zefir-agent.service
SERVICE=zefir-agent
SERVICE_USER=zefir

usage() {
	cat <<EOF
Usage: install.sh [options]

Installs zefir-agent, enrolls this node with a Control Plane and starts the
zefir-agent systemd service. Run it as root.

Enrollment (the values "zefir nodes token create" prints):
  --cp URL            The Control Plane's gRPC URL, https://host[:port].
  --ca-sha256 HEX     SHA-256 fingerprint of the fleet CA.
  --token TOKEN       The enrollment token. Prefer ZEFIR_ENROLL_TOKEN:
                      arguments are visible to other local users.
  --name NAME         The node name, if the token does not set it.
  --tags a,b          Placement tags, if the token does not set them.
  --force             Enroll again although this node is already enrolled.

Installation:
  --version V         Release to install (default: $DEFAULT_VERSION).
  --dry-run           Download and verify the release, then print what would
                      change instead of changing anything.
  -h, --help          Show this help.

Without --cp the binary and the unit are installed but nothing is enrolled
or started.

With a terminal on stdin, the script installs zefir, zefir-control and
zefir-agent (each verified) and hands over to the interactive installer,
"zefir install", passing these options along (see docs/installation.md).

Environment:
  ZEFIR_ENROLL_TOKEN  The enrollment token.
  ZEFIR_VERSION       Same as --version.
  ZEFIR_RELEASE_URL   Base URL of the releases (https:// or file://), for a
                      mirror. Default: $DEFAULT_RELEASE_URL.
  ZEFIR_TARGET        Release target instead of <arch>-unknown-linux-musl,
                      for example aarch64-unknown-linux-musl.
  ZEFIR_INTERACTIVE   auto (default): hand over to the interactive installer
                      (zefir install) when stdin is a terminal; 0: never;
                      1: always.
  DESTDIR             Stage every file under this directory and print the
                      system commands (user, ownership, enrollment, systemctl)
                      instead of running them.
EOF
}

say() {
	printf 'zefir-install: %s\n' "$*" >&2
}

die() {
	say "error: $*"
	exit 1
}

# need_value OPTION ARGS...: fails unless OPTION is followed by a value.
need_value() {
	[ "$#" -ge 2 ] || die "$1 needs a value"
}

# The whole installation runs in main, called on the last line: a download
# cut short while piping (`curl ... | sh`) is a syntax error or defines
# functions only, so a partial script never runs.
main() {
	cp_url=""
	ca_sha256=""
	node_name=""
	tags=""
	force=0
	dry_run=0
	version="${ZEFIR_VERSION:-$DEFAULT_VERSION}"
	token="${ZEFIR_ENROLL_TOKEN:-}"
	release_url="${ZEFIR_RELEASE_URL:-$DEFAULT_RELEASE_URL}"
	destdir="${DESTDIR:-}"
	interactive_mode="${ZEFIR_INTERACTIVE:-auto}"

	while [ "$#" -gt 0 ]; do
		case "$1" in
		--cp) need_value "$@"; cp_url=$2; shift 2 ;;
		--cp=*) cp_url=${1#*=}; shift ;;
		--ca-sha256) need_value "$@"; ca_sha256=$2; shift 2 ;;
		--ca-sha256=*) ca_sha256=${1#*=}; shift ;;
		--token) need_value "$@"; token=$2; shift 2 ;;
		--token=*) token=${1#*=}; shift ;;
		--name) need_value "$@"; node_name=$2; shift 2 ;;
		--name=*) node_name=${1#*=}; shift ;;
		--tags) need_value "$@"; tags=$2; shift 2 ;;
		--tags=*) tags=${1#*=}; shift ;;
		--version) need_value "$@"; version=$2; shift 2 ;;
		--version=*) version=${1#*=}; shift ;;
		--force) force=1; shift ;;
		--dry-run) dry_run=1; shift ;;
		-h | --help) usage; exit 0 ;;
		*) die "unknown argument: $1 (see --help)" ;;
		esac
	done

	# A staged install (DESTDIR) writes files but leaves the system alone.
	staged=0
	if [ -n "$destdir" ]; then
		staged=1
	fi

	# path P: where P is written (under DESTDIR when staging).
	path() {
		printf '%s%s' "$destdir" "$1"
	}

	# system CMD...: runs a command that changes the system outside the installed
	# files, or prints it in a dry run or a staged install.
	system() {
		if [ "$dry_run" -eq 1 ] || [ "$staged" -eq 1 ]; then
			say "would run: $*"
		else
			"$@"
		fi
	}

	# --- Validation --------------------------------------------------------------

	version=${version#v}
	case "$version" in
	'' | *[!0-9A-Za-z.+-]*) die "invalid version: $version" ;;
	esac

	if [ -n "$cp_url" ]; then
		case "$cp_url" in
		https://*) ;;
		*) die "--cp must be https://host[:port] (the Control Plane's gRPC listener)" ;;
		esac
		case "$cp_url" in
		*[!]A-Za-z0-9:/.[_-]*) die "--cp contains unexpected characters: $cp_url" ;;
		esac
	fi
	case "$node_name" in
	*[!a-z0-9-]*) die "--name must use lowercase letters, digits and hyphens" ;;
	esac
	case "$tags" in
	*[!a-z0-9,-]*) die "--tags must be comma-separated lowercase letters, digits and hyphens" ;;
	esac
	case "$ca_sha256" in
	*[!0-9A-Fa-f:]*) die "--ca-sha256 must be a hexadecimal fingerprint" ;;
	esac

	# --- Interactive installer ----------------------------------------------------
	#
	# With a terminal on stdin the script only downloads and verifies the
	# binaries, then hands over to `zefir install` (below, after the download).
	# Piped (`curl ... | sh`), staged (DESTDIR) or as a dry run, it runs the
	# non-interactive path, unless ZEFIR_INTERACTIVE=1.

	case "$interactive_mode" in
	0) interactive=0 ;;
	1) interactive=1 ;;
	auto)
		interactive=0
		if [ -t 0 ] && [ "$dry_run" -eq 0 ] && [ "$staged" -eq 0 ]; then
			interactive=1
		fi
		;;
	*) die "ZEFIR_INTERACTIVE must be auto, 0 or 1" ;;
	esac

	# Enrollment needs the token and the fingerprint: fail before changing anything
	# (the interactive installer asks for them).
	if [ "$interactive" -eq 0 ] && [ -n "$cp_url" ] && { [ "$force" -eq 1 ] || [ ! -e "$(path "$DATA_DIR/tls/node.pem")" ]; }; then
		[ -n "$token" ] || die "the enrollment token is missing: set ZEFIR_ENROLL_TOKEN"
		[ -n "$ca_sha256" ] || die "--ca-sha256 is missing"
	fi

	if [ "$dry_run" -eq 0 ] && [ "$staged" -eq 0 ]; then
		[ "$(id -u)" -eq 0 ] || die "run this script as root"
		command -v systemctl >/dev/null 2>&1 || die "systemd is required (systemctl not found)"
		grep -q '^docker:' /etc/group || die "Docker is not installed (no docker group): install Docker first"
		command -v useradd >/dev/null 2>&1 || id "$SERVICE_USER" >/dev/null 2>&1 ||
			die "useradd is required to create the $SERVICE_USER user"
	fi

	# --- Download and verify -----------------------------------------------------

	detect_target() {
		if [ -n "${ZEFIR_TARGET:-}" ]; then
			case "$ZEFIR_TARGET" in
			*[!A-Za-z0-9_.-]*) die "invalid ZEFIR_TARGET: $ZEFIR_TARGET" ;;
			esac
			printf '%s\n' "$ZEFIR_TARGET"
			return 0
		fi
		[ "$(uname -s)" = Linux ] || die "unsupported operating system: $(uname -s) (Linux only)"
		machine=$(uname -m)
		case "$machine" in
		x86_64 | amd64) arch=x86_64 ;;
		aarch64 | arm64) arch=aarch64 ;;
		*) die "unsupported architecture: $machine (supported: x86_64, aarch64)" ;;
		esac
		# Static (musl) binaries run on glibc and musl distributions alike.
		printf '%s-unknown-linux-musl\n' "$arch"
	}

	# fetch URL FILE: downloads URL (https:// only, or file:// for a local mirror).
	fetch() {
		case "$1" in
		file://*) cp "${1#file://}" "$2" ;;
		https://*)
			if command -v curl >/dev/null 2>&1; then
				curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 3 -o "$2" "$1"
			elif command -v wget >/dev/null 2>&1; then
				wget -q -O "$2" "$1"
			else
				die "curl or wget is required"
			fi
			;;
		*) die "refusing to download $1: only https:// (or file://) URLs" ;;
		esac
	}

	# sha256_of FILE: the file's SHA-256, lowercase hex.
	sha256_of() {
		if command -v sha256sum >/dev/null 2>&1; then
			sha256sum "$1" | cut -d ' ' -f 1
		elif command -v shasum >/dev/null 2>&1; then
			shasum -a 256 "$1" | cut -d ' ' -f 1
		elif command -v openssl >/dev/null 2>&1; then
			openssl dgst -sha256 -r "$1" | cut -d ' ' -f 1
		else
			die "sha256sum, shasum or openssl is required to verify the download"
		fi
	}

	tmp=$(mktemp -d)
	trap 'rm -rf "$tmp"' EXIT
	trap 'exit 1' INT TERM HUP

	target=$(detect_target)
	asset="zefir-agent-$version-$target"
	release_url=${release_url%/}
	base="$release_url/v$version"

	fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" || die "cannot download $base/SHA256SUMS"

	# download NAME FILE: downloads the release asset NAME-<version>-<target> to
	# FILE and verifies it against SHA256SUMS.
	download() {
		asset="$1-$version-$target"
		say "downloading $asset from $base"
		fetch "$base/$asset" "$2" || die "cannot download $base/$asset"
		expected=$(awk -v name="$asset" '$2 == name || $2 == "*" name { print $1; exit }' "$tmp/SHA256SUMS" |
			tr 'A-F' 'a-f')
		case "$expected" in
		'' | *[!0-9a-f]*) die "SHA256SUMS has no valid checksum for $asset" ;;
		esac
		[ "${#expected}" -eq 64 ] || die "SHA256SUMS has no valid checksum for $asset"
		actual=$(sha256_of "$2")
		[ "$actual" = "$expected" ] ||
			die "checksum mismatch for $asset: expected $expected, got $actual (nothing was installed)"
		say "verified $asset (sha256 $actual)"
	}

	download zefir-agent "$tmp/zefir-agent"
	if [ "$interactive" -eq 1 ]; then
		download zefir "$tmp/zefir"
		download zefir-control "$tmp/zefir-control"
	fi

	# --- Install -----------------------------------------------------------------

	# Set when the binary or the unit changed: the service is restarted.
	changed=0

	# install_file SRC DEST MODE: installs SRC as DEST atomically unless it is
	# already identical.
	install_file() {
		dest=$(path "$2")
		if [ -f "$dest" ] && [ "$(sha256_of "$dest")" = "$(sha256_of "$1")" ]; then
			say "$2 is up to date"
			return 0
		fi
		changed=1
		if [ "$dry_run" -eq 1 ]; then
			say "would install $2 (mode $3)"
			return 0
		fi
		mkdir -p "$(dirname "$dest")"
		cp "$1" "$dest.zefir-new"
		chmod "$3" "$dest.zefir-new"
		mv -f "$dest.zefir-new" "$dest"
		say "installed $2"
	}

	# make_dir DIR MODE: creates DIR with MODE.
	make_dir() {
		if [ "$dry_run" -eq 1 ]; then
			say "would create $1 (mode $2)"
			return 0
		fi
		mkdir -p "$(path "$1")"
		chmod "$2" "$(path "$1")"
	}

	# Hand over to `zefir install`: it checks the host, asks for what is missing
	# and installs the services (the token goes through the environment).
	if [ "$interactive" -eq 1 ]; then
		install_file "$tmp/zefir-agent" "$BIN_PATH" 0755
		install_file "$tmp/zefir-control" "$CONTROL_PATH" 0755
		install_file "$tmp/zefir" "$CLI_PATH" 0755
		set -- install
		if [ -n "$cp_url" ]; then
			set -- "$@" --mode agent --cp "$cp_url"
		fi
		if [ -n "$ca_sha256" ]; then
			set -- "$@" --ca-sha256 "$ca_sha256"
		fi
		if [ -n "$node_name" ]; then
			set -- "$@" --name "$node_name"
		fi
		if [ -n "$tags" ]; then
			set -- "$@" --tags "$tags"
		fi
		if [ "$force" -eq 1 ]; then
			set -- "$@" --force
		fi
		if [ "$dry_run" -eq 1 ]; then
			say "would run: $CLI_PATH $*"
			exit 0
		fi
		if [ -n "$token" ]; then
			ZEFIR_ENROLL_TOKEN=$token
			export ZEFIR_ENROLL_TOKEN
		fi
		say "starting the interactive installer"
		rm -rf "$tmp"
		trap - EXIT
		exec "$(path "$CLI_PATH")" "$@"
	fi

	if [ "$dry_run" -eq 0 ] && [ "$staged" -eq 0 ] && id "$SERVICE_USER" >/dev/null 2>&1; then
		say "user $SERVICE_USER exists"
	else
		system useradd --system --user-group --home-dir "$DATA_DIR" --no-create-home \
			--shell /usr/sbin/nologin --comment "Zefir agent" "$SERVICE_USER"
	fi

	make_dir "$CONFIG_DIR" 0755
	make_dir "$DATA_DIR" 0750
	system chown "$SERVICE_USER:$SERVICE_USER" "$DATA_DIR"

	# The unit is kept identical to deploy/systemd/zefir-agent.service (a test
	# compares them).
	cat >"$tmp/zefir-agent.service" <<'EOF'
# The Zefir agent of a remote node (see docs/multi-server.md).
# Installed by deploy/install.sh as /etc/systemd/system/zefir-agent.service.
[Unit]
Description=Zefir agent
Documentation=https://github.com/LuiferEduardoo/zefir/blob/main/docs/multi-server.md
Wants=network-online.target
After=network-online.target docker.service

[Service]
Type=simple
User=zefir
Group=zefir
# The Docker socket: membership of the docker group is root-equivalent on the
# host (see docs/security.md).
SupplementaryGroups=docker
ExecStart=/usr/local/bin/zefir-agent run --config /etc/zefir/agent.toml
Restart=on-failure
RestartSec=5s
# /var/lib/zefir: agent.db, node.key, tls/. /run/zefir: the Caddy Admin API
# socket directory, kept across restarts because the Caddy container mounts it.
StateDirectory=zefir
StateDirectoryMode=0750
RuntimeDirectory=zefir
RuntimeDirectoryMode=0750
RuntimeDirectoryPreserve=yes
UMask=0077

# Hardening: the agent only talks to Docker, Caddy and the Control Plane.
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=/var/lib/zefir /run/zefir
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
RestrictSUIDSGID=yes
RestrictRealtime=yes
RestrictNamespaces=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native
CapabilityBoundingSet=
AmbientCapabilities=

[Install]
WantedBy=multi-user.target
EOF

	install_file "$tmp/zefir-agent" "$BIN_PATH" 0755
	install_file "$tmp/zefir-agent.service" "$UNIT_PATH" 0644

	# --- Enroll ------------------------------------------------------------------

	enrolled=0
	if [ -e "$(path "$DATA_DIR/tls/node.pem")" ]; then
		enrolled=1
	fi
	enrolled_now=0
	enrolled_name=$node_name

	if [ -z "$cp_url" ]; then
		if [ "$enrolled" -eq 0 ]; then
			say "no --cp given: the agent is installed but not enrolled"
		fi
	elif [ "$enrolled" -eq 1 ] && [ "$force" -eq 0 ]; then
		say "this node is already enrolled: skipping enrollment (--force enrolls it again)"
	else
		set -- enroll --cp "$cp_url" --ca-sha256 "$ca_sha256" --config "$CONFIG_PATH"
		if [ -n "$node_name" ]; then
			set -- "$@" --name "$node_name"
		fi
		if [ -n "$tags" ]; then
			set -- "$@" --tags "$tags"
		fi
		if [ "$force" -eq 1 ]; then
			set -- "$@" --force
		fi
		if [ "$dry_run" -eq 1 ] || [ "$staged" -eq 1 ]; then
			say "would run: ZEFIR_ENROLL_TOKEN=<redacted> $BIN_PATH $*"
		else
			# The token goes through the environment, never the command line.
			ZEFIR_ENROLL_TOKEN=$token
			export ZEFIR_ENROLL_TOKEN
			output=$("$BIN_PATH" "$@") || die "enrollment failed"
			unset ZEFIR_ENROLL_TOKEN
			printf '%s\n' "$output"
			name_line=$(printf '%s\n' "$output" | sed -n 's/^node_name: //p')
			case "$name_line" in
			'' | *[!a-z0-9-]*) ;;
			*) enrolled_name=$name_line ;;
			esac
			chown -R "$SERVICE_USER:$SERVICE_USER" "$DATA_DIR"
		fi
		enrolled=1
		enrolled_now=1
	fi
	token=""

	# --- Configuration -----------------------------------------------------------

	if [ -e "$(path "$CONFIG_PATH")" ]; then
		say "$CONFIG_PATH exists: keeping it"
	elif [ -n "$cp_url" ]; then
		{
			printf '# Written by install.sh; see docs/configuration.md#remote-agent.\n'
			printf 'data_dir = "%s"\n' "$DATA_DIR"
			if [ -n "$enrolled_name" ]; then
				printf 'node_name = "%s"\n' "$enrolled_name"
			fi
			printf '\n[control_plane]\nurl = "%s"\n' "$cp_url"
		} >"$tmp/agent.toml"
		if [ "$dry_run" -eq 1 ]; then
			say "would write $CONFIG_PATH:"
			cat "$tmp/agent.toml" >&2
		else
			cp "$tmp/agent.toml" "$(path "$CONFIG_PATH").zefir-new"
			chmod 0640 "$(path "$CONFIG_PATH").zefir-new"
			mv -f "$(path "$CONFIG_PATH").zefir-new" "$(path "$CONFIG_PATH")"
			say "wrote $CONFIG_PATH"
		fi
		system chown "root:$SERVICE_USER" "$CONFIG_PATH"
	fi

	# --- Start -------------------------------------------------------------------

	if [ "$enrolled" -eq 0 ]; then
		say "next: enroll with ZEFIR_ENROLL_TOKEN=... $BIN_PATH enroll --cp URL --ca-sha256 HEX,"
		say "then: systemctl enable --now $SERVICE"
		exit 0
	fi

	system systemctl daemon-reload
	system systemctl enable "$SERVICE"
	if [ "$changed" -eq 1 ] || [ "$enrolled_now" -eq 1 ]; then
		system systemctl restart "$SERVICE"
	else
		system systemctl start "$SERVICE"
	fi
	if [ "$dry_run" -eq 1 ] || [ "$staged" -eq 1 ]; then
		say "done (nothing was started)"
	else
		say "done: $SERVICE is running (journalctl -u $SERVICE -f)"
	fi
}

main "$@"
