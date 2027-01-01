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
    // 未开启注入时 begin 是空操作（宿主环境恰好设了 GITG_DEMO_PROGRESS 时跳过）。
    if steps().is_none() {
        let mut injection = Injection::default();
        injection.begin(Some(SyncOp::Fetch));
        assert!(!injection.active());
        assert!(injection.current().is_none());
    }
    // 时钟路径不依赖环境变量：子模块直接构造私有字段，宿主设没设
    // GITG_DEMO_PROGRESS 都真实执行 begin→按钟产出→自动收工 这条链。
    let mut injection = Injection {
        op: Some(SyncOp::Push),
        started_at: Some(Instant::now()),
        step: None,
        steps: 4,
    };
    assert!(injection.active());
    // 同一时刻重复调用只产出一次。
    let first = injection.current().expect("第一步应立即产出");
    assert_eq!(first.op, SyncOp::Push);
    assert!(injection.current().is_none());
    // 到最后一步后自动收工，把同步条交回真实状态。
    std::thread::sleep(STEP_INTERVAL * 4 + Duration::from_millis(20));
    let mut last = None;
    for _ in 0..6 {
        if let Some(progress) = injection.current() {
            last = Some(progress);
        }
    }
    assert!(last.is_some());
    assert!(!injection.active(), "走完就应该结束");
}
