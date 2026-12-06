use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub const MAX_INFLIGHT_RESPONSE_BYTES: usize = 48 * 1024 * 1024;
pub const MAX_CONCURRENT_CONNECTIONS: usize = 64;
pub const HTTP1_MAX_BUF_BYTES: usize = 64 * 1024;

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
    data: Vec<u8>,
    offset: usize,
    _permit: ResponseBudgetPermit,
}

impl BudgetedBody {
    pub(crate) const fn new(data: Vec<u8>, permit: ResponseBudgetPermit) -> Self {
        Self {
            data,
            offset: 0,
            _permit: permit,
        }
    }

    fn remaining_len(&self) -> usize {
        self.data.len().saturating_sub(self.offset)
    }
}

impl Body for BudgetedBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let remaining = self.remaining_len();
        if remaining == 0 {
            self.data = Vec::new();
            self.offset = 0;
            return Poll::Ready(None);
        }
        let chunk_len = remaining.min(RESPONSE_STREAM_CHUNK_BYTES);
        let end = self.offset.saturating_add(chunk_len);
        let Some(slice) = self.data.get(self.offset..end) else {
            self.data = Vec::new();
            self.offset = 0;
            return Poll::Ready(None);
        };
        let chunk = Bytes::copy_from_slice(slice);
        self.offset = end;
        if self.offset >= self.data.len() {
            self.data = Vec::new();
            self.offset = 0;
        }
        Poll::Ready(Some(Ok(Frame::data(chunk))))
    }

    fn is_end_stream(&self) -> bool {
        self.remaining_len() == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(u64::try_from(self.remaining_len()).unwrap_or(u64::MAX))
    }
}

fn bytes_to_units(bytes: usize) -> u32 {
    if bytes == 0 {
        return 0;
    }
    let units = bytes.div_ceil(RESPONSE_BUDGET_UNIT_BYTES);
    u32::try_from(units).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::error::Error;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use axum::body::Bytes;
    use http::{Request, Response, StatusCode};
    use hyper::body::{Body, Frame, Incoming, SizeHint};
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::task::JoinHandle;

    use super::{
        BudgetedBody, HTTP1_MAX_BUF_BYTES, RESPONSE_STREAM_CHUNK_BYTES, ResponseMemoryBudget,
    };
    use crate::server::listener::build_http1_server;

    type TestResult = Result<(), Box<dyn Error>>;

    fn make_pattern_payload(len: usize) -> Vec<u8> {
        (0..len)
            .map(|idx| u8::try_from(idx % 251).unwrap_or(0))
            .collect()
    }

    fn assert_unique_chunk_bounded(chunk: Bytes) -> TestResult {
        assert!(chunk.len() <= RESPONSE_STREAM_CHUNK_BYTES);
        assert!(chunk.is_unique());
        let Ok(mut_buf) = chunk.try_into_mut() else {
            return Err("yielded chunk must be uniquely owned".into());
        };
        assert!(mut_buf.capacity() <= RESPONSE_STREAM_CHUNK_BYTES);
        Ok(())
    }

    #[test]
    fn budgeted_body_emits_uniquely_owned_chunks_and_drops_backing_buffer_before_permit_release()
    -> TestResult {
        let budget = ResponseMemoryBudget::new(8 * 1024 * 1024);
        let payload_len = 4 * 1024 * 1024 + 123;
        let payload = make_pattern_payload(payload_len);
        let permit = budget
            .try_acquire_bytes(payload.len())
            .ok_or("failed to acquire budget permit")?;
        assert!(budget.in_use_bytes() >= payload_len);

        let mut body = BudgetedBody::new(payload.clone(), permit);
        assert!(!body.is_end_stream());
        assert_eq!(body.size_hint().exact(), Some(u64::try_from(payload_len)?));

        let mut cx = Context::from_waker(Waker::noop());
        let mut held_chunks = Vec::new();
        while let Poll::Ready(Some(Ok(frame))) = Pin::new(&mut body).poll_frame(&mut cx) {
            let Ok(chunk) = frame.into_data() else {
                return Err("expected data frame from BudgetedBody".into());
            };
            assert!(chunk.len() <= RESPONSE_STREAM_CHUNK_BYTES);
            if body.is_end_stream() {
                assert_eq!(chunk.len(), 123);
                assert_eq!(body.data.len(), 0);
                assert_eq!(body.data.capacity(), 0);
                assert!(budget.in_use_bytes() >= payload_len);
            } else {
                assert_eq!(chunk.len(), RESPONSE_STREAM_CHUNK_BYTES);
                assert!(body.data.capacity() >= payload_len);
                assert!(budget.in_use_bytes() >= payload_len);
            }
            held_chunks.push(chunk);
        }

        assert!(matches!(
            Pin::new(&mut body).poll_frame(&mut cx),
            Poll::Ready(None)
        ));
        assert!(body.is_end_stream());
        assert_eq!(body.size_hint().exact(), Some(0));

        drop(body);
        assert_eq!(budget.in_use_bytes(), 0);

        let mut reassembled = Vec::with_capacity(payload_len);
        for chunk in &held_chunks {
            reassembled.extend_from_slice(chunk);
        }
        assert_eq!(reassembled, payload);

        let last_chunk = held_chunks
            .pop()
            .ok_or("expected at least one yielded chunk")?;
        assert_unique_chunk_bounded(last_chunk)?;
        for chunk in held_chunks {
            assert_unique_chunk_bounded(chunk)?;
        }
        Ok(())
    }

    #[test]
    fn budgeted_body_releases_buffer_and_permit_on_early_drop() -> TestResult {
        let budget = ResponseMemoryBudget::new(8 * 1024 * 1024);
        let payload_len = 4 * 1024 * 1024;
        let payload = make_pattern_payload(payload_len);
        let permit = budget
            .try_acquire_bytes(payload.len())
            .ok_or("failed to acquire budget permit")?;

        let mut body = BudgetedBody::new(payload, permit);
        let mut cx = Context::from_waker(Waker::noop());
        let mut held_chunks = Vec::new();
        for _ in 0..2 {
            let Poll::Ready(Some(Ok(frame))) = Pin::new(&mut body).poll_frame(&mut cx) else {
                return Err("expected initial data frame".into());
            };
            let Ok(chunk) = frame.into_data() else {
                return Err("expected data frame".into());
            };
            held_chunks.push(chunk);
        }
        assert!(!body.is_end_stream());
        assert!(budget.in_use_bytes() >= payload_len);

        drop(body);
        assert_eq!(budget.in_use_bytes(), 0);

        for chunk in held_chunks {
            assert_unique_chunk_bounded(chunk)?;
        }
        Ok(())
    }

    #[derive(Default)]
    struct ChunkObservation {
        chunks_emitted: AtomicUsize,
        max_chunk_capacity: AtomicUsize,
        shared_allocation_detected: AtomicBool,
    }

    struct InspectingBudgetedBody {
        inner: BudgetedBody,
        observation: Arc<ChunkObservation>,
    }

    impl Body for InspectingBudgetedBody {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
            match Pin::new(&mut self.inner).poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => match frame.into_data() {
                    Ok(chunk) => {
                        let verified = match chunk.try_into_mut() {
                            Ok(mut_buf) => {
                                self.observation
                                    .max_chunk_capacity
                                    .fetch_max(mut_buf.capacity(), Ordering::AcqRel);
                                mut_buf.freeze()
                            }
                            Err(shared) => {
                                self.observation
                                    .shared_allocation_detected
                                    .store(true, Ordering::Release);
                                shared
                            }
                        };
                        self.observation
                            .chunks_emitted
                            .fetch_add(1, Ordering::AcqRel);
                        Poll::Ready(Some(Ok(Frame::data(verified))))
                    }
                    Err(other) => Poll::Ready(Some(Ok(other))),
                },
                other => other,
            }
        }

        fn is_end_stream(&self) -> bool {
            self.inner.is_end_stream()
        }

        fn size_hint(&self) -> SizeHint {
            self.inner.size_hint()
        }
    }

    async fn open_duplex_http1_preview(
        budget: ResponseMemoryBudget,
        payload: Arc<Vec<u8>>,
        observation: Arc<ChunkObservation>,
    ) -> Result<(u16, DuplexStream, Vec<u8>, JoinHandle<()>), Box<dyn Error>> {
        let (mut client_io, server_io) = tokio::io::duplex(16 * 1024);
        let server_task = tokio::spawn(async move {
            let service = service_fn(move |_req: Request<Incoming>| {
                let budget = budget.clone();
                let payload = Arc::clone(&payload);
                let observation = Arc::clone(&observation);
                async move {
                    let response = if let Some(permit) = budget.try_acquire_bytes(payload.len()) {
                        let body = InspectingBudgetedBody {
                            inner: BudgetedBody::new(payload.as_ref().clone(), permit),
                            observation,
                        };
                        let mut resp = Response::new(body);
                        *resp.status_mut() = StatusCode::OK;
                        resp
                    } else {
                        let permit =
                            budget
                                .try_acquire_bytes(0)
                                .unwrap_or(super::ResponseBudgetPermit {
                                    permit: None,
                                    reserved_units: 0,
                                });
                        let body = InspectingBudgetedBody {
                            inner: BudgetedBody::new(Vec::new(), permit),
                            observation,
                        };
                        let mut resp = Response::new(body);
                        *resp.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
                        resp
                    };
                    Ok::<_, Infallible>(response)
                }
            });
            let _ = build_http1_server()
                .serve_connection(TokioIo::new(server_io), service)
                .await;
        });

        client_io
            .write_all(b"GET /preview HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        client_io.flush().await?;

        let mut raw = Vec::new();
        let mut scratch = [0_u8; 4096];
        let header_end = loop {
            let read = tokio::time::timeout(Duration::from_secs(2), client_io.read(&mut scratch))
                .await
                .map_err(|_| "timed out reading HTTP/1 response headers")??;
            if read == 0 {
                return Err("unexpected EOF before HTTP/1 header end".into());
            }
            raw.extend_from_slice(scratch.get(..read).ok_or("invalid header read slice")?);
            if let Some(pos) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8(raw.get(..header_end).ok_or("invalid head slice")?.to_vec())?;
        let status: u16 = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .ok_or("missing HTTP/1 status code")?
            .parse()?;
        let initial_body = raw.get(header_end..).unwrap_or(&[]).to_vec();
        Ok((status, client_io, initial_body, server_task))
    }

    async fn read_body_until(
        stream: &mut DuplexStream,
        received: &mut Vec<u8>,
        target_len: usize,
    ) -> TestResult {
        let mut scratch = [0_u8; 8192];
        while received.len() < target_len {
            let want = (target_len - received.len()).min(scratch.len());
            let read = tokio::time::timeout(
                Duration::from_secs(2),
                stream.read(scratch.get_mut(..want).ok_or("invalid read slice")?),
            )
            .await
            .map_err(|_| "timed out reading HTTP/1 body")??;
            if read == 0 {
                return Err("unexpected EOF before reaching target body length".into());
            }
            received.extend_from_slice(scratch.get(..read).ok_or("invalid read slice")?);
        }
        Ok(())
    }

    async fn wait_for_budget_release(budget: &ResponseMemoryBudget) -> TestResult {
        for _ in 0..200 {
            if budget.in_use_bytes() == 0 {
                return Ok(());
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err(format!(
            "budget did not release after final chunk, still in use: {}",
            budget.in_use_bytes()
        )
        .into())
    }

    #[tokio::test]
    async fn hyper_http1_bounded_buffer_blocks_503_mid_body_and_caps_final_chunk_retention()
    -> TestResult {
        assert_eq!(HTTP1_MAX_BUF_BYTES, 64 * 1024);

        let budget = ResponseMemoryBudget::new(6 * 1024 * 1024);
        let payload_len = 4 * 1024 * 1024 + 777;
        let payload = Arc::new(make_pattern_payload(payload_len));
        let observation = Arc::new(ChunkObservation::default());

        let (status_one, mut client_one, mut body_one, server_one) = open_duplex_http1_preview(
            budget.clone(),
            Arc::clone(&payload),
            Arc::clone(&observation),
        )
        .await?;
        assert_eq!(status_one, 200);
        if body_one.len() < 16 * 1024 {
            read_body_until(&mut client_one, &mut body_one, 16 * 1024).await?;
        }
        tokio::task::yield_now().await;
        assert!(budget.in_use_bytes() >= payload_len);
        assert!(!server_one.is_finished());

        let (rejected_status, mut rejected_client, mut rejected_body, rejected_server) =
            open_duplex_http1_preview(
                budget.clone(),
                Arc::clone(&payload),
                Arc::clone(&observation),
            )
            .await?;
        assert_eq!(rejected_status, 503);
        let _ = rejected_client.read_to_end(&mut rejected_body).await?;
        rejected_server.await?;

        let stall_target = payload_len - 24 * 1024;
        read_body_until(&mut client_one, &mut body_one, stall_target).await?;
        wait_for_budget_release(&budget).await?;
        assert!(!server_one.is_finished());

        let mut stalled = vec![(client_one, body_one, server_one)];
        for _ in 0..2 {
            let (status, mut client, mut body, server_task) = open_duplex_http1_preview(
                budget.clone(),
                Arc::clone(&payload),
                Arc::clone(&observation),
            )
            .await?;
            assert_eq!(status, 200);
            read_body_until(&mut client, &mut body, stall_target).await?;
            wait_for_budget_release(&budget).await?;
            assert!(!server_task.is_finished());
            stalled.push((client, body, server_task));
        }

        assert_eq!(budget.in_use_bytes(), 0);
        assert!(
            !observation
                .shared_allocation_detected
                .load(Ordering::Acquire)
        );
        assert!(observation.chunks_emitted.load(Ordering::Acquire) > 0);
        assert!(
            observation.max_chunk_capacity.load(Ordering::Acquire) <= RESPONSE_STREAM_CHUNK_BYTES
        );

        for (mut client, mut body, server_task) in stalled {
            let _ = tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut body))
                .await
                .map_err(|_| "timed out draining stalled final chunk")??;
            assert_eq!(body.len(), payload_len);
            assert_eq!(body, *payload);
            server_task.await?;
        }
        assert_eq!(budget.in_use_bytes(), 0);
        Ok(())
    }
}
