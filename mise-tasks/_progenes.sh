# shellcheck shell=bash
# Sourced by the relay tasks. Not executable, so mise doesn't list it as a task.
#
# Each relay pins the binary with #MISE tools={"github:guillaumeLamanda/progenes-tooling"="<version>"}:
# mise installs it from the GitHub release of that version before running the task.
# scripts/check-version keeps the pin equal to the version in cli/Cargo.toml.

# relay <progenes arguments...>: replaces the shell with progenes, or exits 127 when it is missing.
relay() {
	if ! command -v progenes >/dev/null 2>&1; then
		local message='progenes not found on PATH: run this task through mise, which installs github:guillaumeLamanda/progenes-tooling, or put the binary on PATH'
		case " $* " in
		*" --json "*) printf '{"error": {"kind": "progenes_not_found", "message": "%s"}}\n' "$message" ;;
		esac
		printf '❌ %s\n' "$message" >&2
		exit 127
	fi
	exec progenes "$@"
}
