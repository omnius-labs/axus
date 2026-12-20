use async_trait::async_trait;

mod task_group;

pub use task_group::TaskGroup;

/// A component that can stop the work it owns.
///
/// [`Shutdown::shutdown`] cancels ongoing work and waits for the owned tasks to finish.
/// Calling it more than once is safe.
#[async_trait]
pub trait Shutdown {
    async fn shutdown(&self);
}
