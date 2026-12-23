//! Native Helper/APK IPC boundary (Windows Named Pipe + Android Abstract LocalSocket/TCP).

pub mod android_socket;
pub mod framing;
pub mod native_state;
pub mod native_state_models;
pub mod requests;
pub mod transport;
pub mod transport_models;
pub mod windows_helper;
pub mod windows_helper_models;
pub mod windows_pipe;

pub use android_socket::*;
pub use framing::*;
pub use native_state_models::*;
pub use requests::*;
pub use transport::*;
pub use transport_models::*;
pub use windows_helper::*;
pub use windows_helper_models::*;
pub use windows_pipe::*;
