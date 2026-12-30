use std::{
    fmt,
    io::{self, ErrorKind, Write},
};

/// Writes to stdout. A reader such as `head` may close the pipe early, which
/// isn't an error: the rest of the output is dropped, and the command still
/// finishes.
pub fn write(output: fmt::Arguments) -> io::Result<()> {
    match io::stdout().write_fmt(output) {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

/// Replaces the standard `println!` in this crate, which panics when the
/// reader closes the pipe early.
macro_rules! println {
    ($($arg:tt)*) => {
        $crate::output::write(format_args!("{}\n", format_args!($($arg)*)))
            .expect("failed printing to stdout")
    };
}
