//! Span receiver for ingestion
//!
//! Placeholder for OTLP/gRPC receiver implementation.

use lmql_core::{Result, Span};
use tokio::sync::mpsc;

/// Span receiver
pub struct SpanReceiver {
    /// Channel for receiving spans
    rx: mpsc::Receiver<Vec<Span>>,
}

/// Span sender (used by OTLP receiver)
pub struct SpanSender {
    tx: mpsc::Sender<Vec<Span>>,
}

impl SpanReceiver {
    /// Create a new receiver/sender pair
    pub fn new(buffer_size: usize) -> (Self, SpanSender) {
        let (tx, rx) = mpsc::channel(buffer_size);
        (Self { rx }, SpanSender { tx })
    }

    /// Receive the next batch of spans
    pub async fn recv(&mut self) -> Option<Vec<Span>> {
        self.rx.recv().await
    }
}

impl SpanSender {
    /// Send a batch of spans
    pub async fn send(&self, spans: Vec<Span>) -> Result<()> {
        self.tx
            .send(spans)
            .await
            .map_err(|_| lmql_core::Error::IngestBackpressure)?;
        Ok(())
    }

    /// Check if the channel is closed
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_span_receiver() {
        let (mut rx, tx) = SpanReceiver::new(10);

        let spans = vec![Span::new("test", "project")];
        tx.send(spans.clone()).await.unwrap();

        let received = rx.recv().await.unwrap();
        assert_eq!(received.len(), 1);
    }
}
