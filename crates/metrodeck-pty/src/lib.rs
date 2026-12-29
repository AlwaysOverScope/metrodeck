//! `metrodeck-pty`: Persistent, cross-platform PTY session host & binary wire protocol (`mdpty/v1`).
//!
//! Keeps interactive shell and agent PTYs alive across `metrodeck-daemon` restarts and
//! self-updates, maintains server-side VT100 screen snapshots (`plain` + `ansi`), tracks
//! OSC titles / alternate-screen / exit codes without subprocess polling, and streams live
//! raw PTY bytes over a local socket or named pipe.

pub mod client;
pub mod protocol;
pub mod server;
pub mod session;

pub use client::{
    spawn_detached_sidecar, spawn_detached_sidecar_command, AttachedEvent, AttachedSession,
    PtyClient,
};
pub use protocol::{
    CaptureResult, ClientRequest, PtySignal, ServerMessage, SessionEvent, SessionInfo,
    SpawnRequest, PROTOCOL_VERSION,
};
pub use server::{default_socket_path, run_pty_sidecar_server, PtyServer};
