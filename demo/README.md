# 演示环境（预览包与截图复现）

这个目录只放**外部条件**：把 GitG 跑起来、造演示仓库、在 Windows 宿主上截图与断言。
进度事件本身的可观测性（回调日志、发布点日志、`GITG_DEMO_PROGRESS` 注入开关）在代码里，
见 `src/demo.rs` 与 `GITG_TRACE_PROGRESS` / `GITG_TRACE_TOAST` / `GITG_DEBUG_LAYOUT`。
两边没有耦合，可以单独回滚。

## 为什么必须走 X11 后端

WSLg 的 Wayland 路径把 surface 报成可见窗口的 2 倍（`window=2200x1440` 而桌面窗只有
1100×720），所以任何 `--zoom` 都救不回来。`x11/run-x11.sh` 用 XWayland：

```sh
unset WAYLAND_DISPLAY
DISPLAY=:0 WINIT_X11_SCALE_FACTOR=1 ./target/debug/gitg --size 1138x779 <repo>
```

`1138x779` = 客户区 1100×720 加上 X11 装饰（左 38px、上 59px），截图后客户区正好完整。

## 目录

| 脚本 | 作用 |
| --- | --- |
| `x11/run-x11.sh` | X11 后端启动，默认补 `--size 1138x779`，日志写 `/tmp/gitg-app.log` |
| `x11/git-daemon.sh` | 起 `git daemon`（9418）+ 限速代理（19418，两个方向都限 1.5MB/s） |
| `repos/make-states.sh` | 造演示仓库 01-dirty … 05-diverge（状态形态） |
| `repos/make-06-behind.sh` | 造 06-behind（本地落后上游 2 个提交） |
| `repos/make-sync-repos.sh` | 造 07-rejected（推送被拒）、08-firstpush（首次推送设上游） |
| `repos/make-10-progress.sh` | 造 10-progress（多对象 + 大总量，慢传输进度条素材） |
| `windows/make-demo-repo.sh` | Windows（Git Bash）侧造演示仓，临时目录用 %TEMP% |
| `windows/acceptance-shot.ps1` | 验收截图重试门：启动 → 等 12 秒 → 枚举窗口 → 不在位重开，最多 5 轮 |
| `windows/baseline-window.ps1` | 第二桌面工装（CreateDesktop + EnumDesktopWindows + PrintWindow flag=3） |
| `windows/content-assert.ps1` / `windows/deskshot.ps1` | 截图内容断言 / 第二桌面截图 |
| `x11/throttle.py` | git daemon 的限速代理（git-daemon.sh 调用） |
| `shots/capture.ps1` | 找到 GitG 窗口并 `PrintWindow` 存 PNG |
| `shots/click.ps1` | 按截图坐标点击（窗口原点从 `GetWindowRect` 取，不写死） |
| `shots/assert-rows.ps1` | 空闲帧与目标帧逐行比对，定位同步条/按钮区域 |
| `shots/assert-region.ps1` | 统计指定区域的颜色分布，用来确认某个控件真的在画面里 |

## 同步进度那一态怎么拍

`file://` 本地传输几十毫秒就结束，会被 worker 的「<150ms 不发 Job」规则抑制，
截图必然拍不到进度条。`10-progress` 用 `git://` + 约 114MB 的包 + 限速，实测一次 fetch
约 77 秒，进度回调与 Job 发布两侧都有记录：

```sh
GITG_TRACE_PROGRESS=1 bash x11/run-x11.sh /tmp/gitg-demos/10-progress
# 点「抓取」后轮询日志，出现「接收对象 x/403」再截图
grep transfer_callback /tmp/gitg-app.log | tail -3
grep "job progress publish" /tmp/gitg-app.log | tail -3
```

截图脚本不要用固定延时：轮询 `transfer_callback` 的计数增量，涨了再拍。

## 已知限制

- `GITG_DEMO_PROGRESS` 只造数据，证明不了 libgit2 回调那一段；那一段只能靠 `git daemon` 慢传输。
- 截图坐标里的装饰偏移（38/60）来自这台机器的 WSLg X11 装饰，换机器要重新量。

## 起慢传输

```sh
bash demo/x11/git-daemon.sh /tmp/gitg-net
```

## 可观测性开关（在代码里，不在本目录）

这三个开关只影响日志，不改变行为：

| 环境变量 | 作用 | 输出示例 |
| --- | --- | --- |
| `GITG_TRACE_PROGRESS=1` | 打印底层进度回调、Job 发布点与 Job 抑制 | `[gitg] transfer_callback #1300 op=Fetch stage=接收对象 done=396 total=403` |
| `GITG_TRACE_TOAST=1` | 打印 toast 文案与错误 `detail` | `[gitg] toast error 远程仓库不存在或无权访问` / `[gitg] toast detail NotFound: the remote repository does not exist` |
| `GITG_DEBUG_LAYOUT=1` | 同步按钮坐标变化时打印客户区坐标 | `[gitg] layout "抓取" rect=Rect { x: 881.0, y: 37.5, w: 52.0, h: 23.0 }` |

`GITG_DEMO_PROGRESS=<n>` 的单位是**步数**，不是毫秒也不是百分比：

- 默认未设置＝关闭。`0`、空值与非法字符都当作关闭。
- 每步间隔 `demo::STEP_INTERVAL = 150ms`，所以 `=20` 会持续约 3 秒。
- 注入的总数固定为 400，日志里的 `done=66/200/400` 是按步数等分推进的中间值，
  最后一步一定走满 `done=400 total=400 percent=100`。
- 阶段文案按真实回调顺序推进：`开始` → `计数对象` → `压缩对象` → `接收对象`。
- 它只造数据，不经过 libgit2 回调，所以**不能**用它证明真回调那一段。
