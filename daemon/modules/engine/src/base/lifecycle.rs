use async_trait::async_trait;

/// A component that can stop the work it owns.
///
/// [`Shutdown::shutdown`] cancels ongoing work and waits for the owned tasks to finish.
/// Calling it more than once is safe.
#[async_trait]
pub trait Shutdown {
    async fn shutdown(&self);
}
