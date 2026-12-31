//! 进度注入开关：`GITG_DEMO_PROGRESS=<n>`。
//!
//! 它只在 UI 侧合成 `SyncProgress` 数据，不经过 libgit2 回调，
//! 因此证明的是「SyncProgress -> 同步条」这一段链路；
//! libgit2 回调那一段仍然要靠 `demo/` 里的 git daemon 慢传输来验证。
//!
//! 注入按操作开始时间推进，而不是读帧时刻的 `syncing`：本地操作几十毫秒就结束，
//! 那一帧里 `syncing` 往往已经翻回 false，读标志会一步都发不出来。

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

/// 注入使用的阶段顺序，与真实回调里出现的顺序一致。
pub fn stage_names() -> [&'static str; 4] {
    ["开始", "计数对象", "压缩对象", "接收对象"]
}

/// 合成第 `step` 步（0-based）的进度。
pub fn progress(op: Option<SyncOp>, step: usize, steps: usize) -> SyncProgress {
    let steps = steps.max(1);
    let step = step.min(steps - 1);
    let total = 400u64;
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

/// 一次注入会话的计时状态；每次同步开始时重新 `begin`。
#[derive(Debug, Default)]
pub struct Injection {
    op: Option<SyncOp>,
    started_at: Option<Instant>,
    step: Option<usize>,
    steps: usize,
}

impl Injection {
    /// 开启一次注入；未设置 `GITG_DEMO_PROGRESS` 时什么都不做。
    pub fn begin(&mut self, op: Option<SyncOp>) {
        let steps = steps().unwrap_or(0);
        if steps == 0 {
            return;
        }
        self.op = op;
        self.started_at = Some(Instant::now());
        self.step = None;
        self.steps = steps;
    }

    /// 结束一次注入（真实进度到达或操作真正完成时调用）。
    pub fn finish(&mut self) {
        self.started_at = None;
        self.step = None;
        self.steps = 0;
    }

    /// 是否仍在注入中。
    pub fn active(&self) -> bool {
        self.started_at.is_some() && self.steps > 0
    }

    /// 距离下一步还剩多久；用于 `request_repaint_after`，没有注入时返回 None。
    pub fn until_next_step(&self) -> Option<Duration> {
        let started = self.started_at?;
        if self.steps == 0 {
            return None;
        }
        let elapsed = started.elapsed();
        let next = STEP_INTERVAL * (self.step.map(|s| s as u32).unwrap_or(0) + 1);
        (elapsed < next).then(|| next - elapsed)
    }

    /// 按已经过去的时长返回应当显示的进度；到点才换步，重复调用不重复产出。
    pub fn current(&mut self) -> Option<SyncProgress> {
        let started = self.started_at?;
        if self.steps == 0 {
            return None;
        }
        let elapsed = started.elapsed().as_millis() as usize;
        let step = (elapsed / STEP_INTERVAL.as_millis() as usize).min(self.steps - 1);
        if self.step == Some(step) {
            return None;
        }
        self.step = Some(step);
        if step + 1 >= self.steps {
            // 最后一步发完就收工，把同步条交回真实状态。
            self.finish();
        }
        Some(progress(self.op, step, self.steps))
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
    fn injection_runs_on_its_own_clock_after_begin() {
        let mut injection = Injection::default();
        // 未开启注入时 begin 是空操作。
        if steps().is_none() {
            injection.begin(Some(SyncOp::Fetch));
            assert!(!injection.active());
            assert!(injection.current().is_none());
            return;
        }
        injection.begin(Some(SyncOp::Push));
        assert!(injection.active());
        // 同一时刻重复调用只产出一次。
        let first = injection.current().expect("第一步应立即产出");
        assert_eq!(first.op, SyncOp::Push);
        assert!(injection.current().is_none());
        // 到最后一步后自动收工，把同步条交回真实状态。
        let steps = steps().unwrap();
        std::thread::sleep(STEP_INTERVAL * steps as u32 + Duration::from_millis(20));
        let mut last = None;
        for _ in 0..steps + 2 {
            if let Some(progress) = injection.current() {
                last = Some(progress);
            }
        }
        assert!(last.is_some());
        assert!(!injection.active(), "走完就应该结束");
    }
}
