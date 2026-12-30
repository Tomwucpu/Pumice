//! 公式与 Mermaid 共用的编辑期实时渲染基础设施：事件唤醒、DPI 量化与合并队列。
//!
//! 编辑态输入走单槽 live 队列：新输入覆盖尚未开始执行的等待帧，但不打断正在执行的在途帧；
//! 非编辑态的普通卡片进入去重队列（同键合并取更高的光栅倍率）。渲染线程完成一帧后通过
//! [`RenderNotify::wake`] 立即唤醒 GPUI 刷新任务，替代定时轮询。

use std::{
    collections::VecDeque,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context as TaskContext, Poll, Waker},
    time::{Duration, Instant},
};

pub(super) const DEFAULT_DISPLAY_SCALE: f32 = 2.0;

/// 将窗口显示缩放率量化为 2.0–3.0 之间、步进 0.25 的光栅化倍率。
pub(super) fn normalize_display_scale(scale_factor: f32) -> f32 {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return DEFAULT_DISPLAY_SCALE;
    }
    ((scale_factor.clamp(2.0, 3.0) * 4.0).ceil() / 4.0).clamp(2.0, 3.0)
}

/// 轻量级纯 `std` 异步唤醒器，供后台渲染线程在产出结果时立即唤醒 GPUI 任务。
#[derive(Clone, Default)]
pub(super) struct RenderNotify {
    inner: Arc<NotifyInner>,
}

#[derive(Default)]
struct NotifyInner {
    pending: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl RenderNotify {
    pub fn wake(&self) {
        self.inner.pending.store(true, Ordering::Release);
        if let Some(waker) = self
            .inner
            .waker
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
        {
            waker.wake();
        }
    }

    pub fn notified(&self) -> Notified {
        Notified {
            notify: self.clone(),
        }
    }
}

pub(super) struct Notified {
    notify: RenderNotify,
}

impl Future for Notified {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.notify.inner.pending.swap(false, Ordering::AcqRel) {
            return Poll::Ready(());
        }
        if let Ok(mut guard) = self.notify.inner.waker.lock() {
            if self.notify.inner.pending.swap(false, Ordering::AcqRel) {
                return Poll::Ready(());
            }
            match guard.as_mut() {
                Some(existing) if existing.will_wake(cx.waker()) => {}
                _ => *guard = Some(cx.waker().clone()),
            }
        }
        Poll::Pending
    }
}

struct LiveQueue<K> {
    live: Option<(K, u64, f32)>,
    cards: VecDeque<(K, f32)>,
    closed: bool,
}

impl<K> Default for LiveQueue<K> {
    fn default() -> Self {
        Self {
            live: None,
            cards: VecDeque::new(),
            closed: false,
        }
    }
}

pub(super) enum SendResult<K> {
    Queued {
        superseded: Option<(K, u64)>,
    },
    Closed,
}

pub(super) enum NextJob<K> {
    Live {
        key: K,
        job_id: u64,
        scale_factor: f32,
    },
    Card {
        key: K,
        scale_factor: f32,
    },
}

/// 跨线程渲染任务邮箱：编辑态 live 单槽 + 普通卡片去重队列。
pub(super) struct LiveMailbox<K> {
    queue: Mutex<LiveQueue<K>>,
    cvar: Condvar,
}

impl<K> LiveMailbox<K> {
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(LiveQueue::default()),
            cvar: Condvar::new(),
        }
    }

    /// 停止接收任务并立即释放尚未开始的请求。
    pub fn close(&self) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.closed = true;
            queue.live = None;
            queue.cards.clear();
            self.cvar.notify_all();
        }
    }
}

impl<K: Clone + PartialEq> LiveMailbox<K> {
    pub fn send(&self, key: K, job_id: Option<u64>, scale_factor: f32) -> SendResult<K> {
        let Ok(mut guard) = self.queue.lock() else {
            return SendResult::Closed;
        };
        if guard.closed {
            return SendResult::Closed;
        }
        let mut superseded = None;
        if let Some(id) = job_id {
            // 不打断正在执行的上一帧，让其完成并立刻刷新预览；仅合并等待槽位中尚未开始的旧输入。
            if let Some((old_key, old_id, _)) = guard.live.take()
                && old_key != key
            {
                superseded = Some((old_key, old_id));
            }
            guard.live = Some((key, id, scale_factor));
        } else if let Some(existing) = guard.cards.iter_mut().find(|(k, _)| *k == key) {
            existing.1 = existing.1.max(scale_factor);
        } else {
            guard.cards.push_back((key, scale_factor));
        }
        self.cvar.notify_one();
        SendResult::Queued { superseded }
    }

    /// 阻塞等待下一个渲染任务；空闲超出 `idle_timeout` 后关闭邮箱并返回 `None`。
    pub fn recv_timeout(&self, idle_timeout: Duration) -> Option<NextJob<K>> {
        let mut guard = self.queue.lock().ok()?;
        let wait_start = Instant::now();
        loop {
            if guard.closed {
                return None;
            }
            if let Some((key, job_id, scale_factor)) = guard.live.take() {
                return Some(NextJob::Live {
                    key,
                    job_id,
                    scale_factor,
                });
            }
            if let Some((key, scale_factor)) = guard.cards.pop_front() {
                return Some(NextJob::Card { key, scale_factor });
            }
            let remaining = idle_timeout.saturating_sub(wait_start.elapsed());
            if remaining.is_zero() {
                guard.closed = true;
                return None;
            }
            let (next_guard, timeout) = self.cvar.wait_timeout(guard, remaining).ok()?;
            guard = next_guard;
            if timeout.timed_out() && guard.live.is_none() && guard.cards.is_empty() {
                guard.closed = true;
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_display_scale_clamps_and_quantizes_upwards() {
        assert_eq!(normalize_display_scale(1.0), 2.0);
        assert_eq!(normalize_display_scale(1.25), 2.0);
        assert_eq!(normalize_display_scale(1.5), 2.0);
        assert_eq!(normalize_display_scale(2.1), 2.25);
        assert_eq!(normalize_display_scale(2.5), 2.5);
        assert_eq!(normalize_display_scale(4.0), 3.0);
        assert_eq!(normalize_display_scale(f32::NAN), 2.0);
    }

    #[test]
    fn live_slot_coalesces_waiting_frames_and_reports_superseded() {
        let mailbox: LiveMailbox<u32> = LiveMailbox::new();
        assert!(matches!(
            mailbox.send(1, Some(1), DEFAULT_DISPLAY_SCALE),
            SendResult::Queued { superseded: None }
        ));
        match mailbox.send(2, Some(2), 2.5) {
            SendResult::Queued { superseded } => assert_eq!(superseded, Some((1, 1))),
            SendResult::Closed => panic!("mailbox unexpectedly closed"),
        }
        // 同键覆盖不报告被抢占。
        match mailbox.send(2, Some(3), 2.5) {
            SendResult::Queued { superseded } => assert_eq!(superseded, None),
            SendResult::Closed => panic!("mailbox unexpectedly closed"),
        }
        match mailbox.recv_timeout(Duration::from_secs(1)) {
            Some(NextJob::Live {
                key,
                job_id,
                scale_factor,
            }) => {
                assert_eq!(key, 2);
                assert_eq!(job_id, 3);
                assert_eq!(scale_factor, 2.5);
            }
            _ => panic!("expected live job"),
        }
        // 卡片队列按同键去重并取较高倍率。
        assert!(matches!(
            mailbox.send(7, None, 2.0),
            SendResult::Queued { superseded: None }
        ));
        assert!(matches!(
            mailbox.send(7, None, 3.0),
            SendResult::Queued { superseded: None }
        ));
        match mailbox.recv_timeout(Duration::from_secs(1)) {
            Some(NextJob::Card { key, scale_factor }) => {
                assert_eq!(key, 7);
                assert_eq!(scale_factor, 3.0);
            }
            _ => panic!("expected card job"),
        }
    }

    #[test]
    fn mailbox_closes_after_idle_timeout() {
        let mailbox: LiveMailbox<u32> = LiveMailbox::new();
        assert!(mailbox.recv_timeout(Duration::from_millis(10)).is_none());
        assert!(matches!(
            mailbox.send(1, Some(1), DEFAULT_DISPLAY_SCALE),
            SendResult::Closed
        ));
    }

    #[test]
    fn render_notify_wakes_registered_waker() {
        use std::task::{Wake, Waker};

        struct FlagWaker(AtomicBool);
        impl Wake for FlagWaker {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Release);
            }
        }

        let notify = RenderNotify::default();
        let flag = Arc::new(FlagWaker(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&flag));
        let mut fut = Box::pin(notify.notified());
        let mut cx = TaskContext::from_waker(&waker);
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        notify.wake();
        assert!(flag.0.load(Ordering::Acquire));
        assert!(fut.as_mut().poll(&mut cx).is_ready());
    }
}
