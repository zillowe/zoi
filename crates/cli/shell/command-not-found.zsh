# Zoi's command-not-found handler for zsh: when a command is not found,
# names the package that provides it and offers to install it.
# Source it from ~/.zshrc or /etc/zsh/zshrc. Set ZOI_COMMAND_NOT_FOUND=list to
# only name the package, or =off to turn it off.

command_not_found_handler() {
	# Without zoi, or from inside the handler, the shell's own message.
	if [[ -n "${ZOI_COMMAND_NOT_FOUND_RUNNING-}" ]] || (( ! ${+commands[zoi]} )); then
		print -u2 -r -- "zsh: command not found: $1"
		return 127
	fi
	ZOI_COMMAND_NOT_FOUND_RUNNING=1 zoi command-not-found --shell zsh -- "$@"
}
