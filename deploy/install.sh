#!/bin/sh
# Zefir installer. Two modes:
#
# - all-in-one (the default): installs `zefir`, `zefir-control` and
#   `zefir-agent`, then hands over to `zefir install --mode all-in-one`, which
#   starts the Control Plane, publishes the dashboard on https://<domain>/
#   through Caddy and prints the setup token. See docs/installation.md.
#
#     curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
#       | sudo sh -s -- --domain zefir.example.com --acme-email ops@example.com
#
#   Without --domain it asks for it through the terminal (also when piped);
#   without a terminal it fails, printing the command to run.
#
# - agent (with --cp or ZEFIR_ENROLL_TOKEN, or --mode agent): installs
#   `zefir-agent` and `zefir` (the self-updater, docs/updates.md), enrolls the
#   agent with a Control Plane and starts it. This is the
#   command a Control Plane prints for a new node (docs/multi-server.md):
#
#     curl -fsSL https://zefir.example.com/install.sh \
#       | sudo ZEFIR_ENROLL_TOKEN=zfe_... sh -s -- --cp https://cp.example.com:8444 --ca-sha256 3b1f...
#
# Run it as root. It is idempotent. Docker is installed when missing (unless
# --no-install-docker).
#
# Every binary is verified against the release's SHA256SUMS before it is
# installed; a missing or mismatching checksum aborts before anything changes.
# Release layout (override the base with ZEFIR_RELEASE_URL for a mirror):
#
#   <base>/v<version>/zefir-agent-<version>-<arch>-unknown-linux-musl
#   <base>/v<version>/SHA256SUMS
#
# POSIX sh only (checked with `shellcheck -s sh` in CI and run under dash in
# the tests).

set -eu

# The version this script installs by default: the workspace version, kept in
# sync by a test in zefir-control (the Control Plane serves this script, so a
# node gets the agent matching its Control Plane).
DEFAULT_VERSION="0.1.0"
DEFAULT_RELEASE_URL="https://github.com/LuiferEduardoo/zefir/releases/download"
LATEST_SCRIPT_URL="https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh"
DOCKER_SCRIPT_URL="https://get.docker.com"

BIN_PATH=/usr/local/bin/zefir-agent
CLI_PATH=/usr/local/bin/zefir
CONTROL_PATH=/usr/local/bin/zefir-control
CONFIG_DIR=/etc/zefir
CONFIG_PATH=/etc/zefir/agent.toml
DATA_DIR=/var/lib/zefir
UNIT_PATH=/etc/systemd/system/zefir-agent.service
UPDATER_PATH_UNIT=/etc/systemd/system/zefir-updater.path
UPDATER_SERVICE_UNIT=/etc/systemd/system/zefir-updater.service
UPDATE_REQUEST_DIR=/var/lib/zefir/update
UPDATER_DIR=/var/lib/zefir-updater
SERVICE=zefir-agent
SERVICE_USER=zefir

usage() {
	cat <<EOF
Usage: install.sh [options]

Installs Zefir on this server. Run it as root.

All-in-one (the default: the Control Plane, the dashboard and the agent):
  --domain HOST       The dashboard's domain: it is published on
                      https://HOST/ with a Let's Encrypt certificate. Its A
                      record must point to this server.
  --acme-email EMAIL  Let's Encrypt account email (optional).
  --no-domain         No domain: the dashboard stays on 127.0.0.1:8443.
  --skip-dns-check    Do not check that the domain resolves to this server.
  --migrate WHAT      Migrate Docker + nginx sites: all, none (default) or
                      container names separated by commas.

  Without --domain or --no-domain, the domain is asked through the terminal;
  without a terminal the script fails before changing anything.

Agent (a node of an existing Control Plane; the values
"zefir nodes token create" prints):
  --cp URL            The Control Plane's gRPC URL, https://host[:port].
  --ca-sha256 HEX     SHA-256 fingerprint of the fleet CA.
  --token TOKEN       The enrollment token. Prefer ZEFIR_ENROLL_TOKEN:
                      arguments are visible to other local users.
  --name NAME         The node name, if the token does not set it.
  --tags a,b          Placement tags, if the token does not set them.
  --force             Enroll again although this node is already enrolled.

Installation:
  --mode MODE         all-in-one or agent. Default: agent with --cp or
                      ZEFIR_ENROLL_TOKEN, all-in-one otherwise.
  --install-docker    Install Docker when it is missing (the default).
  --no-install-docker Fail when Docker is missing instead.
  --version V         Release to install (default: $DEFAULT_VERSION).
  --dry-run           Download and verify the release, then print what would
                      change instead of changing anything.
  -h, --help          Show this help.

Environment (give it to sh after sudo, which drops the caller's variables:
curl ... | sudo ZEFIR_DOMAIN=zefir.example.com sh):
  ZEFIR_DOMAIN        Same as --domain.
  ZEFIR_ACME_EMAIL    Same as --acme-email.
  ZEFIR_ENROLL_TOKEN  The enrollment token (agent).
  ZEFIR_INSTALL_DOCKER
                      auto or 1 (default): install Docker when missing;
                      0: same as --no-install-docker.
  ZEFIR_VERSION       Same as --version.
  ZEFIR_RELEASE_URL   Base URL of the releases (https:// or file://), for a
                      mirror. Default: $DEFAULT_RELEASE_URL.
  ZEFIR_TARGET        Release target instead of <arch>-unknown-linux-musl,
                      for example aarch64-unknown-linux-musl.
  ZEFIR_INTERACTIVE   auto (default): the interactive installer when a
                      terminal is available and values are missing; 0:
                      never; 1: always.
  ZEFIR_OS_RELEASE    The os-release file to identify the distribution
                      (default: /etc/os-release; for tests).
  ZEFIR_TTY           The terminal the interactive installer reads when
                      stdin is not one (default: /dev/tty; for tests).
  DESTDIR             Stage every file under this directory and print the
                      system commands (Docker, user, ownership, enrollment,
                      systemctl) instead of running them.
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

# os_field FILE KEY: the value of KEY in an os-release FILE, unquoted. The file
# is parsed, never sourced.
os_field() {
	sed -n "s/^$2=//p" "$1" | head -n 1 | tr -d "\"'"
}

# The whole installation runs in main, called on the last line: a download
# cut short while piping (`curl ... | sh`) is a syntax error or defines
# functions only, so a partial script never runs.
main() {
	mode=""
	cp_url=""
	ca_sha256=""
	node_name=""
	tags=""
	force=0
	dry_run=0
	no_domain=0
	skip_dns_check=0
	migrate=""
	domain="${ZEFIR_DOMAIN:-}"
	acme_email="${ZEFIR_ACME_EMAIL:-}"
	version="${ZEFIR_VERSION:-$DEFAULT_VERSION}"
	token="${ZEFIR_ENROLL_TOKEN:-}"
	release_url="${ZEFIR_RELEASE_URL:-$DEFAULT_RELEASE_URL}"
	destdir="${DESTDIR:-}"
	interactive_mode="${ZEFIR_INTERACTIVE:-auto}"
	install_docker="${ZEFIR_INSTALL_DOCKER:-auto}"
	os_release="${ZEFIR_OS_RELEASE:-/etc/os-release}"
	tty_device="${ZEFIR_TTY:-/dev/tty}"

	while [ "$#" -gt 0 ]; do
		case "$1" in
		--mode) need_value "$@"; mode=$2; shift 2 ;;
		--mode=*) mode=${1#*=}; shift ;;
		--domain) need_value "$@"; domain=$2; shift 2 ;;
		--domain=*) domain=${1#*=}; shift ;;
		--acme-email) need_value "$@"; acme_email=$2; shift 2 ;;
		--acme-email=*) acme_email=${1#*=}; shift ;;
		--no-domain) no_domain=1; shift ;;
		--skip-dns-check) skip_dns_check=1; shift ;;
		--migrate) need_value "$@"; migrate=$2; shift 2 ;;
		--migrate=*) migrate=${1#*=}; shift ;;
		--install-docker) install_docker=1; shift ;;
		--no-install-docker) install_docker=0; shift ;;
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

	# The mode: agent when the values of an enrollment are given.
	case "$mode" in
	'')
		if [ -n "$cp_url" ] || [ -n "$token" ]; then
			mode=agent
		else
			mode=all-in-one
		fi
		;;
	agent | all-in-one) ;;
	*) die "--mode must be all-in-one or agent" ;;
	esac

	case "$install_docker" in
	auto | 1 | 0) ;;
	*) die "ZEFIR_INSTALL_DOCKER must be auto, 1 or 0" ;;
	esac

	if [ -n "$cp_url" ]; then
		[ "$mode" = agent ] || die "--cp is for --mode agent (a node of an existing Control Plane)"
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
	case "$domain" in
	*[!A-Za-z0-9.-]*) die "--domain must be a host name such as zefir.example.com: $domain" ;;
	esac
	case "$acme_email" in
	*[!A-Za-z0-9@._%+-]*) die "--acme-email contains unexpected characters: $acme_email" ;;
	esac
	case "$migrate" in
	*[!A-Za-z0-9_.,/-]*) die "--migrate must be all, none or container names separated by commas" ;;
	esac
	if [ -n "$domain" ] && [ "$no_domain" -eq 1 ]; then
		die "give --domain or --no-domain, not both"
	fi
	if [ "$mode" = all-in-one ]; then
		# An enrollment token in the environment is not for this mode.
		token=""
		unset ZEFIR_ENROLL_TOKEN
	fi

	# --- Interactive installer ----------------------------------------------------
	#
	# The script downloads and verifies the binaries, then hands over to
	# `zefir install` (below, after the download): with the terminal interface
	# (interactive) or with --yes.
	#
	# - agent: the interface when stdin is a terminal (`sh install.sh`);
	#   piped, the script installs the agent itself.
	# - all-in-one: unattended with --domain or --no-domain; otherwise the
	#   interface, through /dev/tty when piped (`curl ... | sudo sh`), and an
	#   error without any terminal.
	#
	# A dry run or a staged install (DESTDIR) is never interactive unless
	# ZEFIR_INTERACTIVE=1.

	# has_terminal: stdin is a terminal, or the controlling terminal can be
	# opened (a subshell: a failed redirection must not end the script).
	has_terminal() {
		[ -t 0 ] || (: <"$tty_device") 2>/dev/null
	}

	case "$interactive_mode" in
	0) interactive=0 ;;
	1) interactive=1 ;;
	auto)
		interactive=0
		if [ "$dry_run" -eq 0 ] && [ "$staged" -eq 0 ]; then
			if [ "$mode" = agent ]; then
				if [ -t 0 ]; then
					interactive=1
				fi
			elif [ -z "$domain" ] && [ "$no_domain" -eq 0 ] && has_terminal; then
				interactive=1
			fi
		fi
		;;
	*) die "ZEFIR_INTERACTIVE must be auto, 0 or 1" ;;
	esac

	# The interface reads the terminal: piped, stdin is the script itself.
	use_tty=0
	if [ "$interactive" -eq 1 ] && [ ! -t 0 ] && [ "$dry_run" -eq 0 ]; then
		(: <"$tty_device") 2>/dev/null ||
			die "no terminal for the interactive installer: pass --domain (or ZEFIR_INTERACTIVE=0)"
		use_tty=1
	fi

	# All-in-one without a domain and without a terminal to ask for one: fail
	# before changing anything, with the command to run.
	if [ "$mode" = all-in-one ] && [ "$interactive" -eq 0 ] && [ -z "$domain" ] && [ "$no_domain" -eq 0 ]; then
		say "error: the domain is missing: the dashboard is published on https://<domain>/"
		say "with a Let's Encrypt certificate. Point an A record to this server, then run:"
		say ""
		say "  curl -fsSL $LATEST_SCRIPT_URL \\"
		say "    | sudo sh -s -- --domain zefir.example.com --acme-email you@example.com"
		say ""
		say "(or ZEFIR_DOMAIN, given after sudo: | sudo ZEFIR_DOMAIN=zefir.example.com sh),"
		say "or --no-domain to keep the dashboard on 127.0.0.1:8443."
		exit 1
	fi

	# Enrollment needs the token and the fingerprint: fail before changing anything
	# (the interactive installer asks for them).
	if [ "$mode" = agent ] && [ "$interactive" -eq 0 ] && [ -n "$cp_url" ] && { [ "$force" -eq 1 ] || [ ! -e "$(path "$DATA_DIR/tls/node.pem")" ]; }; then
		[ -n "$token" ] || die "the enrollment token is missing: set ZEFIR_ENROLL_TOKEN"
		[ -n "$ca_sha256" ] || die "--ca-sha256 is missing"
	fi

	if [ "$dry_run" -eq 0 ] && [ "$staged" -eq 0 ]; then
		[ "$(id -u)" -eq 0 ] || die "run this script as root"
		command -v systemctl >/dev/null 2>&1 || die "systemd is required (systemctl not found)"
		command -v useradd >/dev/null 2>&1 || id "$SERVICE_USER" >/dev/null 2>&1 ||
			die "useradd is required to create the $SERVICE_USER user"
	fi

	# --- Download helpers ----------------------------------------------------------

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

	tmp=$(mktemp -d)
	trap 'rm -rf "$tmp"' EXIT
	trap 'exit 1' INT TERM HUP

	# --- Distribution --------------------------------------------------------------
	#
	# Tested (tier 1): Ubuntu 22.04 and 24.04, Debian 12 and 13. Best effort
	# (tier 2): Rocky Linux and AlmaLinux 9, Fedora. Others get a warning: the
	# binaries are static, but Docker's installation and systemd's behaviour are
	# only tested on the distributions above.

	distro_id=""
	if [ -r "$os_release" ]; then
		distro_id=$(os_field "$os_release" ID)
		distro_version=$(os_field "$os_release" VERSION_ID)
		distro_name=$(os_field "$os_release" PRETTY_NAME)
		[ -n "$distro_name" ] || distro_name="$distro_id${distro_version:+ $distro_version}"
		case "$distro_id:$distro_version" in
		ubuntu:22.04 | ubuntu:24.04 | debian:12 | debian:12.* | debian:13 | debian:13.*)
			say "$distro_name: supported"
			;;
		rocky:9 | rocky:9.* | almalinux:9 | almalinux:9.* | fedora:*)
			say "$distro_name: supported on a best-effort basis (tier 2)"
			;;
		*)
			say "warning: $distro_name is not a tested distribution (tested: Ubuntu 22.04/24.04, Debian 12/13; best effort: Rocky Linux/AlmaLinux 9, Fedora): continuing"
			;;
		esac
	else
		say "warning: cannot identify the distribution ($os_release is missing): continuing"
	fi

	# --- Docker --------------------------------------------------------------------
	#
	# Zefir runs services and Caddy in Docker. When it is missing it is
	# installed (unless --no-install-docker): Docker's convenience script
	# (get.docker.com: Docker CE and the Compose plugin) on Debian, Ubuntu and
	# Fedora, Docker's dnf repository on RHEL and its rebuilds.

	if command -v docker >/dev/null 2>&1; then
		say "Docker is installed"
	elif [ "$install_docker" = 0 ]; then
		die "Docker is not installed: install it (https://docs.docker.com/engine/install/), or run this script without --no-install-docker"
	else
		case "$distro_id" in
		ubuntu | debian | raspbian | fedora)
			say "Docker is not installed: installing it with $DOCKER_SCRIPT_URL"
			if [ "$dry_run" -eq 1 ] || [ "$staged" -eq 1 ]; then
				say "would run: sh get-docker.sh (downloaded from $DOCKER_SCRIPT_URL)"
			else
				fetch "$DOCKER_SCRIPT_URL" "$tmp/get-docker.sh" || die "cannot download $DOCKER_SCRIPT_URL"
				sh "$tmp/get-docker.sh" || die "the Docker installation failed"
			fi
			;;
		centos | rocky | almalinux | rhel)
			repo_os=centos
			if [ "$distro_id" = rhel ]; then
				repo_os=rhel
			fi
			say "Docker is not installed: installing it from Docker's $repo_os repository"
			system dnf -y install dnf-plugins-core
			system dnf config-manager --add-repo "https://download.docker.com/linux/$repo_os/docker-ce.repo"
			system dnf -y install docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin
			;;
		*)
			die "Docker is not installed and cannot be installed automatically on ${distro_id:-this distribution}: install it (https://docs.docker.com/engine/install/), then run this script again"
			;;
		esac
		system systemctl enable --now docker
		if [ "$dry_run" -eq 0 ] && [ "$staged" -eq 0 ]; then
			docker info >/dev/null 2>&1 || die "Docker was installed but does not answer (docker info failed)"
			say "Docker is installed and running"
		fi
	fi
	if [ "$dry_run" -eq 0 ] && [ "$staged" -eq 0 ]; then
		grep -q '^docker:' /etc/group || die "the docker group is missing: Docker's installation looks incomplete"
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

	# `zefir install` does the installation (all-in-one, or the interface).
	hand_over=0
	if [ "$interactive" -eq 1 ] || [ "$mode" = all-in-one ]; then
		hand_over=1
	fi

	download zefir-agent "$tmp/zefir-agent"
	# `zefir` is also the self-updater (`zefir update apply-staged`).
	download zefir "$tmp/zefir"
	if [ "$hand_over" -eq 1 ]; then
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
	# (interactive) and installs the services (the token goes through the
	# environment).
	if [ "$hand_over" -eq 1 ]; then
		install_file "$tmp/zefir-agent" "$BIN_PATH" 0755
		install_file "$tmp/zefir-control" "$CONTROL_PATH" 0755
		install_file "$tmp/zefir" "$CLI_PATH" 0755
		set -- install
		if [ "$mode" = all-in-one ]; then
			set -- "$@" --mode all-in-one
		elif [ -n "$cp_url" ]; then
			set -- "$@" --mode agent --cp "$cp_url"
		fi
		if [ -n "$domain" ]; then
			set -- "$@" --domain "$domain"
		fi
		if [ "$no_domain" -eq 1 ]; then
			set -- "$@" --no-domain
		fi
		if [ -n "$acme_email" ]; then
			set -- "$@" --acme-email "$acme_email"
		fi
		if [ "$skip_dns_check" -eq 1 ]; then
			set -- "$@" --skip-dns-check
		fi
		if [ -n "$migrate" ]; then
			set -- "$@" --migrate "$migrate"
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
		if [ "$interactive" -eq 0 ]; then
			set -- "$@" --yes
		fi
		if [ "$dry_run" -eq 1 ]; then
			say "would run: $CLI_PATH $*"
			exit 0
		fi
		if [ -n "$token" ]; then
			ZEFIR_ENROLL_TOKEN=$token
			export ZEFIR_ENROLL_TOKEN
		fi
		rm -rf "$tmp"
		trap - EXIT
		if [ "$interactive" -eq 0 ]; then
			say "running: $CLI_PATH $*"
			exec "$(path "$CLI_PATH")" "$@"
		fi
		say "starting the interactive installer"
		if [ "$use_tty" -eq 1 ]; then
			exec "$(path "$CLI_PATH")" "$@" <"$tty_device"
		fi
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

	# The self-updater: units kept identical to deploy/systemd/zefir-updater.*
	# (a test compares them), the request directory the agent writes to and
	# the updater's own directory (docs/updates.md).
	cat >"$tmp/zefir-updater.path" <<'EOF'
# Starts zefir-updater.service when the Control Plane or the agent requests
# an update by writing /var/lib/zefir/update/request (see docs/updates.md).
# Installed by `zefir install` and deploy/install.sh as
# /etc/systemd/system/zefir-updater.path.
[Unit]
Description=Zefir update requests
Documentation=https://github.com/LuiferEduardoo/zefir/blob/main/docs/updates.md

[Path]
PathExists=/var/lib/zefir/update/request
Unit=zefir-updater.service

[Install]
WantedBy=paths.target
EOF
	cat >"$tmp/zefir-updater.service" <<'EOF'
# The privileged side of Zefir's self-update (see docs/updates.md). Started by
# zefir-updater.path: it reads the requested version (nothing else), downloads
# and verifies that release itself, replaces the binaries in /usr/local/bin
# (keeping *.previous), restarts zefir-control and zefir-agent, and restores
# the previous binaries if they do not become healthy.
# Installed by `zefir install` and deploy/install.sh as
# /etc/systemd/system/zefir-updater.service.
[Unit]
Description=Zefir self-updater
Documentation=https://github.com/LuiferEduardoo/zefir/blob/main/docs/updates.md
Wants=network-online.target
After=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/local/bin/zefir update apply-staged
# zefir-control lets running deployments finish before it stops
# (TimeoutStopSec=5min), then the new version must become healthy.
TimeoutStartSec=30min

# Hardening: root (it replaces root-owned binaries and restarts units), but
# only the binaries, its own directory and the request directory are writable.
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=/usr/local/bin -/var/lib/zefir-updater -/var/lib/zefir/update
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
SystemCallArchitectures=native
EOF

	install_file "$tmp/zefir-agent" "$BIN_PATH" 0755
	install_file "$tmp/zefir" "$CLI_PATH" 0755
	install_file "$tmp/zefir-agent.service" "$UNIT_PATH" 0644
	install_file "$tmp/zefir-updater.path" "$UPDATER_PATH_UNIT" 0644
	install_file "$tmp/zefir-updater.service" "$UPDATER_SERVICE_UNIT" 0644
	make_dir "$UPDATE_REQUEST_DIR" 0770
	system chown "root:$SERVICE_USER" "$UPDATE_REQUEST_DIR"
	make_dir "$UPDATER_DIR" 2750
	system chown "root:$SERVICE_USER" "$UPDATER_DIR"
	# A change of group may clear setgid.
	system chmod 2750 "$UPDATER_DIR"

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
	system systemctl enable --now zefir-updater.path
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
