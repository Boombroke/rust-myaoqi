# MyPura 功能对齐与迁移矩阵

> 原则：目标是**行为兼容与体验对齐**，不是复制 MyPura 的私有二进制代码。原 Pura 的核心是 Flash/AVM2 补丁；当前独立客户端运行官方 H5/Laya，因此 Flash 专属字节码补丁不能“原封不动”拷贝，必须按等价能力重写为 H5 服务调用与自动化状态机。服务端能观察到的协议语义尽量保持一致，界面操作尽量比 Pura 更快、更稳。
>
> 标记：✅ 已实现并实机验证；🟡 已接入但仅登录前/未写操作验证；🧩 已定位 H5 源码协议，尚未接线；⬜ 尚未开始。

## 1. 本轮已经落地的核心底座

| 能力 | 状态 | 实现 |
|---|---|---|
| 脱离 MyPura 运行官方客户端 | ✅ | 独立 Rust 启动器拉起 Chrome H5（专用 profile），不调用 Pura 二进制 |
| 官方登录入口 | ✅ | H5 100% 加载、微信/QQ/百田登录页，实机截图由自有 Rust 指令桥抓取 |
| 原生侧边指令中心 | ✅（构建后实机预览） | GDI 自绘、状态灯、按钮网格、排队/完成/失败计数、最近反馈 |
| Rust↔H5 快速命令通道 | ✅ | 零依赖 Rust CDP WebSocket 客户端 → `Runtime.evaluate` → `window.__AOQI_RUST__.exec` |
| 优先队列 | ✅ | 高优先级队列先于普通队列；全部指令带 label/参数/结果/耗时反馈；支持取消排队 |
| 命令取消 | ✅ | 取消尚未开始的排队项；正在执行的同步 JS 调用不强行中断，避免破坏游戏 VM |
| 任务/结果事件 | ✅ | `recent`环形列表、last_result、last_error、内存 CSV、滚动日志 |
| 原 H5 服务调用桥 | ✅ | `AQLib.ServiceContainer.getService(ServiceConfig.X)`，经 `Runtime.evaluate` 直接调用 |
| 通用 Xt 发送 API | ✅（通道） | `AutomationHandle::submit_xt(ext,cmd,params)` → `AQLib.SocketClient.instance.sendXtMessage`；需登录后 socket transport 存在 |
| 内存守护 | ✅ | V8 老生代上限、软/硬私有提交阈值、工作集整理、连续样本重启、冷却/熔断；H5 用进程树聚合与整树清理 |

## 2. 首批真实指令（不是占位按钮）

| 指令 ID | 功能 | 落地路径 | 当前验证 |
|---|---|---|---|
| `status` | 页面、AQLib/Laya、Socket 状态 | `__AOQI_RUST__.health()` | ✅ 实机 4/4 探针通过 |
| `read_state` | 页面+Socket+战斗简化+任务缓存 | `BattleService.getSimpleResState` 等只读 | ✅ 登录前安全基线返回 |
| `read_tasks` | 用户任务缓存摘要 | `TaskService.userTasks` | ✅ 登录前 count=0；登录后由游戏自身缓存填充 |
| `screenshot` | 游戏真实画面 PNG | CDP `Page.captureScreenshot` + Rust base64 解码 | ✅ 由 Rust 指令桥抓取 1899×1001 官方登录页 |
| `reload_game` | 刷新 H5 并重新注入桥 | CDP `Page.reload` | ✅ 通道已接入（建议用户手动确认重载后状态） |
| `task_load` | 同步任务包 | `TaskExtension / 6_0` | 🟡 需登录后的 Socket，源码协议确认 |
| `open_daily` | 打开日常/福利面板 | `DailyTaskService.showDailyTaskPanel` | 🟡 服务 facade 路径确认；需初始化/登录 |
| `open_arena` | 打开竞技场 | `ArenaService.showArenaPanel(null)` | 🟡 需要已登录角色数据 |
| `open_arena_rank` | 竞技场排行 | `ArenaService.showArenaKingPanel()` | 🟡 同上 |
| `open_arena_exchange` | 竞技场兑换 | `ArenaService.showArenaHonourExchange()` | 🟡 同上 |
| `enter_farm` | 进入自己的农场 | `FarmService.enterFarm(null)` | 🟡 同上 |
| `open_chat` | 打开聊天面板 | `ControlBarService.showChatPanel("")` | 🟡 未登录时 ChatService 会提示缺少账号 |
| `simple_battle_on/off` | 强制简化战斗资源 | `BattleService.setForceSimpleBattleRes(bool)` | 🟡 调用可返回，显示状态需登录/战斗初始化后验证；Pura 的 0/1/2 模式需映射 `setSimpleResState` |

## 3. 与 Pura 的对齐路线

### A. 日常/领奖（最高优先）

Pura 的 `daily.*`、`rewards/tree/hunt/fossilGet/fossilSell/beast/wheel/sign/lucky/sweep/treasure/duel` 等：

- 🧩 H5 限时活跃：`TimelinessActExtension`，`1008_20170623_dt_0`（查询）、`dt_1`（日奖，`{ci,bi}`）、`dt_2`（周奖，`{ci,bi}`），事件 `dt_3` 更新。参数 `ci` 是客户端生成的变更号，`bi` 是奖励档；必须登录并初始化模型后验证，不能硬编码猜测。
- 🧩 H5 任务：`TaskExtension 6_0` 同步、`6_4` 更新、`6_2` 执行步骤、`6_8` 助手材料；Rust 任务状态机要等待 `6_4` 成功/失败事件，不可仅凭发出响应宣称完成。
- ⬜ 将 Pura 的日常项逐项映射到 H5 对应活动/服务；每个任务实现为可取消状态机，带次数、冷却、重试、材料校验、幂等保护。
- 验收：真实登录账号下，每个任务单独跑通并记录请求/事件日志，重复执行不会重复领奖或丢次数。

### B. 战斗/刷关/队列

- 🧩 Pura 的刷关、扫荡、自动挑战在 H5 中由对应 Arena/活动控制器发送协议并由 `BattleService`/battle scene 消费回放。
- 🧩 竞技场源码确认：`ArenaExtension 16_24_A` 获取信息，`16_24_V` 扫荡，`16_24_K` 领单次奖；参数里的 `_ci` 由控制器生成并写回模型，不能简单重放固定参数。
- ⬜ Rust 实现 `Queue`：阶段队列、次数上限、失败退避、体力/次数检测、停止/暂停/恢复、进程重启后的队列恢复策略。
- ⬜ 自动战斗与策略：观察 H5 战斗回放数据、记录出手顺序、导入/导出策略、按对局结果迭代；与 Pura 的 strategy/replay 对齐，但数据结构独立设计。
- 验收：模拟/真实对局下能停止、能恢复、不会因为一次失败无限消耗资源。

### C. 邮件、活动、社交、背包

- 🧩 邮件由 `QuestionBankService` 背后的 `MailBoxExtension` 实现：`62_2` 拉列表、`62_4` 读信、`62_5/62_6` 领取；必须等待 `62_A` 事件确认。先接只读列表，再接一键领取（带可领判定与幂等）。
- 🧩 活动协议按活动名动态加载 `js/activities/...`，需逐活动分析注册入口、参数、次数与截止时间。
- ⬜ 背包/材料/邮件/活动统一只读快照，给调度器提供决策数据。
- ⬜ 聊天/社交发送默认不纳入自动脚本；仅保留用户手动触发的面板快捷打开。

### D. 账号、多开、策略/更新

- ⬜ Rust 多实例管理：每账号独立 profile、独立 CDP 端口、独立内存预算；避免同一 profile 两个进程争抢登录态。
- ⬜ 官网登录/扫码状态只显示“已连接/等待登录”，不读取或上传 Cookie。
- ⬜ 配置云端同步/分享、CDK/公告、版本更新等 Pura 外围功能，可在核心玩法对齐后按需接入；不得绕过官方验证码、实名或支付。
- ✅ 本启动器已更优的部分：零第三方 Rust crate、原生 0.5MB 界面、V8 堆上限、可配置进程树内存阈值、无响应探测、指数/窗口熔断、CSV 遥测。

## 4. “原封不动”怎样理解

1. **服务端协议语义**：如 Task/Arena/Mail/日常扩展的消息含义可以严格对齐，因为都是同一游戏服务。
2. **用户可感知操作**：按钮名称、任务分类、快捷发送、队列与策略体验对齐并优化（优先级队列、取消、状态灯）。
3. **代码实现**：必须改写为 Rust + H5 JS 注入，不能复制原 Flash AVM2 字节码补丁；H5 和 Flash 的类结构、事件回调、显示对象完全不同。
4. **需要真实账号验证**：未登录只能确认 API 形状、源码协议、无登录基线和安全只读调用；领奖、扫荡、战斗、邮件领取等写操作在没有授权账号对局前一律标记 🟡/🧩，不得伪称已实机完成。

## 5. 下一步执行顺序

1. 登录一次真实账号，抓取 H5 自身请求/事件（只用于本机功能适配，不导出 Cookie）。
2. 先接：任务同步→日常积分查询→日/周奖励→邮件只读→邮件领取。每项对齐 Pura 的按钮与反馈。
3. 再接：竞技场只读→扫荡/奖励→活动日常→队列刷关。
4. 最后：策略/回放、多账号、外围账号服务。

> 状态更新以实际代码和实机验证为准；本文件用于防止把“界面按钮存在”误报成“功能已经对齐”。
