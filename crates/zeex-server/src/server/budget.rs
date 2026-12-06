use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub const MAX_INFLIGHT_RESPONSE_BYTES: usize = 48 * 1024 * 1024;
pub const MAX_CONCURRENT_CONNECTIONS: usize = 64;

const RESPONSE_BUDGET_UNIT_BYTES: usize = 4 * 1024;
const RESPONSE_STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct ResponseMemoryBudget {
    semaphore: Arc<Semaphore>,
    capacity_units: u32,
}

impl ResponseMemoryBudget {
    pub(crate) fn new(max_bytes: usize) -> Self {
        let capacity_units = bytes_to_units(max_bytes).max(1);
        let permits = usize::try_from(capacity_units).unwrap_or(usize::MAX);
        Self {
            semaphore: Arc::new(Semaphore::new(permits)),
            capacity_units,
        }
    }

    pub(crate) fn default_budget() -> Self {
        Self::new(MAX_INFLIGHT_RESPONSE_BYTES)
    }

    pub(crate) fn try_acquire_bytes(&self, bytes: usize) -> Option<ResponseBudgetPermit> {
        let units = bytes_to_units(bytes);
        if units == 0 {
            return Some(ResponseBudgetPermit {
                permit: None,
                reserved_units: 0,
            });
        }
        let permit = Arc::clone(&self.semaphore)
            .try_acquire_many_owned(units)
            .ok()?;
        Some(ResponseBudgetPermit {
            permit: Some(permit),
            reserved_units: units,
        })
    }

    pub(crate) fn capacity_bytes(&self) -> usize {
        usize::try_from(self.capacity_units)
            .unwrap_or(usize::MAX)
            .saturating_mul(RESPONSE_BUDGET_UNIT_BYTES)
    }

    pub(crate) fn available_bytes(&self) -> usize {
        self.semaphore
            .available_permits()
            .saturating_mul(RESPONSE_BUDGET_UNIT_BYTES)
    }

    pub(crate) fn in_use_bytes(&self) -> usize {
        self.capacity_bytes().saturating_sub(self.available_bytes())
    }
}

#[derive(Debug)]
pub(crate) struct ResponseBudgetPermit {
    permit: Option<OwnedSemaphorePermit>,
    reserved_units: u32,
}

impl ResponseBudgetPermit {
    pub(crate) fn adjust_to_bytes(
        &mut self,
        budget: &ResponseMemoryBudget,
        actual_bytes: usize,
    ) -> bool {
        let needed_units = bytes_to_units(actual_bytes);
        if needed_units == self.reserved_units {
            return true;
        }
        if needed_units < self.reserved_units {
            if needed_units == 0 {
                self.permit = None;
                self.reserved_units = 0;
                return true;
            }
            let excess = usize::try_from(self.reserved_units - needed_units).unwrap_or(0);
            if let Some(permit) = self.permit.as_mut()
                && let Some(released) = permit.split(excess)
            {
                drop(released);
                self.reserved_units = needed_units;
            }
            return true;
        }
        let delta = needed_units - self.reserved_units;
        let Ok(extra) = Arc::clone(&budget.semaphore).try_acquire_many_owned(delta) else {
            return false;
        };
        if let Some(permit) = self.permit.as_mut() {
            permit.merge(extra);
        } else {
            self.permit = Some(extra);
        }
        self.reserved_units = needed_units;
        true
    }
}

#[derive(Debug)]
pub(crate) struct BudgetedBody {
    remaining: Bytes,
    _permit: ResponseBudgetPermit,
}

impl BudgetedBody {
    pub(crate) const fn new(data: Bytes, permit: ResponseBudgetPermit) -> Self {
        Self {
            remaining: data,
            _permit: permit,
        }
    }
}

impl Body for BudgetedBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.remaining.is_empty() {
            return Poll::Ready(None);
        }
        let chunk_len = self.remaining.len().min(RESPONSE_STREAM_CHUNK_BYTES);
        let chunk = self.remaining.split_to(chunk_len);
        Poll::Ready(Some(Ok(Frame::data(chunk))))
    }

    fn is_end_stream(&self) -> bool {
        self.remaining.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(u64::try_from(self.remaining.len()).unwrap_or(u64::MAX))
    }
}

fn bytes_to_units(bytes: usize) -> u32 {
    if bytes == 0 {
        return 0;
    }
    let units = bytes.div_ceil(RESPONSE_BUDGET_UNIT_BYTES);
    u32::try_from(units).unwrap_or(u32::MAX)
}
