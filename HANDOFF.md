# HANDOFF：踩过的坑

- 编排会话的输入框要从会话持有的执行路由取模型名、菜单勾选和思考档位。排查显示与实际请求不一致时，按内核会话 ID 对照网关的 `turn`、`orchestrator_plan` 和 `auto`；三者可能各用不同模型。
- **经 magpie `/v1/messages → /v1/responses` 调 GPT 推理模型必须同时带 `thinking: {"type": "adaptive", "display": "summarized"}` 和 `output_config.effort`**：只发 `output_config.effort` 不带 `thinking` 时，magpie 不会把上游 `reasoning_summary_text` 转成 Anthropic `thinking_delta`（即使 `usage.output_tokens_details.thinking_tokens > 0`），界面思考块会完全为空。

接新任务前先读这一页；踩到新的坑就往对应小节加一行（是什么现象、为什么、怎么绕开）。
按主题分节，写完超过一屏就往下归档。

- 推理用完输出额度时，Command Code Plan 会发含 `empty reply` 和 `whole output spent on reasoning` 的流错误，其他端点可能只发空的 `length`。工具循环从已提交结果重试当前请求一次，保留有正文的半截报告，并沿用原有的截断工具保护。

- 无头交互回归用 #[gpui::test] 时，测试模块显式导入类型；use super::* 会把 GPUI 的 test 宏也带进来，导致生成的内层测试递归展开。
- **低频头像动画**：GPUI 通知子视图也会标脏祖先。子代理精灵把六拍掩码随图片提交给 Scene，由 Windows 在换拍时重呈现；无头验收可对同一场景间隔一拍读回两次。
- **Windows 托盘与无头验收**：关闭策略只挂在交互式主窗口，隐藏验收实例继续用 `WM_CLOSE` 结束。托管先注册图标再隐藏；点系统通知要先显示隐藏的 HWND，GPUI 的 `activate_window` 只会主动还原最小化窗口。关闭弹窗可用截图构建配 `CLAUDESKTOP_OPEN=close-window` 离屏验收。

- 设置页改默认模型时，现有会话仍持有建会话时的服务商和模型配置；子任务继承父会话。跨端点回归会挂起父、子两条请求，改默认模型后验证新会话的请求去向和旧会话收到的报告。
- 主会话换模型后，`task_send` 续发旧子会话也要按角色、子任务设置、当前主模型的顺序重新选模，并将本轮模型传给桌面端。休眠续发的回归测试核对实际请求里的模型和上一轮报告。

- **右侧子代理卡取活跃状态**（2026-11-29）。`Session::subagents` 同时存历史报告，不能按表里的条目数显示。托管子会话同一轮会发 `SubagentFinished` 和 `ChildSessionClosed`，退场时刻只取第一条，续发清空，重放不写。终态行原位淡出再移除，避免 `Reveal` 在终态初帧把图标裁掉。隐藏窗口验收见 `.claudesktop/bench/subagent-sidebar-20261129/overview-lifecycle.png`。
- **子会话休眠与续发**（2026-11-29）。子会话 ID 含 `/`，快照文件名须换成单个安全组件。先发布报告，再在工作线程卸载上下文。续发先占运行名额，恢复后才追加指令。桌面快照读取期间，把续发指令与后续事件按顺序回放；父会话回放生命周期事件时，不再对同一子会话重复执行续发或归档。 子会话没有自己的 `TurnEnded`，终态处理须刷出合并中的最后一块正文并关闭日志句柄。 回归覆盖同一父会话连续完成 13 个子任务、恢复第一份上下文、关闭后清理快照。隐藏窗口验证四份报告逐次交付、再续发一次、日志顺序及重启后侧栏展开、收起和重看，见 `.claudesktop/bench/subagent-reclaim-20261129-03/`。
- 后台命令可能先于发起轮结束。完成快照和 `TurnEnded` 都要尝试领取续办，在内核按会话原子消费；后台结果单独标记轮次，否则统计会覆盖用户刚聊完的那一轮。
- **子任务改为纯后台自动回报（移除 `task_wait` 与 `wait` 参数）**（2026-11-30）：`task` / `task_send` 统一异步派发、完成时自动通过 `SubagentWaitReady` → `SubagentResumed` 推送主对话，与命令行 `bgtasks` 各自独立共享 `resume_background` 调度口；仅保留 `task_close` 用于取消并丢弃待汇报子任务，避免主会话漏等。
- **Windows 清理远端跟踪引用**（2026-11-29）：沙箱内 Git 连不上本机代理时，授权后运行 `git remote prune origin --dry-run` 核对名单。PowerShell 文本管道的 CRLF 会让 `git update-ref --stdin` 报 `extra input`。核对提交仍可从其他引用找到后，直接用 `git remote prune origin`。
- **清理被工作树占用的已合并分支**（2026-11-29）：工作树有未提交改动时，可在原提交执行 `git switch --detach <原提交>`。核对操作前后的状态与差异一致，再用 `git branch -d`。
- **移除旧工作树前检查被忽略的文件**（2026-11-29）：普通 `git status` 看不到 `.cargo/config.toml` 和 `.claudesktop/` 等本地数据。用 `git status --short --ignored` 核对，再把需保留的内容归档并逐文件校验。

- Goal 领取部分子任务报告时须沿用同一目标的取消标识与剩余步数，否则第二份报告会变成普通消息，绕开目标验收。回归见 `goal_resumes_with_partial_reports_and_reviews_only_after_both_arrive`。
- **Goal 验收防死循环与挂起续办领养**（2026-12-04）：验收熔断不能只比对候选回复逐字相等（执行模型微调措辞就会清零计数，2026-12-03 曾出现连续 12–25 轮 0 工具空转）；改按「连续无新工具/子任务进展的打回次数（3 次，逐字重复 2 次）」和「单次目标累计打回 `continue` 上限（8 次）」双熔断，并将计数传给验收请求；新目标、挂起续办与重开恢复须对称领养待完成子任务及 `bgtasks` 续办，取代旧挂起目标时中止旧子任务；同步补齐自动压缩失败/停滞禁重压（单轮最多 3 次）、连续 8 步全失败熔断及 MCP `tools/list` 游标防死循环（最多 64 页、拒绝重复游标）。
- 同轮 `PlanReplaced` 会原位更新待办，对话条数不变。弹出的计划面板按 `plan_revision` 刷新，避免每帧扫描历史。待办重排和报告重放用稳定 ID 关联。无头显示验收见 `.claudesktop/bench/todo-subagent-links/todo-reports.png`。
- Git 改动面板用 `git diff --no-ext-diff` 关闭外部 diff。把选项放在 `diff` 前会被 Git 拒绝，未提交档会悄悄显示空白。
- Goal 日志先记录扣减的模型请求预算，再发请求。后台登记只在进程中有效，重开后保留已完成报告和验收记录，等用户点击继续。旧验收记录按目标 ID 和递增版本恢复，跨重启的命令结果提示重新核对。
- 子任务独立 worktree 从父会话已提交的 HEAD 检出，父目录的暂存、未暂存和未跟踪文件不复制。子任务写出的检查点留在子会话，避免父会话回退误改另一个工作树。

## 构建 / 测试

- **发布前同步 `Cargo.toml` 和 `Cargo.lock`**（2026-11-30）。`v0.21.1` 的标签已推送，但锁文件仍记录三个 workspace 包为 `0.21.0`，GitHub Release 在 `cargo build --release -p claudesktop --locked` 失败，未生成草稿。提交两处版本变更后，先用 `--locked` 验证，再打发布标签。
- **并行工作区共用 `D:/t3` 时核对依赖产物**（2026-11-29）。隔离副本的 Clippy 曾读到其他工作区编出的 `QuestionAnswer` 枚举，报源文件里不存在的分支。更新隔离副本 `crates/core/src/lib.rs` 的修改时间强制重编，Clippy 和工作区测试通过。
- **侧栏无头交互需要先绘制命中区**（2026-11-29）。隐藏窗口发 `WM_MOUSEMOVE`、按下、拖动或松手后，用 `WM_GPUI_FORCE_UPDATE_WINDOW`（`0x405`）推进离屏绘制。展开后根据新位置点「收起」，避免点到新增行。左右卡片展开、收起、拖动落位和重启保序的截图在 `.claudesktop/bench/sidebar-cards-20261129/`。
- **Codex 沙箱的临时 HTML 可能跨调用不可见**（2026-11-29）。`am render` 回退到带 `#!sandbox` 的 `Temp` 后，下一次命令找不到产物。用 `--no-open -o` 直接写入项目忽略的 `.claudesktop/answer-me-with-html/`，再用产物路径交付。
- **并行压测的回环请求和进程树采样**（2026-11-29）。控制口有发现文件但 Node 连回环报 `EACCES` 时，检查沙箱网络权限。旧采样按父 PID 递归并缓存一秒，曾在 4 个主会话组误计 237 个进程。`-LiveTree` 每次用 Toolhelp 取进程快照，比较父子进程的创建时间排除过期父 PID，并同时采样主进程线程数。旧结果留档用于排查。
- **混合并发基线**（2026-11-29）。`tools/parallel-bench.mjs` 实跑 1 / 4 / 12 主会话各三轮，每主会话 4 子代理，核对 51 个主会话及 204 份子会话日志。12 + 48 组的控制口 p95 三轮中位 149 ms，最多 49 个本地模型请求在途。单轮 1000 条冷历史组达到 439 ms。控制口往返是代理指标，输入到绘制另测。数据在 `.claudesktop/bench/parallel-baseline-20261129-03/`、`parallel-cold-20261129-01/` 和 `parallel-faults-20261129-01/`。
- **并发诊断构建无需截图依赖**（2026-11-29）。Release 开截图特性以 6 个作业并行编译时，`gpui-component` 报 LLVM 内存不足。并发探针改用无新增依赖的 `parallel-trace`，固定 `D:/t3` 并用 `-j 1`；别在压测进行时同时编译。
- **并发控制口长尾主要在 GPUI 排队**（2026-11-29）。同一 Release 开关交替测试 200 / 1000 条冷历史各三对，均为 12 主会话 + 48 子代理。6 个逐轮最慢探针的 85%–96% 花在排队，子会话创建和收尾用掉事件处理时间的 49%–64%。先验证事件消费让步与父子状态同步频率。原始汇总在 `.claudesktop/bench/parallel-trace-build-20261129/diagnosis.json`。串行构建通过，已采样的 Cargo、编译器和链接器合计最高约 2.13 GiB。
- **内核事件消费按 4 ms 让步**（2026-11-29）。mpsc 持续 ready 时不会自己挂起，达到预算后唤醒当前任务并返回一次 Pending。完整处理当前事件后才让步，顺序不变。200 / 1000 条冷历史各三对，12 主 + 48 子，输入到离屏绘制 p95 三轮中位 101 → 37 / 146 → 44 ms。整批时间分别 +5.4% / +0.2%，内核事件入队到消费 p95 则 39 → 125 / 52 → 162 ms。原始对照在 `.claudesktop/bench/parallel-budget-build-20261129/comparison.json`，保留绘制触发与硬件呈现的边界。
- **侧栏子会话归属一次建索引**（2026-11-29）。旧分组让每个父会话扫描整份列表，折叠预览还会再扫。新索引按父令牌和持久化 ID 合并，去重并保留打开顺序；指纹只算时间档位。12 主 + 48 子且有 1000 条冷历史时，侧栏同步每轮累计中位 262.5 → 54.2 ms，输入到离屏绘制 p95 中位 51.9 → 45.7 ms。对照固定 4 ms 事件预算，数据在 `.claudesktop/bench/parallel-sidebar-build-20261129/comparison.json`。
- **后台子任务终态可能早于派发回执**（2026-11-29）。父卡片保留已到达的终态，历史给模型保留当时的派发回执，报告由后台续办单独送入。主轮让出时，后台子任务的审批与工具状态要留给子任务自己收尾。 控制接口的 `wait: true` 到主轮让出就可以返回。用隐藏窗口和四个可单独放行的模拟子会话验证，父会话先回复用户追问，再收到四次单报告续办。日志在 `.claudesktop/bench/parallel-1795929766433/`。
- **子任务报告合并按完成时刻排序**（2026-11-29）。等主轮空闲再领取时，等待登记顺序可能和报告返回顺序相反。空闲会话收到停止后也无需等前台结束事件。隐藏窗口用 `subagent-stop-check.mjs` 验证先返回 3、1、4 号报告，停止中途插问后按该顺序续办，2 号仍可单独唤醒，空闲时重复停止仍返回 `idle`。结果见 `.claudesktop/bench/parallel-1795930332666/`。
- **隔离源码快照可用 ZIP 保留中文路径**（2026-11-28）。本机 `tar.exe` 解 `git archive` 生成的 TAR 时，部分中文文档路径报 `Invalid empty pathname`。改用 `git archive --format=zip` 和 `Expand-Archive -LiteralPath` 已复核。
- **本机 cargo 在 `D:\dev\cargo\bin`，不在 PATH 里**（2026-11-25）：`cargo`/`rustfmt` 直接敲会报「无法将 cargo 项识别为 cmdlet」。先 `$env:Path="D:\dev\cargo\bin;$env:Path"` 再构建；目标目录固定 `$env:CARGO_TARGET_DIR="D:/t3"`，否则 `ring` 在项目内 `target` 下报 D8050。
- **lld 链接器要用 `rust-lld.exe`，不是 `gcc-ld\lld-link.exe`**（2026-11-25）：本机 `D:\dev\cargo\config.toml` 里配 `linker` 时，`lib/rustlib\x86_64-pc-windows-msvc\bin\gcc-ld\lld-link.exe` 是固定 link flavor 的构建，会忽略并拒绝 rustc 传来的 `-flavor link`（报 `could not open 'link'`）；同目录树的 `...\bin\rust-lld.exe` 是多路复用器，接受该参数。链接器配好后 debug PDB 从 660 MB 降到 120 MB。`[profile.dev]` 与 `[profile.dev.package."*"]` 都设 `debug = false` / `line-tables-only`；`D:/t3/debug` 清理旧增量后从 20.8 GB 降到约 3.8 GB。裁剪 tree-sitter feature 后 debug exe 117.5 → 107.6 MB，`syntax.rs` 的别名表对缺失语言自动跳过，不用改代码。
- **桌面端没有 lib target**：`cargo test -p claudesktop --lib` 报 "no library targets found"，单测入口是 `cargo test -p claudesktop --bin claudesktop`。
- **全量测试链接时盘满**：保留 `D:/t3`，用 `compact.exe /C` 无损压缩明确列出的旧 exe / PDB，
  再用 `CARGO_INCREMENTAL=0` 和 `cargo test --workspace -j 1` 串行重跑，不用清掉整个缓存。
- **程序自己正跑着时编不了桌面端 exe**（2026-11-27）：`cargo build -p claudesktop` 报
  `failed to remove ...\debug\claudesktop.exe`（os error 5），因为 `D:/t3/debug/claudesktop.exe`
  就是正在运行的这个应用。Windows 允许**重命名**正在运行的 exe：先
  `Rename-Item claudesktop.exe claudesktop-prev.exe` 再编，进程手里的旧句柄照旧有效；
  新 exe 编好后旧的备份要等应用退出才能删。顺带：`CLAUDESKTOP_BG_PREVIEW=dock|dock-open|menu`
  （`headless-screenshot` 构建）会塞几条假后台任务，配 `CLAUDESKTOP_DATA_DIR` 隔离数据目录
  就能拍停靠条 / 顶栏弹层，实拍在 `.claudesktop/bench/bg-tasks-01/`。
  若 Release 已链接，但更新 `D:/t3/release/claudesktop.exe` 时才报 os error 5，可核对 `release/deps/claudesktop.exe` 的新时间戳，直接将本轮产物传给打包脚本，再用包内同一份 exe 做无头验收（2026-11-29 已验证）。
- **`Get-Content -Raw | Set-Content` 往返会永久损坏 UTF-8 源码**（2026-11-25）：PowerShell 5.1 的 `Get-Content` 默认按 ANSI / GBK（CP936）解码，中文变乱码；GBK 解不开的字节被替换成 `?` 并吞掉后一个字节（`— ` 变 `鈥?`），再写回 UTF-8 就丢了原文。本轮对 `vendor/gpui-base/src/text/node.rs` 做 `-replace` 时中招，编译报 `unknown start of token: \u{e15f}`。改源码一律用 Edit / Write 工具；非要用脚本就先 `[IO.File]::ReadAllText($p,[Text.UTF8Encoding]::new($false,$true))`。抢救办法：按 CP936 把乱码还原回字节，再把每处 `?` 用 `git show HEAD:file` 的上下文补齐（脚本留在 `D:/t3/repair_node.py` 可参考）。
- **PowerShell 的 `>` 重定向会写坏 UTF-8 源码**（2026-11-25）：`git show HEAD:file > out.rs` 之后的文件是 UTF-16 且带 BOM，粘回仓库会让整个文件变成二进制 diff。要还原被自己改过的文件用 `git restore --source=HEAD --worktree -- <path>`；读带中文的文件用 `[IO.File]::ReadAllText($p,[Text.Encoding]::UTF8)`，`Get-Content` 默认按 GBK 解码会出乱码。
- **`**加粗链接**` 星号外露在 2026-11-14 的 vendor/markdown 补丁里已经修好**（2026-11-25 复核）：用探针把 12 组 `**http://…**` 写法在有 / 无补丁下对比，输出完全一致；真正还漏网的是 `close_dangling_markup` 按单个反引号数奇偶配对行内代码（双反引号里夹单反引号时把代码里的 `**` 当成粗体标记），改用同长反引号串配对后修好。
- **D 盘满时可复用 Release 缓存换盘续编**（2026-11-25）：`gpui-component` 写 `.rlib` 报 Windows 错误 112 后，用 `robocopy /E /COPY:DAT /DCOPY:DAT` 把 `target/release` 复制到可写临时目录的 `release` 子目录（跳过锁文件、`*.rcgu.o` 和旧的桌面 exe / PDB），再用 `cargo build --release -p claudesktop --locked --offline --target-dir <临时目录>`。本次复用了已编好的依赖，普通 Release 构建通过，旧的 `target/release/claudesktop.exe` 仍是上一次的产物。
- **`CLAUDESKTOP_STRESS` 报完统计不会自己退出**（2026-11-24）：busy 模式 5 秒后 `stress_report()` 打完就留在前台（只有 `CLAUDESKTOP_STRESS_SESSIONS` 那条会定时退出）。脚本里跑要设 `CLAUDESKTOP_STRESS_OUT=<文件>`（默认写 stderr），`Start-Process -PassThru` 起进程、等够时间再 `Stop-Process`，否则管道一直挂着看不到结果。同一台机器上还开着正式实例时数字会被抢 CPU，最好先关。
- **Windows SDK 的 Lib / Include 曾被掏空，`setup.exe modify --add` 不修**（2026-11-24，已修复）：现象是编译卡在 `LNK1181 无法打开输入文件 kernel32.lib`，`C:\Program Files (x86)\Windows Kits\10\` 只剩 `bin` / `Redist` / `DesignTime`。此时 `vswhere -requires Microsoft.VisualStudio.Component.Windows11SDK.26100` 仍返回安装路径，`modify --add` 6 秒退出 0（组件登记着，MSI 的 `Lib`/`Include` 文件没了）。正确做法是跑 `setup.exe repair --installPath ...\2022\BuildTools --quiet --norestart`：它会先自更新 installer，再在后台进程里重装缺的 MSI；父进程立刻返回，要以 `Get-Process setup` 是否退出为准。修复后 `Windows Kits\10\Lib\10.0.26100.0\um\x64\kernel32.lib` 回来，`cargo check` 通过。
- **Windows 沙箱里的 exe 可带低完整性标签，离开沙箱双击也不一定恢复**（2026-11-24）：滚轮候选从 Explorer 启动后，进程令牌仍为 `S-1-16-4096`。用该进程的令牌只请求目录的 `FILE_ADD_FILE`，用户目录、桌面、文档和默认会话目录均返回 Windows 错误 5，低完整性的工作区可写。排查导出弹窗和历史不落盘，先核对实际运行的 exe、令牌完整性和目标目录；版本号相同不代表是同一构建。给用户验收时，从发布 ZIP 用资源管理器重新解压到普通用户目录，不复用沙箱解压的 exe，也不改目录权限。
  2026-11-29 再次复现：`dist` 里的 exe 继承低完整性，隔离到同样低完整性的工作区做无头验收会漏掉。交付直跑路径前核对 exe 的完整性标签，并从普通目录启动同一 SHA256 的产物，确认其进程令牌能对真实会话目录请求 `FILE_ADD_FILE`（无需写入用户数据）。
- **桌面 exe 已打开时，沙箱内 `Get-Process` 可能漏报**（2026-11-29）。在获准的宿主命令里启动 v0.21.0 后，沙箱命令找不到该 PID，但桌面窗口列表仍能看到同一个窗口句柄。先核对桌面窗口或同权限环境里的进程再决定是否重开。
- **磁盘余量不足时截图构建可能报 `LNK1318: LIMIT (12)`**：本轮临时 PDB 已 503 MiB，删除后普通链接仍失败；
  曾只为截图 exe 加 `cargo rustc … -- -C link-arg=/DEBUG:NONE` 临时通过。清理旧临时 target 释放约 16 GiB 后，
  标准 `cargo build -p claudesktop --features headless-screenshot` 重新通过；最终验收用标准构建，不能用早期绕过结果代替。
- **LLVM 输出失败也要查磁盘空间**（2026-11-16）：内核对照构建报 `IO failure on output stream: no space on device`，D 盘只剩 44 KiB。
  本轮仅移除自己创建的失败源码副本 / LLVM 残片，以及逐 SHA256 核对过的重复构建 exe；有效普通候选仍在 `D:/t3/gateway-memory/receive-fixed/claudesktop.exe`。
  有效 ETW 原始记录改存 `.claudesktop/bench/gateway-memory/latency-etw-02/system.etl.gz`，599785472 → 112014444 字节；完整解压流的字节数与 SHA256 校验通过后才删除未压缩副本。
  原文 SHA256 为 `9eed1844faf58f502714e80c63c2387c127785d5b726c799748fb0a5c71ccb81`，清理后可用 662061056 字节；重做跟踪分析先解压，不能把压缩文件直接交给 TraceEvent。
- **Git Bash 调 `vcvars64.bat` 的路径会被多层转义吃掉**（2026-11-16）：直接拼 `cmd /c` 的引号或反斜杠，
  曾分别变成带字面引号的命令和没有分隔符的路径；Node `spawn` + `/s /c` 也可能报「文件名、目录名或卷标语法不正确」。
  已验证的稳法是把临时 `.cmd` 放在项目内的无空格相对路径，在脚本里 `call` vcvars 后运行 cargo，再从 Git Bash 执行
  `cmd.exe //d //c ".claudesktop\bench\_check-desktop.cmd"`（`//` 防止 MSYS 把开关当路径）；目标目录仍用 `D:/t3`。
- **调试环境变量是 `CLAUDESKTOP_*`，不是 `CLAUDEDESKTOP_*`**：多拼一个 `DE` 会让截图、样本、启动计时等钩子全部无效，表现为窗口照常启动但没有截图或日志。先核对 `main.rs` 实际读取的名字，不要据此推断启动卡死。
- **markdown crate 在 vendor 里打过补丁（2026-11-14）**：GFM 自动链接只把 ASCII 空白当 URL 终点，
  全角标点（`，。（）`）被连字吞进 URL（`http://a.b/，好的` 整句成链接；`**http://a.b/**（注）` 星号露出）。
  改动在 `vendor/markdown/src/construct/gfm_autolink_literal.rs`（标 `claudesktop patch`，详见
  `vendor/README.md`），回归测试 `chat.rs` 的 `autolink_ends_at_fullwidth_punctuation`。
  坑：路径里的 ASCII 标点（`/` `?` `=` `&`）必须继续吞、只有非 ASCII 标点才收尾——第一版补丁按
  「是标点就收」写，URL 的路径被砍掉，被这个测试当场抓回来。
- 本机内存小，本地 `cargo test` / `cargo check` 会因页面文件太小（os error 1455）失败：改动直接提交，验证交给 CI。
- **v0.15.0 分发验收**：本地普通 release 已通过 604 项 workspace 测试、fmt 和 Clippy；打包核对 exe 版本 / x64、ZIP 内三份文件及两份 SHA256。
  隐藏运行实际分发 exe，走真实窗口消息新建 / 切换 / 发送，4 个会话、7 次主会话回环请求已验证历史无损恢复、运行中回合不休眠、流取消、正常退出清快照和重启续接。
  GitHub 构建的下载包也通过同一组快查，exe 与 ZIP 内的 exe 一致，版本 / README / LICENSE / 两份 SHA256 全部核对；`dist/` 已同步为下载产物。
  快查仅把 idle 阈值缩到 2 秒，仍走生产的 30 秒回收定时器。下载包不设休眠开关和 idle 阈值的完整验收也已通过：601.028 秒后自动休眠，随后恢复 / 运行中保护 / 停止 / 正常退出清快照 / 重启续接全部成功。
  下载包 SHA256 为 `8be90fc5cf8c7a15e38082a30444a34f1f45d5a77ef7baedf984475b6a99e948`；空数据首帧 485.62ms，4 会话重启首帧 303.73ms（本机快查，非冷缓存 A/B）。
  原始记录在 `.claudesktop/bench/release-local-07/`、`release-github-fast-02/` 和 `release-github-default-01/`。
- **v0.16.0 发布候选**：`48026aa` 保留设置未保存草稿，`13ab5d1` 统一「自己说」提示；真实无头检查覆盖
  修改 → 关闭 → 重进保留 → 手动重开丢弃，截图 `.claudesktop/bench/settings-drafts-03.png`。注意重进走
  `open_settings`，不是同分类的 `select_settings_tab`。
- **工具图片资源表测试要共隔离锁**：`assets::tests::isolated` 会清空进程级资源表，并行显示快照测试若不持同一把锁，
  会偶发 `工具图片资源读取失败`。`7b4c7ee` 已统一隔离，随后 workspace 623 项测试、fmt、Clippy、普通构建和
  `release-clean-fast-01` 全部通过。干净 worktree 内 `target/` 仍会踩已知 `ring/cc-rs` 问题，按旧约定用 `D:/t3`；
  D 盘曾只剩 9 MiB，只清理了 24 GiB 可重建 debug 产物，未动原始验收数据。
- **v0.16.0 包**：`384a887` 更新 workspace 与 lock 版本。包内 exe / README / LICENSE 三文件正确，构建 exe 与包内 exe
  SHA256 同为 `1f3925b142f8d9e3299f7e1fa699c629988573ec1e30293fb6c272f0393bc6a7`，ZIP 为
  `9ec9f9dc90a28b3a8dc0b16e6ef13c06eff3139f5da142d65c45b1ec28edbb03`。包内快查 `v016-package-fast-01`
  通过（4 会话、14 次请求、双层休眠、停止、清理与重启续接）；`v016-package-default-01` 也通过：
  604.174 秒自动双层休眠，随后恢复 / 运行中保护 / 停止 / 正常退出清快照 / 重启续接全部成功。
- **v0.16.0 GitHub 构建**：master CI `43759000764` 通过（含 `-D warnings` Clippy 和 workspace 测试），tag 构建
  `43759466703` 通过，Release 保持草稿。下载 exe 的 SHA256 为
  `59ba57e093ad60a1dcb2fd9e39fae3a030ea465bb7e60536190b0efdc130cee9`，ZIP 为
  `affa841d6db4dec627211c3aec1522fd01d3f2467be22d45c7a0c0b4a7877295`；与本地构建不同是工具链差异，
  但 ZIP 内外和 `SHA256SUMS.txt` 一致。`v016-github-fast-01` 通过（4 会话、14 次请求、双层休眠、
  停止、清理与重启续接）；`v016-github-default-01` 也通过：603.027 秒自动双层休眠，
  随后恢复 / 运行中保护 / 停止 / 正常退出清快照 / 重启续接全部成功，`dist/` 已同步为下载产物。

- **隐藏窗口验收退出只关主窗口**（2026-11-16）：同 PID 还拥有平台内部消息窗口，给枚举出的所有窗口都发 `WM_CLOSE`
  会造成退出超时；按 PID + 标题 `claudesktop` 筛选主窗口后通过。复用 `.claudesktop/bench/release-window-driver.ps1` 的筛法，别批量关同进程的 HWND。
- **v0.21.0 下载包验收**（2026-11-29）。ZIP、内外 exe 和 `SHA256SUMS.txt` 与 GitHub 摘要一致。三对隐藏窗口使用 12 会话 / 577 轮，打开用量后观察 2 秒。v0.20.0 对 v0.21.0 的首帧中位 262.49 → 259.17 ms，CPU 937.50 → 640.63 ms，峰值提交内存 210.00 → 171.75 MiB，均为 0 次模型请求。两版打开用量时走各自的默认范围。复跑见 `.claudesktop/bench/release-v0.21.0/`。Python 驱动的轮次变量用 `pair_index`，避免覆盖窗口坐标换算用的 `round()`。
- **正式包也要用同一份 exe 验收**：`CLAUDESKTOP_HEADLESS=1` 隐藏窗口、每 250ms 离屏绘制；不用截图 feature 或文件控制入口。
  本机把 GUI 放到 `CreateDesktop` 新建桌面时，进程在 `main` 前以 `0xc0000142` 退出，不能拿它判断业务启动失败；
  验收走隐藏窗口、隔离数据目录和回环模拟端点，按自己创建的 PID 发送窗口消息，不切前台、不移动用户鼠标。
  窗口消息验收不要模拟 `WM_ACTIVATE`（实测触发了前台保护）；先向隐藏输入区派发鼠标按下 / 抬起以取得界面焦点，快捷键要补齐抬键。
  每步检查窗口仍隐藏且未到前台；`WM_GPUI_KEYDOWN` 的返回值不能代表业务成功（回车返回 1 仍会正常发送），应核对实际日志 / 请求和会话归属。
  退出后立刻重命名 stderr 日志可能遇到 Windows `EBUSY`；验收中每次启动直接写独立日志，避免用日志归档动作阻断重启续接检查。
- **隐藏窗口的 Ctrl 快捷键不能靠 `PostMessage(WM_KEYDOWN)` 伪造**（2026-11-15 正式包验收）：目标线程
  `current_modifiers` 读 `GetKeyState`，只投修饰键消息不会置位，Ctrl+N / Ctrl+Tab 返回 1 且未执行。
  不要为验收用全局 `keybd_event` 干扰用户；直接向隐藏窗口发侧栏新建 / 会话行的鼠标消息。
  老版重启后会落在空白新会话；续接验收先核对活跃会话的持久化 ID。
- **旧版启动只装入最近 100 份会话**（2026-11-29，已修复）。原版从 105 份日志只建出 100 个侧栏占位，磁盘文件仍齐全。
  新版装入全部元信息，按空间保存最后打开的会话 ID，启动只后台加载当前会话正文；没有 ID 或原会话已删除时选最近的未归档主会话。
  验收覆盖 105 份旧日志、旧会话重启自动打开、空白页退出后回到原会话、真实窗口续聊。
- **含中文的 `.ps1` 必须带 UTF-8 BOM**（2026-11-14 实锤）：PowerShell 5.1 对无 BOM 文件按
  ANSI（GBK）解码，中文注释 / 字符串里的 UTF-8 字节会跟后面的 ASCII 配对吞字符，
  报一堆莫须有的语法错（「,」后面缺少表达式、字符串缺少终止符）。Edit/Write 工具重写整个
  脚本会丢 BOM——改完用 `printf '\xef\xbb\xbf'` 补回头三个字节，再用
  `[System.Management.Automation.Language.Parser]::ParseFile` 验一遍。
- **`target/` 旧产物会坏**（2026-11-12 实锤）：`target/debug/build/ring-*/` 的 build script
  残留一旦被杀毒 / 360 动过，再编就在 `cc-rs` 报 `exit code: 2`（cl.exe 的 `D8050: 未能将命令行
  放入调试记录中`，真实原因被 cc 吞了）。同样的源码换个 `CARGO_TARGET_DIR` 就能编。
  **修法：`CARGO_TARGET_DIR=D:/t3 cargo build`（干净目录，一次性编完约 2 分钟）**，
  项目内新建 `target/compact-verify` 仍会在同一步失败（2026-11-13），仅换子目录不够。
  或删 `target/debug/build/ring-*` 后换新目录。别再顺着 cc-rs / vcvars / CFLAGS 排查——
  那条路本机已全部证伪（INCLUDE/LIB/并发内存都不是原因）。
- **拆模块时的三个必踩点**（2026-11-25，session / settings_view / builtin tools 大拆分）：
  ① 父模块 `pub(crate) use child::*;` 再接子模块 `use super::*;` 是循环 glob，rustc 不保证链式可见——
  兄弟模块之间直接写 `use super::files::*;`，被共享的项改 `pub(super)`；凡是原来 `pub(super)`
  的方法搬进子模块后含义会缩成「仅 settings_view 内可见」，外层 `app::keys` 调用的要升成 `pub(crate)`。
  ② 用「方法名 + 大括号计数」切函数会提前收尾（字符串 / 注释里有 `}`），按顶层 items 或方法边界切；
  ③ 切分点落在 `///` 注释和下一项之间会留下「empty line after doc comment」的孤儿注释，clippy 必报——
  文档注释要跟着函数一起搬。新增自由函数若在子模块里被 `impl` 块后插入，记得先闭合 `impl`。
- **`core.autocrlf=true` + `.gitattributes eol=lf` 下批量改 EOL 后 `git status` 会残留假脏**（2026-11-25）：
  工作区的 CRLF 一次性转成 LF 后，200 多个文件显示 ` M`，但 `git diff` / `git diff-files` 的 blob 哈希完全一致，
  `git update-index --refresh` 也清不掉（只对确认无改动的单个文件 `git checkout -- <path>` 才恢复）。
  **判断改动一律以 `git diff` 为准，不要被 status 的 M 数吓到**；正常编辑源码不需要手动转 EOL，
  git 提交时会按 `eol=lf` 归一，脚本批量改写时才要自己写 LF（见上一条 —— 全程用 Edit/Write）。

## UI / gpui

- **提问面板（`ask_user`）三项改造**（2026-11-29）：
  1. 协议层新增 `QuestionAnswer::Answers { answers: Vec<QuestionResponse> }`（每题 `selected: Vec<usize>` + `custom: Option<String>`），
     「自己说」从「中止本轮」变成正常答案回传；旧的 `Choices` / `SelfAnswer` 变体不能删，历史 `.jsonl` 和休眠快照还在里面对号。
     `ChatItem::Question` 新增的 `custom_answers` / `custom_selected` / `cursor` 一律 `#[serde(default)]`，漏一个旧快照就加载失败。
  2. 行内「自己说」输入框是 `ChatApp::question_input`（在 `ChatApp::new` 建一次）：换题靠 `question_input_for` 记住 `(卡片 id, 题号)`
     再 `set_value` 换成这题自己的草稿。在 `render_question_panel` 里 `cx.new` 会每帧重建，焦点和中文输入法组合态都会丢。
  3. 面板只在需要显式提交时画底栏（多选 / 选中「自己说」/ ACP 表单），单题单选点完即走；多题用可点的题签切换，
     切题不清空已选，题数大于 1 也不再显示「第 N/M 题」那行计数。ACP 表单（`QuestionView::id` 有值）不画「自己说」行，
     它的枚举字段不能提交 schema 外的自由文本。
     两处容易写错：**多选点第一项不能自动交卷**（否则来不及勾第二项，判定统一在 `ChatItem::question_auto_submits`），
     底栏按钮叫「下一题」还是「提交」看 `next_open_question` 还有没有别的题空着（先答完后几题再回第一题不能卡在「下一题」上）。
     「自己说」那一行点输入框只落光标、点左侧图标才切换勾选，删空文本也不反选——否则点一下就把手打的内容和底栏一起弄丢。
  4. 验收：`CLAUDESKTOP_OPEN=question[:multi|:many|:picked]` 摆出待答卡，截图在 `.claudesktop/bench/question-panel-03/`。

- **概览卡里嵌计划卡会画出双层框**（2026-11-28）：`ChatApp::render_plan` 自己带 `rounded_xl + border + CARD` 外壳和「计划 N/M」标题，`overview_pane` 的 `card_box()` 也有一层，于是同一条计划出现两层边框、两个标题。共用外壳的容器改用 `render_plan_rows`（纯步骤列表，`gap_1` + 每行 `plan_row`），对话流和计划 Pane 仍用 `render_plan`。
- **改右侧栏默认宽度后老用户看不到变化**（2026-11-28）：`workspace.rs` 启动时优先读 `<数据目录>/layout.json` 里的 `right_dock.size`，存过 460 就不会再跑 `right_dock_w()`。`PANEL_DEFAULT_W` 从 `rems(28.75)`(460px) 收到 `rems(20.)`(320px) 后，验默认值要删 `layout.json` 或走「重置工作区布局」；不要为此升 `persist.rs` 的 `LAYOUT_SCHEMA_VERSION`（会连用户所有分屏和弹出窗存档一起清掉）。
- **侧栏覆盖层不能拿窗口坐标直接当绝对定位 `top/left`**：全局顶栏 `chrome_bar` 独立占顶部 `CHROME_H` 后，主体 `h_flex` 容器的原点在 `(0, CHROME_H)`。`SidebarSpinners` 若按 `prepaint` 记下的窗口坐标去摆 `div().absolute().top(clip.origin.y)`，会把 `CHROME_H` 再加一遍（往下偏约 48px）。现改由 `SidebarSpinners` 在 `canvas` 的 `paint` 阶段直接用窗口坐标绘制闪烁圆点（`motion::paint_pulse_dot`），并在 `prepaint` 取数、同时按侧栏开合滑移量 `slide_dx` 裁切平移，既消除了顶栏高度偏移也省掉了 `render` 时的 1 帧滞后。
- **命令运行中的双块 / 扫光跳帧**（2026-11-27）：原先在绘制阶段记时，下一拍却在绘制前检查 14ms 门槛。60Hz 下，前一帧从回调到画出动画若用了 3ms，下一拍只过去约 13.7ms，就再等一拍。现由 `wait_for_tick` 在发出通知时更新 `LAST_LOOP_TICK`，正文、侧栏和并排面板的绘制都不改这个时刻。真实 PowerShell + 隐藏窗口的两对对照，持续输出时绘制间隔 p95 从 32.1–35.2ms 降到 17.8–18.3ms（`.claudesktop/bench/command-frame-1127/native-summary.json`）。
- **加载动效改走 D3D11 保留场景**（2026-11-28）：旧覆盖层即使复用正文缓存，每拍仍会唤醒 GPUI，扫光还会分档重复画字。现在由同一 Scene 记录双块、字形和侧栏呼吸点，窗口可见时按合成节拍推进着色器时钟。隐藏窗口对同一份 Scene 间隔 173ms 读回两次，三种运行状态只有动画像素变化，关闭动画时完全相同。400 行历史、5 秒的两对模拟帧消息测试，根视图重绘 217 / 211 → 50 / 52 次。这个计数衡量界面工作量，实屏掉帧要另测呈现时序。记录在 `.claudesktop/bench/loading-motion/`。
- **流式代码围栏由解析器在 EOF 收束**：预览额外加结束围栏会让每次追加都变成替换，短正文还会走主线程同步解析。保留未闭合的代码围栏，让 `TextViewState::set_text` 识别追加；行内代码和粗体仍补齐。帧压测的逐帧推送钩子会每个 chunk 通知根视图，真实事件只在合批提交时通知。
  编译结束后同机串行跑 400 行历史、300 次追加，界面工作耗时 p95 从 52.40ms 降到 14.87ms，最大值从 61.76ms 降到 26.51ms。并行编译时同一候选 p95 曾为 35.17ms；压测独立进程要等编译停稳，帧间隔与界面工作耗时分开读。
- **`Reveal` 必须一直挂着，自动收起不能播弹簧**（2026-11-24）：只在 `reveal < 1.0` 时包 `Reveal`，展开期间它的高度从没量过（`height == None`），一收起第一帧按 0 排，整页塌一下再弹回。列表里 `layout.member` 的行一律挂 `Reveal::new(..)`，进度 1.0 也挂。反过来，自动收起（新行涌入、正文到达、`apply_event`）得走 `reveal_progress_when(.., animate=false)`（内部 `Spring::with_travel(false)`，直接落位、不请求帧），否则每出一行列表高度都一涨一缩。只有用户点过的组（`Session::animated_group`）才播。
- **折叠态工具的 `ToolCallProgress` 会每 500ms 重排整页**（2026-11-24）：`run_shell` 跑着时每 0.5 秒报一次最新几行，原来每次进 `apply_event` 都改 `ToolCard.output` 并 `cx.notify()`——那条工具收在折叠组里看不见，却让虚拟列表重测行高、内容区整页重排，还把滚动的转圈画了一帧就重置。现在两条一起：`ChatApp` 收到进度先按 `is_tool_output_visible` 判断这条展开着没有，不可见就不通知；`ChatItem::fingerprint` 不再把 `output.len()` 编进去（改在 `Session::row_key` 里只对**展开中**的工具行算长度），折叠行的指纹不随输出变。
- **内层滚动区不能在 capture 阶段「放行」，要自己滚掉**（2026-11-24）：展开的工具输出靠 `overflow_y_scroll` 自己滚，`div` 的内置处理**不调用** `stop_propagation`，同一条 `ScrollWheelEvent` 会继续走 bubble 到外层对话 `List`，两边各滚一次（双滚动、整页跟着硬跳）。正确做法是在 capture 阶段按指针命中的句柄直接 `set_offset`，并**照常** `cx.stop_propagation()`；登记命中区时要和 `window.content_mask().bounds` 求交，卡片被视口裁掉的那半不能再命中。

- **12px 的小图形直接 `paint_quad` 比 `PathBuilder` 干净**（2026-11-26）：转圈换成弹性双块后就画两支圆角方块——
  `fill(bounds, rgba)` 得到 `PaintQuad`，改 `corner_radii = Corners::all(px)` 再 `window.paint_quad(quad)`，
  不建路径也没有描边圆头的补点。两个坑：`Pixels` 同时有派生的 `Div<f32, Output = Pixels>`（`gauge.rs` 的
  `stroke / 2.` 靠它）和手写的 `Div<Pixels, Output = f32>`，除数是**整数字面量**时两条都不匹配（`d / 2` 报错，
  写 `d / 2.` 或 `d * 0.5`）；圆角按 `w.min(h)` 算，伸长的条才不会被夹成胶囊。

- **对话滚动的卡感要分别量位移和绘制耗时**（2026-11-24）：当前 60px 一格先走 30px，按 16ms 帧间隔计算，显示步长约为 38、6、4、3px。隐藏窗口用 100 轮短对话实测，应用内 300 帧整窗重绘的 p95 为 2.99–4.41ms（三次）。在末条回复加一张 256 行四列表后，p95 为 26.44–27.16ms，两次都超过 60Hz 的 16.7ms 预算；直接滚动也有 23.59ms。同样的表格数据拆成同一条回复里的 8 块仍有 25.91ms，分到 8 条回复后降为 8.09–8.29ms。外层按消息虚拟化，可见消息里的表格由 `gpui-base::text` 整表构造。查普通文本的顿挫先看单格位移分布；查复杂回复再看一帧构造的块和表格行数。复现脚本、截图与逐帧数据在 `.claudesktop/bench/wheel-stutter-20261124/`。
- **对话滚轮的绝对像素目标会在补量行高后失效**（2026-11-24）：`wheel_by` 保存滚动条的绝对目标，`step_wheel` 用下一帧的滚动条读数计算剩余距离。GPUI 给未测行记 0 高，补量视口上方的行会抬高该读数，顶端仍可停在同一条消息。每帧限速只能压低单步位移。从底部向上连滚四格，100 轮历史的隐藏窗口中直接滚动走 240 个逻辑像素，首次平滑走约 525，预先滚过再回底仅走 150。后者还暴露了连滚时即时位移消耗上一格余量的问题。修复时应按输入累计带方向的剩余位移，换向清余量，并对照同一消息的实际屏幕位置。复现脚本和离屏帧位于 `.claudesktop/bench/wheel-root-20261124/`。
  已按此修复（2026-11-24，三轮）：对话滚轮状态换成 `session::WheelInput`——每次离散输入累加 `84px` 相对剩余位移（不再记滚动条绝对目标），每帧按 `τ=68ms` 指数阻尼缓出（`1 - exp(-dt/0.068)`，剩不到 `0.5px` 时当帧带完不留零头）。同向累加、反向清空，单帧最多 48px，到边界把朝外的余量作废。`step_wheel` 排在 `sync_list` 之后，定位 / 恢复先完成再推进当帧滚轮。
  四个坑：①**不能把未走完的亚像素增量清零**。每帧剩余不到 `0.5px` 时必须顺手带完而不是丢弃，否则高刷或小步长会连续吃掉余量；现在仅靠 `(remaining - raw).abs() < 0.5` 时一次收完保证位移严格守恒。②`ListState` 正跟随末尾时逻辑位置记在**末尾之后**（读数比可滚范围多一个视口，只在 `set_follow_mode(Tail)` / `scroll_to_end()` 之后到下次 `prepaint` 之前），先 `scroll_by(-viewport)` 会先拿这段溢出抵掉，表现为一开始滚要空滑几帧——往上先归位到 `max_scroll` 再用读数算；往下跟随时直接判到底。③`scroll_by` 只在内部夹顶部，底部靠布局夹。单步一律裁到**已量出的底部 `max`**（未测行记零高，但列表留了 600px 尾部 overdraw，正常 48px 和触控板输入都碰不到），这样触控板甩滑也不会一步跨过整片零高的未测行瞬移到底；「到没到底」要按**滚动之后**的读数问 `is_scrolled_to_end()`。④`layout_items` 里「离底不到 1px 就重新跟随」会把微秒级紧邻重绘或极小步长下的上滚拽回底部，所以还在往上走时 `step_wheel` 每帧再 `pause_following_tail()` 一次。
  另外：两帧间隔超过 500ms（去了设置页、最小化）整串作废，`push` 也按同样的间隔判断，回来不补几秒前的滚轮、也不会把刚推入的那一格一起清掉；进设置 / 子任务 / 审查页与 `sync_list` 的重置也清掉余量。`WHEEL_HOLD`（400ms 一步都走不出去就丢）只在 `applied == 0` 时计时，`push` 会重置它。
- **滚轮手感第二版：换 $C^1$ 三次贝塞尔 + VSync 节拍 + 物理像素对齐**（2026-11-24）：指数阻尼在真机上仍能看出两个毛病——首帧按墙钟一步冲 18px、尾部靠亚像素爬 130ms（1px 行距微颤），连滚时每格一次 4 倍锯齿。现在 `WheelInput` 沿一段三次贝塞尔 `(0,0)-(x1,y1)-(0.55,1)-(1,1)` 推进，段长 = 欠量、段时长 180ms 起按欠量收到 135ms；单格 60Hz 走 `6, 9, 11, 12, 12, 10, 9, 7, 5, 2, 1`（11 帧、总计严格 84）。四个新坑：
  ①**帧间隔要按刷新周期量化**（`window.refresh_interval(cx)`，查不到用 `DEFAULT_FRAME_DT`）。直接用墙钟差值会把 `WM_PAINT` 的消息队列抖动算成速度变化；现在首帧固定按一个刷新周期起步（到达时刻不再影响首步），后续帧把间隔舍入到 1..=4 个刷新周期，同一周期内的杂重绘（< min(0.25T, 2ms)）直接跳过、不动 `last`。
  ②**`applied == 0` 时必须重锚曲线**：计划了却走不动（等未测行 / 撞边界）不能推进 `seg_elapsed`，否则解堵那一帧 `u >= 1` 会把剩余距离一次性吐出来。但高刷尾段 `advance` 自己返回 0（不到半个物理像素）时 `step_wheel` 不会调 `consume`，那是正常记账——`consume` 里靠 `pending` 有没有来区分这两种 0。
  ③**量化 + 误差扩散**：每帧步长取 `round(want * scale) / scale`，小数余量沿当前方向累加到下一帧，总位移严格守恒；高刷尾段攒不够一个物理像素就返回 0 等下一帧。配合 `vendor/gpui-pre` 里 `prepaint_items` 把绘制起点也钉到物理像素网格，整屏文字在所有滚动帧里相位恒定。
  ④**连滚接速度而不是接距离**：同向追加输入时把当前 `vel` 归一化成新段的起手斜率（`x1 = min(0.85 / slope, 0.42)`，保证严格单调无过冲），所以连滚没有「一格格一冲」的节奏；被限速 / 部分截断时按实际速度重锚剩余距离，平滑脱离 48px 上限。
- **距底 80px 内松手不再瞬移吸底**（2026-11-24）：旧 `sync_follow` 在「距底 ≤ 80px + 正在往下滚 + 尾部已实测」时直接 `set_follow_mode(Tail)`，用户滚到距底 40–60px 一松手视口就跳到底。现在 `ScrollFollow` 多两个字段：`armed`（已进吸附带待命）+ `armed_seq`（进入待命那一刻的 `content_seq`）。停在 1..=80px 之间只置 `armed`、视口原地不动；真来了新内容（`content_seq > armed_seq`）才 `sync_follow` 返回 `true`，由 `content.rs` 起一个 `motion::JumpAnim` 平滑滑回底部（减少动态效果时直接 `follow_tail()`）。`sync_list` 同步把 `armed` 也算进「都看到了」，所以待命期间不出未读红点。用户自己往上翻 / 拖滚动条 / 重定位 / `follow_tail` 都会清掉 `armed`。判定本身抽成纯函数 `follow_step`，单测直接覆盖六种几何组合。

- **正文滚动快照要跟着帧状态接力**（2026-11-24）：`cached_scroll` 从未被外层视口裁切的正文快照按物理像素平移，
  每帧再应用当前视口。图元和 hitbox 的基准坐标不累加。普通 `ContentView::cached` 下的临时 `refreshing` 与
  `Window::refresh()` 的整窗刷新分开处理，否则每个滚动帧都会错过正文缓存。滚停按真实位置 prepaint，鼠标按下或横滚前
  同步重建输入回调捕获的绝对坐标。后台 Markdown 解析由 `TextViewState` 观察器使缓存失效。会话休眠、回收正文或重建行划分时清理正文实体缓存。
- **第三版滚轮**（2026-11-24）：默认 3 行走 96px，Impulse 单格 210ms，积到 480px 时逐步增加到 320ms。
  静止控制点为 `(0.22, 0.24)` 和 `(0.25, 1)`，连续输入继承起手速度。Windows 绘制锁内在绘制前校验失效区，给绘制期间新到的 VSync 保留失效标记。
- **对齐滚轮轨迹时保留各格采样进度**（2026-11-26）：直接拉远活动曲线的终点会在第二格到来时把已经采样的位移放大。对话滚轮按格叠加曲线，列表消费后确认位移。截图读回放在滚动结束后，逐帧检查用 `CLAUDESKTOP_WHEEL_TRACE`。
- **慢速连滚要量整格内的速度起伏**（2026-11-26，旧曲线基线）：相邻两帧速度连续，下一格到来前仍可能已经大幅减速。按 80/120/160ms 间隔各推 14 格，用相邻两帧（60Hz）或四帧（180Hz）的累计位移比较巡航速度。60Hz 单格前 50ms 从 12 增至 21 逻辑像素。180Hz、150% 缩放下，160ms 一格的峰谷比由 2.17 降至 1.22，单格前三帧由 0/1/1 变为 3/3/3 物理像素。
  隐藏窗口载入 30 轮纯文本后，用 Windows 滚轮消息先上滚一格，停稳后再以 160ms 间隔上滚两格，离屏正文分别移动 144、288 物理像素（144 DPI，每格三行），下滚三格回到原位。前台呈现节拍与 Kimi 的实机对照仍待测量。
  起步截图和总位移用两次独立输入。debug 离屏截图在 UI 线程读回并保存 PNG，本机一次请求约 0.9–1.8s，超过滚轮的 500ms 过期阈值。在同一格中途截图会干扰后续推进，实测曾只走首步 3 物理像素。
- **短程滚轮动画的节拍验收**（2026-11-27）：`wheel_motion=short` 时三行一格固定为 64px，再用 120ms 曲线推进。144 DPI / 180Hz release 补绘制节拍后，首步约 5.2ms、位移 0.667px，过半 p50 为 60.5ms，收尾 p50 为 115.2ms。该组数据只验证动画步进。脚本和摘要见 `.claudesktop/bench/wheel-latency-20261127/`。
- **滚轮输入到正文首帧要单独量**（2026-11-28）：人工补 `WM_PAINT` 会掩盖原窗口等帧的时间，隐藏窗口自带的 250ms 绘制也会拉长结果。复现时先确认 exe，再将本机鼠标输入、正文的 `input/step/paint` 与 DXGI 提交对齐。现有 debug 窗口从鼠标输入到下一次提交最慢 317ms，前后两次提交调用均不到 0.1ms。同一 debug exe 的隔离窗口最慢 11ms，正文处理到绘制最慢 10ms。原窗口有提交也无法判断正文是否已动，`CLAUDESKTOP_WHEEL_TRACE` 需在启动时启用。证据在 `.claudesktop/bench/wheel-first-frame-20261128/`。
- **滚轮验收要覆盖恢复已保存的布局**（2026-11-28）：恢复布局会创建新的 `ContentView`。原滚轮回调通知的是 `ChatApp` 初始持有的内容区，恢复出的正文只能等其他刷新。没有动画帧的时间达到 500ms 后，滚轮余量会过期。修复后，滚轮回调按收到事件的内容区及其会话更新正文。相同保存布局的 Release A/B 中，输入到首绘中位 73.19 → 4.97ms，最慢 234.95 → 7.72ms。修复版连滚 28 格，1792 逻辑像素全部应用。离屏定时器会补画，旧版样本最终也能走完。原始记录在 `.claudesktop/bench/wheel-first-frame-20261128/` 的 `release-restored-*` 与 `release-fixed-restored-*`。
- **「回到底部」按钮会把点击透给下方卡片**（2026-11-30）：GPUI 普通命中区重叠时，上层和下层都能收到点击。只在圆形按钮上用 `block_mouse_except_scroll()`，保留正文的滚轮处理。隐藏窗口让箭头叠在 t7 卡片上，旧版误开详情，修复版回到主会话末尾。箭头上滚轮和直接点击卡片也已验证，截图见 `.claudesktop/bench/jump-over-card-20261130/comparison.png`。
- **设置页滚轮也要通知当前内容区**（2026-11-30）：设置页和内层模型清单共用的滚轮入口仍在通知初始 `ContentView`。沿用 `32364b5` 的正文修复，由绘制设置页的实体接收重绘通知。恢复同一份布局做隐藏窗口对照，旧路径两页的输入帧都没移动，修复后首绘前进约 39 逻辑像素，一格走完 60，再反向一格回到顶部。精确输入首绘直接移动 60。结果见 `.claudesktop/bench/settings-wheel-20261130/summary.json`。
- **滚轮曲线与落定帧**（2026-11-24）：Chromium 在 2024 年移除了 Impulse，156 的鼠标滚轮参考曲线为
  `EASE_IN_OUT + INVERSE_DELTA`。默认一格 96px、200ms，欠量从 120px 增至 480px 时默认段长线性缩至 100ms。
  旧控制点横坐标 `x1 > x2` 会在中慢速连滚时放大速度起伏。固定横坐标 0.42/0.58，继承速度过大时缩短段长以压住 `y1`，
  单周期限速 6000px/s、单帧至多 48px。[Chromium 移除 Impulse 的提交](https://chromium.googlesource.com/chromium/src/+/890cc838a079823dac40fd37b9e4edc1c73cc9f4)
  - 最后一步会清空平滑状态，但这一帧依然移动过。回底和滚轮推进报告当帧是否移动，`transcript_scrolling` 继续复用快照。
    指针点击、释放或纯横滚前同步重建布局。悬停落点继续记录，停稳 120ms 后再淡入，触控板和拖动滚动条也进同一段静默期。
  - `WM_PAINT` 投递差会在 180Hz 下把单周期误算成两个。每窗独立保存最后一个 `DwmFlush` 时间戳，仅在绘制回调内读取。
    隐藏窗口、计时器回退及其他平台用墙钟，量化的二帧阈值为 1.75 个周期。GPUI profiler 仍单独保留首个信号。
  - 180Hz / 150% DPI 的步进模拟中，单格用 35 帧，峰值后无零位移帧。120ms / 160ms 连滚的稳态步长峰谷比为
    1.60× / 2.33×。10 格每 35ms 输入一次，最后一格后 157ms 停稳。
  - `paced_180.py` 本轮 A/B 的 `rest` 最大耗时（short / many / code）为 6.58 / 6.38 / 4.26 → 4.15 / 6.48 / 2.60ms。
    原脚本在停输入后等待 800ms 并截图才采 `rest`，不能定位最后一个移动帧。在 `up` 与截图间补 60 帧无输入采样后，
    该段 p95 为 6.01 / 6.34 / 3.92 → 2.68 / 4.08 / 3.51ms。`rest` 峰值仍未稳定在约 2ms。
    原始数据在 `.claudesktop/bench/wheel-stutter-20261124/vsync-hover-*/frames.json`。180Hz 前台呈现和实际点选仍需实机核对。
  - 普通及无头 release 构建通过，桌面 253 项测试通过。Windows VSync 三项测试用 `claudesktop/headless-screenshot` 提供
    GPUI 的 test-support。GPUI 隔离套件的 profiler 和缓存测试通过，弹簧重定向用例在本次构建和改动前二进制中同样失败。
- **滚动压测要走正常缓存路径**：旧 `draw_bench.py` 强制 `Window::refresh()` 并清理继承的 `CLAUDESKTOP_*` 环境变量。
  通过进程启动选项传 `CLAUDESKTOP_STRESS_RETAINED=1` 才能测平移缓存。`draw_retained_ab.py` 都用这一路径跑 Step 2 和候选，
  `paced_180.py` 用无头窗口的 180Hz 消息节拍辅助测交互。手动离屏 draw 数字不包含真实显示器的 Present/VSync 交付。
  vendored GPUI 的原始测试需要未随 crate 带来的上游夹具。滚动测试在同源码隔离副本里取出那几组不相干的测试并关闭离线不可解析的
  可选上游基准依赖，见 `.claudesktop/bench/wheel-stutter-20261124/translate-gpui-tests.log`。

- **行级快照与第三版滚轮的实测**：144 DPI、1920×1230 隐藏窗口，release 每场景三对，每轮 300 帧。
  下列 p50 / p95 是三轮各自百分位的中位数，单位 ms。Step 2 → 最终版，代码 1.41 / 3.09 → 0.73 / 0.97，
  多消息表格 2.40 / 4.31 → 1.25 / 1.77，离底表格 2.44 / 4.64 → 1.24 / 1.82，短消息 1.68 / 2.42 → 1.67 / 2.47，
  大量历史 1.72 / 2.55 → 1.52 / 2.15。短消息和大量历史的 p50 仍超过 1.20ms。
  180Hz 节拍下，代码/表格消息处理 p95 最高 3.08 / 3.75ms，最大 9.87 / 14.27ms。路径见
  `.claudesktop/bench/wheel-stutter-20261124/translate-final-ab.json` 和 `translate-final-paced180-*/frames.json`。
  桌面 249 项和 GPUI 隔离滚动测试 21 项通过。完整工作区套件受回环 socket 错误 10013 阻挡，
  单独执行 core 已编译的测试另有 5 个插件 hook / 本地仓库用例失败，移到无 `#` 的可写临时目录重试结果相同。
  当前 gpui-base 代码块默认折行，普通长代码没有水平滚动条，水平裁切使用 Scene 测试验证。
  180Hz 前台呈现、与 Kimi Code 并排体感、正文选择/链接和实际切 DPI 仍待实机核对。

- **顶行切换和触控板斜向输入**（2026-11-24）：列表保留连续的逻辑 Y 坐标，逐项把绘制坐标对齐物理像素，
  自动滚动用绘制坐标反推偏移。半像素统一往正方向取整，跨零点时也能按整数物理像素平移。
  触控板输入只在有横移且纵移为零时同步重建布局，因为对话区会截住含纵移的滚轮事件。
  新测试在旧版复现 150% DPI 半像素位置偏差和斜向输入强制重画。日志在
  `.claudesktop/bench/wheel-stutter-20261124/phase-fix-regressions-before.log`。
  修复后 GPUI 滚动 22 项和桌面端 249 项通过。同机 144 DPI、每场景三对各 300 帧，三轮中位 p50/p95（ms）
  短消息 1.54/2.04 → 1.46/1.91，大量历史 1.38/1.80 → 1.36/1.87。两组 p50 仍超过 1.20ms。
  GPUI 的 Taffy 测量边界本身也有物理像素取整，半像素跳位的复现不能推断整屏正文都在重排。
  原始数据见 `phase-fix-ab.json`。同目录 `phase-fix-paced180-*/frames.json` 记录 180Hz 节拍离屏测试。
  复制 vendor 代码到测试副本后要更新目标文件的修改时间。保留较旧时间戳会让 Cargo 判定 Fresh，误跑上一轮的测试可执行文件。

- **隐藏窗口的鼠标消息坐标要用物理像素**（2026-11-16）：PowerShell 默认 DPI 不感知时 `GetClientRect` 可能报 1280×820，
  而同帧离屏截图是 1920×1230，按这个假比例换算会点空。窗口驱动先 `SetProcessDPIAware()` 再取客户区 / DPI，
  截图坐标直接作为 `WM_LBUTTONDOWN` / `WM_LBUTTONUP` 的客户区坐标；验收脚本还要持续更新控制命令，90 秒不更新会触发看门狗。
- **右侧面板首次打开不要先选文件再初始化会话**（2026-11-16）：`RightPanelState::sync_session` 首次绑定会清空文件树和预览；
  截图 / 调试入口先调用 `sync_session`，再 `open_file` / `open_right_diff`，否则画面只剩未选择状态。
  正常用户点击发生在绑定之后，不受影响。
- **右侧文件树基线**：`.claudesktop/bench/file-tree-baseline/baseline-01/aggregate.json` 记录 100 文件、单层 1 万文件和 10×1000 文件各 3 次隐藏 release 运行。视口约 27 行；后两种每次滚动分别构造 10000 / 10010 行，滚动 p95 三轮中位 412.90 / 292.05ms，单层根目录读盘加排序约 8ms。先测虚拟列表，再量缓存回收收益。
  单层 / 分层的进程私有字节峰值三轮中位为 495.94 / 486.13 MiB，关闭 3 秒后为 403.71 / 393.97 MiB；仍持有的目录数据估算只有 2.98 / 2.78 MiB。峰值含整进程，不能按差值给具体分配器归因。
  筛选探针用 `InputState::replace_all` 走 `InputEvent::Change`，`set_value` 不发事件。原 60 秒看门狗截断第三轮分层组；保留失败目录，只补未完成组，改为 150 秒，样本数和测量逻辑相同。临时探针补丁已撤下，普通 exe 已恢复并核对哈希。
- **文件树虚拟化验收**：`.claudesktop/bench/file-tree-baseline/paired-01/comparison.json` 的 9 对全部达标。单层 / 全展开分层每滚动帧 10000 / 10010 → 29 行，三轮滚动 p95 中位 455.87 / 431.21 → 1.97 / 2.15ms，桌面进程私有内存峰值 495.20 / 485.51 → 159.11 / 159.24 MiB。索引容量 384 KiB。百文件同版本单对 p95 差 2.53ms，未通过预设 2ms 校准；保留 `aa-small-01`，正式对照三对小目录的实测均无倒退，精确小差值受本机抖动影响。
  普通 release 的隐藏窗口经鼠标和字符消息操作，UI Automation 验证输入框状态。`window-capture-02` 离屏图补验目录名、滚动、预览与切换会话后的文件归属；UI Automation 不返回这些普通文件行的文本。格式、Clippy、660 项工作区测试与普通 release 构建通过。
- **源码预览基线**：`.claudesktop/bench/source-preview-baseline/baseline-01/aggregate.json` 有 5 组各 3 轮、每轮 60 次滚动。256 KiB / 8192 短行的读取、打开和滚动 p95 三轮中位分别为 0.44 / 606.15 / 485.45ms；每帧构造全部 8192 行。私有字节峰值较打开前多 271.68 MiB，关闭 3 秒后仍多 242.67 MiB。这是进程级测量，预览保留的文本只有 256 KiB。
  320 个长行在 345 / 453 / 779 逻辑像素宽下，每行实排 22 / 17 / 9 排，优先试按实际高度虚拟化。普通版隐藏窗口通过 13 个交互步骤；`smoke-capture-01` 离屏图覆盖换行、回到首行、截断、截断处 UTF-8、CRLF 空行、二进制和文件消失。
  独立计时区间转成浮点毫秒后相加有舍入误差；允许 1µs 容差，首次并排组原始样本保留，补跑后完成三轮。临时探针补丁已撤下并核对普通 exe 哈希。
- **预览变高列表的末尾要按实际行高排**：`List` 重排会丢掉旧高度；估算高度让未测行仍参与滚动，只有视口附近实测。
  滚动跨过估算的底部时，改走 `scroll_to_end` 从末项反向排，才能一次到截断提示。26 万空行的坐标计算从视口顶部累加，避免大坐标相减令末项位置断言失真。
- **源码预览虚拟化验收**：`.claudesktop/bench/source-preview-baseline/ab-01/comparison.json`，5 组各 3 对、1800 次滚动、24 项检查通过。
  8192 行每滚动帧构造 8192 → 37 行，首帧 610.32 → 7.98ms，滚动 p95 433.49 → 2.12ms，进程私有内存峰值增量 271.48 → 6.26 MiB。
  `verify-02` 验证第 161 行在拖宽、全宽和字号变化时保留 41.36% 行内锚点。262144 空行与单行 256 KiB 均可到末尾；空行极端样本单次峰值增量 52.65 MiB。
  `smoke-virtual-normal-02` 普通版 13 步交互通过，`smoke-virtual-capture-02` 核对截断、回首行、CRLF 和错误提示。fmt、Clippy、661 项 workspace 测试及普通 release 构建通过。
- **右侧改动面板基线**：`.claudesktop/bench/diff-panel-baseline/baseline-01/aggregate.json`，5 组各 3 轮，720 次确认位移的滚动。千文件窄面板首帧 138.17ms、滚动 p95 114.76ms、每帧构造千行，进程私有内存峰值增量 68.82 MiB。滚动汇总中位 59.04ms；点选后又为查预览重算一遍。单文件 400 行短 / 长 Diff 的滚动 p95 为 34.71 / 35.86ms，点选首帧 43.72 / 156.64ms。
  `window-capture-02` 复现同一工具改两文件时，点清单第二行无响应，点对话改动卡第二行则显示第一份 Diff；全宽会同时高亮两行。`window-large-03` 的同一滚轮操作在窄面板移动到第 17 号文件，在并排和全宽时首行仍是 0 号，两个布局的滚动时延待功能修复后补测。
  GPUI 会在分发抬键前补画脏帧。测快捷键打开时先采按键到首帧，再发抬键；第一次快查把两次场景构建算成一帧的记录留在 `smoke-01`。探针补丁已撤下，普通 exe 哈希未变。
- **改动清单的布局与回退夹具**：并排和全宽的左列用纵向 flex 限住清单视口。`uniform_list` 的行要显式 `.w_full()`，否则点击和高亮只覆盖文字，增删数贴着文件名。
  走对话回退的历史夹具把元信息 `agent` 写成 `builtin:diff-fixture`。`builtin` 会按旧格式识别为 ACP，只允许还原文件。看回退日志的 `conversation` 字段可区分两种路径。
  GPUI 滚轮先累加偏移，布局时才夹到上下限。验证大步滚到表尾时要先绘制一帧，或用 `candidate-large-02` 的窗口消息和离屏图核对末行及其 Diff。
- **改动清单虚拟化验收**：`.claudesktop/bench/diff-panel-baseline/candidate-ab-02/comparison.json` 记录三轮交替对照、42 个独立进程和 2340 次有位移校验的滚轮事件。
  窄栏千文件每滚动帧 1000 → 27 行，首帧 135.55 → 9.78ms，滚动 p95 229.61 → 5.20ms，私有内存峰值增量 68.43 → 3.63 MiB。并排／全宽带预览时的最慢一轮滚动 p95 为 7.74／2.81ms。
  三种布局都能点开第 1000 个文件。`candidate-normal-02` 验证第二行右端可点，`candidate-verify-02/1-selection-candidate` 确认同工具多文件和回退，`candidate-history-02` 核对同路径两轮预览与切会话。fmt、Clippy、662 项测试及普通 release 构建通过。
  该批 400 行短／长 Diff 正文的滚动 p95 中位 64.82／65.50ms。清单已退出窄栏预览的渲染路径，当时正文仍构造整份 Diff。
  工作区根目录运行 `node .claudesktop/bench/diff-panel-baseline/compare-candidates.mjs <新目录> ab` 复跑，脚本核对两份冻结探针和该批候选源码哈希。
- **改动正文虚拟化**复用源码预览的变高列表。共享 Diff 行与卡片表头，正文行内样式直接设在行上，列表单独量行时不会继承卡片的字体样式。
  正文剩余高度由 flex 确定，表头固定，截断提示作为末行。关闭或切页释放已测行高，保留定位和滚动位置；实时替换同一份 Diff 时按修订号失效高度。
  `.claudesktop/bench/diff-body/ab-01/comparison.json` 冻结清单优化版为基线，三轮交替有 30 个独立进程、2520 次有位移校验的滚轮事件。用的是同一份历史夹具，1280×820 逻辑像素、字号 100%、动画关闭。
  400 短／长行的正文首帧三轮中位 41.52／135.62 → 9.26／9.11ms，滚动 p95 中位 55.93／59.73 → 8.26／7.75ms，每帧最多构造 400 → 34／5 行。候选三轮最慢的滚动 p95 分别为 11.40／7.85ms，长行首帧最慢 10.61ms。
  桌面进程私有内存峰值增量 19.38／24.22 → 5.25／4.03 MiB，关面板 3 秒后 14.55／19.43 → 2.37／1.37 MiB。千文件三布局继续每帧至多 27 文件行，最慢清单滚动 p95 7.01ms；窄栏该场景峰值增量中位 3.67 → 4.36 MiB。
  `verify-01` 验证第 161 行在拖宽、全宽与 125% 字号下保留约 20.16% 的行内位置；实时替换重测行高，回退清掉预览。`capture-01` 用窗口消息滚到三种布局的末行和截断提示，`normal-01` 用普通 release 核对打开、返回和切文件。fmt、Clippy、663 项测试及普通 release 构建通过，探针插桩已移除。
  工作区根目录运行 `node .claudesktop/bench/diff-body/run.mjs <新目录> probe-01 ab` 复跑。用 `build-probe.mjs <新构建名>` 另建探针，原基线与 `probe-01` 保持冻结。

- **请求原文弹窗基线（`6580825`）**：从侧栏「用量」滚到「请求明细」，展开一轮再点「原文」。
  `.claudesktop/bench/raw-request/baseline-01/summary.json` 有五组各三轮，15 个隐藏进程共 30 次打开、75 次绘制。1 / 12 / 32 MiB 合成请求配 128 KiB SSE，另测 12 MiB 配空响应和 2 MiB 截断响应。
  1 / 12 / 32 MiB 请求点击到首次内容绘制的中位分别为 0.99 / 10.37 / 26.85 秒，打开峰值私有内存比打开前多 40.28 / 412.91 / 1069.90 MiB。关 3 秒后的增量为 3.36 / 7.26 / 14.09 MiB。
  32 MiB 样本的后台解压和排版中位合计 102.49ms，请求编辑器初始化 120.04ms，从原文视图 `render` 到内容绘制 26.53 秒。首次切到 2 MiB 截断响应的帧工作为 264.46ms，切回已显示的「请求」约 8ms。
  `capture-01` 有空与截断响应的离屏图，`normal-04` 的普通 release 验过打开 / 切页 / 关闭 / 重开。普通 exe 的 UI Automation 要在打开用量页之前激活；探针 stderr 用共享读写句柄读，避免等待已经写出的标记。截图构建走控制入口的 `quit`，直接发 `WM_CLOSE` 会碰到绘制定时器的 `window not found`。
  `wrap-ablation-01` 用同一个诊断 exe 交替三轮，只切换请求页软换行。12 MiB 样本首帧中位数 9551.56 → 205.67ms，首次帧工作 9344.88 → 47.51ms，私有内存峰值增量 413.67 → 93.21 MiB。gpui-base 首次获得换行宽度时会测量整个文档；关闭换行也会量最长行，后续须加入超长单行夹具。
  探针在忽略目录的独立源码副本构建。工作区根目录运行 `node .claudesktop/bench/raw-request/run.mjs <新目录> probe-01 baseline` 复跑；软换行对照用 `probe-wrap ablation 12m`。同目录 `verify.mjs` 核对原文 gzip、帧序列与汇总。
- **请求原文按页读取与视口排版验收**。`.claudesktop/bench/raw-request/ab-02/comparison.json` 有六组各三对，36 个隐藏进程和 180 次绘制校验。
  12 / 32 MiB 点击到首帧中位 8787.87 / 22693.31 → 244.74 / 244.16ms，首次绘制工作 8510.00 / 22411.90 → 26.45 / 35.11ms。两个请求样本的首次绘制各构造 7 个正文块，峰值私有内存增量 413.85 / 1070.81 → 62.82 / 158.20 MiB，关后 3 秒增量 7.23 / 14.14 → 3.33 / 3.76 MiB。
  2 MiB 截断响应首切绘制 217.18 → 16.60ms。16 KiB 小请求保留编辑器，首次绘制中位 96.71 → 75.12ms，点击到画面 331.60 → 359.57ms（含隐藏窗口等帧）。仅打开请求时未开始读响应，第二次切到已查看页复用正文。
  `edge-02` 搜索到 12 MiB Base64 单行末尾，切页恢复位置，复制数据和导出文件的 SHA256 均与全文一致。用诊断副本接管剪贴板和系统打开动作。`race-02` 验证加载时关闭并快速切页，`missing-01` / `empty-01` 核对缺失和空响应，普通版在 `final-normal-01` 的小请求与 `final-normal-02` 的 32 MiB 请求完成主窗口操作。
  保留 `ab-01` 的早期窗口尺寸失败。启动稳定后重新读客户区和 DPI，`--resume=ab-01` 复用完成的配对，补跑最后三组完整配对。隐藏窗口需要立即刷新关闭按钮的命中区时发 `WM_GPUI_FORCE_UPDATE_WINDOW`。空响应的禁用观感用离屏图核对，普通版 UI Automation 的 `IsEnabled` 断言在该路径不一致。
  fmt、all-targets release Clippy 和普通 release 构建通过。工作区测试首次在既有的资源缓存并行断言失败，完整重跑 667 通过 / 13 忽略。普通 exe 位于本节 `release-02/claudesktop.exe`，探针与源码哈希见 `candidate-01/build.json`。
  复跑 `node .claudesktop/bench/raw-request/run.mjs <新目录> candidate-01 ab tiny 1m 12m 32m 12m-empty 12m-cut`，再用同目录 `verify-candidate.mjs <新目录> candidate-01` 复核。
- **请求原文峰值分段（`75f9af1`）**：`raw-request/stages-02/stages.json` 记录 32 MiB 多行、Base64 单行各三次真实窗口打开。
  两组的解压缓冲容量都到 64 MiB，解压阶段峰值增量中位为 97.26 / 97.28 MiB，JSON 解析后为 101.54 / 97.28 MiB，排版后为 158.30 / 193.49 MiB；行索引容量均为 1.5 MiB。峰值来自 Windows `PeakPagefileUsage`。
  分段打点同时标记请求和返回的索引分配。128 KiB SSE 有 4163 行，也走大正文列表；`stages-01` 首次校验漏算它的两个标记，修正序列后重测。
- **请求原文复用解压缓冲**：同一解析器成功后清空解压缓冲，由 `to_writer_pretty` 写回，释放 `Value` 后收紧缓冲容量。无效 JSON 仍退回原始文本。
  `.claudesktop/bench/raw-request/peak-ab-01/peak-verification.json` 有五组各三对，30 个隐藏进程和 150 次绘制校验。12 MiB、32 MiB 多行、32 MiB 单行的打开峰值增量中位为 62.84 → 33.76、158.28 → 101.53、193.51 → 97.26 MiB，两种 32 MiB 样本每对均降。
  32 MiB 多行 / 单行后台加载中位为 75.13 → 65.82 / 67.90 → 60.24ms，首次绘制工作为 15.99 → 25.59 / 12.49 → 11.78ms。定时绘制的多行点击到首屏为 254.33 → 322.69ms，其中等待绘制的中位为 158.67 → 230.15ms。各阶段中位不能相加推导总中位。
  `peak-prompt-01/prompt-verification.json` 在后台加载完成后立即驱动隐藏窗口绘制，两种样本各三对，峰值依然逐对下降。点击到首屏中位为 104.91 → 107.11 / 99.47 → 103.29ms，最慢一对多行增加 19.97ms。以 `ab --against=candidate-01 --prompt-paint 32m 32m-line` 复跑。
  `peak-edge-01` 真实窗口查找到单行末尾（字节 33554463..33554487）并验证切页位置，复制和导出各 33554548 字节，SHA256 与完整排版一致。诊断版把剪贴板写到夹具目录，未启动外部编辑器。`peak-normal-01` 用普通 exe 验证小正文和两种 32 MiB 正文的窗口操作。
  fmt、全工作区 release Clippy（-D warnings）、普通 release 构建和 668 项测试通过（13 项忽略）。原始记录和普通 exe 在 `peak-release-01/`，SHA256 `9a78f54947bc603292270e2e3f8fb301451d6a515387056c2fa216183dcd9c84`。
  复跑 `node .claudesktop/bench/raw-request/run.mjs <新目录> peak-probe-01 ab --against=candidate-01 tiny 1m 12m 32m 32m-line`，再用同目录 `verify-peak.mjs <新目录> candidate-01 peak-probe-01` 复核。
- **大原文缓冲容量与解析峰值**：以 `peak-probe-01` 的缓冲复用版作基线。`capacity-baseline-stages-01` 的两种 32 MiB 输入仍把解压容量撑到 64 MiB。
  gzip 尾部大小只作有界预留提示，解压器继续检查内容和校验值。仅改预留的 `capacity-ab-02` 单行峰值降 32.9%，多行降 11.7%。多行剩余峰值来自同时持有原文和完整解析树。
  逐项预算内使用借用的数组元素，逐项解析并写入有界排版缓冲。形状、嵌套或输出超预算时回退完整解析。`capacity-ab-03` 多行峰值降 34.5%，首屏中位却慢 27.37ms，其中一对慢 53.58ms。保留该批，后续只遍历一次 `messages` / `input` / `tools` 数组。
  `capacity-aa-01` 用同一 exe 校准首屏，最坏配对绝对差 70.68ms。分段时延帮助定位，最终验收仍看首屏配对门槛。
  `capacity-ab-05/capacity-verification.json` 含五组各三对，均通过绘制和字节数核对。32 MiB 多行和单行的打开峰值增量中位为 101.50 → 66.55、97.27 → 65.24 MiB。首屏中位差 +9.93 / -4.60ms，多行一对 +36.83ms 超过 +20ms 门槛。16 KiB / 1 MiB / 12 MiB 的后台加载和首绘中位差均在 +10ms 内。
  `--wake-on-load` 仅在测试驱动把等待后台完成的轮询改为 2ms。`capacity-aa-02` 校准通过，但 `capacity-ab-06` 多行一对 +71.09ms，后台、绘制和等待分别多 37.86 / 23.03 / 10.21ms。保留未达标记录。
  `--pin-bench-cpus` 仅给测试 PID 固定性能核，应用逻辑 4–11，驱动 0–1，每个采样读回核对。`capacity-aa-03` 最大绝对首屏差 6.91ms。相同条件的 `capacity-ab-07/capacity-verification.json` 六对全部达标：两种 32 MiB 输入的峰值增量中位 101.45 → 66.52、97.23 → 65.27 MiB，首屏中位分别多 9.27 / 1.40ms，最慢配对多 15.85ms。
  在同一机器用 `node .claudesktop/bench/raw-request/run.mjs <新目录> capacity-probe-05 ab --against=peak-probe-01 --prompt-paint --wake-on-load --pin-bench-cpus 32m 32m-line` 复跑，接着运行同目录 `verify-capacity.mjs <新目录>`。
  `capacity-normal-05` 验证普通版打开、切页、关闭、重开。`capacity-edge-05` 验证两种大原文文末查找、切页锚点和全文复制 / 导出哈希。`capacity-race-05` 验证加载中关闭与快速切页。
  普通 release、fmt、全工作区 release Clippy 和 672 项测试通过，13 项忽略。普通 exe 位于 `capacity-release-05/claudesktop.exe`，SHA256 `d4afa6938c57b68fbe1010ce3cd4db04356debad138c4ef2828ed3faceb8612a`。
- **用量索引按行补扫**：`.claudesktop/bench/usage-stream-01/final-ab-01/summary.json` 用 12 个普通隐藏进程验证约 48 MiB 的首次扫描、再追加约 12 MiB 后重启。每对缓存偏移、轮次和用量统计一致。
  首次索引的私有内存峰值中位 206.54 → 158.30 MiB，索引 42.51 → 21.54ms。追加后重启为 169.74 → 159.16 MiB、12.34 → 6.33ms。进程读取量基本持平，追加仅补读新字节。首次扫描的启动首帧中位 291.40 → 325.17ms，未观察到首帧加快。
- **用量横轴从 1969 年开始**（2026-11-29）。旧压测轮次的 `at_ms=0` 也会保存在用量缓存，日期分桶跳过这些轮次即可保留全部总计。最近七天含本地当天，网关日志从第七天零点起读，缓存键也用这个零点。
- **历史重放与磁盘搜索**：`.claudesktop/bench/history-replay-01/ab-01/summary.json` 记录同一约 48 MiB 日志的三轮交替 A/B，12 个隐藏进程。重放峰值私有内存增量中位 123.63 → 58.08 MiB，搜索 100.54 → 0.26 MiB。日志读取到重放完成为 96.21 → 83.77ms，磁盘扫描为 79.26 → 26.68ms。
  搜索峰值在选中命中前读取，从命令面板输入并确认后核对实际跳转。两边 12 次有效对话内容指纹相同，包含回退、短回复、长思考与附件。`normal-02` 的普通版验过有效历史、展开提示词和原图进请求，新回复追加到原会话。fmt、全工作区 release Clippy（-D warnings）、普通 release 构建及 674 项测试通过，13 项忽略。
  用同一 Cargo 源码副本构建 A/B 时，复制源码后刷新修改时间，避免 Cargo 把候选 core 错判为 Fresh（`after-stale`）。`normal-01` 在系统临时数据目录收到请求但等不到日志追加。改用本轮输出下的数据目录后通过，未改系统权限。搜索扫到上限后仍读完当前日志，后续回退可能移除暂存命中。
  复跑 `node .claudesktop/bench/history-replay-01/run.mjs <新目录> ab`，使用该目录冻结的两个探针。
- **请求明细补读与费用汇总**。同一时间范围内按文件身份、字节偏移和尾部校验补读。尾部半行等下次，旧文件有变或手动重新读取时全读。费用一次遍历更新总额、模型和会话，每种模型只匹配一次单价。
  `.claudesktop/bench/request-log-memory-01/append-ab-01/summary.json` 有小、大两组各三轮交替对照。约 40 MiB 的样本追加一条时只解析 1 条，进程读量中位 41583020 → 480 字节，读盘 177.30 → 0.62ms，费用汇总 1506.53 → 13.60ms。刷新开始到绘制为 1825.04 → 278.69ms，前置的 2 秒合批另计。首开峰值增量中位 86.94 → 88.18 MiB。
  `first-append-ab-01/summary.json` 隔离前面的范围切换后，单次追加峰值增量三轮中位 97.62 → ≤11.74 MiB。候选三轮都未超过进程的既有高水位，采样中位 7.06 MiB 只代表下界。`live-append-03` 用真实回环对话核对自动补读和新增费用。首轮结束还会发 `GET /v1/models?limit=1000`，所以这个夹具会新增对话和列模型两条，列模型费用为零。
  fmt、全工作区 release Clippy（-D warnings）、678 项测试和普通 release 构建通过，13 项忽略。`raw-request/request-log-normal-01` 用普通版隐藏窗口验证点开明细和原文、切换请求与返回并重开。普通 exe 归档在 `request-log-memory-01/release-01/`。
  复跑 `node .claudesktop/bench/request-log-memory-01/run.mjs <新目录> indexed append small,large 3 6`。隔离首次追加用 `indexed append large 3 1 --append-only`，真实回环用 `append append edge 1 0 --append-only --live`。
- **请求明细字符串共享与增量归组**。补读保留已有下标，按发出时间把新请求并进涉及的回合，时间相同保留文件行顺序。连续请求用下标区间，交错请求用下标清单。文件替换或范围到期重建归组。费用和首字中位数仍按筛选结果汇总。
  `.claudesktop/bench/request-log-memory-01/grouped-ab-01/summary.json` 是 41,581,587 字节、96,004 条日志的三轮交替对照。首开私有内存峰值增量中位 88.16 → 66.22 MiB，解析完成时的私有内存增量 66.09 → 44.68 MiB，归组阶段再增 20.31 → 9.19 MiB。全量读取与解析 167.61 → 213.22ms，首次绘制 404.29 → 356.86ms。单条追加归组 19.43 → 0.010ms，刷新到绘制 232.65 → 220.86ms，18 次追加均未超过打开或切换范围时的峰值。
  `grouped-first-01/summary.json` 隔离范围切换后仍只读约 480 字节。首次追加的峰值未刷新历史高点，两版采样下界中位 7.23 → 1.71 MiB，历史高点给出的上界 11.42 → 14.88 MiB。上下界交叠，无法确定真实峰值变化。
  `grouped-late-01` 对照了迟到、同刻、筛选、各类费用和原文关联。`grouped-manual-01` 在隐藏窗口点重新读取后核对同文件改写。`grouped-live-01` 由真实回环网关自动补读两条并核对费用。普通版隐藏窗口原文交互见 `raw-request/request-log-normal-02`，exe 在 `request-log-memory-01/release-02/`。fmt、全工作区 release Clippy（-D warnings）、679 项测试和普通 release 构建通过，13 项忽略。
  复跑沿用 `request-log-memory-01/run.mjs`，用 `<新目录> append grouped large 3 6`，隔离首次追加用 `<新目录> append grouped large 3 1 --append-only`。两版 `derived` 探针的计时起点不同，比较归组用 `group_ms`，端到端用 `paint_ms`。
- **请求日志借用解析**。`LogRecord` 共用日志格式，读取时短字符串先从 JSON 行缓冲借用查表，未命中才创建 `Arc<str>`。转义交给 Serde 解码。范围过滤在共享前，旧 JSONL、损坏行和偏移检查规则照旧。
  `.claudesktop/bench/request-log-memory-01/borrowed-ab-01/summary.json` 的三轮交替对照（同一 41,581,587 字节样本）首开读取解析中位 412.93 → 276.18ms，首次绘制 766.97 → 599.38ms，私有内存峰值增量 67.27 → 63.61 MiB。`borrowed-first-01` 的隔离追加对照首开读取解析 303.78 → 195.53ms，首次绘制 393.60 → 381.65ms，峰值 65.27 → 66.43 MiB，首次追加仍读 480 字节。之前的约 170ms 绝对目标本次未达，三套同条件对照的首开读取解析缩短 33% 至 36%。`borrowed-pinned-01` 只绑定本次探针进程的性能核，466.01 → 295.98ms，结果另记。`parse-profile-01.json` 是包含释放开销的隔离诊断，部分采样与编译重叠，验收以桌面对照为准。
  `borrowed-edge-01` 对照乱序、筛选、手动重读，`borrowed-live-01` 核对真实回环追加和费用。fmt、全工作区 release Clippy（-D warnings）、680 项测试及普通 release 构建通过，13 项忽略。普通版隐藏窗口原文验收在 `raw-request/request-log-normal-03`，exe 在 `request-log-memory-01/release-03/`。归档脚本匹配 Cargo 错误时须锚定行首，宽泛的 `error:` 会匹配成功的 `json_error::tests`。
  复跑用 `node .claudesktop/bench/request-log-memory-01/run.mjs <新目录> grouped borrowed large 3 6`；隔离首次追加用 `grouped borrowed large 3 1 --append-only`。
- **请求日志读取缓冲与相邻文本复用**。按剩余字节分配至多 64 KiB 读缓冲，短字符串和上一条保留记录的同一字段相同时直接复用。`profile-02/results.json` 的拆测里解码约 95ms，查表及共享约 36ms，顺序样本排序不到 1ms。直接分割读缓冲和保留 `read_until` 的收益相近，采用后者。
  同一约 40 MiB 日志（96004 条）三套各三轮对照，`buffered-first-01`、`buffered-ab-01`、`buffered-paint-ab-01` 的首开读解析中位分别为 151.82 → 132.00、146.30 → 134.83、151.27 → 135.40ms。9 对都更快，候选最慢 140.04ms。首开峰值增量中位 65.32—66.27 MiB，首次追加仍读 480 字节，未刷新历史峰值。
  按 250ms 离屏定时器绘制的两组首绘中位分别多 19.61 / 24.68ms。后台提交后由驱动立即请求绘制的三轮中位 220.67 → 206.81ms；`buffered-paint-aa-01` 同版最大配对首绘差 28.10ms，首绘收益仍待确认。补测用 `borrowed buffered large 3 0 --append-only --prompt-paint --pin-bench-cpus`，只绑定本次探针及驱动 PID。
  `buffered-edge-01` 对照迟到、同刻、筛选与手动重读，`buffered-live-01` 核对回环对话的两条网关增量与费用。fmt、全工作区 release Clippy（-D warnings）、680 项测试和普通 release 构建通过，13 项忽略。`raw-request/request-log-normal-04` 完成普通版请求原文交互，exe 在 `request-log-memory-01/release-04/`，SHA256 `7fa097397916136be8dd70ecf09366f8e86997047d249df8a99386a07be340ab`。
- **请求明细首帧跳过屏外行**。加载占位时量起点，若还在视口和预排区下方，数据到齐的首帧先用估算高度占位。首帧已接近视口时正常排行，列表自己的 prepaint 更新实际起点。用量页与首页请求页签切换时重新量起点。
  `request-log-memory-01/frame-profile-01` 在后台提交后直接离屏绘制，未先画加载帧时，首帧会排 20 个屏外行，布局至内容 prepaint 中位 33.60ms。`frame-ab-01` 两版都先画加载帧，再在提交后直接绘制。约 1 / 40 MiB 样本各三对，首帧均为 20 → 0 行。40 MiB 布局 15.75 → 3.12ms，读解析以外 42.32 → 28.95ms，读取开始到首绘 186.32 → 165.13ms。1 MiB 首绘 70.48 → 61.38ms。`frame-aa-01` 的同版布局最大配对差 6.03ms，首绘差 38.38ms（主要在读解析）；按同组布局衡量收益。
  大日志首开私有内存峰值增量中位 66.70 → 66.90 MiB，单条追加继续读 480 字节。`frame-scroll-01` 切范围再滚入明细后截图逐字节一致，`frame-visible-03` 组合高窗与空会话统计夹具验证首帧在屏内的首行。高窗会被工作区限制实际客户区，单设尺寸的 `frame-visible-01` 只覆盖了接近视口的场景，`frame-visible-02` 的默认窗口也未达到可见断言。`frame-edge-01`、`frame-live-01` 覆盖迟到、筛选、手动重读及真实回环网关追加。
  fmt、全工作区 release Clippy（-D warnings）、680 项测试和普通 release 构建通过，13 项忽略。普通 exe 在 `request-log-memory-01/release-05/`，SHA256 `84c0956dd4c81b4216e74e66104b3353f9d332749b2e9f7f8ddad2eb56da94d6`，`raw-request/request-log-normal-05` 验过展开、原文请求与返回切换、关闭和重开。
  复跑 `node .claudesktop/bench/request-log-memory-01/run.mjs <新目录> frame-baseline frame-candidate small,large 3 1 --append-only --draw-on-commit --draw-loading --pin-bench-cpus`，用同目录 `frame-results.mjs <结果目录>` 看配对数据。
- **请求明细离页回收**。请求与归组数组容量合计达到 16 MiB 时，离页约 30 秒后释放明细、归组、游标和排版缓存。快速返回与小日志复用缓存。返回时按选定范围后台重读。
  `.claudesktop/bench/request-cache-01/ab-01/comparison.json` 用约 40 MiB、96,004 条日志做三轮交替普通隐藏窗口对照。离页 33 / 35 / 37 秒采样，进程 PB 中位 170.54 → 122.05 MiB，WS 113.13 → 76.18 MiB。快速返回中位 98 → 116ms，过回收期返回 115 → 337ms（点开到界面可操作，含离屏绘制与采样）。部分运行与验证构建并行，小差值受负载影响。
  `smoke-range-02` 用 7 天范围核对重读从 64,004 增至 64,005 条；`smoke-small-01` 的 2,404 条样本离页后继续复用。`expand-03` 核对应用模型筛选后，同一展开轮重开仍显示两处原文入口。首次窗口驱动的原子改名遇短暂 `EPERM`，只重试测试命令文件。普通 release 候选在 `request-cache-01/release/claudesktop.exe`，SHA256 `5b8c80c4922176ec71c4f8a8d5c85094ac7e0aa603ed1c74de7a1d2664b83431`。
  自动模式写入集成测试的临时目录不能放项目 `.claudesktop/` 内，否则会命中保护目录。改回默认临时目录后 683 项 workspace release 测试与 Clippy 通过（13 项忽略）。
- **温会话恢复减少大文本复制**。读取时校验内容哈希及全部引用长度，校验通过后每个块最后一处引用接收原缓冲。引用错误时保持所有预览，修复后可重试。
  `request-cache-01/warm-smoke-01` 用三个温会话和本地端点验证 50 次请求、24 次界面指纹和 38 次历史核对；坏块时消息留队、修复后只发送一次，退出清理通过。此轮恢复 p95 6.406ms，属于单版快查。

- **连接中的自研会话回收显示数据不能整对象换占位**：`from_records` 会清内核绑定，也丢工具图片和本轮文本附件。
  新路径在 `session/cache.rs` 只搬 `transcript` / `subagents`，以原子临时快照保存；保留同一个 `Session`、模式、队列和界面状态。
  后台任务按 token + 快照的 `Arc` 身份接回，删除中的会话不会被迟到结果复活；写失败把原数据交回，读失败保留快照、不降级成日志续接。
  内容区先检查显示数据是否加载，再判断子任务详情页，避免加载的空档误清 `viewing_task`。按需日志加载替换对象时也要搬回期间排队的消息。
- **显示回收 A/B 要隔离内核变量**：`tools/hibernate-bench.mjs --compare=display` 两边都开内核休眠，只切界面层；不能沿用旧测量的 `CLAUDESKTOP_DISABLE_RECLAIM=1`。
  启动时的空白 builtin 会话不计入「已加载的有内容会话」，否则 4 会话快查会误数成 5 个；实际内存仍按完整进程 / 进程树测。
  50 会话三轮已通过：PB 中位数 272.10 → 234.88 MiB（省 37.23），WS 179.95 → 142.19 MiB（省 37.76）；每轮各省 PB 21.56 / 37.23 / 46.46 MiB。
  最差界面数据读取 / 解析 / 回 UI 的 p95 为 6.405ms，预恢复 200ms 后发送额外等待 p95 最差 +2.295ms；每轮配对峰值均下降。
  这组增加了界面内容指纹校验，绝对占用不能直接与上次内核 A/B 的数字拼接；原始结果在 `.claudesktop/bench/display-ab50-01/`。
  200 会话三轮也通过：PB 589.34 → 438.61 MiB（省 150.73），WS 467.83 → 316.91 MiB（省 150.92）；三轮各省 PB 135.43 / 154.92 / 159.89 MiB。
  最差界面数据恢复 p95 5.190ms，预恢复后发送额外等待 p95 最差 +9.275ms；配对 PB 峰值比最差 0.8201。结果在 `.claudesktop/bench/display-ab200-01/`。
  两个规模合计 4506 次本地主会话请求、1500 次界面指纹和 1506 次模型历史前缀校验；实际采样最大间隔 809ms，峰值用 Windows 保存的 PeakPagefileUsage。
  文件控制和每 250ms 离屏绘制会增加压测 CPU / I/O，不能当普通应用空闲开销；显示数据只在落盘 / 唤醒时读写，不增加模型请求。
  长测分组结果逐组写盘，命令超时可用 `--resume` 复用已验证完成的组；中断组先保留到另一个目录，避免把半组数据当结果。
  最终源码已通过 610 项 workspace 测试、fmt、常规 Clippy 和普通 release 构建。界面快查还覆盖损坏快照 → 消息留队 → 修复后只发送一次，以及写入失败回滚和写入期间关闭清理。
  普通正式 exe 的真实窗口消息验收（4 会话、7 次主会话请求）也通过：运行中保护、无损恢复、取消、退出清理两层快照和重启续接；窗口始终隐藏且未到前台。
  原始记录在 `.claudesktop/bench/display-smoke-02/`、`display-release-02/`；普通 exe 在 `D:/t3/release/claudesktop.exe`，SHA256 `0d7922dfffb4bdaf5307b2bffcd3a0770a85605d4552b89f4e8dbdef206b57b6`。
  本机快查空目录首帧 253.49ms、4 会话重启首帧 499.87ms；未做冷缓存启动 A/B，不能据此推断启动变快。发送时跟随底部必须清掉待恢复的旧滚动锚，避免旧锚盖掉新消息的位置。
- **当前 HEAD `8bd19d0` 复验（2026-11-15）**：CI 成功；本地 fmt、Clippy、611 项 workspace 测试和普通 /
  截图 release 构建通过。50 会话三轮界面回收 A/B：PB 中位数 277.26 → 250.52 MiB（省 26.74），
  WS 181.75 → 149.64 MiB（省 32.11）；每轮各省 PB 28.64 / 41.48 / 18.66 MiB，最差配对峰值比 0.85074。
  界面恢复 p95 最差 4.458ms；预恢复后发送额外等待 p95 最差 +14.696ms，仍低于 20ms 门槛，
  但高于上一批的 +2.295ms，后续不能漏看这项。原始结果在 `.claudesktop/bench/head-display-ab50-01/`。
  ZIP 内普通 exe（SHA256 `f58e132b3dcb678d7daf60ed6b85902344dd24cd32318e7ea246af357a71207f`）的真实窗口消息快查也通过：
  4 会话、14 次请求、28.56 秒触发双层休眠，运行中保护、2 次精确历史校验、流取消、退出清理和重启续接成功；
  全程隐藏且未到前台。结果在 `.claudesktop/bench/head-release-fast-05/`。
  截图构建的故障注入 / 混合快查同样通过：33 次请求、19 次历史校验、4 次界面指纹；损坏界面快照后消息留队、
  修复后只发一次，读写 / 提问 / 子任务 / 后台命令 / 取消 / 压缩 / 回退 / 关闭各覆盖一次。
  结果在 `.claudesktop/bench/head-display-smoke-01/`。
  不设休眠开关和 idle 阈值的正式包验收也通过：603.464 秒后自动双层休眠，随后恢复 / 运行中保护 /
  停止 / 正常退出清快照 / 重启续接全部成功。结果在 `.claudesktop/bench/head-release-default-04/`。
- **M0 渲染缓存账本（2026-11-15）**：50 个不同图片 / 公式 / 长 Markdown 会话，交替三轮的原始结果在
  `.claudesktop/bench/m0-render-ab50-01/`。每轮工具图片内联字节 44.5 MiB、公式资源约 33.8 MiB、
  排版缓存约 5.1 MiB；解码图按 384×768 首样本已观察 22.5～37.1 MiB，合计远超 32 MiB 决策门槛，进入图片改造。
  `ImageCacheItem` 完成后的字节只在下次 `load/get` 才入账，离开视口后没再用的项会暂时显示 loading，不能拿这个字段当真实在途请求；
  后续样本改成 512×1024（约 100 MiB）且每次激活显式跳到图片行。M0  workspace 612 项测试通过；既有内核休眠在该样本有 2 组峰值比 >1.10，不能算图片阶段验收。
- **温会话压测别造一整段无换行文本**：8 MiB 单段 Markdown 曾把三个会话的 PB 放大到约 2 GiB，主要测到排版派生数据；
  改成多段、每会话 2 MiB 后才是可复用的温会话样本（`--sample=warm`，3 会话、8 轮频繁切换，24 次内容指纹校验）。
- **资源表持续写盘失败会死循环**（M1 故障测试实锤）：失败条目重新插回并标成新，两条会轮流成为最旧项，永远淘汰不完；
  现在每次 `trim` 最多尝试原有条目一轮，失败保留原字节并返回，回归测试 `failed_spill_keeps_original_bytes_and_missing_reads_return_none`。
- **图片缓存注入别包整个主区**：`ImageCacheElement` 替换原 body 会让内容区高度变 0、输入框跑到顶栏下；注入只放 `content_slot`
  原来的 `size_full` 位置。静止可见图片不一定每帧再调 `ImageCache::load`，只看时间戳会误淘汰；还要把缓存条目和
  `get()` 临时副本之外的 `Arc<RenderImage>` 引用当作钉住。截帧控制 `capture` 先等 `history_loaded`，标准视图只展开过程组，避免长思考挡住图片行。
- **图片 A/B 必须隔离内核休眠**：`m1-image-ab50-01` 同时切了内核休眠，PB 中位省 334.59 MiB 不能全归图片，留作诊断；
  正式对照两边都开同一内核休眠，只切 `CLAUDESKTOP_DISABLE_IMAGE_RECLAIM`，结果看 `m1-image-ab50-03`
  （`02` 的断言仍按开关推断休眠状态，首轮等错目标；已修为按比较类型判断）。
- **M1 图片缓存验收通过（2026-11-15）**：50 会话 × 3 轮隔离 A/B（两边同一内核休眠）在
  `.claudesktop/bench/m1-image-ab50-03/`。PB 中位省 113.875 MiB、WS 中位省 104.574 MiB；
  每轮 PB 分别省 104.504 / 106.688 / 115.195 MiB，最差峰值比 0.91617，唤醒 p95 最差 8.468ms，
  预恢复后发送额外等待 p95 最差 +3.532ms。开启组非钉住解码字节始终 64 MiB，加载中计数为 0；
  原始图片字节两组同为 39.52 MiB，工具图片内联引用仅 3350 B。首轮开关节截帧 PNG 字节完全一致。
- **M2 首轮不能直接算通过**：`m2-math-ab50-01` 的 PB / WS 中位分别省 17.305 / 11.367 MiB、
  最差峰值比 1.00331，公式缓存严格 8 MiB，截帧与 M1 字节一致；但第二轮发送等待 p95 多 31.243ms，
  超过 20ms 门槛，其余两轮为 -14.215 / -1.410ms，像尾延迟噪声但不能据此豁免。复验在 `m2-math-ab50-02`。
  SVG 图集的 `PlatformAtlas` 没有占用读取接口，未拿 SVG 源码字节冒充图集占用，也未改 vendor。
- **M2 公式去重验收通过**：混合图片样本两轮噪音较大（`m2-math-ab50-02` 中位 PB 为负），改用公式专用样本并采用
  4 MiB 排版缓存后，`m2-math-only-ab50-03` 三轮全部通过。PB 中位省 5.438 MiB、WS 中位省 8.402 MiB，
  每轮均为正；最差峰值比 1.02880，唤醒 p95 最差 2.310ms，发送额外等待 p95 最差 +2.556ms。
  `Formula` 只留内容哈希 / 尺寸 / 源码，排版按实际字节 LRU；workspace 619 项测试通过。
- **M3 温会话块缓存快查**：`m3-warm-smoke-02` 通过 24 次频繁切换内容指纹、损坏块后发送留队、
  修复后只发一次和正常退出清理；恢复 p95 5.388ms，两个非活动会话外置 4 项 / 5.47 MiB。
  `m3-warm-smoke-01` 仅因 `display-cache/blocks` 空父目录被遗留检查判失败，已补最后一个会话释放时清父目录。
  块恢复先读全并校验，再一次性替换预览；别让错误闭包吞掉写失败，也别在失败时清块文件。
- **M3 温会话三轮 A/B 通过**：`.claudesktop/bench/m3-warm-ab-01/`。PB 中位省 9.832 MiB、WS 中位省 7.359 MiB；
  每轮 PB 分别省 8.809 / 6.980 / 10.738 MiB，最差峰值比 1.03349，恢复 p95 最差 4.670ms，
  发送额外等待 p95 最差 +8.184ms。每轮 24 次内容指纹一致，无功能失败或异常回退。

- **M4 静态验收（2026-11-15）**：fmt、常规 Clippy、普通 / 截图 release 构建均通过；workspace 623 项测试通过。
  阶段提交为 `f036162`（账本）、`ca3c184`（图片）、`15c7f32`（公式）、`f266dc2`（温会话），未改版本号或 tag。
  既有 50 会话显示休眠回归 `m4-display-ab50-01` 三轮通过：150 次内容指纹与模型历史前缀校验，
  最差峰值比 0.82136、显示恢复 p95 5.583ms、发送额外等待为负值；200 会话回归在 `m4-display-ab200-01`。
  `m4-display-ab200-01` 的 600 次界面指纹和 600 次模型历史前缀校验通过，峰值 / 唤醒 / 发送门槛通过，
  但第二轮 PB 为 -21.766 MiB，脚本总门槛未过；复验 `m4-display-ab200-02` 三轮全部通过：
  PB 中位省 31.348 MiB、WS 中位省 32.570 MiB，每轮 PB 分别省 55.566 / 28.563 / 31.828 MiB，
  最差峰值比 1.01609，显示恢复 p95 最差 5.261ms，发送额外等待 p95 最差 +2.863ms。
  普通 exe 快查 `m4-release-fast-01` 和默认路径 `m4-release-default-01` 均通过：4 会话、14 次请求、
  默认 604.137 秒自动双层休眠、恢复 / 停止 / 清理 / 重启续接成功；首帧 277.87ms。
  默认路径最后 60 秒 CPU 为单核 1.594%、读 1052 B / 写 5537 B，包含每 250ms 无头离屏绘制开销，不能当普通产品空闲值。

- **冷会话回收的首次实测（2026-11-14，50 会话×3 轮 A/B，`CLAUDESKTOP_STRESS_SESSIONS`）**：
  逻辑数据确实回收了（`[mem]` retained 43 MB → 3 MB、loaded 45 → 4，淘汰 15 个省 ~15 MB），
  **但主进程 PB 没降**——两组末段稳态都是 ~186 MB。原因：Windows 系统堆不把释放的页
  还给系统（提交停在高水位），且 2/3 轮重加载又重新分配同量内存，峰值反而多 ~14 MB
  （201 vs 187）。WS 只降 ~6 MB（132 vs 138）。结论：**冷回收挡住了「无限增长」
  （不回收时 loaded=50 常驻），但要真降 PB 得分配器配合**（会话独立 arena、HeapCompact、
  或换 mimalloc 这类带 decommit 的分配器）——这是下一批的事。数据在
  `tools/mem-baseline.csv` / `tools/mem-reclaim.csv`。重加载的峰值代价也值得注意：
  高频来回切 50 个会话时，重分配可能让高水位不降反升。
- **资源登记表（公式 SVG / 远程图片）别再用 `Box::leak`**（2026-11-14 改）：现在字节装在
  `Arc<Vec<u8>>` 里、按 24 MiB 预算 LRU 淘汰，挤出内存的写到数据目录 `cache/assets/`，
  `Assets::load` 未命中内存再从盘读回。闭环成立的前提：**`svg().path()` 每次图集未命中
  都会重新走 `AssetSource::load`**（`window.paint_svg` 只按名字查 sprite atlas），
  所以登记表条目放掉后名字仍有效；`img()` 那边解码副本另存在全局 `RetainAllImageCache`
  （按 `hash(Resource)` 持 `Arc<RenderImage>`），登记表释放省的主要是原始字节那份。
  单条超过 12 MiB 的图不入表（一张图占掉大半个预算不划算，按「读不出来」处理）。
- **会话冷回收**：`Session::evictable` 豁免一切活状态（忙 / 排队 / 等应答 / 连着内核会话
  `acp_id.is_some()` / 加载中 / 读取失败）；`evict_to_placeholder` 换占位时**令牌不变**——侧栏、
  `last_active`、`session_index` 都按令牌引用。温会话保 2 个 + 32 MiB 预算（初始提案，
  `app/mod.rs` 的 `WARM_SESSIONS` / `SESSION_CACHE_BUDGET`），`CLAUDESKTOP_MEM_REPORT=1`
  时每 30 秒回收周期打一行 `[mem]`（会话保留字节、资源登记表现状）。
  记忆点：占位会话的 `has_user_message()` 也为真（按元信息算），删除保护照常工作。
- **手动离屏绘制必须清帧 arena**：调用 `window.draw(cx).clear(cx)`，不要丢掉 `draw` 返回的 `ArenaClearNeeded`。
  正常呈现会自动清，手动循环不清会让临时元素随帧堆积，污染内存验收；原截图 / 滚动测试入口也已一起修正。
- **无头截图不要只设 `QUIET`**：它仍会显示窗口。用 `--features headless-screenshot` 编译，设 `CLAUDESKTOP_SCREENSHOT=<PNG 路径>`，
  窗口从创建起隐藏，手动排帧后用 `render_to_image` 离屏导出并退出，不触碰前台。
  配 `CLAUDESKTOP_OPEN=model-menu` 可预览真实默认模型菜单；用组件的 `default_open(true)` 初始化，不用改受控模式。
  不开 `gpui-kit/test-support`（会牵出 gpui-fast 的 Cocoa 版本冲突），截图 feature 只开启现有 gpui / platform 的测试接口。
  Windows 的 `show=false` 原本不应用初始 bounds（只存 placement），截图总是默认尺寸；已在 vendor 隐藏分支用禁止激活 / 改层级的 `SetWindowPos` 修正。
  `CLAUDESKTOP_SCREENSHOT_SIZE=900x650`、`CLAUDESKTOP_SCREENSHOT_SCALE=140` 可验窄窗和大字号；只在截图构建中生效，不写用户设置。
- **流式输出的真正成本是「每个 chunk 整篇 markdown 重解析一次」**（2026-11-13 实测）：
  `reading_markdown` 流式时补齐半截标记（`\n``` ` 之类），交给 TextView 的文本每帧都不是上一帧的
  前缀，gpui-kit 的增量解析（`TextViewState::push_str`，前缀追加只解析增量）整条用不上——
  压测里 7 KB 的流式消息解析一帧 p95 3ms+、max 10ms，消息越长越贵。修法不是改解析，
  是合批：chunk 先进 `Session::stream_pending`，50ms 才并进正文一次（300 chunk → 32 次上屏），
  没并进的 chunk 连 `cx.notify()` 都跳过。另外 `flush_stream` 不分思考 / 正文一次全并，
  正文 chunk  handler 里「先收尾思考」不能直接调它（会把正文缓冲也提前并掉，合批失效），
  要先看 `stream_pending_thought`。
- **PowerShell 5.1 的 `Start-Process -PassThru` 可能拿不到退出码**：截图已生成且 `WaitForExit` 返回真，`ExitCode` 仍可能为空。验收同时要核对退出码时，用 `[Diagnostics.Process]::Start(ProcessStartInfo)` 启动并等待。
- **压测只收尾自己启动的 PID**：Git Bash 的 `$!` 可能是包装进程，不要按 `claudesktop.exe` 名称整批杀进程。
  用 Node `spawn` 取得真实 PID 并等待退出（新休眠验收脚本已如此处理）；未退出的实例会占住 exe，导致下次链接失败。
- **压测数字本身有 ±0.5ms 漂移**（机器负载、热状态）：滚动 p50 同一基线不同时间跑出 2.56→3.94ms。
  对比优化前后要交替 A/B 连跑几次取中位，别拿两次单跑说事。
- **模型页压测后不一定回到顶部**：`CLAUDESKTOP_STRESS_VIEW=settings:4` 的合成滚轮落在右侧模型清单时，
  内层滚动区会先吃掉事件，往返后外层仍可能停在底部；截首屏要在左侧分类导航上滚回顶部，别把压测中的画面当成初始位置。
- **无前台且窗口被遮挡时，滚轮压测可能一直不出统计**：`on_next_frame` 等不到可见窗口的正常呈现，别把超时当通过，
  也别为了拿数字抢前台；功能验证可用 `WM_MOUSEWHEEL` 的 `PostMessage` 驱动真实窗口，再用 `shot.ps1` 截图。

- **实时预览槽已有截图钩子，别另起一个**（2026-11-25）：`CLAUDESKTOP_OPEN=live-preview:<thinking|tool-empty|tool-output|tool-other|parallel|tool-done>`
  在 `ChatApp::debug_live_preview` 里摆状态（仅 `headless-screenshot` 特性）；新增预览样式先往这里加 kind，
  不要再建 `CLAUDESKTOP_PREVIEW_*`（会撞同名方法）。
- **`D:/t3/debug/claudesktop.exe` 被正在运行的实例占用时链接报 `os error 5`**（2026-11-25）：
  先 `Get-Process claudesktop` 看 PID / 路径，确认是自己起的才关；用户前台开着的实例不要动。
  不想关它时可以把 `claudesktop.exe` / `.pdb` `Move-Item` 成别的名字（运行中的镜像允许改名、不允许删除），
  再正常构建——老进程照常跑，名字留到关闭后再删。
- **验证 UI 别用会抢前台的招**：`tools/shot.ps1` 走 PrintWindow，不抢焦点不移动光标，
  随便截；`tools/demo-drive.ps1` 要置顶 + SetCursorPos + 点击，会打断用户手头的事，
  用户明确要求"起无头的、不占前台"后就不要再用它驱动交互。交互逻辑改走单元测试
  （把逻辑提成纯函数测，比如 `BuiltinSettings::menu_flat`）；
  另外合成分发点不到 Popover 的 trigger（普通 on_click 元素可以），弹层类交互别指望它。
- **输入卡片工具栏的按钮被顶到卡片外面**（发送 / 停止键飘在右下角画出来）：工具栏是
  `h_flex` 一行不换行，而 `MenuChip` 的标签是一串不可断行的文字、`Popover` 的 trigger 容器
  按内容撑到 min-content，模型名（`cn:deepseek-v4.1-flash`）这种长单 token 缩不下去，
  加上字号放大就到卡片右边去了，卡片又没裁切（gpui 不自动 clip）就照原样画在外面。
  修法：`MenuChip::shrink()`（`flex_shrink_1` + `min_w(CHIP_MIN_W)` + 标签 `min_w_0`/省略号），
  `menu_popover` 对可缩 chip 的 trigger 容器也套 `trigger_style(flex_shrink_1 + min_w)`——
  **只给 chip 设 min_w 不够**，外层 trigger 撑在 min-content 上，里面照样缩不了；
  发送键外层 `flex_shrink_0`，卡片 `overflow_hidden` 兜底（deferred 弹层不受它影响）。
  **新的 chip 里放长度不由我们定的文字（项目名 / 模型名 / 分支名）时记得 `.shrink()`。**
- **上下文悬停卡的内容闭包拿不到 `ChatApp`**：`HoverCard::content` 是 `Fn(&mut HoverCardState, &mut Window, &mut Context<HoverCardState>)`，
  渲染时先把 gauge / 五类拆分 / 文件展开态拷成一份 `gauge::Card`，动作靠 `cx.entity()` + `app.update` 回主视图。
  文件展开态放 `ChatApp::context_files_open`，别用 `window.use_keyed_state`：弹层内容不会自己重画，
  要点一下能 `cx.notify()` 到 `ChatApp`、重走 composer render 才会重建内容。
- **200 格点阵用一次 `canvas` + `window.paint_quad` 画**，不要铺 200 个 div（Taffy 节点爆炸）。
  格子尺寸按 `bounds` 现算（40 列 × 5 行，间距按宽度取 1/200），圆角 `Corners::all(cell * 0.24)`；
  `Pixels / 整数` 不编译，写 `/ 2.` 或 `* 0.5`。
- **上下文五类拆分是独立事件 `KernelEvent::ContextBreakdownUpdated`**，只发给主会话：子会话、压缩、
  每一步请求都各有自己的总量，别塞进 `UsageUpdated`（会让终端用户看到子任务的上下文）。
  它不进 `Record`，所以恢复的历史会话是单色点阵，下一轮 `UsageUpdated` 后才变五色；ACP 外部内核的
  `ContextUsageUpdated` 要顺手清掉 `context_breakdown`，卡片才能退回单色。

## 内核 / 工具

- **延迟工具搜索按当前请求排除已声明工具**（2026-11-30）。旧实现按 `loaded_tools` 排除，约 2,000 token 的预算挤掉 `task` 后搜不回来。排查时对照 `ToolLoadout` 和实际请求的 `tools`。修复后可重新搜回，按匹配顺序优先下发，保持旧会话的加载记录可用。

- **`ask_user` 的 `multi_select` 与自定义回答**（2026-11-29）：工具 schema 每道题可以带 `multi_select: true`，
  用户勾多项、或在「自己说」里手打一句，都作为 `QuestionAnswer::Answers` 正常回给模型（审批走 `ToolOutput::ok`，
  `history::rebuild` 记 `completed`，不再当作中止本轮）。`question_result` 把每题的选中项与手填文本拼成
  `- 问题 → 答案`；自动审批分类器的 `UserInput::question_answer` 也要带上这些文字，否则它只看到「已回答」。

- **目标等后台命令时按发起轮领取**（2026-11-29）。命令可以比发起轮先退出。同目标成功命令可合并；遇到非零或未知退出码，先送已结束的结果。验收前按发起轮检查剩余续办。退出回执的归属要在公布退出状态前确定，避免批量领取后回收线程再报一次。停下或替换目标后，旧的续办不能领走新目标的预算。计划和验收只读协议无关的文字记录，执行模型的思考签名留在自己的工具请求里。

- **托管子会话是一等会话，老 `Subagent*` 假设会成片失效**（2026-11-28）：`task` 现在发
  `ChildSessionCreated/Prompted/Closed`，子会话事件**直接送到 `父会话/调用 ID`**，再镜像一份
  `for_subagent` 给父会话（父卡片照常完整）。因此：①事件计数类测试要按 session 拆开数
  （FileChanged / ToolCallUpdated 两边各一份）；②`h.text()` 这类跨事件拼接会混进子会话正文；
  ③`can_cancel_subagent` 对托管子会话恒 false，`cancel_subagent` / `request_subagent` 直接报
  「托管子会话由主会话管理」，界面只能看；④主会话 `cancel` / `close_session` 连坐所有子会话
  （内置内核会顺带删掉子会话状态），异步线程靠 `Inner.me` 弱引用拿 `Arc`，别改成强引用（循环）。
  桌面端：子会话 `restored = true` 不向内核 session/new，冷回收跳过托管子会话，父会话还有未结束
  子会话时不能休眠；删父会话要连带删子会话，否则侧栏里它们没有父行可挂、直接消失。
- **子会话终态只发一次，闸门是 `RunRecord.running` 的 CAS**（2026-11-28）：`finish_child` /
  `cancel_child_runs` / `task_close` 都会收尾，用 `std::mem::replace(&mut run.running, false)`
  判断这一轮是否已经报过；谁先抢到谁发 `SubagentFinished` + `ChildSessionClosed`，后来者只改
  内存不补事件（重复发会让桌面归档 / 卡片状态错乱）。由此：①`task_close` 关空闲子会话只释放、
  不能把已报的 Completed 改写成 Cancelled；②主轮取消时 `task_wait` 每轮循环都要看取消标志，
  否则会阻塞到 600 秒超时；③同时运行的名额必须在插入子会话的那把写锁里查，否则同一轮
  并行的 `task` 会一起挤过；④`ChildSessionClosed` 路由在父会话上，桌面要按 `child_session_id`
  找子会话，不能拿事件的路由会话当子会话；⑤`task_send` 的续发（写 `running` + 发 Prompted）也要和
  取消 / 关闭共用 `subagent_events` 锁，否则桌面会先收 Closed 再收 Prompted、永久卡 busy；
  ⑥异步 `spawn` 失败时补发 `ChildSessionClosed { reason: "spawn_failed" }`，否则已建的只读会话
  永远停在运行中。桌面端：删父会话会连坐多个子会话，不能再用 `active.saturating_sub(1)` 回推下标，
  要按活跃会话令牌反查；托管子会话不渲染输入框，焦点必须挂在只读底条的 `FocusHandle` 上
  （`restore_focus` 也要走它），否则 `Ctrl+K` 等全局快捷键全部失效。
- **`max_tokens` 必须按模型下发，别再全局写死**（2026-11-28）：magpie `/v1/models` 的 99/100 个模型都带精确的 `max_output_tokens`（`auto/deepseek-v4.1-flash` 是 200,000，`...-flash-fast` 只有 32,768，`nemotron-3.5-lightning-free` 是 4,096），原来 `ModelInfo` 只解析窗口、`anthropic.rs` 硬编码 16,384，把 200K 的模型砍到 1/12（思考一长就「空回复 / 额度耗尽」），反向写死 64K 又会打爆 4K 的模型。现在 `parse_model_list` 同时取窗口和输出上限（`max_output_tokens` / `max_completion_tokens` / `output_token_limit` / `max_output` / `max_tokens` / OpenRouter 的 `top_provider`），`ProviderProfile::max_output_tokens` → `Kernel::set_max_output_tokens` → `run_steps` 里按 `(模型, 上限, 档位)` 造 provider。优先级：用户显式 `params.max_tokens` > 端点上报 > `fallback_max_tokens` 家族表 > `clamp_to_window` 夹紧（输入 × 1.1 + 1024 的余量，至少 4K），所以 `grok-4.7`（窗口 = 上限）不会每轮 400。模型列表拿到的三个入口（`start_fetch_models` / 批量获取 / `magpie_bootstrap`）都要同步调用两个 setter，只推窗口会让输出上限一直走兜底。**只有 Anthropic 协议自动下发推导值**（它必填）；OpenAI 兼容 / Responses 在用户没设 `params.max_tokens` 时**不发这个字段**——推理模型只认 `max_completion_tokens`，硬塞会 400。
- **网关日志只看 HTTP 状态会漏掉流内错误**（2026-11-28）：三种协议的 SSE 错误都是 `status: 200` + 事件里带 `error`（OpenAI 顶层、Responses 的 `response.failed`、Anthropic 的 `type: "error"`），`StreamStats` 现在把它回填进 `RequestLog.error`，状态码保持原样。Responses 还有不带 `error` 包的扁平 `{"type":"error"}`；流末最后一行可能没有换行（上游直接断），结束前要 `flush` 一次。排查「全 200 但实际报错」要先看 `error` 字段。
- **自动模式的子会话没有 `ask_user`**（2026-11-28）：`denial_text` / `FAILED` / `denials_give_up` 都让模型「去问用户」，子会话照着做只会拿到「未知工具」。按 `is_subagent(session)` 换成 `denial_text_subagent` / `FAILED_SUBAGENT`，要求它换只读路子或停下回报主会话。
- **分类器看不到被执行的脚本正文**（2026-11-28）：`node .tmp/x.mjs` 这类命令原来只带一行命令行，分类器常把临时脚本当成外泄或危险动作。`auto::script_previews` 现在附上正文（限 4000 字符、只读前 32 KiB）：只认解释器 + 工作区内（`canonicalize` 后忽略大小写比较，符号链接逃不出去）+ 非受保护路径 + 非二进制，读不到就不带（边界不降）。参数要扫全部、跳过选项值（`pwsh -ExecutionPolicy Bypass -File x.ps1` 也能找到），`-c` / `-e` / `-m` 内联代码本来就在命令行里，不重复附；截断提示用英文并说明尾部未审。
- **读本程序自己的凭据文件要单独拦**（2026-11-28）：`read_file` / `grep` 原来走 `Access::Read => Allow` 免审快路，模型读一下数据目录的 `settings.json` 就把 API Key 抄进对话了。新增 `safety::is_app_secret_path`（只认 `settings.json` / `brave_key` / `deepseek_key` / `mcp.json` / `auth.json` 和 `mcp-auth/**`，`sessions/`、`gateway/` 日志和项目 `.env` 照旧放行），自动模式走 `hard_block`，其他模式改走人工确认。路径逐段忽略大小写比较（Windows 路径不区分大小写，`strip_prefix` 区分）；`grep` / `glob` 的根是数据目录的上级时也拦（结果会带出文件名）。`secret_read_target` 不猜命令形状：先看整条命令里「按路径段出现的数据目录名 + 凭据文件名」的组合（纯子串会误杀 `-p claudesktop` / `fix(claudesktop):` 这类项目名），再对每个去壳 token 展开 `%VAR%` / `$env:VAR` 比对，`(Get-Content …)`、`cd …; cat …`、`node -e`、`[IO.File]::ReadAllText` 都能认出来。

- **自动分类器的缓存统计**（2026-11-28）。用量页按整轮汇总，排查分类器先从网关日志筛 `purpose=auto`。改动前 DeepSeek V4.1 Flash 样本 293 次里 291 次读到缓存，命中输入 token 占 69.4%。零输入 token 的日志缺少可比较的用量。Anthropic 分类请求现按授权记录分块，在动作前放断点。滑窗移除旧记录或回退时，按当前授权重建请求。兼容端点是否遵守 `cache_control` 要用同端点 A/B 验证。
- **子任务收尾要同时核对终态、日志和后台命令归属**（2026-11-28）。报告截断或步数耗尽应回失败，工具前旁白只留在过程里。子任务的普通后台命令归主会话，失败或停止时只清理该子任务启动的命令。完整报告由 `SubagentFinished` 持久化。旧日志只有摘要时，只有最后一段子会话正文和摘要吻合才补回全文。并行入口要执行和串行入口一致的白名单校验。
- **Anthropic 休眠快查取消后要认最新标签**（2026-11-28）。两条相邻的用户消息会合并进一个请求消息。模拟端点取首个标签会把取消后发出的新消息当成上一轮，误报 `send did not reach provider`。`hibernate-bench.mjs` 按最新消息的最后一个标签验收。修正后隐藏窗口快查通过，4 个会话、31 次请求和 17 次历史核对，结果在 `.claudesktop/bench/subagent-fixes-20261128-132724/`。
- **插话（steer）只能在步间注入，且不能跟新消息抢第 0 步**（2026-11-25）：`run_steps` 第 0 步正上方
  刚由 `prepare_prompt` 提交用户消息，此时再取插话就成了连续两条 `user`（Anthropic 400），所以第 0 步
  不收、留到第 1 步；模型说完最后一段话时若 `pending_steer` 非空要 `continue` 再跑一步，否则输入框
  已清空的插话既没送到模型也没退回；步数耗尽 / 取消时由 `finish` / `cancel` 丢弃并发 `Notice`，
  绝不能让它在下一轮被幽灵注入。协议侧还有两处配套：Anthropic 的工具结果后面紧跟插话要并进同一条
  `user` 消息（`wire_messages`），OpenAI 兼容端点开头多条 `system` 要合并成一条（`request::WireMessages`，
  vLLM / Ollama 模板只认一条）。界面侧目前只允许插纯文字——`SteerInjected` 不带附件，带图 / 文件插话
  会在气泡和续接历史里缺内容。
- **待注入的插话只画在虚拟列表末行**（2026-11-30）。提前加 `ChatItem::User` 会截断流式回复和思考，也会提前切轮。
  内核收下后用 `cx.notify()` 通知正文，末行指纹带待注入文本以重测高度。只在 `SteerInjected` 到达后落成真实气泡。
  Esc 收回的插话放在普通队列和当前草稿之前，供用户编辑。用回环模拟端点在隐藏窗口验过两个发送入口、流式回复、运行中的
  PowerShell 命令及停止回填，截图见 `.claudesktop/bench/steer-20261130/`。验收夹具直接用启动时的空会话，避免
  `hibernate_bench` 的 `open` 在切会话并回收旧空白会话后沿用旧下标。
- **旧回退和插话使用不同的序号**（2026-11-30）。旧 `Rewind` 只数 `Record::User`，新 `RewindMessage` 同时数
  `SteerInjected`。两者折算都从实际目标条目截断，历史搜索用同一套序号换算。检查点和最新一轮审查按正文消息定位。
  隐藏窗口用含旧回退的日志连续回退普通消息和插话，检查回填草稿、重启重放及两次续聊请求。截图和请求记录见
  `.claudesktop/bench/steer-rewind-20261130/1796012081322101400/`。
- **思考强度统一进模型菜单，`modes` 可能只是思考档位**（2026-11-26）：ACP agent 有两条通道——
  原生 `config_options[thought_level]`（走 `session/set_config_option`），和把档位塞进 `session.modes`
  的（pi-acp 的 `off / low / … / xhigh`，只能走 `session/set_mode`）。后者由 `is_thinking_modes`
  认出来后合成一个 `__mode_thought_level__` 配置项，**左侧权限模式要同时清空**，否则 UI 上会出现
  「high / off」这种假权限模式。两个必踩的坑：①agent 换模型 / `config_option_update` 会整表覆盖
  `AcpShared::configs`，合成项必须在 `merge_mode_thought` 里合并回去，否则一换模型 Effort 底栏就消失；
  ②`merge` 发现原生项时要连 `options` 里那份合成副本一起删（只清 map 会两边各显示一个）。
  桌面端配套：空白 ACP 会话不再预填自研的三个权限模式，`Started` 收到空 `modes` 也要清空旧表。
- **`ask_user` 确认要进入自动分类器的上下文**（2026-11-25）。此前主模型收到了工具返回的答案，分类器只读对话消息，用户点了同意后仍会被拦。实时应答和日志重放共用 `auto::UserInput::question_answer`，只提交选中的答案及其题目和描述。沙箱内回环 HTTP 测试报 Windows 10013，可用 `cargo test -p claudesktop-builtin --lib auto`，进程内模拟分类器会检查当前回合、续接和回退的请求内容。

- **提示词里禁止「工具前旁白」会把阶段汇报也一起压掉**（2026-11-24）：10-23 的提速改动加了「don't narrate what you are about to do before a tool call」，
  同一模型在重度轮次里的中间汇报从每轮 8.4 次掉到 1.0 次，93% 的中间请求正文为空，最长连续 33 分钟不出声。
  改成只禁逐步旁白，并点名阶段完成、计划变化、卡住三种要汇报的时机（只注入主会话：子会话被告知没人看得到它、
  也不能提问，两边的指令会打架）；内核在连续 10 步静默（`PROGRESS_REMIND_STEPS`）或连续 3 步的工具调用全失败
  （`FAILURE_REMIND_STEPS`，按步不按调用，避免并行试探几条路径被当成卡住）时挂一次 `<progress-reminder>`
  （只进这一次请求，不进历史）。
  **提醒标签别用 `<system-reminder>`**：现有清单提醒测试按这个子串断言，第 10 步就会撞上。
  计数器是 `run_steps` 的局部变量（只管这一轮，续接 / 回退不用存）；聊天会话不提醒（没有长工具链）。
  同时 `todo_write` 改回常驻：清单是用户看进度的主渠道，搜一次才能用会让模型干脆不用（13 个长会话里 11 个一次没加载）。

- **工具定义共享（2026-11-17，固定测量条件下验收通过）**：`ToolSpec` 用 `Arc<Value>` 持定义；MCP 清单更换时替换整份定义，请求只克隆引用，搜索只取名字 / 说明，调用目标不带 schema 副本。三个 provider 借用工具字段序列化。
  `serde_json` 在本仓库启用了保留插入顺序：Anthropic 工具原顺序是 name → input_schema → description → cache_control，Responses 是 type → name → description → parameters → strict；工具在请求顶层也要占回原来的字段位置。首轮字节断言抓到顺序差异，修复后内核 release 196 项单测通过。
  大型 MCP 基准在 `request-memory-bench.mjs` 加 `--mcp-tools=0,200 --loaded-tools=none,small,all`，默认把 JSON / SHA 校验移到轮后，保留 20ms 发送 / 整轮门槛；A/A 要求同一 exe 哈希且看绝对差。原文只归一化隔离 cwd 后按字节校验，同时核对完整 JSON。
  `tool-memory/smoke-01` 和 `cache-path-check-01` 的请求成功，但夹具额外依赖的 C 盘临时目录 mcp-tools.json 未出现；同夹具的旧基线 `cache-baseline-check-01` 也如此，未确定磁盘缓存未生成的原因。schema 体积改为测试前从模拟 MCP 的真实 tools/list 应答采集，不依赖缓存文件。
  `smoke-02` 已过三协议 × 未加载 / 加载 3 个 / 加载 200 个共 540 次真实请求，实际 MCP 清单 204 项、schema 序列化字节 3500336；旧基线与候选 OpenAI 全加载的 60 次请求，JSON 和归一化隔离 cwd 后的原文字节均一致。本批与编译并行，只算功能快查，性能值不用于收益结论。
  普通桌面夹具也支持 `--mcp-tools=200 --loaded-tools=all`；从日志重放已加载清单，预热后等 MCP 连接再测。`desktop-normal-03` 的第 16 次 Enter 未触发新用户消息 / 请求，保留失败；最终用 `--window-layout=current` 按居中阅读列 / 264px 侧栏 + 6px 手柄计算发送按钮位置，`legacy` 保留旧左对齐坐标。只向指定隐藏窗口发鼠标消息，发送方式记录在 summary 中，旧结果不能与新驱动直接拼接。
  图片要核对像素：read_file 会把 PNG 重新编码，不能要求发给模型的 base64 和源 PNG 字节相同。接收端解析实际三协议的图片结构，校验 1×1 夹具的 RGBA（100/120/140/255）；Anthropic 另断言原思考签名，`desktop-normal-02` 的错误字节断言失败保留。
  本轮工作区 release 659 项通过、13 项忽略，fmt / all-targets release Clippy（-D warnings）和普通 release 构建通过。普通 exe 为 `D:/t3/release/claudesktop.exe`，SHA256 `efdff176f9b7e6e67f4db2bea2e2a9bae118a3dc48590267f3d1ff26c4e5796f`；`desktop-normal-04` 三协议成功 189 次主请求 + 3 次标题，186 次图片像素与 62 次签名校验，保存原文请求 / 响应校验完整，窗口始终隐藏且正常退出。单版本快查的性能状态为 null。
  `aa-01` 同一 exe 三协议 × 三轮的 1080 次请求内容均一致，但仅 1/9 对延迟达标，最大绝对发送 / 整轮 p95 差为 53 / 51.010ms，A/B 未启动。原始失败保留。
  用现有 Node v22.22.1 SDK 编译本次测试端点探针（`tool-memory/tcp-buffer-helper.cc`），真实连接读回 SO_RCVBUF 65536 → 1048576，控制 Node 请求 1ms 定时并在退出释放；只改夹具条件，未动产品发送路径。`aa-02` 固定条件后 9/9 通过，1080 请求，最大绝对发送 / 整轮 p95 差 7 / 4.9039ms，每个接收缓冲都实读验证。
  `ab-02` 三协议 × 零 MCP / 200 项 MCP 的未加载、加载 3 个、加载 200 个 × 交替三轮，共 36 对 / 4320 次真实请求全部达标；2160 次成对 JSON 与仅归一化隔离 cwd 的字节校验全部一致。全矩阵最差额外发送 / 整轮 p95 为 +1 / +1.0283ms，峰值比最高 1.02212，候选末轮闲置 PB 增长最差 2.137 MiB。
  200 项全加载的内核 PB 峰值三轮中位：OpenAI 53.078 → 37.816 MiB、Anthropic 50.672 → 36.641、Responses 51.805 → 35.188；两中位差为 15.262 / 14.031 / 16.617 MiB，全加载 9 对每对均降（至少 13.480 MiB）。每组 60 请求的 CPU 中位分别为 1781.25 → 500 / 1656.25 → 546.875 / 1687.5 → 453.125ms。
  未加载和只加载 3 个的峰值并非每对都降，最差各多 0.621 / 0.676 MiB；零 MCP 的 OpenAI / Responses CPU 中位各多 31.25 / 15.625ms（60 请求，Windows 计量步长 15.625ms），不宣称所有场景 CPU 都下降。数据只代表短历史 + 合成大型 schema 的内核测试进程，MCP 服务与桌面 UI 另计，不与此前历史 / 网关节省量相加；本次通过不替代旧网关原条件的桌面总验收。
  共用 Cargo target 的测试 exe 名字相同，候选构建会覆盖基线：基线必须先归档校验。本轮冻结 SHA 为基线 `fc84f666ee216278d4c9625bb614c55d2881ba82d19d5e2e2a8bc34e21c46192`、候选 `6d09f1d5be61241473bb79bb87b232332c69dcf773124045fe831455ea0a7774`；实际运行副本位于 `D:/t3/tool-memory/{baseline,candidate}/claudesktop.exe`，与归档字节一致。`verified-results.json` 和 `comparison-controlled-receipt.json` 记录复核结果，源码与两边测试夹具哈希复核一致。

- **ACP 通知可能早于 `Started`**：agent 会在 `session/new` 响应到达前先推命令 / 用量 / 压缩，
  此时界面还没有 `acp_id`，直接按 sessionId 找会话会全丢。先在 `AcpShared::early` 缓存，`Started` 绑定后按序回放；
  `AvailableCommandsChanged` 还要刷新已打开的 `/` 面板，否则晚到 Skills 永远不显示。
- **ACP form 不能直接套自研提问的提交逻辑**：把第一个文本答案单独包成 `Form` 会提前唤醒 agent，丢掉后续字段；
  多选若点一项就推进又无法再选。现在用 `text_answers + answered` 暂存进度，多选显式确认，全部字段完成后按原类型一次提交。
  `question_cursor` 对旧快照仍按 `picks` 推断；数值拒绝 NaN / 无穷。验收图是 `.claudesktop/bench/acp-m3-elicitation.png`。
- **终端登录必须等真实进程退出**：Windows 用 `cmd /c start "" /wait …`，漏掉 `/wait` 会把「窗口已打开」误当登录成功；
  等待放在连接任务里，不能卡住其他会话；Agent 的 `authenticate` 也要 `connection.spawn`，不能在指令循环里直接 await。
  回归测试用 2 秒慢登录，要求另一个 `session/new` 在 1 秒内返回。macOS 当前明确报不支持，Linux 走 `x-terminal-emulator`，两者都未实机验收。
  Agent 登录的隐藏窗口重试已验收（`.claudesktop/bench/acp-m3-auth.png`），真实终端登录和付费 Harness 未实测。
- **Git Bash 会把 `/skill` 这类环境变量转成 Windows 路径**：截图调试的 `CLAUDESKTOP_COMPLETION` 曾变成
  `D:/Program Files/Git/skill`。Unix 风格值前加 `MSYS_NO_PATHCONV=1`，别在产物里兼容这种路径误转换。
- **ACP 的 `content` 与 `rawOutput` 不能共用一个输出字段**：`content` 是全量替换的结构化展示内容，
  后到的 `rawOutput` 若覆盖同一字段，会把此前的资源文本 / 图片说明冲掉。现在 `ToolCallContent` 独立保存并入日志，
  `ToolCallUpdated` 继续管原始输出；`ToolCallDiff` 也必须显式加入 `Record::worth_keeping`，否则重启后 Diff 消失。
- **视觉验收别用 1×1 透明 PNG**：它能通过协议和图片解码断言，却在画面上完全不可见。工具图片验收用 32×32
  红蓝 PNG，并额外数实际像素；带 Diff 的工具卡也要检查图片和结构化内容，不能只验证 wire 事件。
- **自动演示在懒启动后要统一走 `submit_to`**：只给新会话写 `autoprompt` 不会启动内核，截图会一直停在首页。
  隔离数据里预写 ACP 档案和默认内核，避免 `CLAUDESKTOP_KERNEL=acp` 在自定义档案创建前解析，及本机 magpie 探活干扰。
- **网关统计不能直接用 `IgnoredAny` 跳过正文**（2026-11-16）：serde_json 的跳过路径不按 `Value` 的规则检查数字范围和嵌套深度。
  现在用 `deserialize_any` 的访问器消费值，只保留模型 / 会话标记和两个数组长度，重复键仍取最后一个、`messages` 存在时遮住 `input`。
  单个转义长字符串仍需反序列化器的复用解码缓冲，不能宣传零分配；无效 JSON 必须整包失败，不能留下部分统计。
- **普通桌面长测夹具要分开计标题请求**：续接后 `SessionState::turns` 从 0 起，第一轮正常结束仍会发 `purpose=title`。
  模拟端点给标题单独回文字，主会话的工具循环按 `purpose=turn` 核对；轮询会话只读初始日志偏移之后的追加段。
  Node 原地覆写控制文件会和 PowerShell 的 `ReadAllText` 争用，实测报 `EBUSY`；改成临时文件 + 改名，并限次等待自己的短暂读锁；读方遇到短暂 I/O 争用保留上一相位重试。
  控制进程先 `SetProcessDPIAware` 再取客户区：本机目标是 144 DPI、1920×1230 物理像素，不声明 DPI 时坐标被虚拟化，会点错输入区 / 发送键。
  隐藏窗口每 250ms 才强制画一帧，聚焦后先等输入处理器登记；发送用窗口内的按钮，时间从鼠标按下前算，不依赖前台修饰键状态。
  `history::rebuild` 有 20 万字符上限，往日志塞 12 MiB 文本实际会被裁掉，不能当长请求；桌面样本改用 3 张有效 PNG 历史附件，端点断言每次主请求 ≥10 MiB。
  `desktop-ab-01` 未通过夹具验收且请求偏小，仅留诊断；`desktop-ab-02` 才使用大图片请求。普通隐藏 D3D 窗口的 PrintWindow 曾返回全黑，不能冒充视觉验收。
  `kernel-ab-01` 的 4320 次请求逐字节一致，但 2/36 组延迟超标；`desktop-ab-02` 的 2268 次主请求与 36 次标题成功，但 8/18 组延迟门槛未过，不能算验收通过。
  后续 `gateway-bench-observer.mjs` 用 3 个可转移的 32 MiB 缓冲循环接收，JSON / SHA 校验不再挡住固定 40ms 模拟响应；每组重置校验 worker，产品退出后才清控制进程的垃圾。
  `kernel-ab-02` 的 4320 次请求字节与统计一致，长历史各组峰值均降，但 6/36 组延迟门槛未过；`desktop-ab-03` 在第 8 个进程停于日志 / 接收序列的消息数校验，不能算完整结果。
  网关在线程结束时追加日志，会和接收顺序不同；夹具按 `at_ms` + `req_id` 排序后，`order-smoke-01` 的 Anthropic 关原文场景 126 次主请求统计和字节一致。
  `kernel-aa-01` 用同一个基线 exe 连跑两组，各 60 轮 / 180 请求：发送 p95 127 → 121ms，整轮 p95 相差 -52.378ms，仅证明本机存在波动，不能豁免 A/B 的 20ms 门槛。
  `desktop-ab-04` 完整三轮已结束：36 进程、2268 次主请求（另有 36 次标题）、1134 份 gzip 请求 / 响应校验，字节和统计全一致；18 对中仍有 8 对延迟超标，发送 p95 差最坏 +28ms、整轮 +74ms，不能宣称性能验收通过。
  保存原文开启时，普通桌面 PB 峰值三轮中位数：OpenAI 232.391 → 224.762 MiB（两中位差 7.629）、Anthropic 233.859 → 223.980（差 9.879）、Responses 232.430 → 224.500（差 7.930）。关原文时有一对 OpenAI 峰值反增 0.746 MiB，不能说每轮都省。
  内核 `kernel-ab-02` 长历史保存原文开启时，PB 峰值中位 75.168 → 63.133 / 83.652 → 68.621 / 73.734 → 61.906 MiB（三协议同上），不当桌面总占用；两批不能直接相加。
  普通候选构建 SHA256 `95bebf178c36ed498911119fe986b30529fe76d98726734bff2a15d40cc62fdb`，归档于 `D:/t3/gateway-memory/candidate/claudesktop.exe`。
  该构建的 workspace release 632 项通过、12 项忽略，fmt、all-targets release Clippy（-D warnings）和普通构建通过；4 次请求的普通隐藏窗口快查也通过图片 / 签名回传与正常退出。
  产品解析代码在这些批次之间未改。随后工作区出现独立 UI 改动，以上构建 / 回归只覆盖保存的网关候选快照；尾延迟回归尚未排除，当前仅为待性能验收候选。
  完整报告：`C:/Users/asus/.answer-me-with-html/pages/claudesktop-gateway-20261116-100334.html`。待办保留性能验收，不能把基准脚本的 `passed: false` 改成通过。
- **网关尾延迟分段诊断（2026-11-16）**：`RequestLog.total_ms` 从读取请求前算，`at_ms` 却在请求体读完后记录，不能直接相加推响应结束；内核诊断按原始 jsonl 追加顺序对齐 `gateway_writes`，完成时刻减写入耗时才是响应后的收尾起点。
  `gateway::request_stats::tests::compare_parse_latency` 是忽略式测试，读取 `CLAUDESKTOP_GATEWAY_PARSE_BENCH` 指定的 gzip 请求，报告写到 `CLAUDESKTOP_GATEWAY_PARSE_REPORT`。
  `parse-alternating-01` 在同一进程内逐次交替旧 / 新解析，各预热 20 对后量 100 对，三协议真实请求加一个 12 MiB base64 字符串样本共 400 对；解析 p95（旧 → 新）为 12.845 → 8.399 / 15.323 → 9.127 / 13.280 → 8.603 / 4.855 → 2.440ms。这不能代替桌面端到端验收。
  `latency-trace-kernel-01` 的 Anthropic 长历史关原文场景各 60 轮，360 次主请求字节 / 统计一致，发送 p95 却多 42ms，整轮多 7.918ms；端点读取请求体的最大耗时为旧 249 / 新 195ms，新增接收开始、响应发出时刻用于区分传输和模拟响应等待。
  `latency-receiver-events-01` 用同一基线改为事件读取，接收尾延迟仍在，不能认定异步迭代器是原因；工具默认仍用原来的 `iterator`，`--receiver=events` 仅供诊断。
  桌面 `--observer=idle` 在每轮完整结束后才校验 JSON / SHA，校验完终止 worker，再开始下一轮，最多保留 4 个接收缓冲（含预热标题）；产品计时不包含校验，全部请求仍逐条验证。
  `latency-idle-desktop-01` 三轮 Anthropic 开原文对照共 378 次主请求、6 次标题，189 次成对字节和 378 份保存原文请求 / 响应校验均一致，但第一对整轮 p95 仍多 49ms，其余两对 -46 / +13ms；该批仍未通过，不能把问题全归校验线程。
  该批响应发出到 UI 记录完成的分组 p95 为 2～4ms、全样本最大 5ms，异常主要出现在相邻请求的传输阶段。内核的 idle 校验握手只编进 Windows 测试，普通 exe 不含新入口。
  `latency-aa-desktop-01` 用完全相同的普通基线 exe 交替三轮，378 次主请求、6 次标题、189 次成对字节和 378 份原文请求 / 响应校验通过，但两对发送 p95 差 +65 / +90ms、整轮 +43 / +32ms，另一对 -23 / -2ms；说明当前测量自身波动已超过门槛，不能据此认定所有 A/B 超标都是噪声，也不能豁免验收。
  `latency-affinity-aa-01` 再把测试控制进程固定到逻辑 0～1、产品固定到 4～11（`cpu-topology.json` 确认均为性能核；仅这些测试 PID），同一基线三轮仍有两对发送 p95 差 +47 / +36ms；不是核心分配的修复证据。`--control-affinity` / `--product-affinity` 仅作为诊断选项，不改默认分配、不改优先级或电源策略。
  两批 A/A 与 idle A/B 的每个窗口都隐藏且不在前台，三批共 1134 次主请求、18 次标题；问题尚未缩小到可确认的产品侧根因，验收仍卡在本地大请求传输的可重复性。不要根据单项 p95 相加算整轮 p95，也不要把 A/A 的任何内存差称为优化收益。
  新诊断入口通过 builtin release 单测 191 项（6 项忽略）、该包 all-targets release Clippy（-D warnings）、fmt、JS 和 PowerShell 语法检查。`latency-tool-smoke-01` 用新测试构建实际验证三协议的 idle 握手与事件接收，180 次请求的统计和 gzip 原文一致；单版本快查没有 A/B 配对，不算性能验收通过。
  普通候选 exe 仍是已归档的 `95bebf178c36ed498911119fe986b30529fe76d98726734bff2a15d40cc62fdb`，本轮只加测试诊断与记录，没有新的产品逻辑修复，也没有更新 dist。
  系统级跟踪脚本是 `.claudesktop/bench/gateway-memory/trace-latency.ps1`，配置是 `gateway-latency.wprp`；PowerShell 语法和 WPR 配置校验通过。脚本跟踪一次本地隐藏基线场景，使用独立实例名，只停止自己的实例；本次管理员级系统跟踪已获用户明确授权。
  **WPR 内置 CPU.light + Network.light 的缓冲不轻**：本机配置共约 960 MiB；准备的自定义配置改为系统 64 MiB + TCP 16 MiB，只保留调度 / 采样 / TCP 事件。80 MiB 是配置缓冲，不是实测总开销，跟踪期间的数据不能用于性能门槛验收。
  本轮诊断报告：`C:/Users/asus/.answer-me-with-html/pages/claudesktop-gateway-20261116-114944.html`；原性能验收仍未通过，候选版状态不变。
  用户随后通过结构化选项明确授权本次管理员级系统跟踪，已运行准备的脚本，目标目录 `latency-etw-01`；后续状态以该目录和工具任务完成结果为准，授权不需重复询问。
  `latency-etw-01` 的 80 MiB 内存环形记录覆盖了主要请求时段：虽然 EventsLost 为 0，完整内核事件仅留最后约十几秒，不能用来判断产品线程行为。已改 `-filemode`，配置增加 WPR 的 `NetworkTrace`（不是 `NetworkTCPIP`）；`latency-etw-02` 572 MiB ETL 完整覆盖 63 次请求，7,490,708 条事件，丢失 0；两次均正常停止，`wpr -status` 无运行记录。
  ETL 解码用微软 NuGet `Microsoft.Diagnostics.Tracing.TraceEvent 4.0.0`，DLL 签名 Valid；依赖 `System.Runtime.CompilerServices.Unsafe 6.1.2`（程序集 6.0.3.0，独立 exe.config 做 bindingRedirect），都在 bench 的 `traceevent-run/`，没有加入产品依赖。
  D 盘目录会被 .NET Framework 判为网络来源，Unblock-File 不解决；仅独立分析 exe 的 config 允许 loadFromRemoteSources。原自写 OpenTrace 读取只留诊断，最终用微软 Reader 解码，`decoded-events.jsonl` 含产品 1948、控制端 36624、驱动 8832 三个 PID。
  `timing-analysis.json` 对齐 TCP 与调度：慢请求上传 49ms，其中网关线程阻塞约 43.265ms、运行 4.103ms、就绪等待 1.503ms；控制端阻塞 32.740ms、运行 15.840ms、就绪 0.273ms，收发同时出现约 17.3～17.6ms 空档。栈在恢复运行时对齐，确认网关 `ws2_32!send`（+349）→ `ZwWaitForSingleObject`（+20），控制端 `GetQueuedCompletionStatusEx`（+207）→ `ZwRemoveIoCompletionEx`（+20）；不是解析或 CPU 排队证据。
  `write-buffer-ab-01` 用同一个 Windows 测试构建临时对照默认 128 KiB 与 16 KiB 发送批，360 次请求逐字节 / 统计一致，但 16 KiB 的三轮整轮 p95 分别多 42.555 / 75.784 / 73.395ms，CPU 各多 1250 / 1546.875 / 1250ms；假设未成立，实验环境变量入口与 CLI 参数已移除，生产传输未改。原实验 exe 和结果保留复核。
  本机 Node v22.22.1 的 HTTP 请求与 socket 读取水位实测均为 16 KiB，`createServer({ highWaterMark: 1024 * 1024 })` 可改为 1 MiB；两套工具加 `--high-water-mark` 用来单独诊断接收端背压，默认仍沿用原值，不改变产品配置。单版本快查的总 `passed` 改为 null，避免空配对数组被 `.every` 当成性能通过，功能校验照常失败即退出。
  `endpoint-hwm-aa-01` 两边仍是同一个内核基线，接收水位 1 MiB，360 次请求字节 / 统计一致；三对发送 p95 差 -15 / -10 / -5ms、整轮 -1.822 / -18.127 / -24.543ms。前两对因长历史峰值未下降总门槛为 false（A/A 没有优化，不可解释成内存收益）；不能仅凭这批认定提高水位已消除抖动。
  `endpoint-hwm-desktop-aa-01` 同一个普通桌面基线、idle 校验、接收水位 1 MiB，378 次主请求与 6 次标题、189 次成对字节、378 份 gzip 请求 / 响应校验通过；三对发送 p95 差 -11 / 0 / -3ms、整轮 +20 / -10 / +1ms，原 20ms 门槛下三对均过。其峰值差为负是 A/A 波动，不是优化收益。
  `desktop-controlled-ab-01` 已完整结束，仍是归档普通 exe，三协议 × 原文 on/off × 三轮，36 进程、2268 次主请求 + 36 次标题；1134 次成对请求逐字节校验、2268 次统计和 1134 组 gzip 请求 / 响应校验均通过，每次主请求 ≥10 MiB、每个窗口隐藏且未到前台。原 20ms 门槛下 17/18 对通过，发送 p95 差最坏 +19ms，唯一未过是第一轮 Anthropic 开原文的整轮 p95 388 → 417ms（+29ms），总 `passed` 仍为 false。
  该批开原文时 PB 峰值三轮中位数：OpenAI 230.391 → 223.543 MiB（两中位差 6.848）、Anthropic 233.078 → 224.023（差 9.055）、Responses 232.906 → 225.352（差 7.555）；18 对峰值均下降，最少省 1.289 MiB。CPU 不能宣称全面下降，尤其 Responses 关原文的中位由 3078.125 → 3765.625ms。
  唯一失败组的逐轮时序保存在各自 `turn-analysis.json`，选择出 p95 样本的分解是 `remaining-failure.json`；它只解释这次 29ms 差由各阶段如何组成，不能相加各阶段 p95，也不能据此确定原因。该批未采 ETW，不可直接把先前基线的 Winsock 等待认作本次剩余超标的全部原因。
  目前没有新的产品逻辑修复；发送批实验已清除，`gateway.rs` SHA256 与此前验收候选仍完全一致。诊断工具的 JS / PowerShell 语法复查和普通归档二进制哈希核对通过，系统跟踪已全部停止。原完整内核 / 桌面性能失败记录继续保留；未因剩余 9ms 放宽门槛，也未无理由重跑同一批碰运气，性能验收仍待完成。
- **Anthropic 剩余延迟的独立分段诊断与接收缓冲修复（验收中）**：用户再次要求继续。副本在 `.claudesktop/bench/gateway-memory/profile-build-v3/`，UI / core 取归档 HEAD，覆盖已验收的请求共享源码；两边只在网关旧 / 新解析上不同，都加相同 `request_profile` 计时。计时覆盖 submit、prompt_prepare、history_snapshot、step_prepare、json_build、provider_send / response、gateway_receive / roundtrip、gzip_save、statistics_parse、log_lock / write。
  此模块只存在独立副本，不进入主工作区产品源码；二进制名 `claudesktop-gateway-profile`，不会替换普通 `claudesktop.exe`。CLI `--profile=1` 才为该诊断 exe 指定记录路径，工具要求每次主请求有完成的 gateway_write 记录。分析器是 `.claudesktop/bench/gateway-memory/analyze-request-profile.mjs`；这些带打点的耗时只能定位，不能替代普通 exe 的性能验收。
  准备脚本 `prepare-profile-build.mjs` 用 GNU tar 时必须转 `/d/...` 路径并带 `--force-local`；对 git archive 取出的文本先统一 CRLF 再按完整片段替换，替换数量一律断言，测试模块不改。桌面还要带上 `tools/markdown-sample.md`（`include_str!` 编译依赖，不能只归档 apps / crates）。早期 v1 / v2 是未完成副本，最终仅用 v3。
  两份预先建好的源码副本共享 target 时，曾出现 Cargo 对第二份只报 Fresh、产出的候选与基线 SHA256 完全相同；已在构建候选前刷新该副本主入口 / lib / gateway / profile 的修改时间，要求实际重编。最终仍必须核对 exe 哈希与运行记录中的 variant，不能把同一 exe 误当 A/B。
  `profile-desktop-01` 与 `profile-io-smoke-01` 没有通过夹具验收：该诊断 exe 对 `C:/WINDOWS/TEMP/...` 的原文和网关日志创建返回 Windows 错误 5（PermissionDenied），会话也未追加；请求虽已跑完，不能用这些耗时作结论。没有改系统 ACL。
  诊断专用 `--data-in-output=1` 把应用数据放在本次 bench 输出的 runtime-data 下，工作目录仍是同一个仓库外临时 cwd，避免注入真实项目说明；只允许与 `--profile=1` 一起使用，不改普通验收默认路径。
  `profile-data-smoke-01` 成功：63 次主请求、1 次标题，统计 / gzip 原文 / 完整分段记录通过；在该快查中提示词准备 p95 1.467ms、历史快照很小，JSON 构建三次合计 p95 51.777ms，本地网关读取合计 p95 72.011ms。它们是独立分位值，不能相加解释一轮总耗时；带打点且数据盘位置不同，只能用于定位。
  三轮分段对照 `profile-desktop-02` 已完成，使用 `.claudesktop/bench/gateway-memory/profile-io-baseline.exe` / `profile-io-candidate.exe`，378 次主请求、6 次标题、189 次成对字节与 378 组原文校验通过；带打点的三对整轮 p95 差 -17 / +5 / -62ms。候选统计解析三次合计 p95 10.491 / 15.522 / 12.050ms，基线 18.407 / 24.076 / 22.322ms；gzip 相近、传输波动较大。诊断通过不能覆盖普通 exe 的 29ms 失败。
  `profile-local-buffer-ab-01` 同一候选解析，只把 Anthropic 发往本机网关的 ureq 输出缓冲由 128 KiB 改成 1 MiB：378 次请求 / 6 次标题内容和统计一致，但三对 PB 峰值多 1.930 / 1.844 / 1.422 MiB，整轮 p95 差 +49 / +47 / -32ms，不合入；副本里的该行已撤销。
  独立 WinSock 读取确认本机 TCP 默认 SO_SNDBUF / SO_RCVBUF 均 65536 字节（`socket-defaults.rs`）。`profile-receive-buffer-ab-01` 只把已接受连接的 SO_RCVBUF 设成 1 MiB，两边均为按需解析：378 次主请求、6 次标题、189 次成对字节、378 组 gzip 校验通过，三对整轮 p95 为 384 → 353 / 420 → 360 / 416 → 389ms，均过原门槛。
  第一跳网关读取三次合计 p95 为 80.404 → 23.834 / 80.976 → 31.565 / 83.403 → 35.346ms；发送 p95 差 -20 / -12 / 0ms，CPU 各少 218.75 / 265.625 / 531.25ms。PB 差分别省 0.855 / 0.910 / -0.145 MiB，只是单因素诊断，不能充作普通桌面验收或称零额外内存。
  产品现在由 `gateway/socket.rs` 为 Windows 本地已接受连接设同样的接收缓冲，设置失败保留默认；未改变 provider 输出缓冲、外部服务器连接或依赖。系统 TCP 缓冲上限每活动连接比本机默认多约 960 KiB，不完全包含在进程 PB / pool 计数中。
  新修复已通过 builtin 包 release 292 项测试（11 项忽略）、all-targets release Clippy（-D warnings）、fmt 及 JS / PowerShell 语法检查；其中真实 loopback 的 getsockopt 测试确认接受连接实际至少 1 MiB。普通无打点候选从独立快照 `release-receive-fix/` 构建成功，归档 UI / core 避免混入并行界面工作；构建当时的 builtin 全部源码与工作区逐文件一致。后续并行工作继续改动了内核和 ACP，以上验收只覆盖冻结快照，不代表后续全部工作区改动。
  普通候选 SHA256 `cb521af354ea01c5dbdddae0b1393b54632e59e337e99416736e5ace81e99feb`，确认不含诊断环境变量标记。`receive-fixed-desktop-targeted-01` 的候选从项目 bench 下的自定义文件名启动，已完成预热三次请求却无日志 / 会话追加，夹具超时，不能作为性能数据。
  将同一字节产物复制到常规 `D:/t3/gateway-memory/receive-fixed/claudesktop.exe` 后，`receive-fixed-normal-name-smoke-01` 在原 C 盘临时数据目录成功：63 次主请求、1 次标题、统计 / gzip 原文完整、0 条诊断记录，始终隐藏。未修改 ACL 或搬数据盘；只能确认 exe 位置或文件名影响了行为，不能声称已确定具体安全机制。新三轮 A/B 继续使用常规产物位置，旧普通失败保留。
  `receive-fixed-desktop-targeted-02` 的普通无打点 Anthropic 开原文三轮全部通过：378 次主请求、6 次标题、189 次成对字节、378 组原文请求 / 响应校验一致。三对发送 p95 差 -17 / -4 / -44ms，整轮 p95 差 -7 / -82 / -62ms，PB 峰值分别省 7.355 / 9.242 / 7.680 MiB；沿用原 C 盘临时数据目录和 20ms 门槛。`receive-fixed-desktop-full-01` 全三协议 × 原文 on/off × 三轮结束：2268 次主请求、36 次标题、1134 次成对字节与 1134 组 gzip 校验均通过，但仅 16/18 对达标，Responses 第 2 轮和 OpenAI 第 3 轮开原文整轮 p95 差 +43 / +42ms。Anthropic 六对均过，全部发送 p95 差 ≤20ms；原文关闭有两对 PB 峰值增加 2.711 / 5.176 MiB，不能说每对都省。
  开原文 PB 峰值三轮中位：OpenAI 232.191 → 224.289、Anthropic 233.199 → 223.977、Responses 233.453 → 224.047 MiB；CPU 并非全降，OpenAI 开原文中位多 78.125ms。新增进程非分页池计数中位约 422 KiB，不能据此推断系统 TCP 的全部内存成本。
  `remaining-failures.json` 按各组真实 p95 对应回合拆分：Responses 候选在首个网关之前少 22ms、三次上游上传合计多 62ms；OpenAI 对应为少 35ms、多 91ms。两组额外时延主要落在网关 → 模拟端点的上传，不能相加各阶段独立 p95。
  独立原生测试探针证实 Node 已接受的 socket 内核 SO_RCVBUF 仍为 65536，`highWaterMark=1 MiB` 并没有改它。测试专用 `tcp-buffer-helper.cc` / `build-tcp-buffer-helper.cmd` 放在本节 bench 目录，无产品依赖；用 Node-API + libuv 按本进程两个回环端口找唯一连接再设置 / 读取缓冲。不要把 Node `_externalStream` 当 libuv handle，它实际不能传给 uv_fileno。
  两个基准工具新增显式 `--receive-buffer=1048576 --tcp-buffer-helper=.claudesktop/bench/gateway-memory/tcp-buffer-helper.node`，默认不改；每次请求记录 `socket_receive_buffer.before/after`，summary 标记端点配置。真实回环快查确认 65536 → 1048576。`endpoint-rcvbuf-desktop-aa-01` 同一普通基线的双协议 × 三轮 A/A 完成：756 次主请求、12 次标题、378 次成对字节与 756 组 gzip 校验一致，但只有 5/6 对达标；Responses 第 2 轮发送 / 整轮 p95 仍差 +38 / +48ms。这个实验没有证明测量已稳定，工具默认仍不设置端点内核缓冲，也不能据它豁免旧 A/B 的失败。
  交付快照初次包测试因缺 `tools/mock-mcp-server.mjs` 导致 2 项 MCP 集成失败；补齐同一夹具后只重跑这 2 项和未执行的 MCP / truncation / doc，全部通过，快照累计 292 项成功。原失败和补跑日志分别为 `receive-fix-snapshot-tests.log` / `receive-fix-snapshot-retry.log`。
  内核对照另建 `release-kernel-baseline/`，从交付快照复制，只换回 `gateway-baseline.rs`（旧 Value 统计、系统默认接收缓冲）；两边完全相同的 `request_memory.rs` 支持 idle 握手。基线测试 exe SHA256 `e9d3048ce9889c29de591522760b1596cea71b09f9ee539a97d41feb147c4172`，候选快照测试 exe 为 `172ba8f9149edd1b9450214fedb08bac49758728dfc0c85740e13956dc028dba`，均归档在本节 bench 目录。
  `receive-fixed-kernel-full-01` 三协议 × 短 / 长历史 × 原文 on/off × 三轮已结束：4320 次主请求、2160 次成对字节和 2160 组 gzip 校验全部一致，35/36 对达标，唯一失败为 OpenAI 第 1 轮长历史开原文整轮 p95 多 26.5492ms（发送多 6ms）。长历史每对 PB 峰值均降，最少省 11.457 MiB；开原文 PB 峰值中位为 OpenAI 75.406 → 63.270、Anthropic 83.676 → 68.766、Responses 73.746 → 62.027 MiB，只代表内核测试进程。
  本批仍是原端点内核缓冲、读取水位 1 MiB、idle 校验；不豁免超标。`remaining-failure.json` 按真实 p95 回合对齐：候选首个网关前少 8ms，上游三次上传多 76ms，候选服务器等待反而少 12ms；不能把失败直接归于统计解析。
  为分离变量，新建 `release-parse-only-baseline/`：两边都固定产品的 1 MiB 网关接收缓冲，仅恢复基线的旧 Value 统计。普通基线为 `D:/t3/gateway-memory/parse-only-baseline/claudesktop.exe`（SHA256 `911f9c941849fa4aaeddff1d834d696e1bc71c3fd1fb72b01b16622d76c2a2f4`），配套测试 exe 为 `parse-only-baseline-kernel.exe`（SHA256 `5b1fdf0b296e10775fa6d903a4c92f3b90d9c902c01492ef2e8fc73cc88662be`）；两边测试入口完全相同，基线真实 socket 单测也通过。
  `endpoint-timer-probe.json` 同进程各量 80 次 `setTimeout(40)`：默认 p95 47.790ms、最大 54.930ms；只给 Node 控制进程 `timeBeginPeriod(1)` 后 p95 40.985ms、最大 42.961ms。原生测试助手的环境清理钩子调用 timeEndPeriod，未修改产品进程或系统设置；新 CLI `--precise-timers=1` 显式启用，summary 记录 `controller_timer_ms`。
  `fixed-clock-desktop-aa-01` 同一普通候选、两跳接收缓冲均 1 MiB、控制端精确定时，双协议 × 三轮 A/A 完成：756 次主请求、12 次标题、378 次成对字节与 756 组 gzip 校验一致，仍只有 5/6 对达标。OpenAI 第 2 轮整轮 p95 273 → 302ms（+29ms，发送反少 5ms）；`failure-analysis.json` 对齐真实 p95 回合，上传合计多 34ms、其余合计少 5ms，不能再把剩余超标归于未固定的第一跳或定时精度。
  进一步用独立 std::net HTTP 客户端隔离 WinSock SO_SNDBUF（`socket-send-bench.rs` + `socket-send-probe.mjs`，构建用同目录 cmd）：同一进程交替默认 64 KiB / 1 MiB，128 KiB 输出批，固定 1 MiB 接收缓冲和 1ms 控制时钟，5 对预热后量 50 对。110 次每次 12 MiB 传输全部 SHA256 一致，但发送 p95 28.246 → 33.246ms、完整往返 p95 76.551 → 86.737ms、端点读取 p95 28.989 → 39.680ms；最大接收空档两边都约 22ms。该假设未成立，没有修改产品发送缓冲或引入新连接层 / 依赖。
  当前仍无法在本机证明 20ms 门槛下可重复通过：旧组合桌面 16/18、内核 35/36，最新同版本 A/A 5/6。新的只隔离解析的对照构建已完成但没有在 A/A 未稳定时重跑整套碰运气。下一步需要在独立、空闲 Windows 环境先验 A/A，再运行同样的完整 A/B；本机功能回归、内存收益和失败数据已齐，性能状态保持未通过，未提交或发布。
- **独立网关验收包（2026-11-16，待远端执行）**：本机未检测到可调用的 Hyper-V / VMware / VirtualBox / Sandbox 管理器，同仓库 GitHub 自托管 runner 为 0；现有 CI 为 GitHub Windows 托管运行器。未安装虚拟机或改系统设置。
  `tools/gateway-validation.mjs pack` 把已核对的三组桌面 / 内核二进制、Node v22.22.1、工具、原生探针和许可证直接流式压入 ZIP，不复制整套源码或重编；每个条目解压流重新核对 SHA256。PowerShell 5.1 的 `@(... | ConvertFrom-Json)` 曾把顶层数组包成一个元素，不能对它再枚举属性；修为直接赋解析结果。
  冻结包 `.claudesktop/bench/gateway-validation-kit-20261116-01.zip` 为 98135781 字节、22 个 ZIP 条目（manifest 包含 20 个受校验文件），SHA256 `54f7e9e4fe51345757733592090a991b9e2a8a6a0be459ae8268f3478cd68622`。manifest SHA256 `d0eaf0ddca1279e4c7ab28d08af33ac25e50f239dc0d7aabbb6367a3b60b52b2`，不含原用户配置 / key / 真实会话；Node 官方许可证从 nodejs/node 的 v22.22.1 精确版本取得。
  包内 `run.cmd verify` 逐文件核对，`smoke --scope=all` 只做功能快查；`run --scope=all --set=combined --condition=reference` 用 Windows UUID + 主机名的哈希防止原机误算独立环境。先跑三轮三协议 A/A，任何绝对发送 / 整轮 p95 差 >20ms 就不启动 A/B；只有完整原组合、原端点条件、两范围全过才 `full_combined_passed=true`。parser / calibrated 必须显式选择且单独标记。
  两个原基准新增 `--comparison=aa`，先要求二进制 SHA256 相同，再看延迟绝对差，不套内存收益条件；A/B 保留单向额外等待 20ms、峰值比 ≤1.1、内核长历史 PB 峰值必降。旧 54 对 A/B 判定逐项回放完全一致；最新旧 A/A 用严格绝对差会拒绝 4/6 对（原 5/6 是单向门槛），不得改写原始结果。
  包损坏注入可在启动前拒绝，恢复后完整性通过；原机 `run` 拒绝且 `ab_started=false`、0 子任务、性能 false。实际从 ZIP 解包到系统临时目录后，三组桌面 / 内核各三协议共 18 进程，1107 主请求 + 9 标题，1107 组 gzip 请求 / 响应和统计均过；桌面隐藏且未到前台，`performance_passed=null`。新 A/A CLI 的短历史 120 请求真实快查也过，但因矩阵不完整被总验收器拒绝，不能充完整校准。
  receipts 在 `.claudesktop/bench/gateway-validation-input/{package-validation,guard-tests}.json`，详细 smoke 结果在这次解包目录（`extracted-01.json` 记录位置）。D 盘空间仍紧：失败发送缓冲原型已无损压缩为 `profile-local-buffer.exe.gz`，原 SHA256 验过再删原文件；没有清理别人的构建。
  手动流程 `.github/workflows/gateway-validation.yml` 从同仓库 Release 资产 ID 下载精确 SHA256 的包，只读权限，不 checkout / 不重编，失败也上传结果；现有 `ci.yml` 仅在手动传 `gateway_asset_id` 时调用它，正常 push / PR 保持原检查。YAML、PowerShell 语法、路由结构和 actionlint v1.7.12 均通过（下载包按同一次 Release 的 checksums 核对）。具体待授权动作在 `.claudesktop/bench/gateway-validation-input/remote-actions.json`：只提交两份工作流到临时分支、诊断 Release 草稿上传 93.59 MiB 包、手动运行原组合 / 原条件 all；当前本地 HEAD 与远端 master 同为 `7951eada`。用户随后通过结构化选项明确授权完整远端步骤。已用独立 Git index 创建并推送临时分支 `codex/gateway-validation-20261116`，提交 `46cedfd523e749d77a589e8844af92be9bf1252f` 只含两份工作流；当前工作区仍在 master、其他改动未入提交。固定包已上传到 `diagnostic-gateway-validation-20261116` 诊断 Release 草稿（release ID 447067582，草稿 URL 的 tag 显示为 untagged-635073dcae321ba33a92）；asset ID 754932863，GitHub 返回的 digest 与本地 SHA256 完全一致、大小 98135781。
  第一轮远端作业 `43874795094` 在下载时被 403 `Resource not accessible by integration` 拦住，0 性能测试；草稿资产的 GITHUB_TOKEN 需要 contents:write 才能读取。仅给诊断 job / 可复用流程补此权限，常规检查仍无新增写动作；不 checkout 仓库，token 只传下载步骤。补提交 `a2f84f9c459d297c35cf92b902890aaefe4e2730` 已推到同一临时分支，并开 `include-hidden-files` 保留 bench 目录的结果。
  第二轮作业 `43875031087` 的下载 / 文件校验成功，已在独立 GitHub Windows 运行器执行：内核三协议 × 三轮 A/A 的 1080 次主请求、540 次成对字节和 1080 组 gzip 校验全过，但 0/9 对延迟达标，最大绝对整轮 p95 差 150.7767ms，发送绝对差最大 41ms；总状态 calibration_failed，桌面和 A/B 均未启动。artifact 14230131799（29147991 字节）已成功上传，原始结果已下载到 `gateway-validation-input/remote-43875031087/`；本地总验收器重新核对矩阵、计数、二进制哈希与门槛，结果保存在 verification-receipt.json。运行器为 Windows Server 2025、4 逻辑 CPU 的 Hyper-V VM；不把共享托管 VM 的独立性当作测量稳定性。
  `timing-analysis.json` 对齐最大差异的实际 p95 回合：两边首个网关前相差 1ms，三次上传从合计 194 → 350ms（+156ms），服务器等待合计反少 10ms；其余约 +4ms，组成整轮 +150.7767ms。同一 exe 的上传波动仍大，不能当作候选回退或放行证据。
  第三轮 `43876139647` 用同一冻结包和同一临时工作流显式选择 calibrated（端点接收缓冲 1 MiB、控制端 1ms 时钟）：独立内核 A/A 9/9 对通过（1080 次主请求与 gzip），桌面 A/A 7/9 对通过（1134 次主请求 + 18 标题、567 次成对字节、1134 组 gzip）。桌面失败为 Anthropic 第 2 轮整轮差 -42ms、OpenAI 第 3 轮 -24ms，严格绝对差门槛拒绝；全流程 calibration_failed，A/B 未启动，原条件失败继续保留。
  该批 artifact 14230662760（30022522 字节）已生成。直接 `gh run download` 解包途中因 D 盘满而失败；仅清理本次不完整解包目录后，改为流式下载原始 `gateway-validation-input/remote-43876139647.zip`，按上传时 SHA256 `f82a671c1f71f21e12fd20e7a92a5c9f2bf6eb599b40e615273099e48446495d` 验整包，再只提取摘要和失败组的 gateway-logs 到同名目录。完整明细仍保存在原始 ZIP，不必展开数千 gzip 文件。原始 ZIP 已完整下载并验 SHA256，8 个关键文件提取后由本地总验收器复核通过：内核仍 9/9（最大绝对发送差 6ms、整轮差 16.2488ms）、桌面仍 7/9；receipt 和两组真实 p95 回合拆分分别是该目录的 verification-receipt.json / timing-analysis.json。桌面 Anthropic 的 42ms 差由首个网关前 10ms、上传合计 21ms、响应等待 5ms、请求间 6ms 组成；OpenAI 的 24ms 分散为 4 / 10 / 5 / 5ms，未发现足以支持再改产品传输参数的单一原因。第四轮 `43878228861` 仍用同一包，选择 kernel / combined / calibrated，已成功结束：内核 A/A 9/9、完整 A/B 36/36 全部通过，A/B 4320 次主请求 / 2160 组保存原文全部校验一致。作业摘要 performance_passed=true、full_combined_passed=false；单独内核与改变端点条件不替代桌面 / 原条件总验收。artifact 14231522885（65944117 字节、SHA256 `af5923e373a0b59eaff3e5e2f18a0a62c4dd7d29b6bda670ac4d7e93d16cbc06`）已流式下载并完整验哈希，归档 `gateway-validation-input/remote-43878228861.zip`；只提取四份分析 JSON 后，本地总验收器重新核对矩阵、二进制哈希、请求数与全部门槛，结果一致。为腾出本任务落盘空间，旧 `profile-candidate.exe` 已校验后无损压缩为 .gz，没有改冻结候选字节。
  最新独立内核的 A/A 最大绝对发送差 3ms、整轮差 19.9961ms（贴近 20ms 门槛，不据此宣称有大余量）；A/B 最差额外发送 p95 +3ms、额外整轮 p95 +16.3469ms、最高峰值比 0.990060。全部长历史配对峰值均降，最少省 7.082 MiB；开启原文的 PB 峰值三轮中位为 OpenAI 75.336 → 63.125（差 12.211）、Anthropic 82.805 → 61.211（差 21.594）、Responses 73.449 → 61.617（差 11.832）MiB，内核进程数据不能当桌面总占用，也不能与桌面数据相加。
  开原文长历史的 CPU 中位分别少 20.0% / 21.9% / 13.4%；短历史 Responses 开原文反多 46.875ms / 60 请求，不宣称所有场景 CPU 都降。候选 20 轮后的闲置 PB 增长最差 2.148 MiB，未单独设置新门槛。细项与复核 receipt 为 `gateway-validation-input/remote-43878228861/verification-receipt.json`。
  内核和固定条件的验收已完成；桌面 A/A、原条件的整体性能仍未通过，当前没有运行中的验证作业，不再按同一条件重跑碰运气。保留冻结候选、诊断 Release 草稿、临时工作流分支和所有失败记录，未合并到 master 或发布产品。
- **请求 A/B 的校验别堵住 HTTP 主线程**（2026-11-16）：大 JSON 的解析、排序和哈希放在独立 worker，
  否则回环接收计时会混进校验线程的 GC / 调度成本。每组 3 次发送的 p95 实际就是最大值，正式样本改为 20 次发送 / 60 次真实请求，
  另记请求构建完成时间以区分构建与传输；20ms 发送等待门槛不变。夹具 cwd 和数据目录放系统临时目录，
  别放仓库的 `.claudesktop/bench` 下，那里会读到真实项目说明和项目记忆；仅原始结果留在 bench，子进程代理环境单独清空。
  `request-memory/ab-01` 有一次回环连接超时，`ab-02` 的内存 / 内容校验通过但尾延迟门槛未过；`ab-03` 在旧实现也出现建连超时。
  服务端允许 keep-alive 后，`ab-04` 实测仍是每 60 次请求 60 次 TCP 连接，不能假定已复用；SSE 在结束标记返回，没有继续读到 EOF。
  `ab-04` 一对 Anthropic 长历史的发送 p95 多 24ms（构建 p95 少 47ms），整组未过；接收端改为复用大缓冲后复验 `ab-05`。
  前四批保留诊断，不能合并成已通过的数据。
- **请求历史共享 / 借用序列化验收通过**（2026-11-16）：`request-memory/ab-05`，三种协议 × 短 / 长历史 × 交替三轮，
  每组 20 次发送 / 60 次请求，共 2160 次真实回环请求、1080 次成对 JSON 内容校验，18 对场景全部达标。
  14.71 MiB 合成历史下，PB 峰值的三轮中位数：OpenAI 70.02 → 46.28 MiB（省 23.74）、Anthropic 87.75 → 44.73（省 43.02）、
  Responses 81.53 → 43.69（省 37.84）；长历史累计 CPU 中位分别下降约 39% / 50% / 43%，20 轮后的闲置 PB 增长最差 0.629 MiB。
  最差配对发送 p95 差为 +2ms（门槛 20ms）；长历史三种协议的最差差值为 -26 / -5 / -9ms，构建 p95 也均下降。
  短历史进程 CPU 含采样线程且按 15.625ms 跳变：Anthropic / Responses 中位多 46.875 / 31.25ms（每组 60 请求），不宣称短场景 CPU 都下降。
  基线为 `12033a9` 的请求实现加相同测试计时入口；计时仅编进 Windows 测试二进制，普通 exe 没有新增监控开销。数据仅代表内核测试进程，不能当桌面总占用。
  workspace release 627 项通过、12 项忽略；最终内核单测 187 项通过、5 项忽略；fmt、workspace all-targets release Clippy（-D warnings）通过。
  最终普通 release exe 的隐藏窗口验收 `request-memory/desktop-normal-03` 通过：4 次本地请求、工具图片与思考签名回传、正常退出，始终隐藏且未到前台。
  普通 exe 在 `D:/t3/release/claudesktop.exe`，SHA256 `a6e827d1178ef14e894375c348ff6e045d5ad61b6ba9adfde3a00571087d4733`；未改版本号。
- **自研历史休眠别只看 `TurnEnded`**（2026-11-14）：标题生成 / 记忆提炼在这之后仍读历史，靠 `history_activity`
  阻止搬空；事件一到就立刻 `hibernate_session` 可能什么都不做（不是状态机坏了）。竞态测试先完成一次休眠 +
  唤醒把这段活动放完，再等 `transitioning_sessions == 1`，才是真的 `Spilling`。Windows 原子重命名前先 `drop(File)`。
- **自研历史快照流式写盘**：按条借用历史，通过 64 KiB 缓冲写 v1 JSON。失败时只删除本次成功创建的临时文件；
  `create_new` 失败要保留原路径。`encode_write_ms` 合计编码和缓冲写出，`commit_ms` 含同步及改名。
  `.claudesktop/bench/snapshot-stream-01/normal-02/` 用普通 release 的隐藏窗口走定时双层休眠、无损继续和重启续接。夹具的不透明 PNG 经 `read_file` 重编码成 JPEG，按实际媒体类型验图，再比对唤醒前后的请求内容。`normal-01` 保留初次误判记录。
  v1 文件字节兼容、写入期间关闭 / 发送、读写失败恢复及 675 项 release 测试通过（13 项忽略），fmt、Clippy 和普通构建通过。
  `snapshot-stream-01/verified-write.json` 复核 50 / 200 会话各三对，双方均开内核休眠，界面回收关闭，732 份成对快照消息字节及 2250 对请求指纹相同。取首批落盘结束的 Windows 高水位减落盘前 PB，三轮中位 62.45 → ≤10.42、72.80 → ≤16.22 MiB。候选未刷新写盘前高水位，只能报上界。
  200 会话单文件写入 p95 中位 118.69 → 221.23ms，首批完成 433 → 377ms，其中一对慢 185ms。六对切回等 200ms 再发送，唤醒 p95 最高 4.71ms，发送额外等待 p95 最大 +8.42ms。单独看全流程峰值，50 会话有一对多 5.03 MiB。
- **快照流式读取试验**：`snapshot-stream-01/read-isolated-01` 在同一诊断 exe 中比较 `from_slice` 和 64 KiB `BufReader` + `from_reader`，内核和界面各三个样本，每个七对。24.85 MiB 多条快照的内核峰值增量中位 50.71 → 26.86 MiB，读取 p95 22.75 → 174.45ms。界面为 39.93 → 16.39 MiB、28.08 → 83.73ms。
  含 24 MiB 单字段时，`from_reader` 的字符串暂存缓冲使两层峰值都上升。84 次读取内容一致，10 种损坏或归属不符的输入两边均拒绝。50 会话各单对实际唤醒 p95 为内核 3.98 → 29.04ms、界面 6.18 → 6.54ms。产品保留整包读取。
  首次界面对照的采样器读 `phase.txt` 遇共享冲突退出。诊断夹具改用临时文件加改名，采样遇短暂 I/O 冲突时沿用上个阶段，`display-read-desktop-02` 通过。两层数据在 `verified-read.json`，读盘试验只编入诊断副本。
- **自研历史休眠的内核合成测试（2026-11-14，release，50 会话 × 约 2.25 MiB × 3 轮）**：仅测试进程的 PB
  中位数 117.3 → 2.0 MiB、WS 120.2 → 7.3 MiB，不能当桌面应用总占用。唤醒 p95 5.16ms；
  0.002ms 只是驻留后再次 wake，不是真实发送延迟。118.5 MiB 峰值每 5 会话才采一次，不能据此认定峰值门槛通过。
  复跑 `cargo test -p claudesktop-builtin hibernation_ab_memory --release -- --ignored --nocapture`；正式验收用下面的完整桌面场景。
- **完整桌面休眠 A/B（2026-11-15）**：`tools/hibernate-bench.mjs --mode=ab`，release + `headless-screenshot`，
  50 个真实内核完成会话 × 每个约 1.92 MiB 快照，含有效 PNG、完整工具结果和思考签名；保留界面正文，交替 3 轮。
  主进程 PB 中位数 366.53 → 236.50 MiB（省 130.04），WS 251.09 → 143.19 MiB（省 107.89）；A/B 无外部子进程，进程树相同。
  每轮分别达标：最差峰值比 1.00436（用 Windows 的 PeakPagefileUsage，非采样峰值），恢复 p95 ≤2.617ms，
  激活预恢复 200ms 后实际发送至本地服务收到请求的 p95 差值 ≤1.410ms，内核发送前处理 p95 差值 ≤0.047ms。
  外部采样目标间隔 100ms、实测最长间隔 263ms；稳态只读约 4KiB 控制数据，没有读取约 2MiB 的历史快照。
  PowerShell 采样用 `OpenProcess` 持句柄、`DateTimeOffset.ToUnixTimeMilliseconds()` 记时间，避免动态 Handle 空值和 UTC / 本地时间相差 8 小时。
  窗口隐藏、每 250ms 手动离屏重画，CPU 含控制与绘制开销，不代表正常应用空闲 CPU。结果在 `.claudesktop/bench/desktop-ab-01/`。
- **30 分钟混合验收（2026-11-15）**：`tools/hibernate-bench.mjs --mode=soak`，实际 1800.414 秒、60 轮、1280 次请求、
  700 次历史内容校验。读文件 / 单次授权写文件 / 提问 / 子任务 / 后台命令 / 停止流式 / 压缩 / 回退 / 新建关闭各 60 次，
  后台任务运行时确认不休眠，所有会话 ID 和权限模式保持不变，无失败、无重复 Started，正常退出无遗留快照。
  长测主进程 PB 峰值 439.19 MiB、恢复 p95 3.751ms；后台命令的进程树另计，不与无子进程的 A/B 峰值混比。
  原始结果在 `.claudesktop/bench/desktop-soak-01/`。通过后默认开启（仍保留当前 + 最近 2 个会话、闲置 10 分钟），
  可用 `CLAUDESKTOP_HIBERNATE=0` 关闭；`--mode=smoke --sessions=4 --activation=default` 验证不设开关时的真实路径。
  默认开启版本已重新通过 workspace 604 项测试、普通构建和 release 截图构建；默认路径混合快查也通过（31 次请求、17 次内容校验）。
- **测试用 `BuiltinConfig::new` 要隔离默认路径**：它会带上用户的 MCP / 说明 / 记忆 / 规则文件。测试显式设对应字段为 `None`，否则会连真实 MCP，Windows 上还可能因子进程占着临时工作目录导致清理报 os error 32。
- **每一步的用量当场报**：`run_steps` 里每次 `stream_chat` 拿到用量就 `Inner::report_usage`，
  `context_tokens` = 这一步的输入 + 输出（`Steps::Done` 不再带用量）。端点只报输出时按发出的
  消息估算输入，只更新圆环，自动压缩继续沿用已有测量或本地估算。Anthropic 流尾可能分项补报
  输入与缓存，内核和网关共用解析，累计计数逐项保留。原来攒到轮末才报一次，
  表现是用量环跑着的时候不动、轮末跳一下。压缩和子会话报 `context = 0`，
  界面把 0 当「这次不更新上下文」（只并进本轮累计）。
- **自动模式改不了本程序自己的配置**（`%APPDATA%\claudesktop\mcp.json`、`settings.json`、插件里的 `plugin.json`）：
  被判成「agent 自己的配置」，写操作会被拦。要改就让用户自己贴，别反复重试。
- **REA 这类大目录 MCP 服务**（207 个工具）：默认 `tools/list` 一帧 3.1 MB（含 outputSchema），
  真正进请求的 inputSchema 约 66.7 万字节（≈17 万 token）+ 描述 9 万字节；
  注册时给 env 加 `REA_MCP_INPUT_SCHEMA_PROFILE=compact`、`REA_MCP_OUTPUT_SCHEMA_PROFILE=off`
  能降到 schema 8.6 万字节（≈2.1 万 token），帧降到 219 KB。会话不用时在「MCP」页关掉它。
- **REA + Ghidra 在 Windows 上**：Ghidra 只认 `12.1.x`（`GhidraReleasePolicy.js` 里写死
  `SUPPORTED_GHIDRA_VERSION=12.1.4`，装最新的 12.2 会被判 unsupported），要 JDK 21+（JDK 17 不够）。
  本机装在 `E:\DevTools\rea-engine\`（Ghidra 12.1.4 + Corretto 21），环境变量见
  `~/.rea-ghidra-env.ps1`。**REA 给 Ghidra 的默认堆只有 2G，分析 whoami.exe 这种小文件都会
  `OutOfMemoryError`**，必须设 `GHIDRA_HEADLESS_MAXMEM=4G`（`GhidraJavaLaunch.js` 读这个变量，
  兜底顺序 `GHIDRA_HEADLESS_MAXMEM` → `GHIDRA_MAXMEM` → `2G`）。
- 本机直连 GitHub release 只有 ~70 KB/s，下载走系统代理 `http://127.0.0.1:7890`（Clash）能到 3 MB/s；
  `curl.exe --proxy` 一把就完，`Invoke-WebRequest` 默认不吃系统代理。
- **REA + JADX（APK）**：JAR 是 `jadx-headless-mcp 0.7.1`（作者 1013503897，不是 skylot/jadx 本体），
  REA 源码里写死了地址和 sha256（`dist/android/JadxRelease.js`），本机在
  `E:\DevTools\rea-engine\jadx-mcp\`。它要一个带 `jdk.compiler` 的**完整 JDK**（`java --list-modules`
  里得有），Ghidra 那份 JDK 21 直接能复用。REA 不代下，也不给装 ADB/Apktool（那两个另外配）。
- **本机自测 APK 要自己组装**：`aapt2 link` 出来的 base.apk 没有 `classes.dex`，
  `zip/tar` 追加进 zip 的条目会让 `zipalign` 说 “Unable to open as zip archive”，
  要用 .NET 的 `System.IO.Compression.ZipFile` 以 `Update` 模式写进去，再 `zipalign` + `apksigner`。
  引用了 `R.string.*` 时要先 `aapt2 compile --dir res -o compiled.zip` 再 `aapt2 link -R compiled.zip --java gen`，
  否则 javac 找不到 R 类。
- **REA + Apktool**：REA 要的是 apktool **可执行启动器**（`REA_APKTOOL_COMMAND`，必须绝对路径），
  不是 JAR。自己写个 `.bat` 包一层 `java -jar` 就行——但**这个 .bat 里不能有中文**：
  cmd 按系统码页（GBK）读批处理，UTF-8 的中文注释会被拆成乱码命令执行（报 `'D' is not recognized`）。
  另外不要带 BOM。Windows 上 `.bat` 会被套一层 `cmd.exe` 跑，路径里不能有 `" % ^ ! & | < >`。
- **REA + ADB**：`REA_ADB_PATH` 同样要绝对路径；不给就在 PATH 里找。本机用 SDK 自带那份
  `E:\Android\Sdk\platform-tools\adb.exe`（37.0.1），只探测客户端版本，不碰设备。
- **输入框模型选择器的弹层内容要做成独立 entity**（2026-11）：`gpui-kit` 的 `Popover::content`
  是 `Fn`，每次父视图渲染都会重跑，但 `PopoverState` 自己 `notify` **不会**重建面板那棵树——
  悬停换说明卡时想只重绘弹层，必须把内容做成 `window.use_keyed_state` 里 `cx.new` 出来的 entity
  （`ModelPickerContent`），让它观察 `ChatApp` 并在自己的 `Render` 里读状态；否则只能通知整个
  `ChatApp`，会话区跟着重画。注意 `use_keyed_state` 返回的是 `Entity<Entity<T>>`（init 的返回值外面
  再包一层），要 `.read(cx).clone()` 取里面的 entity。
- **弹层内的单行搜索框要同时消费 `Enter` 和 `Confirm`**（2026-11-27）。输入组件会让 `Enter`
  继续冒泡，而 `Popover` 又把回车绑成 `Confirm`；只在输入框上拦 `Enter` 仍会偶发收起菜单。
  即时筛选面板要在 `Popover` 内容节点上把两者都截住。
- **`ScrollHandle::scroll_to_item` 在首帧会被丢掉**：新弹层第一次渲染时还没有子元素的 bounds，
  active_item 被消费掉但滚不动。要连着请求几帧（`scroll_attempts`）直到 `offset().y != 0`
  （GPUI 向下滚是**负**的，别写 `> 0`），并补 `window.request_animation_frame()` 让 prepaint
  真的跑一次；`window.on_next_frame` 里的回调在无头截图路径下不一定触发，别只靠它。
  同理，滚动请求要作用在挂了 `track_scroll` 且带 `overflow_y_scroll` 的同一个元素上。
- **底部锚定的弹层，悬停区不能随内容伸缩**（2026-11 模型选择器）：说明卡高度随文案行数变化时，
  面板从顶边往下长，指针下的行会跟着位移、看起来「不断跳变」。给卡片定高（`h(CARD_H)` +
  `justify_center()`），没有说明的模型也留一行淡色占位，各行高度才一致；别用「有就显示、没有就
  不显示」的写法。
- **对话列表的行下标和记录下标是两套**（2026-11 滚动手感改造）：`Session::rows` 把很大的已完成回复
  拆成多个虚拟行之后，`list` / `measured` 用**行下标**，`layout` / `transcript` / `is_turn_end` 仍是
  **记录下标**；两者用 `Session::row_of(ix)` 换算。新代码碰列表下标前先想清楚在哪一套里：
  `reveal`、`pin_row`、闪烁（`with_flash`）、搜索结果跳转都传记录下标、内部换算；
  元素 id（`("agent", key)`、`("agent-msg", key)`）用行下标，否则拆开的几块 id 撞车。
- **重建行划分要自己记锚点**：`ListState::reset` 会清掉 `logical_scroll_top`（跟随中的用户会直接落回顶部）。
  先在旧 `rows` 里把视口顶的记录下标和 `offset_in_item` 记下来，重建后行都塞进去（`splice_with_hints`）
  再 `scroll_to` 回去；顺手 `wheel = None`、`pin = None`。`reset(1)` 之后**不要**再 `reset(n+1)` 再补行，
  会变成 2n+1 行——补行走 `sync_list` 里已有的新增分支。
- **拆 Markdown 的围栏状态**：判断「关闭围栏」必须看**读这一行之前**围栏是否已经打开，
  在 push 之后再置 `fence = None`；先置后 push 会把开围栏那一行当成关围栏，整段代码块被当成普通文本切。
  表格同理：空行要结束表格，否则空行后的一行表格会被当成「还在表里」而不补表头。
  拆块文本是复制出来的（`Rc<[SharedString]>`），`retained_breakdown` 里已经计入这份额外内存。
- **跟随判定不能只看 `is_scrolled_to_end()`**：列表有未测 / 估高行时它返回 `None`，一帧内判断不了。
  `sync_follow` 用距底像素 + 最近输入方向 + `is_tail_measured()`；向上任何一格就 `pause_following_tail`
  （流式追加会抢位置），向下回到 80px 内且尾行已测才重新 `FollowMode::Tail`，中间带保持原状。
  程序化定位（reveal、恢复位置）后要 `quiet_follow(700ms)`，否则会被自动吸附拉走。
- **多内核默认选择**（2026-11）：`settings_view/form.rs` 的 `form_settings()` 以前结尾写死 `s.kernel = None`，
  保存一次设置就把默认内核清空，`Settings::kernel()` 于是永远回落自研。改成保留原值（`keep_kernel_choice`）：
  所选 ACP 档案被停用 / 删掉时置空；默认是 `Builtin` 但自研已没配好、又有启用的 agent 时也置空，
  否则保存会被自研校验锁死。输入框内核菜单选完会写成默认（`choose_session_kernel`）。
  注意设置页「内核」里的自研选项（自动模式 / 运行参数 / 用量记录）**不能**再按 `f.kernel == Builtin` 判断，
  否则默认选成 agent 后整块消失——改看「自研是否已配置，或一家 agent 都没启用」。
- **原地换内核不能直接 `new_session`**：会把 `task` 重算、`worktree` 元信息丢掉（项目会话被降成任务）。
  `replace_session` 现在用 `new_session_of(..., sk)` 并回写 `task` / `worktree`；切到 ACP 仍保持懒启动（等首次发送）。
- **ACP 首轮 Prompt 前的 `AgentMessageChunk` 不是回复**（pi-acp 会在 `session/new` 后塞开机清单）：
  `AcpShared::prompted` 记发过 Prompt 的会话，之前的正文降级成 `KernelEvent::Notice`（淡色提示、不进日志）。
  pi-acp 的 `setTimeout(..., 0)` 可能晚于客户端首轮 Prompt（懒启动 autoprompt）：再用 `agent_name == "pi-acp"`
  + 该会话第一个正文块 + 以 `## Context` / `pi v` 开头兜一层。`session/load` 重放本来就被 `replaying` 丢弃；
  别按 `Retrying (attempt` 前缀硬拦正文（会误伤正常回复）。命令重复校验比较时 Windows 上要剥掉 `cmd /c` 前缀。
- **侧栏「按项目 / 按时间」与项目管理**（2026-11-26）：`Settings::sidebar_by_date` 降级成只读迁移字段，
  新字段 `sidebar_grouping`（None = 按项目），`normalize` 里折算完置空、不再写盘；单测覆盖迁移后序列化里没有旧键。
  路径比较一律走 `settings::same_project_path`（Windows 大小写 / 斜杠 / `\\?\`），否则同一个目录会在侧栏里出现两次。
  `sync_sidebar` 的 12 元组已满，`sidebar_projects` / `confirm_remove_project` 要单独 `.hash`（漏了侧栏不跟着重画）。
  `set_sidebar_grouping` 必须 `pub(crate)`：`app::sidebar` 不在 `settings_view` 的子树里，`pub(super)` 编译不过。
  移除项目要和「幽灵复现」一起处理：真会话归档 + 纯空会话按**令牌**删（按下标连删会错位），
  否则只删 `sidebar_projects` 里的路径，下一帧 `active_session_groups` 又把这一组带出来。
  项目组头的移除确认条只替换组头、保留会话行（整组消失会让侧栏跳一下），确认态顺手清掉 `renaming` / `confirm_delete`；
  窄侧栏一行放不下「移除 X 并归档 N 个会话？」，所以标题一行、后果（`归档 N 个会话`）和按钮排第二行，
  内边距跟组头一样（第一组 10、其余 16），确认时整块不上下跳。
  按时间分组不拆「任务」区，任务会话只能从「+ 新会话」（跟随当前会话的 task）或项目顶盖的「不选项目（任务）」进。
  截图钩子 `CLAUDESKTOP_OPEN=sidebar-project|sidebar-time`（`:flow` 走添加 / 移除项目的断言，`:pending` 摆出移除确认条）
  全程只动内存：先把 `settings_path` 摘掉再跑，否则换分组 / 登记项目 / 切 workspace 会真的改写用户的 `settings.json`。
  验收时顺手比一下 `%APPDATA%\claudesktop\settings.json` 的哈希，钩子跑完不能变。

## 自定义着色器效果（首页背景 / 输入框棱镜描边）

- **`t1` 是实例缓冲，纹理只能放 `t0` / `t2`**（2026-11-27）：`directx_renderer.rs` 的
  `set_pipeline_state` 里写死 `VSSetShaderResources(1, …)` / `PSSetShaderResources(1, …)`。
  字阵的单元格放 `t0`、62 格字形图集放 `t2`；照抄 `draw_range_with_texture` 那样「两张纹理挨着绑」
  会把槽位 1 的 StructuredBuffer 顶掉（表现是整层不画，或者画出来全是第一格的实例）。
- **StructuredBuffer 按 C 规则紧凑排布，元素长度必须是 16 的倍数**：证据是上游 `Shadow` 的
  `Hsla color` 落在 offset 56（若按「float4 必须 16 字节对齐」排，它会在 64，上游的阴影就会错位）。
  所以 Rust 侧 `#[repr(C)]` 只要成员全是 f32/u32 就逐字节对得上；每个结构体末尾留 `pad` 撑到
  16 的整数倍，并用 `const _: () = assert!(size_of::<T>() % 16 == 0);` 卡住。
- **Y 轴方向各效果不一样**：D3D 的 `SV_Position` 原点在左上角。`horizon_glow` 要翻
  （`uv.y = 1 - local.y / size.y`，极光从底部升起），`ascii_ripple` / `prism_rim` **不能翻**。
  翻错的表现是背景从顶上垂下来、或描边上下颠倒。
- **Release 才走 `fxc.exe`**（debug 走 `D3DCompileFromFile`）：新加的着色器一定要编一次 Release，
  否则 HLSL 的严格错误会漏到最后。本机就有 SDK 里的 fxc，不用等完整构建：
  `& "C:\Program Files (x86)\Windows Kits\10\bin\<ver>\x64\fxc.exe" /nologo /T ps_4_1 /E ascii_ripple_fragment /Fo NUL vendor\gpui-pre-windows\src\ascii_ripple.hlsl`
  （六个入口：`prism_rim` / `horizon_glow` / `ascii_ripple` × `_vertex` / `_fragment`）。
  典型报错 `X3014: incorrect number of arguments to numeric-type constructor`——HLSL 不允许
  `float3(0.)` 这种单参构造，写 `(float3)0` 或三个分量。
- **`Pixels` / `ScaledPixels` 的 `.0` 只在 gpui-pre / gpui-pre-windows 里可见**：`apps/desktop`
  里要转成 f32 用 `f32::from(px)`，构造用 `px(v)`；`Rems`（如 `COMPOSER_RADIUS`）用
  `COMPOSER_RADIUS.to_pixels(window.rem_size())`。
- **gpui-pre 没有公开的字形光栅化**：首页 62 格字阵需要字形位图，`TextSystem` 把
  `Arc<dyn PlatformTextSystem>` 藏着。已按 `claudesktop patch` 补了 `TextSystem::rasterize_mono_glyph`
  （`src/text_system.rs`），返回 `(位图尺寸, 偏移, alpha)`；固定子像素变体 (0,0)、不开子像素渲染。
- **只接了 Windows 渲染器**：`PrimitiveBatch::PrismEffects` 只在 `vendor/gpui-pre-windows` 里处理。
  `gpui-pre-platform`（Linux）不在 vendor 里，那边的 `match` 少一个分支会编译不过——本项目只出
  Windows 包；真要跨平台就照 `directx_renderer.rs` 的写法补一份。
- **指纹式重绘隔离**：`ComposerRimView` / `HomeBackdropView` 各自是 `Entity`，根视图的
  `on_mouse_move` 只写共享的 `Rc<RefCell<…>>`，必要时才 `view.update(cx, |_, cx| cx.notify())`。
  **别在这条路径上调 `ChatApp` 的 `cx.notify()`**：内容区是 `cached` view，`ChatApp` 一变脏整页重排，
  鼠标一动就掉帧。
- **首页静止要真 0fps**：`RippleField::step` 在没有能量时返回 `false`、`pack` 也不改像素版本号，
  背景 view 只有在波纹 / 光圈 / 脉冲三者之一还活着时才 `request_animation_frame()`。
  想验证就盯 `CLAUDESKTOP_STRESS` 的帧时间，或临时在最外层 `paint` 里打点。
- **离屏截图要确定性**：`CLAUDESKTOP_PRISM_SEED=<秒,px,py>`（只在 `--features headless-screenshot`
  构建里生效）固定极光时间、注入一次固定位置的波包、把指针光晕钉在 `(px, py)`，并且不再排帧。
- **显存回收**：`PrismGpuResources::tick_idle` 在连续 `PRISM_IDLE_FRAMES`（120）帧没有字阵后
  `take()` 掉单元格与图集纹理；设备丢失时先 `PrismGpuResources::empty()` 再 `devices.take()`，
  否则 debug 层会报 live object 泄漏。
- **波场：写进速度的格子必须同时扩活跃矩形**。只 `touch` 波心那一格的话，下一帧步进根本
  走不到周边预注入的速度（`step_once` 只扫活跃矩形），`splash` 就等于没发生。现在
  `add_velocity` 内部自己 `touch`，不要再在外面手动补。
- **波场：一遍里读 `height` 又改 `height` 会变成 Gauss-Seidel**，波会明显往右下偏。
  必须两遍：先只读高度更新速度，再用新速度推进高度并统计新的活跃矩形。
- **指针光晕是 GPU 的事，别烤进 CPU 贴图**。CPU 侧把光斑写进像素后，波纹收敛时
  `fill_idle` 会把那个亮斑永久留在静止字阵里；光晕只走 `ascii_ripple.hlsl` 的
  `params.aura`（圆心 / 半径 / 强度），强度按停留时间 `smoothstep` 归零。
- **首页背景挂在主工作区的底层**：`content_slot()` 会在输入框上沿截断字阵；挂在对话 Pane 里，
  打开右侧概览又会在 Dock 接缝截断。Dock 框架透出整张画布，新会话和概览的空白处共用它，
  卡片、历史对话和详情页各自画实底。
- **弹出式提示别用「同帧就卸载」的脉冲**：`surge` 曾经在发送消息时触发，但同一帧
  `home_backdrop_active()` 就变假、整块卸载，一帧都画不出来——已删掉。
- **出图验收清单**（`--features headless-screenshot` + `CLAUDESKTOP_PRISM_SEED=<秒,px,py>`）：
  1. 首页静止：极光最亮那条带没有横向拉丝（点阵折叠已修，见上一条 log 映射）、字阵
     `W/M/8` 没被 7px 格子切边；
  2. 输入框：棱镜描边与 `COMPOSER_RADIUS` 同心，没有溢出或被祖先裁掉；
  3. **进对话后再截一张**：整层背景必须彻底消失，只剩输入卡片（无残留极光 / 字阵）；
  4. 观感旋钮都在两处：极光底部白化 `0.22 * (1. - glow.dark)`（`horizon_glow.hlsl`）、
     字阵 ink / 波面色配比（`home_backdrop.rs` 里 `with_alpha(rgb(INK_FAINT), 0.9)` /
     `with_alpha(rgb(CORAL), 0.8)`）。浅色纸面上觉得抢眼就先调这两个，别动 shader 结构。

## 模块化 Pane 工作台（dock / 弹出窗 / 终端 / 浏览器）

- **设置和用量页都临时隐藏右侧工作区**（2026-11-30）：用 `settings_open` 驱动 `set_hidden_dock`，保留布局里的展开状态、宽度和选中项。`settings_navigation_only()` 只控制左侧分类导航，用量页仍显示普通侧栏。`CLAUDESKTOP_OPEN=settings` / `settings:8` 可无头验收，退出后复核右栏恢复情况。

- **gpui-base 的测试目标跑不起来**（2026-11-28）：`cargo check -p gpui-base --all-targets` 报约
  1600 条既有错误（`simulate_next_frame` / `advance_clock` / `HitboxId::placeholder` 这些 API
  和 vendor 里的 gpui-pre 对不上），lib 本身是干净的。所以 `cargo test -p gpui-base dock` 这条路
  不存在，`src/dock/dock_area.rs` 里新加的 `detach_panel` 用例只是随源码放着，真正的验收在
  桌面端；改 dock 别指望那里能跑测试。
- **`detach_panel` 必须先把 `PanelId` 从 `panels` 表里删掉再 `commit`**：`commit` → `reconcile`
  会把「树里没有、表里还留着」的面板当成本轮离开的面板去调 `on_removed`，活体剥离（弹出窗、
  吸回）就变成关一次面板——PTY 被杀、虚拟滚动归零。`remove_panel_id` 走的是那条路，别拿它当
  剥离用。
- **拖出成独立窗只能靠「宿主报一声 + 松手看落点」**：这版 gpui 没有拖拽结束回调，丢在所有
  drop target 之外什么事件都不发。所以 `DockArea::begin_panel_drag`（skin 在 Tab 的 `on_drag`
  里调）+ 区域根上的 `on_mouse_up` 比较 `bounds` 才凑出 `DockEvent::DragOutside`；`bounds` 是
  上一帧 prepaint 记的，第一帧还没画过时是默认值（= 永远「在外面」），别在窗口刚打开时判拖出。
- **循环动画位置池必须每块内容区一份**：`motion` 里的占位格在 **构建** 时认领池子
  （`with_loop_spots` 期间生效），不是 prepaint 时——prepaint 在整棵树布局完才跑，那时分不清
  这个格属于哪块内容区。两块内容区共用一张全局表时，只重画其中一块就会把另一块记的位置清掉，
  表现为「另一个窗口的转圈消失」。
- **窗口按钮只留在全局顶栏**：`right_panel.rs` 的顶栏以前也挂 `window_controls`，右侧面板一开
  关按钮就跳位置。现在主窗根是 `v_flex[固定顶栏 CHROME_H, h_flex[侧栏, 工作区, 面板]]`，
  侧栏头部不再放 macOS 红绿灯占位（它在顶栏里）。
- **Pane 句柄必须包一层具体类型**（`pane/mod.rs` 的 `PaneHandle`）：base 只存
  `Arc<dyn PanelView>`，而 `Arc<dyn 子 trait>` 收窄成父 trait object 之后**回不去**，皮肤要读
  标题 / 图标只能靠 `as_any().downcast_ref::<PaneHandle>()`。副作用：base 自己的占位面板
  （`PlaceholderPanel`）还原不出来，皮肤要有一条「认不出就用 panel_name 兜底」的分支。
- **`PanelState::panel()` 不存在**：`PanelInfo::panel(json)` 是 `PanelInfo` 的构造函数，
  `PanelState` 得整个结构体字面量写（`pane_state()` 里就是），`children` 必须给空 Vec。
- **皮肤拿不到自己的 `DockArea`**：`with_renderer` 会把 `Rc` 拿走，Tab 的 `on_drag` 闭包又要
  反手报 `begin_panel_drag`。做法是皮肤持 `Rc<RefCell<Option<WeakEntity<DockArea>>>>`，
  `init_workspace` 里建完 area 再 `attach_area` 回填；别用 thread_local 传（Tab 是构建期抓的值，
  渲染顺序一变就抓错）。
- **`render_tab_bar` 的 `cx` 是 `&mut App` 而不是 `Context<Self>`**：那里没有 `cx.listener`，
  要用裸闭包（`|_, window, cx| ...`）；`cx.stop_propagation()` 在 `App` 上有。
- **`div().tooltip(...)` 收的是闭包**，不是字符串（只有 gpui-kit 的按钮收 `SharedString`）。
  给裸 div 加悬停说明要么走 `Tooltip` 组件，要么干脆别加。
- **弹出窗要靠 `AnyWindowHandle` 才管得住**：`cx.open_window(options, cx, |window, cx| 根视图)`
  返回 `WindowHandle<V>`（`.into()` 成 `AnyWindowHandle`）。要在主窗里杀掉弹出窗，用
  `handle.update(cx, |_, window, _| window.remove_window())`；`on_window_closed` 回的是
  `WindowId`，主窗要拿 `window.window_handle().window_id()` 比。
- **跨窗搬面板时 `Arc<dyn PanelView>` 得先 clone 一份给新窗口**：`open_window` 的闭包是 `move`
  的，直接把唯一的 Arc 移进去，后面 `window_changed` 就没得用了（E0382）。
- **不要用 `Window::window_id()`**：这版 gpui 只有 `Window::window_handle()` 和
  `AnyWindowHandle::window_id()`。
- **弹出窗必须走 `gpui_kit::open_window`**：裸 `cx.open_window` 不会在根上包
  `base::Root`，后果是 rem 不跟设置缩放、`Popover` / `Tooltip` / `Dialog` 全都画不出来。
- **跨窗迁移时窗口上下文必须跟着换**：往主窗插面板要用
  `self.window_handle.update(cx, |_, window, cx| ...)`，不能拿弹出窗的 `window`
  （它下一行就 `remove_window()` 了）；反过来 `window_changed` 要传给**新**窗口。
- **Tab 栏空白别放 `chrome::drag_area()`**：那是 `WindowControlArea::Drag`，在窗口中下部
  分屏时双击 Tab 空白会触发系统最大化。窗口标题栏才需要它。
- **`DropIndicator::bounds()` 是窗口绝对坐标**，而皮肤把这个元素塞进 Tab 组的内容区当
  子元素——直接用会偏出面板、左/右分屏也永远整块高亮。只用 `placement()` 自己算相对矩形。
- **`repo_root()` 在 worktree 里给的是主仓库目录**：拿它当 `git diff` 的工作目录会把主仓库
  的改动当成 worktree 会话的。diff 一律用会话自己的 `dir` 跑，`repo_root` 只用来判断
  「这里是不是 git 仓库」。
- **`git diff <base>...HEAD` 的 `base` 会进参数位**：先拒绝以 `-` 开头的值，并统一带
  `--no-ext-diff`（仓库里配了外部 diff 工具时输出会完全变样）。
- **hub 指纹必须带活跃会话的推进量**：只看「几个会话 / 标题 / busy」的话，Agent 跑一轮
  期间 `busy` 一直是 `true`，这一整轮里改文件、推进计划、子代理前进一步都不会让指纹变，
  弹出窗里的 Diff / Plan / Subagent 得等整轮结束才刷。所以 `diff_revision` / `diff_epoch` /
  `transcript.len()` / 子代理条目数都要哈希进去（都是整数，零分配）。
- **吸回时 `home` 要记「哪个区域 + 哪个组」**：`FilesPane` / `DiffPane` 默认在
  `DockPlacement::Right`，只查 Center 会把它吸到中间和对话并成 Tab。
  `InsertTarget::Tabs { node }` 只带组、不带区域，靠 `add_panel_view_at` 自己按 node 找区域——
  所以前提是「这个 node 还在树里」，四个区域都要查一遍。
- **在别的窗口里选中面板要用那个窗口的上下文**：`focus_pane_of_kind` 手里是主窗的
  `window`，弹出窗里的 Pane 必须走 `entry.window.update(cx, |_, pop_window, cx| ...)`，
  顺手 `activate_window()` 把它唤到前台。
- **`git diff` 里不只有正文**：`index` / `new file mode` / `similarity index` / `Binary files`
  这些元信息行既不是 `+` 也不是 `-`，直接当上下文行的话会在面板里画出一串噪音。
  解析时只认「空格 / `+` / `-` 开头」的行，其余一律跳过（`---` / `+++` / `\ No newline` 另判）。
- **改动 Pane 的四档范围取数口径不一样**：「本轮」从最后一条 `User` 记录往后算
  （和 `Session::turn_files(ix)` 同一个口径），「会话」是 0（整个 transcript），
  「未提交 / 基线」走 git。混用 `latest_turn()`（那是第几轮，不是记录下标）会切错段。
- **`ChangedFiles` 的缓存键要带 offset**：只按 `diff_revision` 判脏的话，在「本轮 / 会话」
  之间切换会沿用它算好的另一档清单。
- **`git::base_of` 是「当前 HEAD 的分支」，不是基线**：拿它当 `<base>...HEAD` 的 base
  等于 `HEAD...HEAD`，永远返回空。worktree 会话用 `WorktreeMeta::base`；普通仓库用
  `git::default_base`（上游 → `origin/HEAD` → `main` / `master`，且跳过当前分支）。
- **git 子进程不进 `render`**：`git diff` + `ls-files` 在 Windows 上一次能占几百毫秒。
  现在 `GitDiff` 只记账 `(会话令牌, diff_revision, 范围)`，真正取数在
  `background_executor` 里跑，回来再 `install`（键对不上就丢掉这份迟到的结果）；
  用户手改文件不会递增 `diff_revision`，所以「未提交 / 基线」两档有手动刷新按钮。
- **diff 正文里的 `---` / `+++` 不是文件头**：只在 hunk 之外（`in_hunk == false`）才按
  头部跳过，否则 Markdown 分割线、`--flag`、`++i` 这些真实代码行会被整行吞掉。
- **行内批注的输入框放面板底栏，别嵌进虚拟列表的行里**：diff 正文走变高虚拟滚动，
  行滚出视口就整个卸载，`InputState` 会丢焦点、而且每一帧都在整表重测（8ms 滚动红线）。
  做法是「行上点 `+` → 记下 `(path, line, tag, snippet)` → 底栏聚焦输入框」，
  列表行最多标一个小圆点表示已经有批注。
- **批注按 `session.token` 归属**：不然切到另一个会话会把 A 的批注发进 B 的下一轮。
  发送走 `submit_to`（和 `take_review_note` 同一个注入点），拼成 `<user-review>` 时
  带上「file:line (kind) `code`」和批注正文，空批注不进去。
- **批注输入框绑的是创建它的 `Window`**：Pane 弹出 / 吸回之后要在 `on_window_changed` 里
  重建并回填草稿（`rebuild_comment_input`），否则在弹出窗里打字会绑到主窗。
- **批注不能直接当 `UserPrompt.text` 发**：`<user-review>` 那一坨原始 XML 会露在用户气泡里。
  做法是输入框里只放一句「（N 条行内批注）」摘要，说明挂在 `diff_comment_note` 上，
  由 `submit_to` 把说明拼进**发给内核**的文本（和 `take_review_note` 同一条注入路径）。
- **`CommentTarget` 必须带会话令牌**：点了会话 A 的某行 `+` 又切到 B，底栏还留着 A 的目标，
  点 ✓ 就会写进 B 的批注列表。
- **改 `debug_*` 调试钩子的签名时记得开 `--features headless-screenshot` 编一次**：
  那些函数只在特性里被 `main.rs` 调用，普通 `cargo check` 扫不到。
- **多对话 Pane 用「单活跃 Composer + 草稿热切换」**：GPUI 同一帧里挂两份同一个
  `TextareaState` 会让光标 / 选区 / IME / `composer_top` 互相打架。所以只有聚焦的那块
  （`focused_chat`）挂真输入框，其余把 `{text, pending, pending_files}` 存在 `chat_drafts`，
  点进来时热换进去。切换焦点要在**捕获阶段**听（`capture_any_mouse_down`）：
  对话里的按钮很多会 `stop_propagation`，冒泡阶段的监听器永远轮不到。
- **`with_active` 和「侧问模式」都必须在 `ContentView::render` 里置位**：`ContentView` 是
  独立实体，渲染时机在 `ChatPane::render` 之后，包在 pane 外层等于没包（`active` 已经还原、
  `side_chat_render` 也已经复位）。
- **`ChatPane::{closable, on_removed}` 按 `EntityId` 划名册**：重排布局时新旧两块可能绑
  同一个会话，按令牌划会把刚建好的那块一起划掉。
- **侧问 = 影子 `Session` + `ephemeral`**：落盘 / 日志 / 侧栏列表 / 三处「复用空白会话」/
  休眠快照五个入口都要看这一位；`persist` 和 `ensure_log` 短路之后它永远保持 `meta = None`，
  所以 `save_meta` 那些间接路径也自动安全。关掉 Pane 时先 `stop`（和 Esc 同一个入口），
  再从 `sessions` 里 `remove`，并修 `active`。
- **终端 Pane 用 `portable-pty` + `alacritty_terminal`**：不要引 crates.io 的 `gpui-terminal`
  （它依赖上游 `gpui`，和 vendor 的 `gpui-pre = 0.3.9` 冲突）。`alacritty_terminal` 0.25 的两个签名坑：
  `Term::new(config, &dimensions, listener)`（尺寸在前、监听器在后），
  `vte::ansi::Processor::<StdSyncHandler>::new()`（泛型参数是 timeout 处理器，不是 Handler）。
- **终端读取不碰 UI**：读线程只做 `read → vte.advance → 置 AtomicBool 脏标`；UI 侧按 16ms
  合并重画，拖分割条触发的 resize 50ms 去抖（`on_prepaint` 量到尺寸再折算行列数）。
  回滚缓冲 `SCROLLBACK = 5000` 行。子进程在 `PtySession::drop` 里 `kill + wait`，
  主进程级的兜底是 `process_guard` 的 Job Object。
- **本机磁盘只剩十几 GB**：`D:/t3` 的 `debug/incremental` 曾吃到 19.7 GB，编不动时报
  `os error 112`（磁盘空间不足），清掉 incremental 就能继续（见这一轮的处理）。
- **工作区首次创建、恢复和自动保存都可能重入主窗**：面板构造先延后订阅 hub。注册表重建面板、文件 / 差异面板序列化时都要读取主窗，因此在主窗更新结束后再执行 dock 的 load / dump。空目录启动至少等过 300ms 的首次保存，再拿实际写出的布局重启。
- **命令动画验收要数正文覆盖层的实际绘制**：侧栏也能单独启动节拍器。虚拟列表在布局时才创建行，需要在行回调内绑定所属会话和位置池；双面板同时跑命令时应能数到两份覆盖层。
  `.claudesktop/bench/command-frame-fix/results.json`：隐藏窗口按 60 Hz 驱动，持续输出 P95 为 18.01 ms，同时运行两条命令时两侧分别为 18.04 / 18.15 ms。普通构建的空目录和双面板存档启动均已验证。
- **嵌套视图缓存只能重放紧邻上一帧的区间**：外层重放整页时，正文子视图保留的是更早的文本、图元和输入索引。父视图下次重新布局时要检查子视图的绘制帧号，否则输出变化时可能在 `LineLayoutCache::reuse_layouts` 越界。
- **WebView2 子窗口必须让合成目标不置顶**：`vendor/gpui-pre-windows` 的 `DirectComposition::new` 原本是
  `CreateTargetForHwnd(hwnd, true)`，整条交换链盖在所有 `WS_CHILD` 子窗口之上，`wry::build_as_child`
  建出来的网页会被画死（看不见，不是崩溃）。已改成 `false`（见 vendor/README）。代价是子窗口永远在最上层
  （Airspace），凡是盖在它上面的东西都得让它躲：不在活跃 Tab（`set_active(false)`）、对话框
  （`window.has_active_dialog`：命令面板 / 快捷键速查 / 原始请求）、设置页 / 审查页 / 回退浮层。
- **wry 建窗口会泵消息，但不会打崩 gpui**：`webview2_com::wait_with_pump` 用 `GetMessage(None,0,0)`
  泵掉所有消息。gpui 的 `App` 虽是 `RefCell`，但消息回调走 `AsyncApp::update_window` 的
  `try_borrow_mut`（忙时丢消息）而不是硬借，`draw_window` 还有 `try_begin_draw` 重入守卫，
  所以嵌套泵消息的后果只是丢掉那一小段时间的输入。即便如此，`BrowserPane` 仍在
  `spawn_in` + `update_in` 的前台任务里建，别在 `render` 里建。
- **原生子窗口换窗口就得重建**：`WebView` 绑死在创建时的 HWND 上，弹出 / 吸回（`on_window_changed`）
  只能丢掉重建；位置和尺寸按 prepaint 量到的窗口坐标 × `scale_factor()` 换算成父客户区物理像素，
  并且只在值真的变了才 `set_bounds` / `set_visible`（每次都是跨进程 COM 调用）。
- **Popover 不是 dialog**：`window.has_active_dialog(cx)` 抓不到 gpui-kit 的下拉菜单，
  遮挡判据必须再带一条 `gpui_base::GlobalState::is_in_deferred_context(cx)`
  （它的语义就是「当前有 deferred popover 持有 token」）。少这一条，菜单会被子窗口盖住。
- **焦点进网页后快捷键全失效**：子窗口自己收按键，GPUI 一条也收不到。建好 WebView2 后挂
  `ICoreWebView2Controller::add_AcceleratorKeyPressed`，把带 Ctrl / Alt 的组合键翻成 `Keystroke`
  交给 `Window::dispatch_keystroke`。两个必须一起做的配套：
  - **分发前先 `focus_handle.focus()` 把 GPUI 焦点交给这个 Pane**：点进网页时鼠标被 WebView2
    子窗口截走，GPUI 的焦点还停在主输入框，直接分发会让网页里的 `Ctrl+V` / `Ctrl+Z` 改到聊天草稿；
  - **GPUI 收下后要把系统焦点还回主窗口**（`SetFocus(Some(主窗 HWND))`，HWND 从
    `raw_window_handle::HasWindowHandle::window_handle(window)` 取），否则用户接着打字会打进网页。
  只有 GPUI 真消费了才 `SetHandled(true)`，否则网页连 `Ctrl+C` 都用不了。
  **坑**：`args.Handled(&mut b)` 是 propget（把 WebView2 里的值读出来），设置必须用
  `args.SetHandled(true)`。回调里没有 `&mut App`：用 `AsyncApp::update_window`（`try_borrow_mut`，
  忙就放弃转发），别用会直接 `borrow_mut` 的 `AsyncApp::update`。`controller()` 要
  `use wry::WebViewExtWindows`。
- **子窗口会把地址栏的点击一块吃掉**：`on_mouse_down`（点正文 → 把焦点交给网页）只能挂在正文
  容器上。挂在包着地址栏的外层 `div` 时，点地址栏的点击会冒泡上来立刻 `webview.focus()`，
  光标一进去就被抢走、地址栏根本打不了字。
- **跨进程 `WS_CHILD` 子窗口拿走系统焦点后，`WM_LBUTTONDOWN` 不会自动收回**（2026-11-27 实机复现）：
  `wry` 默认 `with_focused(true)`（需显式 `.with_focused(false)`），且一旦用户点进 WebView2
  （`Chrome_RenderWidgetHostHWND` 属浏览器子进程），GPUI 窗口本身的 `handle_mouse_down_msg`
  只调 `SetCapture`、不调 `SetFocus(Some(handle))`——结果再点地址栏或原 AI 输入框时，GPUI 内部画出了
  光标，但本线程 `GetFocus()` 仍为 `NULL`、系统按键全被 WebView2 截走，所有输入框都打不了字。
  已在 `vendor/gpui-pre-windows/src/events.rs` 的 `handle_mouse_down_msg` 加上 `GetForegroundWindow()
  == handle && GetFocus() != handle` 时 `SetFocus(Some(handle))`，并在切走 Tab / 遮挡隐藏 / 关闭时
  `return_gui_focus`。
- **浏览器 Pane 内部禁止 `app.read(cx)` 取桥接**（v0.26.1 Agent「刷新」即闪退，crash.log：`cannot read ChatApp while it is already being updated` + `panic in a function that cannot unwind`）：`BridgeUiEvent::Execute` 在 `ChatApp::on_browser_bridge_event` 里同步调 `pane.enqueue_command`，WebView2 已建好时走 `dispatch_to_webview` → 旧的 `self.bridge(cx)` 读 `ChatApp` → double lease。首次「打开」没崩只因那时 WebView2 还没建、指令进了队列。现在 `DesktopBrowserBridge` 在 `BrowserPane::new` 时传进来存着；WebView2 原生回调里的 `RefCell` 也一律用 `try_borrow_mut()`。panic 发生在窗口过程（extern "system"）里，所以会直接 abort，没有恢复机会。
- **重排/清空 Dock、关闭弹出窗、子 Pane 订阅回写主窗均禁止同步双借用**：
  - `DockArea::remove_dock` / `set_center` / `set_dock` 替换已有面板时会经 `reconcile` 同步触发 `ChatPane::on_removed` / `SideChatPane::on_removed` 回写 `ChatApp`，因此 `reset_workspace_layout` 和布局恢复回退必须脱离 `ChatApp` 借用（走 `window.defer` + 关联函数 `install_default_layout_detached` / `reset_workspace_layout_detached`）；
  - `Window::remove_window()` 会在 `window.update` 退出前同步触发 `on_window_closed`，因此 `ChatApp::close_popouts` 必须先 `take` 出 `popouts` 并释放 `ChatApp` 借用后再关窗，否则同步进 `forget_popout` 会二次借用 `ChatApp`；
  - `SideChatPane` 在 `subscribe_side_chat_enter` 里正借用自身，调 `ChatApp::send_side_chat` 时必须直接传入 `input` 句柄，不能让 `ChatApp` 再 `pane.read(cx)` 回读 `SideChatPane`。
- **弹出独立窗 / 吸回禁止持有 `ChatApp` 借用**：`popout_pane` / `reclaim_popout` / `forget_popout` 必须写成接收 `Entity<ChatApp>` + `&mut App` 的关联函数（`DockEvent::DragOutside` 回调在 `subscribe_in` 内部，须经 `window.defer` 退出 `ChatApp` 借用后再调用），否则内部调 `PaneHandle::display_title` / `on_window_changed`（如 `DiffPane` 重建批注输入框）或同步 `open_window` 会对 `ChatApp` 触发 `double_lease_panic`。另外 `reclaim_popout` 本身就在弹出窗点击栈里执行，销毁自己必须直接调传入 `window.remove_window()`，不能对 `entry.window` 再次 `update`。
- **非中心 Dock 最后一个面板关闭 / 弹走须 `remove_dock`**：`gpui_base::dock::TabGroup::is_last_panel` 会对只有单个面板的边缘区域（如底部 `TerminalPane`）把 `is_panel_closable` 设为 `false`，`group.close()` 也是空操作；关闭这类面板或把它弹出独立窗导致原 dock 变空时，应调 `DockArea::remove_dock(placement, window, cx)` 连同空 dock 一起清理并触发 `on_removed`（且关闭 `Right` 时同步清 `right_panel.open`）。












## 子任务通知

- 卡片先变红只说明内核记录了终态。查主模型何时得知失败要对照 `SubagentResumed` 与下一次请求。父轮持续调工具时，在完整工具批次之间领取结果；同步 shell 睡眠会推迟这个时点。

## 本地控制接口

- **控制接口切会话后要重取下标**（2026-11-29）。`activate_session` 可能回收前一个空白会话；新建和发送带 `activate: true` 时改用调整后的 `self.active`，避免崩溃或发错会话。
  如果沙箱内的回环调用返回 `EACCES`，确认授权后在沙箱外用隔离数据目录跑本机模拟端点。
- **等待者不能在「还在跑」时把 reply 取走**：`notify_control_waiters` 早期实现每次扫描都先 `reply.take()` 再判断，
  跑着的等待者回复通道被吞掉，`wait=true` 到超时 / 完成都无处回话，HTTP 端只看到 504。
  正确做法：先判条件，只有真要收尾时才取 reply。
- **`ControlEnvelope` 的动作要 `mem::replace` 拿出来**：直接 `match envelope.action` 会把字段移走，
  后面 `envelope.respond(...)` 报 partial move；先换出 action（占位 `Health`）再统一用它回话。
- 实机验收：`CLAUDESKTOP_CONTROL=1 CLAUDESKTOP_HEADLESS=1` 起 `D:/t3/debug/claudesktop.exe`，
  等 `<数据目录>/control.json` 出现；`wait=true` 在演示回放会话上约 11.6 秒收尾，超时会按 `timeout_ms` 回 `timed_out`。
  退出用 WM_CLOSE，且**只发给标题为 `claudesktop` 的主窗口**（按 PID 枚举后逐个发会误伤 GPUI 的内部
  消息窗口，`PostQuitMessage` 再也投不进去——表现是窗口已毁、`drop` 已跑、进程不退，和 [[#隐藏窗口验收退出只关主窗口]] 同一个坑）。
  发现文件只由持有 pid+token 的实例删除。挂着的 `wait=true` 在退出时拿到 `503`（不是 504），实机已验证。
- 停止语义：控制接口的 `/stop` 除了停这一轮，还要清 `autoprompt` 和 `queued` 并 `persist_queued`，
  否则停下之后排队的消息 / 自动续跑会自己再跑起来。演示回放实机验证：排队 1 条 → stop 后 `queued` 为 0。

## 侧栏卡片抓手内嵌（2026-11-29）

- **抓手搬进卡片里**：卡片顶部内缘居中一条胶囊（常态 `opacity(0)`，`group_hover("sidebar-card")` 浮现，
  再悬停抓手本身加宽加深），左右侧栏共用 `sidebar_cards::grip`。抓手外层是全宽绝对定位包装，
  只负责居中，**不能加 `id` / `occlude`**，否则整条顶带吃掉卡片点击。
  左侧分组卡因此把内边距从 `py_1` 改成 `pt_2/pb_1`、组头从 `1.875rem` 收到 `1.75rem`，
  概览栈用 `gap_2p5`、侧栏卡片列表用 `gap_2` 走均匀节奏。折叠成一行（无展开行、无空提示）时底边补回 `pb_2`，
  否则单行卡片看起来偏下。
- **抓手胶囊的颜色别用 `LINE_STRONG`**：深色卡底上几乎看不见（实拍放大 4 倍才认出来）。静止用 `INK_SOFT`、
  悬停用 `INK`，浅色深色都不用按 `is_dark()` 分支。
- **`v_flex().child(抓手).child(card)` 的老写法要去掉**：抓手现在是卡片子元素，`motion::ReorderSlide`
  直接收 `card`，否则卡片上方又冒出 18px 的抓手行。
- **拖拽浮层不要复用 `card()`**：它带 `group("sidebar-card")`，浮层里挂着会跟卡片悬停状态混在一起。
- **`verify.py` 的 steps 参数在 PowerShell 里传不进去**：`[["move",132,300]]` 的引号会被吞，
  `json.loads` 报 `Expecting value: line 1 column 3`。要么在 Python 里直接调 `verify.run()`，要么写文件传参。
  坐标是逻辑像素，脚本自己按 `dpi/96` 换算；截图 PNG 是 `CLAUDESKTOP_SCREENSHOT_SIZE` × dpi 比例（1152x850 → 1728x1275）。
