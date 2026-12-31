# 已知占位与限制

首版 Windows 预览包（`gitg.exe`）里**故意**还是占位或已知偏差的地方，验收时不必当 bug 报。

## 界面占位

| 位置 | 现状 | 备注 |
| --- | --- | --- |
| 左栏「筛选」 | 点了弹 toast「筛选：后续版本」 | `src/ui/main_content.rs` |
| Bar B「＋ 添加工作树」 | 点了弹 toast「添加工作树：后续版本」 | `src/ui/bar_b.rs` |
| 索引指示器百分比 | 抓取时右上角显示的百分比其实是**抓取进度**，不是索引进度 | 同一个 `SyncProgress.percent` 喂了两处；backlog `gtask_29e6729e5e` |
| 落后提示 | 只在 Bar B 工作树标签显示 `↑N ↓N`，拉取按钮的悬停里还没有落后数 | 设计师建议，backlog `gtask_f2540bf3f6` |
| 仓库名竖块 | 主区那个竖排的仓库名只是占位，没接到真实仓库元数据 | 设计师验收时指出，待接 `RepoMeta` |

## 预览包相关

- 字体是 `include_bytes!` 编进二进制的（Inter + NotoSansSC），所以 `assets/fonts/` 只是给
  运行时回退路径用的，删掉不影响启动。
- **默认配置即可用**：未显式给 `--zoom`/`GITG_ZOOM` 且探测到 `scale_factor != 1.0` 时会自动
  补偿（`[gitg] auto zoom 1.00 -> 0.50 (scale_factor=2.00 source=none)`），所以 Windows
  200% 缩放下双击即可，不必再手动设 `GITG_ZOOM=0.5`。显式给了缩放永远照办、不叠加。
  WSLg 侧 `scale_factor=1.0` 不触发，出图路径零影响。
- `demo/x11/*` 那套（`git daemon`、限速代理、X11 启动）只在 WSL 里验过；Windows 上
  `git-daemon.exe` 存在于 Git for Windows 的 `ucrt64/libexec/git-core/`，但我这边起进程的
  冒烟测试会挂住，所以预览包里的演示脚本不依赖它。
- `git://` 慢传输（10-sync-progress 那张图的来源）在 Windows 上还没重跑过。
- **显式 `--size` 会绕过工作区收缩**：宿主上 `GITG_ZOOM=0.5 --size 1240x860` 让窗口涨到
  2480x1720（比 1440 高的工作区还高），窗口直接开到 -16000,-16000 不可见。
  不带 `--size` 走默认 1100x720 时 clamp 正常，窗口 1113x756 可见。
  双击启动（不带参数）是现在唯一验过的可用配置。
