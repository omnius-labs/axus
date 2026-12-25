use std::{sync::Arc, time::Duration};

use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::Mutex as TokioMutex,
};

use omnius_core_omnikit::service::connection::codec::{DeadlineReceiver, FramedReceiver, FramedRecv, FramedSend, FramedSender, ReceiveDeadline};

#[derive(Clone)]
pub struct FramedStream {
    pub receiver: Arc<TokioMutex<dyn FramedRecv + Send + Unpin>>,
    pub sender: Arc<TokioMutex<dyn FramedSend + Send + Unpin>>,
    receive_deadline: ReceiveDeadline,
}

impl FramedStream {
    pub fn new<R, W>(reader: R, writer: W, max_frame_length: usize) -> Self
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let receive_deadline = ReceiveDeadline::default();
        let receiver = Arc::new(TokioMutex::new(DeadlineReceiver::new(
            FramedReceiver::new(reader, max_frame_length),
            receive_deadline.clone(),
        )));
        let sender = Arc::new(TokioMutex::new(FramedSender::new(writer, max_frame_length)));
        Self {
            receiver,
            sender,
            receive_deadline,
        }
    }

    /// Makes a receive fail when no frame arrives within `timeout` of the last received frame, counting from now.
    pub fn set_receive_timeout(&self, timeout: Duration) {
        self.receive_deadline.set(timeout);
    }

    /// Whether the error is a receive that exceeded the deadline of `set_receive_timeout`.
    pub fn is_receive_timeout(error: &(dyn std::error::Error + 'static)) -> bool {
        ReceiveDeadline::is_timeout(error)
    }

    pub async fn set_max_frame_length(&self, max_frame_length: usize) {
        self.receiver.lock().await.set_max_frame_length(max_frame_length);
        self.sender.lock().await.set_max_frame_length(max_frame_length);
    }
}
