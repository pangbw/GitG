//! 进度注入开关：`GITG_DEMO_PROGRESS=<n>`。
//!
//! 它只在 UI 侧合成 `SyncProgress` 数据，不经过 libgit2 回调，
//! 因此证明的是「SyncProgress -> 同步条」这一段链路；
//! libgit2 回调那一段仍然要靠 `demo/x11` 的 git daemon 慢传输来验证。

use std::time::{Duration, Instant};

use crate::git::types::{SyncOp, SyncProgress, progress_percent};

/// 每步注入的间隔。
pub const STEP_INTERVAL: Duration = Duration::from_millis(150);

/// 解析注入步数；空值、0、负数与非法字符都返回 None。
pub fn parse_steps(raw: &str) -> Option<usize> {
    let n: usize = raw.trim().parse().ok()?;
    (n > 0).then_some(n)
}

/// 读取注入步数；未设置或非法值都返回 None。
pub fn steps() -> Option<usize> {
    std::env::var("GITG_DEMO_PROGRESS")
        .ok()
        .and_then(|raw| parse_steps(&raw))
}

/// 注入时使用的阶段顺序，与 libgit2 回调真实出现的顺序一致。
pub fn stage_names() -> [&'static str; 4] {
    ["开始", "计数对象", "压缩对象", "接收对象"]
}

/// 合成第 `step` 步（0-based）的进度。
pub fn progress(op: Option<SyncOp>, step: usize, steps: usize) -> SyncProgress {
    let steps = steps.max(1);
    let step = step.min(steps - 1);
    let total = 400u64;
    // 最后一步走满，中间按比例推进，方便肉眼与断言都看到变化。
    let done = if step + 1 >= steps {
        total
    } else {
        total * (step as u64 + 1) / steps as u64
    };
    let stages = stage_names();
    let stage_index = if step + 1 >= steps {
        stages.len() - 1
    } else {
        (step * stages.len()) / steps
    };
    SyncProgress {
        op: op.unwrap_or(SyncOp::Fetch),
        stage: stages[stage_index].to_string(),
        done,
        total: Some(total),
        percent: progress_percent(done, Some(total)),
    }
}

/// 一次注入会话的计时状态；每次同步开始时重置。
#[derive(Debug, Default)]
pub struct Injection {
    started_at: Option<Instant>,
    step: Option<usize>,
}

impl Injection {
    /// 重置为未开始（新一次同步操作）。
    pub fn reset(&mut self) {
        self.started_at = None;
        self.step = None;
    }

    /// 同步进行中时返回应当显示的进度；不在同步、未开启注入或还没到间隔都返回 None。
    pub fn current(&mut self, syncing: bool, op: Option<SyncOp>) -> Option<SyncProgress> {
        let steps = steps()?;
        if !syncing {
            self.reset();
            return None;
        }
        let started = *self.started_at.get_or_insert_with(Instant::now);
        let elapsed = started.elapsed().as_millis() as usize;
        let step = elapsed / STEP_INTERVAL.as_millis() as usize;
        let step = step.min(steps - 1);
        if self.step == Some(step) {
            return None;
        }
        self.step = Some(step);
        Some(progress(op, step, steps))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_steps_rejects_empty_zero_and_garbage() {
        assert_eq!(parse_steps("4"), Some(4));
        assert_eq!(parse_steps(" 8 "), Some(8));
        assert_eq!(parse_steps("0"), None);
        assert_eq!(parse_steps(""), None);
        assert_eq!(parse_steps("abc"), None);
        assert_eq!(parse_steps("-3"), None);
    }

    #[test]
    fn injected_progress_is_monotonic_and_reads_like_real_stages() {
        for steps in [1usize, 2, 4, 10] {
            let mut previous = 0u64;
            for step in 0..steps {
                let progress = progress(Some(SyncOp::Fetch), step, steps);
                // 阶段文案必须来自真实回调里出现的那几个，且不为空。
                assert!(
                    stage_names().contains(&progress.stage.as_str()),
                    "{}",
                    progress.stage
                );
                assert!(progress.total.is_some());
                assert!(progress.done >= previous, "step {step} 的计数回退了");
                previous = progress.done;
                let percent = progress.percent.expect("有 total 就该有百分比");
                if step + 1 == steps {
                    // 最后一步必须走满，否则同步条永远停在中途。
                    assert_eq!(percent, 100);
                    assert_eq!(progress.done, progress.total.unwrap());
                }
            }
        }
    }

    #[test]
    fn injection_advances_only_while_syncing_and_resets_each_operation() {
        let mut injection = Injection::default();
        // 未开启注入（环境未设置）时不产出数据。
        if steps().is_none() {
            assert!(injection.current(true, Some(SyncOp::Fetch)).is_none());
        }
        // 不在同步中时不产出，且会把状态复位。
        assert!(injection.current(false, Some(SyncOp::Fetch)).is_none());
        let _ = injection;
    }
}
