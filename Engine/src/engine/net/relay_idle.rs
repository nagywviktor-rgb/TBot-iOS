use parking_lot::Mutex;
use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
#[derive(Clone)]
pub struct Activity {
    last: Arc<Mutex<Instant>>,
    timeout: Duration,
}
impl Activity {
    pub fn new(timeout: Duration) -> Self {
        Self {
            last: Arc::new(Mutex::new(Instant::now())),
            timeout,
        }
    }
    fn touch(&self) {
        *self.last.lock() = Instant::now();
    }
    async fn wait<T>(&self, future: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(future);
        loop {
            let deadline = *self.last.lock() + self.timeout;
            match tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), future.as_mut())
                .await
            {
                Ok(value) => return Some(value),
                Err(_) => {
                    if self.last.lock().elapsed() >= self.timeout {
                        return None;
                    }
                }
            }
        }
    }
}
pub async fn pump<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    mut from: R,
    mut to: W,
    activity: Activity,
) {
    copy(&mut from, &mut to, &activity).await;
    let _ = activity.wait(to.shutdown()).await;
}
async fn copy<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    from: &mut R,
    to: &mut W,
    activity: &Activity,
) {
    let mut buffer = vec![0u8; 16384];
    loop {
        let Some(Ok(n)) = activity.wait(from.read(&mut buffer)).await else {
            return;
        };
        if n == 0 {
            return;
        }
        activity.touch();
        let mut offset = 0;
        while offset < n {
            let Some(Ok(written)) = activity.wait(to.write(&buffer[offset..n])).await else {
                return;
            };
            if written == 0 {
                return;
            }
            offset += written;
            activity.touch();
        }
    }
}
