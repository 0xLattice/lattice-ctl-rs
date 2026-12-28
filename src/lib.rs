//! `lattice`: runs and operates a host's node, and signs transactions.
pub mod child;
pub mod keys;
pub mod mining;
pub mod node;
pub mod operate;
#[cfg(unix)]
pub(crate) mod process;
#[cfg(unix)]
pub mod service;
pub mod transaction;
pub mod tree;

/// Ends once this process is asked to.
pub(crate) async fn stop_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {ended = tokio::signal::ctrl_c() => ended, _ = term.recv() => Ok(())}
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}
