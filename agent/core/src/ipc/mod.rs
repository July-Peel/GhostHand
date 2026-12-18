//! Native Helper/APK IPC boundary (Windows Named Pipe + Android Abstract LocalSocket/TCP).

pub mod android_socket;
pub mod framing;
pub mod requests;
pub mod windows_pipe;

pub use android_socket::*;
pub use framing::*;
pub use requests::*;
pub use windows_pipe::*;
