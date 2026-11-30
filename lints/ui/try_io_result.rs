// Tests for the `try_io_result` lint.
// Adapted from Trail of Bits' Dylint, the try_io_result example's UI test (Apache-2.0 OR
// MIT; README.md, Credits). Halicarnassus swapped anyhow and thiserror for std types, so
// the test needs no dependencies.

#![allow(dead_code)]

use std::{error::Error as StdError, fmt, fs::File, io, path::PathBuf};

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    OpenFailed(PathBuf, io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(_) => write!(f, "io error"),
            Error::OpenFailed(path, _) => write!(f, "failed to open {path:?}"),
        }
    }
}

impl StdError for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Error::Io(error)
    }
}

fn main() {}

fn foo() -> Result<(), Box<dyn StdError>> {
    let _ = File::open("/nonexistent")?;
    Ok(())
}

fn foo_with_context() -> Result<(), Box<dyn StdError>> {
    let _ = File::open("/nonexistent")
        .map_err(|error| format!("could not open `/nonexistent`: {error}"))?;
    Ok(())
}

fn bar() -> Result<(), Error> {
    let _ = File::open("/nonexistent")?;
    Ok(())
}

fn bar_with_context() -> Result<(), Error> {
    let _ = File::open("/nonexistent")
        .map_err(|error| Error::OpenFailed(PathBuf::from("/nonexistent"), error))?;
    Ok(())
}

fn baz() -> io::Result<()> {
    let _ = File::open("/nonexistent")?;
    Ok(())
}
