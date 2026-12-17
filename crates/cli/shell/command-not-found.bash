# Zoi's command-not-found handler for bash: when a command is not found,
# names the package that provides it and offers to install it.
# Source it from ~/.bashrc or /etc/bash.bashrc. Set ZOI_COMMAND_NOT_FOUND=list
# to only name the package, or =off to turn it off.

command_not_found_handle() {
	# Without zoi, or from inside the handler, the shell's own message.
	if [[ -n "${ZOI_COMMAND_NOT_FOUND_RUNNING-}" ]] || ! command -v zoi >/dev/null 2>&1; then
		printf 'bash: %s: command not found\n' "$1" >&2
		return 127
	fi
	ZOI_COMMAND_NOT_FOUND_RUNNING=1 zoi command-not-found --shell bash -- "$@"
}
