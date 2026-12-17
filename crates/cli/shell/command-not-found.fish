# Zoi's command-not-found handler for fish: when a command is not found,
# names the package that provides it and offers to install it. Installed in
# fish's vendor_functions.d, fish loads it by itself. Set
# ZOI_COMMAND_NOT_FOUND=list to only name the package, or =off to turn it off.

function fish_command_not_found
	if set -q ZOI_COMMAND_NOT_FOUND_RUNNING; or not command -q zoi
		__fish_default_command_not_found_handler $argv
		return 127
	end
	ZOI_COMMAND_NOT_FOUND_RUNNING=1 zoi command-not-found --shell fish -- $argv
end
