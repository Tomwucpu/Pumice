//! 公式与 Mermaid 共用的编辑期保底预览状态（Stale-While-Revalidate）。
//!
//! 记录每个块的请求键序列、最近一次成功结果与错误起始时间，供编辑态在等待新帧时继续显示
//! 上一帧成功渲染结果，并对真实语法错误施加宽限，避免输入半截源码时闪烁。

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const MAX_RECENT_KEYS: usize = 16;

/// 编辑态真实错误延迟显示时间，宽限真实语法错误、避免输入半截源码时闪烁报错。
pub(super) const ERROR_GRACE_DELAY: Duration = Duration::from_millis(350);

#[derive(Clone)]
pub(super) struct PreviewState<T, K> {
    pub last_good: Option<T>,
    pub last_good_key: Option<K>,
    recent_keys: VecDeque<K>,
    pub error: Option<(K, String, Instant)>,
}

impl<T, K> Default for PreviewState<T, K> {
    fn default() -> Self {
        Self {
            last_good: None,
            last_good_key: None,
            recent_keys: VecDeque::new(),
            error: None,
        }
    }
}

impl<T, K: Clone + PartialEq> PreviewState<T, K> {
    pub fn record_key(&mut self, key: &K) {
        if self.recent_keys.back() == Some(key) {
            return;
        }
        if let Some(pos) = self.recent_keys.iter().position(|k| k == key) {
            self.recent_keys.remove(pos);
        }
        if self.recent_keys.len() >= MAX_RECENT_KEYS {
            self.recent_keys.pop_front();
        }
        self.recent_keys.push_back(key.clone());
    }

    /// 仅当新完成的结果在请求序列中不早于当前 `last_good_key` 时才晋升，避免乱序回退旧图。
    pub fn promote_if_newer(&mut self, key: &K, value: T) -> bool {
        let Some(new_idx) = self.recent_keys.iter().position(|k| k == key) else {
            return false;
        };
        let old_idx = self
            .last_good_key
            .as_ref()
            .and_then(|prev| self.recent_keys.iter().position(|k| k == prev));
        if old_idx.is_some_and(|old| new_idx < old) {
            return false;
        }
        self.last_good = Some(value);
        self.last_good_key = Some(key.clone());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promote_rejects_out_of_order_older_key() {
        let mut state: PreviewState<u32, u32> = PreviewState::default();
        state.record_key(&1);
        state.record_key(&2);
        assert!(state.promote_if_newer(&2, 20));
        assert!(!state.promote_if_newer(&1, 10));
        assert_eq!(state.last_good, Some(20));
        assert_eq!(state.last_good_key, Some(2));
        // 新键晚于当前保底键时允许晋升。
        state.record_key(&3);
        assert!(state.promote_if_newer(&3, 30));
        assert_eq!(state.last_good, Some(30));
        // 未记录过的键不晋升。
        assert!(!state.promote_if_newer(&99, 990));
    }

    #[test]
    fn record_key_deduplicates_and_caps_history() {
        let mut state: PreviewState<u32, u32> = PreviewState::default();
        for key in 0..20u32 {
            state.record_key(&key);
        }
        // 最旧的键已被挤出历史，无法晋升。
        assert!(!state.promote_if_newer(&0, 1));
        assert!(state.promote_if_newer(&19, 2));
    }
}
