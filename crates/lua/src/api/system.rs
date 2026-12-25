use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mlua::{self, Lua, Table, Value};

/// Quotes a value for a POSIX shell using single quotes.
///
/// Inside single quotes nothing is expanded (`$`, backticks, `\`), so the
/// only character needing care is `'` itself, which is written as `'\''`.
pub(crate) fn sh_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Reports whether `name` is safe to use as an environment variable name in a
/// generated `export`/`$env:` statement.
fn is_valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Appends a statement that sets environment variable `name` to `value` in the
/// session shell, quoting the value so it is never expanded.
fn push_env_assignment(env_cmds: &mut String, name: &str, value: &str) {
    if !is_valid_env_name(name) {
        return;
    }
    if cfg!(target_os = "windows") {
        let value = zoi_core::utils::powershell_quote(value);
        let _ = writeln!(env_cmds, "$env:{name} = {value}");
    } else {
        let _ = writeln!(env_cmds, "export {name}={}", sh_single_quote(value));
    }
}

/// Starts a build shell without the secrets in Zoi's own environment (see
/// [`zoi_core::utils::is_secret_env_name`]): the signing passphrase, CI
/// tokens and the like never reach package code.
trait EnvClearSecrets {
    /// Removes every secret-looking variable from the command's
    /// environment.
    fn env_clear_secrets(&mut self) -> &mut Self;
}

impl EnvClearSecrets for Command {
    fn env_clear_secrets(&mut self) -> &mut Self {
        for (name, _) in std::env::vars_os() {
            if zoi_core::utils::is_secret_env_name(&name.to_string_lossy()) {
                self.env_remove(name);
            }
        }
        self
    }
}

/// Configuration for the Lua shell session.
pub struct ShellSessionConfig {
    /// Whether command output should be silenced.
    pub quiet: Arc<AtomicBool>
}

/// Represents an active shell process used for executing commands from Lua.
struct InnerSession {
    /// The handle to the child shell process.
    child: Child,
    /// Where the shell reads the commands from: its standard input, or a
    /// pipe of its own (see [`powershell_session`]).
    stdin: Box<dyn std::io::Write + Send>,
    /// The buffered standard output stream for the child process.
    stdout: BufReader<ChildStdout>,
    /// The shared buffer for capturing standard error.
    stderr_buffer: Arc<Mutex<String>>,
    /// A unique string used to identify the end of a command's output.
    sentinel: String,
    /// The same for its error output, followed by the command's number.
    stderr_sentinel: String,
    /// The number of the last command.
    command_number: u64,
    /// The numbers of the commands whose error output was read to its end.
    stderr_done: Receiver<u64>
}

/// How long to wait for the end of a command's error output, which only
/// fails to come when the command redirected the session's stderr or ended
/// the session.
const STDERR_WAIT: Duration = Duration::from_secs(2);

impl InnerSession {
    /// Waits until everything the current command wrote to stderr is in the
    /// buffer: another thread reads it.
    fn wait_for_stderr(&self) {
        let deadline = Instant::now() + STDERR_WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.stderr_done.recv_timeout(left) {
                // The end of an earlier command's, which came late.
                Ok(number) if number < self.command_number => {}
                _ => return
            }
        }
    }
}

/// Reads the next line of a command's output into `line`, whatever its
/// encoding: a byte that is not UTF-8 becomes a replacement character.
/// Returns `false` at the end of the output.
fn read_output_line(
    reader: &mut impl BufRead,
    line: &mut String
) -> std::io::Result<bool> {
    let mut bytes = Vec::new();
    let read = reader.read_until(b'\n', &mut bytes)?;
    line.clear();
    line.push_str(&String::from_utf8_lossy(&bytes));
    Ok(read > 0)
}

impl Drop for InnerSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Set as app data of a [`Lua`] whose script changes the system (a package's
/// `uninstall()`), not one that builds: the commands of its `cmd` finish even
/// when the terminal is closed or Ctrl+C is typed.
pub struct ChangesSystem;

/// A wrapper around `InnerSession` providing thread-safe access.
struct ShellSession {
    /// The inner session state, protected by a mutex.
    inner: Mutex<InnerSession>,
    /// Whether command output should be silenced.
    quiet: Arc<AtomicBool>
}

impl ShellSession {
    /// Creates a new `ShellSession` within the specified build directory.
    fn new(
        lua: &Lua,
        build_dir: &str,
        quiet: Arc<AtomicBool>
    ) -> Result<Self, anyhow::Error> {
        let sentinel =
            format!("---ZOI_CMD_COMPLETE_{}---", uuid::Uuid::new_v4());
        let stderr_sentinel =
            format!("---ZOI_CMD_STDERR_{}---", uuid::Uuid::new_v4());

        // The pipe `PowerShell` reads its commands from.
        let pipe = format!("zoi-{}", uuid::Uuid::new_v4());
        let mut child = if cfg!(target_os = "windows") {
            Command::new("pwsh")
                .arg("-NoProfile")
                .arg("-NonInteractive")
                .arg("-Command")
                .arg(powershell_session(&pipe))
                .env_clear_secrets()
                .current_dir(build_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?
        } else {
            let mut command = Command::new("bash");
            command
                .arg("--noprofile")
                .arg("--norc")
                .env_clear_secrets()
                .current_dir(build_dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if lua.app_data_ref::<ChangesSystem>().is_some() {
                zoi_core::process::outlive_terminal(&mut command);
            }
            command.spawn()?
        };

        let mut stdin: Box<dyn std::io::Write + Send> = match child.stdin.take()
        {
            Some(stdin) => Box::new(stdin),
            None => Box::new(open_pipe(&mut child, &pipe)?)
        };
        let stdout =
            BufReader::new(child.stdout.take().expect("Failed to open stdout"));
        let stderr = child.stderr.take().expect("Failed to open stderr");

        let stderr_buffer = Arc::new(Mutex::new(String::new()));
        let buffer_clone = Arc::clone(&stderr_buffer);
        let quiet_clone = Arc::clone(&quiet);
        let end_mark = stderr_sentinel.clone();
        let (done, stderr_done) = mpsc::channel();

        // Spawn a thread to consume stderr continuously
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            while read_output_line(&mut reader, &mut line).unwrap_or(false) {
                let (output, number) = match line.split_once(&end_mark) {
                    Some((output, number)) => {
                        (output, number.trim().parse::<u64>().ok())
                    }
                    None => (line.as_str(), None)
                };
                if !output.is_empty() {
                    if !quiet_clone.load(Ordering::Relaxed) {
                        eprint!("{output}");
                        let _ = std::io::stderr().flush();
                    }
                    if let Ok(mut buf) = buffer_clone.lock() {
                        buf.push_str(output);
                    }
                }
                if let Some(number) = number {
                    let _ = done.send(number);
                }
            }
        });

        // Inject Zoi environment variables
        let mut env_cmds = String::new();
        let globals = lua.globals();

        let vars = [
            ("BUILD_TYPE", "BUILD_TYPE"),
            ("SUBPKG", "SUBPKG"),
            ("PKGLUADIR", "PKGLUADIR")
        ];

        for (lua_name, env_name) in vars {
            if let Ok(val) = globals.get::<String>(lua_name) {
                push_env_assignment(&mut env_cmds, env_name, &val);
            }
        }

        // BUILD_DIR and STAGING_DIR come from the Rust-side environment state,
        // not from (script-writable) Lua globals.
        push_env_assignment(&mut env_cmds, "BUILD_DIR", build_dir);
        if let Some(staging_dir) = super::opt_staging_dir(lua) {
            push_env_assignment(&mut env_cmds, "STAGING_DIR", &staging_dir);
        }

        // Also resolve PKGLUADIR from LOCATION table if not set in globals
        if let Ok(loc) = globals.get::<Table>("LOCATION")
            && let Ok(pkg_dir) = loc.get::<String>("PKGLUADIR")
        {
            push_env_assignment(&mut env_cmds, "PKGLUADIR", &pkg_dir);
        }

        // `ROOT` is where files are staged during a build (`LOCATION.ROOT`).
        // It is a shell variable, not exported: build systems such as make
        // read the environment and some give `ROOT` a meaning of their own.
        if let Ok(loc) = globals.get::<Table>("LOCATION")
            && let Ok(root) = loc.get::<String>("ROOT")
        {
            if cfg!(target_os = "windows") {
                let quoted = zoi_core::utils::powershell_quote(&root);
                let _ = writeln!(env_cmds, "$ROOT = {quoted}");
            } else {
                let _ = writeln!(env_cmds, "ROOT={}", sh_single_quote(&root));
            }
        }

        // The build flags, which the user's own environment overrides (the
        // Rust side leaves those variables out).
        if let Some(build_env) = lua.app_data_ref::<super::BuildEnv>() {
            for (name, value) in &build_env.vars {
                push_env_assignment(&mut env_cmds, name, value);
            }
        }

        // Allow GNU autotools builds to run as root in containerized CI
        // environments
        if cfg!(target_os = "windows") {
            let _ = writeln!(env_cmds, "$env:FORCE_UNSAFE_CONFIGURE = '1'");
        } else {
            let _ = writeln!(env_cmds, "export FORCE_UNSAFE_CONFIGURE='1'");
        }

        // Handle SYSTEM and ZOI tables
        let tables = [("SYSTEM", "SYSTEM_"), ("ZOI", "ZOI_")];
        for (table_name, prefix) in tables {
            if let Ok(table) = globals.get::<Table>(table_name) {
                for (k, v) in table.pairs::<String, Value>().flatten() {
                    let val_str = match v {
                        Value::String(s) => s
                            .to_str()
                            .map_err(|e| anyhow::anyhow!(e.to_string()))?
                            .to_string(),
                        Value::Integer(i) => i.to_string(),
                        Value::Number(n) => n.to_string(),
                        Value::Boolean(b) => b.to_string(),
                        _ => continue
                    };
                    let k_upper = k.to_uppercase();
                    push_env_assignment(
                        &mut env_cmds,
                        &format!("{prefix}{k_upper}"),
                        &val_str
                    );
                }
            }
        }

        stdin.write_all(session_assignments(env_cmds).as_bytes())?;
        stdin.flush()?;

        Ok(Self {
            inner: Mutex::new(InnerSession {
                child,
                stdin,
                stdout,
                stderr_buffer,
                sentinel,
                stderr_sentinel,
                command_number: 0,
                stderr_done
            }),
            quiet
        })
    }
}

/// Exports the variable `name` to the shell `cmd` runs in (see
/// [`super::BuildEnv`]): the one running already and those started later.
///
/// # Errors
///
/// Returns an error if the running shell cannot be told.
///
/// # Panics
///
/// Panics if the internal shell session mutex is poisoned.
pub fn set_build_variable(
    lua: &Lua,
    name: &str,
    value: &str
) -> Result<(), anyhow::Error> {
    let mut build_env =
        lua.remove_app_data::<super::BuildEnv>().unwrap_or_default();
    build_env.vars.retain(|(existing, _)| existing != name);
    build_env.vars.push((name.to_string(), value.to_string()));
    lua.set_app_data(build_env);

    if let Some(session) = lua.app_data_ref::<ShellSession>() {
        let mut inner = session.inner.lock().expect("lock poisoned");
        // One that ended is replaced by the next `cmd`, with the variable.
        if matches!(inner.child.try_wait(), Ok(None)) {
            let mut assignment = String::new();
            push_env_assignment(&mut assignment, name, value);
            inner
                .stdin
                .write_all(session_assignments(assignment).as_bytes())?;
            inner.stdin.flush()?;
        }
    }
    Ok(())
}

/// Sets whether the shell session in the Lua environment should run quietly.
pub fn set_session_quiet(lua: &Lua, quiet: bool) {
    if let Some(config) = lua.app_data_ref::<ShellSessionConfig>() {
        config.quiet.store(quiet, Ordering::Relaxed);
    }
    if let Some(session) = lua.app_data_ref::<ShellSession>() {
        session.quiet.store(quiet, Ordering::Relaxed);
    }
}

/// Options accepted by `cmd` as its second argument.
#[derive(Default)]
struct CmdOptions {
    /// Overrides the session's quiet setting for this call.
    quiet: Option<bool>,
    /// Runs the script with `set -e` and raises a Lua error when it fails.
    check: bool,
    /// Environment variables set for this call only.
    env: Vec<(String, String)>
}

impl CmdOptions {
    /// Reads `cmd`'s second argument: a boolean (quiet) or an options table
    /// `{ quiet = bool, check = bool, env = { NAME = value } }`.
    fn parse(opts: Option<&Value>) -> mlua::Result<Self> {
        let table = match opts {
            None | Some(Value::Nil) => return Ok(Self::default()),
            Some(Value::Boolean(quiet)) => {
                return Ok(Self {
                    quiet: Some(*quiet),
                    ..Self::default()
                });
            }
            Some(Value::Table(table)) => table,
            Some(other) => {
                return Err(mlua::Error::RuntimeError(format!(
                    "cmd: options must be a boolean or a table, got {}",
                    other.type_name()
                )));
            }
        };
        let mut env = Vec::new();
        if let Some(vars) = table.get::<Option<Table>>("env")? {
            for pair in vars.pairs::<String, Value>() {
                let (name, value) = pair?;
                if !is_valid_env_name(&name) {
                    return Err(mlua::Error::RuntimeError(format!(
                        "cmd: invalid environment variable name '{name}'"
                    )));
                }
                let value = match value {
                    Value::String(s) => s.to_str()?.to_string(),
                    Value::Integer(i) => i.to_string(),
                    Value::Number(n) => n.to_string(),
                    Value::Boolean(b) => b.to_string(),
                    other => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "cmd: env value for '{name}' must be a string, \
                             number or boolean, got {}",
                            other.type_name()
                        )));
                    }
                };
                env.push((name, value));
            }
        }
        // Stable order, so the generated script does not depend on Lua's
        // table iteration order.
        env.sort();
        Ok(Self {
            quiet: table.get::<Option<bool>>("quiet")?,
            check: table.get::<Option<bool>>("check")?.unwrap_or(false),
            env
        })
    }

    /// The script sent to a POSIX shell. With `check` or `env` it runs in a
    /// subshell, so `set -e`, the variables and any `cd` stay inside it and
    /// a failure cannot end the session.
    fn posix_script(&self, command: &str) -> String {
        if !self.check && self.env.is_empty() {
            return command.to_string();
        }
        let mut script = String::from("(\n");
        if self.check {
            script.push_str("set -e\n");
        }
        for (name, value) in &self.env {
            push_env_assignment(&mut script, name, value);
        }
        script.push_str(command);
        script.push_str("\n)");
        script
    }

    /// What is sent to the `PowerShell` session: a line that runs `command`,
    /// and one that prints `stderr_end` to stderr, then `sentinel` followed
    /// by the exit code. The second also runs when `command` throws, which
    /// ends the line it is on.
    ///
    /// The code is that of the last program that failed, or 1 when `command`
    /// is no valid script, throws or ends with a failed cmdlet.
    fn powershell_script(
        &self,
        command: &str,
        sentinel: &str,
        stderr_end: &str
    ) -> String {
        let mut body = String::new();
        if self.check {
            body.push_str(
                "$ErrorActionPreference = \
                 'Stop'\n$PSNativeCommandUseErrorActionPreference = $true\n"
            );
        }
        // `$env:` is process-wide, so the previous values are restored.
        if !self.env.is_empty() {
            let names = self
                .env
                .iter()
                .map(|(name, _)| format!("'{name}'"))
                .collect::<Vec<_>>()
                .join(",");
            let _ = write!(
                body,
                "$__zoiSaved = @{{}}\nforeach ($__k in @({names})) {{ \
                 $__zoiSaved[$__k] = \
                 [Environment]::GetEnvironmentVariable($__k) }}\ntry {{\n"
            );
            for (name, value) in &self.env {
                push_env_assignment(&mut body, name, value);
            }
        }
        let _ = write!(body, "{command}\n$global:__zoiOk = $?\n");
        if !self.env.is_empty() {
            body.push_str(
                "} finally { foreach ($__k in $__zoiSaved.Keys) { \
                 [Environment]::SetEnvironmentVariable($__k, \
                 $__zoiSaved[$__k]) } }\n"
            );
        }

        let block = powershell_block(&body);
        let mut run = format!(
            "$__zoiBody = {block}; if ($__zoiBody) {{ & $__zoiBody; $__zoiRan \
             = $true }}"
        );
        if self.check {
            run = format!(
                "try {{ {run} }} catch {{ [Console]::Error.WriteLine($_) }}"
            );
        }
        format!(
            "$global:LASTEXITCODE = 0; $__zoiOk = $true; $__zoiRan = $false; \
             $__zoiBody = $null; {run}\n$__zoiCode = if ($LASTEXITCODE) {{ \
             $LASTEXITCODE }} elseif ($__zoiRan -and $__zoiOk) {{ 0 }} else \
             {{ 1 }}; [Console]::Error.WriteLine('{stderr_end}'); \
             \"{sentinel} $__zoiCode\"\n"
        )
    }
}

/// The script of a `PowerShell` session: it runs every line it reads from the
/// named pipe `pipe`, until that is closed.
///
/// The programs it starts have its stdin. If the commands came from there, one
/// that reads it would swallow those that follow, and Zoi would wait forever.
fn powershell_session(pipe: &str) -> String {
    format!(
        "$__zoiPipe = [IO.Pipes.NamedPipeServerStream]::new('{pipe}', \
         [IO.Pipes.PipeDirection]::In, 1, \
         [IO.Pipes.PipeTransmissionMode]::Byte, \
         [IO.Pipes.PipeOptions]::CurrentUserOnly); \
         $__zoiPipe.WaitForConnection(); $__zoiLines = \
         [IO.StreamReader]::new($__zoiPipe); while ($null -ne ($__zoiLine = \
         $__zoiLines.ReadLine())) {{ try {{ . \
         ([ScriptBlock]::Create($__zoiLine)) | Out-Default }} catch {{ \
         [Console]::Error.WriteLine($_) }} }}"
    )
}

/// Opens the named pipe `name` that `child` makes when it has started.
///
/// # Errors
///
/// Returns an error if the child ends before, or the pipe cannot be opened.
fn open_pipe(child: &mut Child, name: &str) -> std::io::Result<std::fs::File> {
    let path = format!(r"\\.\pipe\{name}");
    loop {
        match std::fs::OpenOptions::new().write(true).open(&path) {
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && child.try_wait()?.is_none() =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            opened => return opened
        }
    }
}

/// A `PowerShell` expression, on one line, for the script block `script`: a
/// session (see [`powershell_session`]) runs one line at a time.
fn powershell_block(script: &str) -> String {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(script);
    format!(
        "([ScriptBlock]::Create([Text.Encoding]::UTF8.\
         GetString([Convert]::FromBase64String('{encoded}'))))"
    )
}

/// The assignments `script` (see [`push_env_assignment`]) as they are sent
/// to the session's shell.
fn session_assignments(script: String) -> String {
    if cfg!(target_os = "windows") {
        format!(". {}\n", powershell_block(&script))
    } else {
        script
    }
}

/// How many of the last output lines of a failed quiet command are shown.
const QUIET_FAILURE_LINES: usize = 100;

/// The message of the Lua error a failed checked command raises. The output
/// of a quiet command has not been shown, so its last lines are included:
/// many tools (Meson, Ninja) report their errors on stdout.
fn failure_message(
    exit_code: i32,
    quiet: bool,
    stdout: &str,
    stderr: &str
) -> String {
    let mut message = format!("command failed with exit code {exit_code}");
    if quiet && !stdout.trim().is_empty() {
        let lines: Vec<&str> = stdout.trim_end().lines().collect();
        let skipped = lines.len().saturating_sub(QUIET_FAILURE_LINES);
        message.push_str("\nlast lines of its output:");
        for line in lines.iter().skip(skipped) {
            message.push('\n');
            message.push_str(line);
        }
    }
    message.push('\n');
    message.push_str(stderr.trim_end());
    message
}

/// Exposes system command and patching utilities to the Lua environment.
///
/// `cmd(script, opts)` runs `script` in a shell session that persists for the
/// whole Lua environment, so a plain `cd` carries over to the next call.
/// `opts` is a boolean (quiet) or a table with `quiet`, `check` (`set -e` and
/// a Lua error on failure) and `env` (variables for this call only).
///
/// # Errors
///
/// Returns an error if the `cmd` function cannot be registered in the Lua
/// globals.
///
/// # Panics
///
/// Panics if the internal shell session mutex is poisoned.
pub fn add_cmd_util(lua: &Lua, quiet: bool) -> Result<(), mlua::Error> {
    let session_config = ShellSessionConfig {
        quiet: Arc::new(AtomicBool::new(quiet))
    };
    let _ = lua.set_app_data(session_config);

    let cmd_fn = lua.create_function(
        move |lua, (command, opts): (String, Option<Value>)| {
            let build_dir = super::build_dir(lua)?;
            let options = CmdOptions::parse(opts.as_ref())?;

            // A command such as `exit` ends the session. The next call then
            // starts a fresh one; the command itself is never run twice.
            let session_is_dead =
                lua.app_data_ref::<ShellSession>().is_none_or(|session| {
                    let mut inner =
                        session.inner.lock().expect("lock poisoned");
                    inner.child.try_wait().map_or(true, |s| s.is_some())
                });
            if session_is_dead {
                let quiet_flag =
                    lua.app_data_ref::<ShellSessionConfig>().map_or_else(
                        || Arc::new(AtomicBool::new(quiet)),
                        |c| Arc::clone(&c.quiet)
                    );
                let session = ShellSession::new(lua, &build_dir, quiet_flag)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                lua.set_app_data(session);
            }

            let session = lua
                .app_data_ref::<ShellSession>()
                .expect("ShellSession missing from app_data");
            let cmd_quiet = options
                .quiet
                .unwrap_or_else(|| session.quiet.load(Ordering::Relaxed));

            let mut inner = session.inner.lock().expect("lock poisoned");

            if !cmd_quiet {
                println!("Executing: {command}");
            }

            // Clear stderr buffer before running command
            if let Ok(mut buf) = inner.stderr_buffer.lock() {
                buf.clear();
            }

            inner.command_number += 1;
            let number = inner.command_number;
            let sentinel = inner.sentinel.clone();
            let stderr_sentinel = inner.stderr_sentinel.clone();
            // The session reads its script from stdin, so the command gets
            // /dev/null instead: a program that reads stdin (a test calling
            // `jq` with no input file, say) would otherwise swallow the
            // sentinel line queued behind the command, and the build would
            // wait for it forever.
            let cmd_text = if cfg!(target_os = "windows") {
                options.powershell_script(
                    &command,
                    &sentinel,
                    &format!("{stderr_sentinel} {number}")
                )
            } else {
                // The mark is printed in two pieces, so the trace of a
                // session with `set -x` does not contain it.
                let (head, tail) = stderr_sentinel.split_at(8);
                format!(
                    "{{\n{}\n}} </dev/null\n__zoi_status=$?\nprintf '%s%s \
                     %d\\n' '{head}' '{tail}' {number} >&2\nprintf \"\\n%s \
                     %d\\n\" {sentinel:?} \"$__zoi_status\"\n",
                    options.posix_script(&command)
                )
            };
            inner
                .stdin
                .write_all(cmd_text.as_bytes())
                .and_then(|()| inner.stdin.flush())
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;

            let mut stdout_accum = String::new();
            let mut line = String::new();
            let mut exit_code = None;
            loop {
                let more = read_output_line(&mut inner.stdout, &mut line)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                if !more {
                    break;
                }
                // Here when the command sent the session's stderr to stdout.
                if let Some((output, _)) = line.split_once(&stderr_sentinel) {
                    line = output.to_string();
                }

                if let Some((out_part, rest)) = line.split_once(&sentinel) {
                    stdout_accum.push_str(out_part);
                    if !cmd_quiet && !out_part.is_empty() {
                        print!("{out_part}");
                        let _ = std::io::stdout().flush();
                    }
                    exit_code = Some(rest.trim().parse::<i32>().unwrap_or(0));
                    break;
                }
                stdout_accum.push_str(&line);
                if !cmd_quiet {
                    print!("{line}");
                    let _ = std::io::stdout().flush();
                }
            }

            // No sentinel: the command ended the shell. Its exit status is
            // the command's result.
            let exit_code = match exit_code {
                Some(code) => code,
                None => inner
                    .child
                    .wait()
                    .ok()
                    .and_then(|status| status.code())
                    .unwrap_or(1)
            };

            inner.wait_for_stderr();
            // Retrieve captured stderr
            let stderr = inner
                .stderr_buffer
                .lock()
                .map(|b| b.clone())
                .unwrap_or_default();

            if exit_code != 0 {
                if options.check {
                    return Err(mlua::Error::RuntimeError(failure_message(
                        exit_code,
                        cmd_quiet,
                        &stdout_accum,
                        &stderr
                    )));
                }
                if !cmd_quiet {
                    eprintln!(
                        "[cmd] Command failed with exit code: {exit_code}"
                    );
                }
            }

            Ok((stdout_accum.trim_end().to_string(), stderr, exit_code))
        }
    )?;
    lua.globals().set("cmd", cmd_fn)?;

    let set_quiet_fn = lua.create_function(|lua, quiet: bool| {
        set_session_quiet(lua, quiet);
        Ok(())
    })?;
    lua.globals().set("set_quiet", set_quiet_fn)?;

    Ok(())
}

/// Adds the `zpatch` function to the Lua environment for applying patches.
///
/// # Errors
///
/// Returns an error if the `zpatch` function cannot be registered in the Lua
/// globals.
pub fn add_zpatch(lua: &Lua, quiet: bool) -> Result<(), mlua::Error> {
    let zpatch_fn = lua.create_function(
        move |lua, (patch_file, strip): (String, Option<u32>)| {
            let build_dir = super::build_dir(lua)?;
            let strip_level = strip.unwrap_or(1);

            if !quiet {
                println!("Applying patch: {patch_file}");
            }

            let output = std::process::Command::new("patch")
                .arg(format!("-p{strip_level}"))
                .arg("-i")
                .arg(&patch_file)
                .current_dir(&build_dir)
                .output();

            match output {
                Ok(out) => {
                    if !out.status.success() {
                        // GNU patch names the hunks that failed on stdout.
                        let mut output = String::new();
                        for text in [&out.stdout, &out.stderr] {
                            output.push_str(&String::from_utf8_lossy(text));
                        }
                        return Err(mlua::Error::RuntimeError(format!(
                            "patch failed: {}",
                            output.trim_end()
                        )));
                    }
                    if !quiet {
                        println!("Successfully applied patch {patch_file}");
                    }
                    Ok(())
                }
                Err(e) => Err(mlua::Error::RuntimeError(format!(
                    "Failed to execute patch command: {e}"
                )))
            }
        }
    )?;
    lua.globals().set("zpatch", zpatch_fn)?;
    Ok(())
}

/// What is sent to a `PowerShell` session.
#[cfg(test)]
mod tests {
    use super::*;

    /// The session runs what it is sent line by line.
    #[test]
    fn powershell_gets_every_command_on_one_line() {
        for (check, env) in [
            (false, Vec::new()),
            (true, Vec::new()),
            (true, vec![("NAME".to_string(), "two\nlines".to_string())])
        ] {
            let options = CmdOptions {
                quiet: None,
                check,
                env
            };
            let script =
                options.powershell_script("echo 'é'\necho two", "END", "ERR");
            assert_eq!(script.lines().count(), 2, "{script}");
            assert!(script.ends_with('\n') && script.is_ascii(), "{script}");
        }
    }
}
