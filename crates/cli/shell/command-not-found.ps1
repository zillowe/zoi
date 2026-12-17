# Zoi's command-not-found handler for PowerShell: when a command is not
# found, names the package that provides it and offers to install it.
# Dot-source it from your profile ($PROFILE):
#
#   . /usr/share/zoi/command-not-found.ps1
#
# Set ZOI_COMMAND_NOT_FOUND=list to only name the package, or =off to turn it
# off.

$ExecutionContext.InvokeCommand.CommandNotFoundAction = {
    param([string]$Name, [System.Management.Automation.CommandLookupEventArgs]$EventArgs)

    # Only commands typed at the prompt, not lookups from inside scripts, and
    # not from inside the handler or without zoi.
    if ($EventArgs.CommandOrigin -ne 'Runspace' -or $env:ZOI_COMMAND_NOT_FOUND_RUNNING -or
        -not (Get-Command -Name zoi -CommandType Application -ErrorAction Ignore)) {
        return
    }
    # Zoi says the command was not found, and runs it once installed.
    $EventArgs.StopSearch = $true
    $EventArgs.CommandScriptBlock = {
        $env:ZOI_COMMAND_NOT_FOUND_RUNNING = '1'
        try {
            & zoi command-not-found --shell powershell -- $Name @args
        } finally {
            Remove-Item -Path Env:ZOI_COMMAND_NOT_FOUND_RUNNING -ErrorAction Ignore
        }
    }.GetNewClosure()
}
