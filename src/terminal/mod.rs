//! Console I/O, frame timing, input, and terminal rendering support.

pub(crate) mod console;
#[cfg(windows)]
pub(crate) mod encoding;
pub(crate) mod graphics;
pub(crate) mod navigation;
pub(crate) mod pointer;
pub(crate) mod refresh;
