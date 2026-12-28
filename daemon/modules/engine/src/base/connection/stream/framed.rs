use std::{sync::Arc, time::Duration};

use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::Mutex as TokioMutex,
};

use omnius_core_omnikit::service::connection::codec::{FramedReceiver, FramedRecv, FramedSend, FramedSender};

#[derive(Clone)]
pub struct FramedStream {
    pub receiver: Arc<TokioMutex<dyn FramedRecv + Send + Unpin>>,
    pub sender: Arc<TokioMutex<dyn FramedSend + Send + Unpin>>,
}

impl FramedStream {
    pub fn new<R, W>(reader: R, writer: W, max_frame_length: usize) -> Self
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let receiver = Arc::new(TokioMutex::new(FramedReceiver::new(reader, max_frame_length)));
        let sender = Arc::new(TokioMutex::new(FramedSender::new(writer, max_frame_length)));
        Self { receiver, sender }
    }

    /// Makes a receive fail when no frame arrives within `timeout` of the last received frame, counting from now.
    pub async fn set_receive_idle_timeout(&self, timeout: Duration) {
        self.receiver.lock().await.set_idle_timeout(timeout);
    }

    pub async fn set_max_frame_length(&self, max_frame_length: usize) {
        self.receiver.lock().await.set_max_frame_length(max_frame_length);
        self.sender.lock().await.set_max_frame_length(max_frame_length);
    }
}
