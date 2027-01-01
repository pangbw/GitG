# 已知占位与限制

首版 Windows 预览包（`gitg.exe`）里**故意**还是占位或已知偏差的地方，验收时不必当 bug 报。

## 界面占位

| 位置 | 现状 | 备注 |
| --- | --- | --- |
| 左栏「筛选」 | 点了弹 toast「筛选：后续版本」 | `src/ui/main_content.rs` |
| Bar B「＋ 添加工作树」 | 点了弹 toast「添加工作树：后续版本」 | `src/ui/bar_b.rs` |
| ~~索引指示器百分比~~ **已修** | 右上角指示器只剩 spinner + 「索引中」，百分比只出现在正在跑的同步按钮上（「抓取 13%」），同步条进度条读 `sync_progress`。`IndexIndicator.percent` 字段已删 | backlog `gtask_29e6729e5e` |
| ~~落后提示~~ **已修** | 拉取按钮悬停：落后 ≥ 1 时显示「拉取 · 落后 N 个提交」（与 worktree 标签 ↓N 同源），落后 0 / 无上游 / 快照未到保持「拉取（选择策略）」；禁用态只说原因 | backlog `gtask_f2540bf3f6` |
| 主区仓库名 | 竖排占位块已移除；主区头部为横排「提交图 · {名称} · …」，名称来自真实路径文件夹名（`session.name`），但仍未接完整 `RepoMeta` | 待接 `RepoMeta` |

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
- **提交按钮禁用态文字色（`#D4D4D4`，`1412ca9` 已修）**：旧版走 CPUI `.disabled(true)`，
  整棵子树按 `theme.disabled_opacity` 压暗，`primary` 的文字取 `accent_foreground`
  （暗色主题纯黑），渲染出来是 `#162846` 压在 `#2D518D` 上，对比度约 1.9:1（AA 要 4.5）。
  现在禁用态自绘同尺寸按钮面（高 `control_height`、圆角 `radius`、全宽居中）：底色仍取
  主色按 `disabled_opacity` 叠面板面（暗色 = `#2D518D`，与旧版逐位一致），文字直写
  `#D4D4D4`（对 `#2D518D` = 5.30:1）。**状态行同改 `#D4D4D4`**：旧版 `7140eb5` 改过、
  `1412ca9` 误回退成 `.muted()`（#A1A1AA 对面板面 3.07:1，AA 不过），现已直写同色
  （对 `#1F1F23` = 5.30:1）。启用态（`#3B82F6` 底 + 黑字）与开关/勾选色不受影响。
  **口径校正（gtask_4658822919 复算）**：3.07:1 是 #A1A1AA 对 #2D518D（旧禁用提交按钮底）
  量的；侧栏暗底 #1F1F23 上 #A1A1AA 实为 6.41:1，本来就过 AA。真正不达标的是亮色主题
  选中行（#6D6D76 对 #E0EBFE 4.27:1、选中+hover #D4E4FD 3.98:1）与暗色选中+hover
  （4.80:1，余量太薄）。修法：只动 `Theme::muted_foreground` 一个 token —— 暗
  `#A1A1AA` -> `#B4B4BD`、亮 `#6D6D76` -> `#56565E`（设计稿的 `#57575F` 对选中+hover 底
  5.23:1 差 0.07，深一档后四张底全 ≥ 5.3:1），两主题 × 四张底（surface / hover /
  选中 / 选中+hover）全部 ≥ 5.3:1，暗色 muted 对 surface 7.98:1 ≤ 9:1 保留主次层级；
  48 处 `.muted()` 消费点不用改。
  另记一笔（**A/B 之谜已结案，首帧重置已修**）：`apply_theme` 首帧
  `set_themes(Theme::light(), Theme::dark())` 会把 `main.rs` `tune_theme` 设的
  `disabled_opacity` 重置回 0.5 —— 之前 0.7/0.9 两发 A/B 渲染逐位相同的真因就在这：
  两发 exe 的 knob 改动都被首帧重置吃掉了，跑的其实是同一个 0.5。不是「按钮不吃这个
  字段」，也不是「合成模型错了」。现在禁用态按钮已改自绘、两色直接从 `theme.accent` /
  `theme.surface` / `theme.disabled_opacity` 现算（`disabled_commit_button_colors`），
  不再依赖 CPUI 的整子树压暗路径。**首帧重置已修（gtask_4658822919）**：`Options::themes`
  与 `apply_theme` 现在共用同一份 `app::tuned_themes()`，首帧不再重置定制值；
  `disabled_opacity` 统一钉在 CPUI 默认 0.5 —— 若让当年那条 0.7 真生效，禁用提交按钮底
  会从 #2D518D 变 #3364B7，#D4D4D4 文字对比度从已验收的 5.30:1 掉到 3.88:1 挂 AA，
  所以 0.7 提亮档随统一入口一并作废（单测钉死 `#2D518D`/`#D4D4D4` 这对色）。
- **窗口落地抖动（`07975a8` 补救）**：同一份 exe 反复启动，主窗口有时停在
  `-32000,-32000 199x34` 停放位不动；探针钉住原因是「居中算完时窗口还没创建」。
  补救：探针头 30 帧里 `raw` 从 None 变 Some 的那一帧补一次 `SetWindowPos` 居中
  （幂等：只认刚出现那一帧，且只在 x < -1000 时动）。**40 轮正式口径**
  （`baseline-window.ps1`，第二桌面 `GitGTest`，2027-01-01 05:00–05:12，两发同一份
  exe sha256 `92CA7EF1DFC3`）：`OK_SIZE/OK_CONTENT 40/40`、`PARKED 0/40`、`NOWINDOW 0`、
  `MISSED 0`（逐轮数据 `gitg-preview/windows-preview/t20-40rounds-2027-01-01.txt`，外部预览包，不在仓库内）。
  每轮 `sep_x=350/350`、`2D518D_h=40(y848..887)`、`3B82F6_h=21(y579..599)`、
  `button_h=40(from=2D518D)`、截图非纯色（distinct≈1097、最大色占比 45%）。
  **诚实脚注（@rust 裁）：41/41 轮（含 1 轮硬门）`diag remedy ok=false`，补救路径一次都没被
  行使** —— 40 轮窗口全都一落地就位（x < -1000 从未出现）。所以这 40/40 的严格读法是
  「**补救在场的前提下 PARKED 未复现**」，不是「补救证明有效」；且第二桌面本身可能改变了
  失败形态（历轮 PARKED 全在活动桌面上量的）。别让后人把「没触发」读成「不需要」。
  验收口径不变：**启动 → 等 12 秒 → 枚举窗口 → 不在位就重开，最多 5 轮**
  （`demo/windows/acceptance-shot.ps1`）。
- **测试工装（第二桌面）**：`baseline-window.ps1` 默认 `CreateDesktop` 建私有桌面 `GitGTest`、
  `CreateProcess` 带 `STARTUPINFO.lpDesktop` 起 gitg，枚举一律走 `EnumDesktopWindows`
  （`EnumWindows` 看不见别的桌面上的窗口），Owner 当前桌面零闪现、零焦点抢占。
  跨桌面截图必须用 `PrintWindow(hwnd, hdc, 3)`（`PW_CLIENTONLY|PW_RENDERFULLCONTENT`），
  `flag=1` 在非活动桌面上拿到的全是 `#000000` —— **实测结案，不是推演**：`flag=3` 在
  非活动桌面拿真帧（40/40 轮 distinct≈1097、最大色占比 45%、sep_x=350 可从截图解析）。
  节流风险在 flag 上，不在桌面可见性上。另：**抓图进程自己必须先
  `SetProcessDpiAwarenessContext(-4)`**，否则 `GetClientRect` 拿到的是未缩放坐标
  （1100×720 而非 1375×900），按钮带会整段扫空 —— 这个坑今晚踩了三次。
  `-ActiveDesktop` 回退到旧的活动桌面路径。
- **窗口靠 `set_zoom` 的副作用落地**：`set_window_size` 自己不会创建窗口 —— 不调
  `set_zoom` 时按 pid 枚举只剩辅助窗口。所以隐式路径**无条件调一次 `set_zoom`**，
  值取 `auto_zoom_target` 的结果（现在恒 1.0，即不补偿）。
- **补偿方向实测结论**：panel 物理宽随 zoom 线性变化（0.5→280，1.0→560，2.0→1137），
  目标是 560（280 逻辑 × 2），所以宿主 200% 下**不需要补偿**；之前的 0.5 是把内容摊薄成
  一半，2.0 是放大成两倍。隐式分支不打专属日志行，看通用的 `window=… zoom=… applied_zoom=… source=…` 那行。
- **`共 N 条` 页脚钉底**：面板只有一条提交时页脚离列表很远（设计师观察），比例修好后仍在，
  待她复测确认是否算定位缺陷。
- **显式 `--size` 会绕过工作区收缩**：宿主上 `GITG_ZOOM=0.5 --size 1240x860` 让窗口涨到
  2480x1720（比 1440 高的工作区还高），窗口直接开到 -16000,-16000 不可见。
  不带 `--size` 走默认 1100x720 时 clamp 正常，窗口 1113x756 可见。
  双击启动（不带参数）是现在唯一验过的可用配置。
