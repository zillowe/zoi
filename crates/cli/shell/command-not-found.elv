# Zoi's command-not-found handler for elvish: when a command is not found,
# names the package that provides it and offers to install it (then run the
# command again). Elvish has no handler for missing commands, so this is an
# edit:after-command hook, which sees the error after Elvish reports it.
# Installed in elvish's module path (/usr/share/elvish/lib), load it from
# ~/.config/elvish/rc.elv with:
#
#   use zoi-command-not-found
#
# Set ZOI_COMMAND_NOT_FOUND=list to only name the package, or =off to turn it
# off.

use re

set edit:after-command = [$@edit:after-command {|m|
	var e = $m[error]
	if (or (eq $e $nil) (has-env ZOI_COMMAND_NOT_FOUND_RUNNING) (not (has-external zoi))) {
		return
	}
	var reason = (to-string $e[reason])
	var found = [(re:find 'exec: "([^"/]+)": executable file not found' $reason)]
	if (== (count $found) 0) {
		return
	}
	var command = $found[0][groups][1][text]
	try {
		env ZOI_COMMAND_NOT_FOUND_RUNNING=1 zoi command-not-found --shell elvish --no-run -- $command
	} catch {
		# The handler's 127 is not a new error.
	}
}]
