//! Line-delimited JSON-RPC 2.0 IPC framing re-exported from `gh_protocol`.

pub use gh_protocol::{
    CaptureReply, HelperFrame, IpcError, LineFrameDecoder, OverlayControl, TaskOverlay,
    ANDROID_IPC_MAX_FRAME_BYTES, WINDOWS_IPC_MAX_FRAME_BYTES,
};
