use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Dynamically limits concurrent upload tasks without cancelling active uploads.
pub struct AdaptiveConcurrency {
    state: Mutex<State>,
    changed: Notify,
}

struct State {
    active: usize,
    limit: usize,
    max: usize,
    clean_streak: usize,
}

impl AdaptiveConcurrency {
    pub fn new(max_workers: usize) -> Arc<Self> {
        let max = max_workers.clamp(1, 32);
        Arc::new(Self {
            state: Mutex::new(State {
                active: 0,
                limit: max,
                max,
                clean_streak: 0,
            }),
            changed: Notify::new(),
        })
    }

    pub async fn acquire(&self, cancellation: &CancellationToken) -> bool {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let mut state = self
                    .state
                    .lock()
                    .expect("adaptive concurrency lock poisoned");
                if cancellation.is_cancelled() {
                    return false;
                }
                if state.active < state.limit {
                    state.active += 1;
                    return true;
                }
            }

            tokio::select! {
                _ = cancellation.cancelled() => return false,
                _ = &mut notified => {}
            }
        }
    }

    pub fn release(&self) {
        let mut state = self
            .state
            .lock()
            .expect("adaptive concurrency lock poisoned");
        state.active = state.active.saturating_sub(1);
        drop(state);
        self.changed.notify_waiters();
    }

    /// A transient request retry immediately lowers the limit by one.
    pub fn report_retry(&self) -> Option<(usize, usize)> {
        let mut state = self
            .state
            .lock()
            .expect("adaptive concurrency lock poisoned");
        state.clean_streak = 0;
        if state.limit == 1 {
            return None;
        }
        state.limit -= 1;
        let result = (state.limit, state.max);
        drop(state);
        self.changed.notify_waiters();
        Some(result)
    }

    /// Five clean file completions restore one worker, up to the configured maximum.
    pub fn report_success(&self) -> Option<(usize, usize)> {
        let mut state = self
            .state
            .lock()
            .expect("adaptive concurrency lock poisoned");
        state.clean_streak += 1;
        if state.clean_streak < 5 {
            return None;
        }
        state.clean_streak = 0;
        if state.limit >= state.max {
            return None;
        }
        state.limit += 1;
        let result = (state.limit, state.max);
        drop(state);
        self.changed.notify_waiters();
        Some(result)
    }

    pub fn current_limit(&self) -> (usize, usize) {
        let state = self
            .state
            .lock()
            .expect("adaptive concurrency lock poisoned");
        (state.limit, state.max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_reduce_limit_and_reset_success_streak() {
        let concurrency = AdaptiveConcurrency::new(4);
        assert_eq!(concurrency.current_limit(), (4, 4));
        assert_eq!(concurrency.report_retry(), Some((3, 4)));
        for _ in 0..4 {
            assert_eq!(concurrency.report_success(), None);
        }
        assert_eq!(concurrency.report_retry(), Some((2, 4)));
        assert_eq!(concurrency.report_success(), None);
        assert_eq!(concurrency.current_limit(), (2, 4));
    }

    #[test]
    fn five_successes_restore_one_worker_without_exceeding_maximum() {
        let concurrency = AdaptiveConcurrency::new(3);
        assert_eq!(concurrency.report_retry(), Some((2, 3)));
        for _ in 0..4 {
            assert_eq!(concurrency.report_success(), None);
        }
        assert_eq!(concurrency.report_success(), Some((3, 3)));
        for _ in 0..10 {
            assert_eq!(concurrency.report_success(), None);
        }
        assert_eq!(concurrency.current_limit(), (3, 3));
    }

    #[test]
    fn concurrency_never_falls_below_one() {
        let concurrency = AdaptiveConcurrency::new(2);
        assert_eq!(concurrency.report_retry(), Some((1, 2)));
        assert_eq!(concurrency.report_retry(), None);
        assert_eq!(concurrency.current_limit(), (1, 2));
    }

    #[tokio::test]
    async fn acquire_waits_for_a_slot_and_wakes_after_release() {
        let concurrency = AdaptiveConcurrency::new(2);
        let cancellation = CancellationToken::new();
        assert!(concurrency.acquire(&cancellation).await);
        assert!(concurrency.acquire(&cancellation).await);

        let waiting = {
            let concurrency = concurrency.clone();
            let cancellation = cancellation.clone();
            tokio::spawn(async move { concurrency.acquire(&cancellation).await })
        };
        tokio::task::yield_now().await;
        concurrency.release();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
                .await
                .expect("waiting task should wake")
                .unwrap()
        );
        concurrency.release();
        concurrency.release();
    }

    #[tokio::test]
    async fn cancellation_interrupts_waiting_for_a_slot() {
        let concurrency = AdaptiveConcurrency::new(1);
        let cancellation = CancellationToken::new();
        assert!(concurrency.acquire(&cancellation).await);
        let waiting = {
            let concurrency = concurrency.clone();
            let cancellation = cancellation.clone();
            tokio::spawn(async move { concurrency.acquire(&cancellation).await })
        };
        tokio::task::yield_now().await;
        cancellation.cancel();
        assert!(!waiting.await.unwrap());
        concurrency.release();
    }
}
