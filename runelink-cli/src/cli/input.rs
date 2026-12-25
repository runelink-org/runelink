use std::{
    any::type_name,
    io::{self, IsTerminal, Write},
    str::FromStr,
    sync::atomic::{AtomicBool, Ordering},
};

use crate::error::CliError;

/// Set once from `--non-interactive` before any command runs. Prompts read
/// as blank input while set, and selections fail. Confirmations must treat
/// blank input as no.
static NON_INTERACTIVE: AtomicBool = AtomicBool::new(false);

pub fn set_non_interactive(non_interactive: bool) {
    NON_INTERACTIVE.store(non_interactive, Ordering::Relaxed);
}

pub fn is_non_interactive() -> bool {
    NON_INTERACTIVE.load(Ordering::Relaxed)
}

/// Whether prompts that need a terminal can be shown.
pub fn can_prompt() -> bool {
    !is_non_interactive() && io::stdin().is_terminal()
}

pub fn read_input(prompt: &str) -> io::Result<Option<String>> {
    read_input_internal(prompt, true)
}

pub fn read_password(prompt: &str) -> io::Result<Option<String>> {
    if is_non_interactive() {
        return Ok(None);
    }
    let password = rpassword::prompt_password(prompt)?;
    Ok((!password.is_empty()).then_some(password))
}

pub fn read_input_preserving_whitespace(
    prompt: &str,
) -> io::Result<Option<String>> {
    read_input_internal(prompt, false)
}

/// Reads a password to set from the first line of stdin, or prompts for it.
pub fn read_new_password(from_stdin: bool) -> Result<String, CliError> {
    if from_stdin {
        return read_secret_stdin("--password-stdin");
    }
    read_password("Password: ")?.ok_or_else(|| {
        CliError::InvalidArgument(
            "Password is required. Pass --password-stdin to read it from \
             stdin."
                .into(),
        )
    })
}

/// Reads a password or token from the first line of stdin, for `flag`.
pub fn read_secret_stdin(flag: &str) -> Result<String, CliError> {
    if io::stdin().is_terminal() {
        return Err(CliError::InvalidArgument(format!(
            "{flag} needs its value piped to stdin."
        )));
    }
    let mut buf = String::new();
    io::stdin().read_line(&mut buf)?;
    let line = buf.strip_suffix('\n').unwrap_or(&buf);
    let password = line.strip_suffix('\r').unwrap_or(line);
    if password.is_empty() {
        return Err(CliError::InvalidArgument(
            "Nothing provided on stdin.".into(),
        ));
    }
    Ok(password.into())
}

fn read_input_internal(prompt: &str, trim: bool) -> io::Result<Option<String>> {
    if is_non_interactive() {
        return Ok(None);
    }
    let mut stderr = io::stderr();
    let stdin = io::stdin();

    stderr.write_all(prompt.as_bytes())?;
    stderr.flush()?;

    let mut buf = String::new();
    stdin.read_line(&mut buf)?;
    eprintln!();

    let raw = buf.trim_end_matches(['\n', '\r']);

    if raw.is_empty() {
        Ok(None)
    } else if trim {
        Ok(Some(raw.trim().into()))
    } else {
        Ok(Some(raw.into()))
    }
}

/// Asks a yes or no question that defaults to no.
pub fn confirm(prompt: &str) -> io::Result<bool> {
    let answer = read_input(&format!("{prompt} [y/N]: "))?;
    Ok(answer.is_some_and(|answer| {
        answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes")
    }))
}

/// The error for input that `flags` would provide, when prompts are disabled.
pub fn missing_argument(flags: &str) -> CliError {
    CliError::InvalidArgument(format!(
        "Missing {flags}. Prompts are disabled by --non-interactive."
    ))
}

/// Returns `arg`, or prompts for the value that the `flag` argument would
/// provide.
pub fn unwrap_or_prompt<T: FromStr>(
    arg: Option<T>,
    prompt: &str,
    flag: &str,
) -> Result<T, CliError> {
    if let Some(arg) = arg {
        Ok(arg)
    } else if is_non_interactive() {
        Err(missing_argument(flag))
    } else {
        read_input(format!("{}: ", prompt).as_str())?
            .ok_or_else(|| {
                CliError::InvalidArgument(format!("{} is required.", prompt))
            })?
            .parse::<T>()
            .map_err(|_| {
                CliError::InvalidArgument(format!(
                    "Invalid {} input.",
                    type_name::<T>()
                ))
            })
    }
}
