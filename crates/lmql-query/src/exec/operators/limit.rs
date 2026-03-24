//! Limit operator

use async_trait::async_trait;
use lmql_core::Result;

use crate::exec::operators::Operator;
use crate::exec::Row;

/// Operator that limits output to N rows
pub struct LimitOperator {
    input: Box<dyn Operator>,
    limit: u64,
    emitted: u64,
}

impl LimitOperator {
    pub fn new(input: Box<dyn Operator>, limit: u64) -> Self {
        Self {
            input,
            limit,
            emitted: 0,
        }
    }
}

#[async_trait]
impl Operator for LimitOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        if self.emitted >= self.limit {
            // Signal upstream to stop producing (early termination)
            self.input.cancel();
            return Ok(None);
        }

        match self.input.next_batch().await? {
            None => Ok(None),
            Some(batch) => {
                let remaining = (self.limit - self.emitted) as usize;

                if batch.len() <= remaining {
                    self.emitted += batch.len() as u64;
                    Ok(Some(batch))
                } else {
                    // We got more than we need - take only what's required
                    let truncated: Vec<Row> = batch.into_iter().take(remaining).collect();
                    self.emitted += truncated.len() as u64;
                    // Signal upstream to stop since limit is satisfied
                    self.input.cancel();
                    Ok(Some(truncated))
                }
            }
        }
    }

    fn segments_scanned(&self) -> usize {
        self.input.segments_scanned()
    }

    fn segments_skipped(&self) -> usize {
        self.input.segments_skipped()
    }

    fn is_cancelled(&self) -> bool {
        self.input.is_cancelled()
    }

    fn cancel(&mut self) {
        self.input.cancel();
    }
}
