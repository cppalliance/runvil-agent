//! Convert local I/O failures without logging URLs or credential input.

use std::io;

use runvil_client::ErrorCode;

use crate::Error;

pub(crate) fn io_error(operation: &'static str) -> impl FnOnce(io::Error) -> Error {
    move |err| {
        Error::new(
            ErrorCode::Io,
            format!("{operation}: {}", err.kind()),
            operation,
        )
    }
}
