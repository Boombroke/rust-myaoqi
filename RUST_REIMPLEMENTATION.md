# 奥奇传说桌面端：样本分析与 Rust 复刻方案

> 历史调研与设计记录。当前可用范围、验证方法及已知缺口以 [逐项验收表](PURA_PARITY.md) 为准。

> 分析对象：`E:\MY aoqi`、本机已安装的 MyPura 2.0.1。  
> 结论均来自 PE 元数据、二进制字符串、安装文件与本机运行日志；日志里被脱敏的请求体没有还原。文中标为“示意”的 JSON 不是原程序抓包。

## 1. 先说结论

1. `E:\MY aoqi` 里没有源码或文字设计文档，只有发布物：一个旧的 Qt + CEF + Pepper Flash 启动器、安装器，以及两份战斗结果数据。
2. 本机已经安装了同产品的 Ruffle 版 `MyPura 2.0.1`。它本身就是一个可参考的 Rust 实现：`egui` 侧栏、`wry`/WebView2 登录、独立进程的魔改 `Ruffle 0.7.1` 引擎、本地会话服务器和 AVM2 补丁。
3. 因此“用 Rust 再实现”的正确起点不是从零写 Flash 模拟器，也不是用 Tauri 套网页，而是：**Rust 宿主（启动器/UI/任务调度/通信）+ fork Ruffle（渲染/SWF/AVM2 补丁）+ 游戏侧兼容脚本**。
4. 侧边指令的核心不是图像识别/系统点击脚本。可观察到的是一条拉取式命令通道：按钮进入宿主命令队列，游戏侧兼容层通过本机 HTTP 接口取 `command/next`，在 AVM2 内调用游戏自身服务或执行补丁逻辑，再上报 `event/task_progress`、`event/task_done`、`command/done` 等事件。窗口消息/原生输入通道仍可能负责正常窗口交互，这不影响上述命令链路。

## 2. 样本拆解

### 2.1 `E:\MY aoqi`：旧版发布包

| 文件/目录 | 实际角色 | 证据 |
|---|---|---|
| `myaoqipro_windows-3.4.0\MyPro 3.5.0.exe` | 旧启动器 | x64 PE，11.7 MB，版本 3.5.0.126；产品名“My奥奇传说辅助”；导入 `libcef.dll`、`Qt6Widgets/Gui/Network/Core.dll` |
| `Qt6*.dll`、`libcef.dll`、`*.pak` | Qt 与 CEF 运行库 | 运行库，不是业务源码 |
| `pepflashplayer64.dll` | Pepper Flash 运行库 | 旧版用 CEF 承载 Flash 游戏 |
| `222.json`、`233.json` | 战斗结果/回放数据 | 顶层含 `_cmd:"1019_1_0"`、`br`、`ir`、`or`、`win` 等战斗字段，不是说明文档 |
| `E:\MY aoqi\My奥奇传说Pura 2.0.1.exe` | MyPura 安装器 | 产品名“My奥奇传说辅助Ruffle版本”，33 MB |

`MyPro 3.5.0.exe` 的节表为 `.svmp0/.svmp1/.svmp2`、`.detourc/.detourd`，原始 `.text/.rdata/.data` 的 RawSize 为 0，入口在 `.svmp1`，具有 VMProtect 类虚拟化壳特征。它不适合通过反汇编逐函数“翻译”成 Rust；旧版只能作为行为参考。

### 2.2 已安装的 `MyPura 2.0.1`：Rust 重构版

安装位置：`%LOCALAPPDATA%\Programs\MyPura`。运行数据：`%LOCALAPPDATA%\MyPuraRuffle`。

| 文件 | 作用 | 二进制里的直接证据 |
|---|---|---|
| `aoqi-launcher.exe` | 启动器、侧栏、会话服务、任务编排 | Rust 编译器标记、`egui`、`tao`、`wry`；PDB 名 `aoqi_launcher.pdb`；日志源 `launcher/session/grind/material/strategy/myapi` |
| `aoqi_ruffle.exe` | 游戏引擎子进程 | `Ruffle/0.7.1`、`desktop client (Ruffle + egui + wry)`、`aoqi_ruffle.pdb`；日志源 `engine/host/resident` |
| `resources/overrides/start.swf` | 游戏入口 SWF 覆盖 | 22,921 字节；实为 DoSWF 保护的 `start.swf`，不应误当成应用 UI |
| `resources/runtime/cache-*.dat` | 222 个运行时缓存 | 魔数 `AOQIMOD7`，配合引擎里的 AOT/模块缓存逻辑 |
| `resources/pet/`、`victory.mp3` | 桌宠等附加资源 | 清单可读 |
| `README.txt` | 安装说明 | 明确写的是 WebView2、`aoqi-launcher.exe`、卸载后保留 `%LOCALAPPDATA%\MyPuraRuffle` |

新版两进程都含 Rust 标识和大量共享依赖字符串；从日志可确认启动器先拉起引擎，再附着其窗口。旧版数据目录 `%LOCALAPPDATA%\MuYing\MyAoQi` 会被迁移到 `%LOCALAPPDATA%\MyPuraRuffle`，日志中有 `data_migration`、`myaoqi_data_import`。

### 2.3 从设置与业务字符串看到的版本范围

`%LOCALAPPDATA%\MyPuraRuffle\settings.json` 的键能直接说明产品规模：

- 游戏：画质、帧率、窗口缩放、置顶、速度 1–10、简化战斗资源、背包/模型高清、排行榜/卡面/皮肤等。
- 桌宠：开关、缩放、位置。
- `daily_preset`：`rewards/tree/hunt/fossilGet/fossilSell/beast/wheel/sign/lucky/sweep/treasure/duel` 等日常项，以及次数、农场、骑行、训练、竞技场等参数。
- 策略与队列：`strategy`、`queue.stages/headless/notify/speak`、`auto_save_matched_replays`。
- 账号、面板页签、公告摘要、显示与渲染设置。

日志事件还覆盖：自动插件、挂机/刷取任务、策略上传、战斗观察/结果、材料读取、活动进度和窗口控制。可以判断它不只是“换皮浏览器”，还包含相当规模的游戏逻辑适配。

## 3. 新版总体架构

```mermaid
flowchart LR
    U[用户] -->|点击侧栏按钮| UI["aoqi-launcher.exe<br/>egui SidePanel"]
    UI --> PLAN[任务/队列/策略状态机<br/>Rust host-core]
    UI --> CFG[settings.json / 账号 / 日志]
    PLAN --> SESS["本机会话服务<br/>127.0.0.1 随机端口 HTTP"]
    PLAN --> API["外部业务 API<br/>登录、公告、策略等"]
    SESS -->|命令/事件| BRIDGE[游戏内 aoqi.my.compat 层]
    GAME["原版 SWF 模块<br/>+ 内存/ABC 补丁"] <--> BRIDGE
    BRIDGE <--> NET[游戏服务器]

    subgraph ENG["aoqi_ruffle.exe（Ruffle fork）"]
        RENDER["wgpu/DX12 + egui 渲染"]
        AVM["AVM2 解释/JIT + 补丁加载"]
        WV["wry / WebView2<br/>登录、验证码、支付"]
        BRIDGE
        GAME
        RENDER --- AVM --- GAME
    end

    UI -->|spawn + 环境/窗口信息| ENG
    WV -->|官网登录与 Cookie| SESS
```

### 3.1 启动器 `aoqi-launcher.exe`

- UI 使用 `egui`，二进制中明确出现 `SidePanel`、`TopBottomPanel` 等布局名。
- 渲染走 `wgpu`，日志里有 D3D12 适配器选择；这是 Rust 原生 UI，不是浏览器外壳。
- 负责配置、日志、账号、更新器、托盘、外部 API 客户端、任务调度、素材/战斗记录和本机会话服务。
- 本地 HTTP 使用 `127.0.0.1`，二进制紧邻出现 HTTP 响应模板和一组会话路由；日志确认 `session_server_started`、`bootstrap_served`、`poll_start`。
- `myapi` 客户端出现 `https://api.myfzofficial.cn`、`/login`、`/notice/*`、`/check`、`/cdk/*`、策略查询/上传等字符串；具体令牌和请求体不应从用户数据里复制。

### 3.2 引擎 `aoqi_ruffle.exe`

- 不是原版 Ruffle 黑盒，而是定制 fork：二进制自报 `Ruffle/0.7.1`，并带大量 `AOQI_*` 开关、`aoqi_ruffle` 模块名和 AOT/渲染优化。
- WebView2（经 `wry`/`tao`）用于官网登录、支付页、验证码等；引擎内嵌脚本会处理弹窗、登录页就绪和 Cookie。观测到的登录入口为 `account.100bt.com/game/auth/login.html?gameName=aoqi...`。
- 负责加载 SWF、运行 AVM2、处理资源、渲染、原生输入与游戏事件。它向启动器报告图形初始化、缓存拒绝、窗口位置、引擎阶段、宿主事件等。
- 启动器通过环境/会话标识把 `AOQI_SESSION`、`AOQI_WINDOW`、缓存目录等传给引擎。两进程间的底层“wire”细节在字符串中不完整，复刻时不必逐字节照搬。

## 4. 侧边指令到底如何实现

### 4.1 直接证据

启动器二进制里与本地会话紧邻的字符串（保留原拼接形态）：

```text
command/next
event/task_donepackage/sessionevent/task_progresscommand/done/blob/bootstrap
control/logincontrol/reload
bootstrap_servedexpired_or_used
bootstrap_refusedevent/bootstrap_startversion_loadedlogin_requested...
event/package_evolutionevent/battle_observed
event/battle_resultorigin_or_host
```

拆词后最可信的路由/消息名：

| 名称 | 可能职责 |
|---|---|
| `command/next` | 游戏侧取下一个待执行指令；与日志 `poll_start` 及二进制中的 `poll_superseded`、`holder_age_ms` 对应，像轮询/长轮询 |
| `command/done` | 游戏侧确认某条命令处理完 |
| `event/task_progress` | 上报任务进度 |
| `event/task_done` | 上报任务完成（成功或失败） |
| `event/package_evolution` | 资源/模块包变化 |
| `event/battle_observed`、`event/battle_result` | 战斗观察与结果回传 |
| `event/inventory_changed`、`event/bootstrap_start` | 背包变化、引导启动事件 |
| `package/session`、`blob/bootstrap` | 会话初始化所需的包或引导数据 |
| `control/login`、`control/reload` | 登录与重载控制；仅凭字符串不能确定严格方向 |

其他确定的同名日志：`activity_progress`、`settings_sent`、`settings_applied`、`material_changed`、`material_read`、`strategy_upload`、`auto_plugin.finished`。业务标识中还可辨认出 `task.start`、`task.cancel`、`queue.set`，以及 `daily.*`、`grind.prepare/run/reset/return/suicide/preset`、`activity.run/goto/special`、`package.*`、`formation.*` 等；这些字符串在二进制中连续存放，部分拆分有推断成分。

### 4.2 一次“一键日常”的完整时序

1. **生成意图**：用户勾选日常项并点击发送。egui 不直接操作游戏窗口，只产生强类型命令，例如 `TaskStart { tasks: [...] }`。设置里的 `daily_preset` 即计划输入。
2. **校验与入队**：Rust 宿主检查登录状态、是否有任务占用（字符串有 `not_logged_in`、`task_busy`、`invalid_game_state`、`no_login`、`no_window` 等），再放入队列。队列可暂停/停止；日志里的 `grind.record_started/task_failed` 等显示宿主还负责状态机和记录。
3. **下发**：游戏侧兼容层请求本机 `command/next`。宿主返回一条命令。示意：

   ```json
   {
     "id": "cmd-0007",
     "kind": "task.start",
     "tasks": [
       {"kind": "daily.hunt", "count": 3},
       {"kind": "daily.lucky"}
     ]
   }
   ```

4. **游戏内执行**：AVM2 内的兼容/补丁代码读取游戏单例、界面控制器或服务对象，调用游戏自身逻辑完成对应操作。例如出现过的补丁目标包括 `BattleService`、`BattleUI`、`NoLoadingBattle`、`FormationTipsSprite`，网络层替换名包括 `GameURLLoader`、`GameURLStream`、`ExternalBridge`、`GameSecurity`。它们既能隐藏/简化战斗，也能截获服务器下行数据，供自动挑战、策略和回放使用。
5. **进度回传**：执行中通过 `event/task_progress` 或更细的 `activity_progress/material_changed` 更新宿主；一个子步骤完成后用 `event/task_done`/`command/done` 结束。宿主据此刷新按钮、进度条、日志和下一次计划。
6. **战斗与策略支路**：收到 `battle_observed` 后记录/计算策略；完成后 `battle_result` 可存入回放，`strategy_upload` 上传策略；从父目录里 `222.json/233.json` 的结构看，它们正是保存下来的战斗结果类数据。

这是**拉取式命令总线**，不是 Rust UI 直接跨进程调用 ActionScript。这样做的优点是游戏侧可以控制执行节奏、一次只跑一条、天然支持长任务、断线重连和进度上报。

### 4.3 指令真正落地的地方：AVM2 兼容与补丁

Ruffle 引擎里出现了与补丁加载直接相关的字符串：

```text
<mypura-patch-v1></mypura-patch-v1>
Script patch has no verified target
Script patch source hash does not match official module
Invalid script patch ABC tag
aoqi.my.compat
```

启动器中的补丁/替换列表还出现“官方模块 URL 模式 → 替换文件”的相邻成对关系，例如：

```text
commonhud~*.swf        -> commonhud.abcpatch
common~*.swf           -> common_script.swf
loginservice~*.swf     -> loginservice.abcpatch
battleconfig~*.swf     -> battleconfig.abcpatch
loader~*.swf           -> loader.abcpatch
...
```

这说明核心自动化能力主要不是靠图像识别点击实现的：Rust 侧把官方 SWF/ABC 的指定脚本替换为带源哈希校验的补丁 ABC，或注入 `aoqi.my.compat` 兼容模块，从而在 VM 内拿到真实对象并改行为。引擎还保留 AS `ExternalInterface` 兼容桥，JS 侧出现 `__aoqiWindow`、`__aoqiStartupStage`、`onExtensionResponse`、`callASFromJS` 等名字。侧栏命令最终由这层桥接/补丁落到游戏对象上。个别操作是否额外配合原生输入，静态材料无法逐项判定。

> 证据边界：二进制能证明本地会话接口名、补丁机制、业务命令和事件名；不能证明每个 JSON 字段名及 HTTP 动词。复刻时建议自己定义干净协议，而不是声称逐字段还原了原协议。

## 5. 用 Rust 重写的推荐路径

### 5.1 技术选型

| 层 | 推荐 | 理由 |
|---|---|---|
| 侧栏/浮窗 | `eframe`/`egui` | 与原版同类；即时模式 GUI 适合密集按钮、状态刷新和覆盖层 |
| 异步运行时/本地服务 | `tokio` + `axum`（或 `hyper`） | 命令长轮询、事件上报、静态资源、WebSocket 都易实现 |
| 序列化/日志 | `serde` + `serde_json`、`tracing` | 与日志/配置/协议一致；日志必须做脱敏 |
| 登录/支付 WebView | `wry` + `tao`（或直接 `webview2-com`） | 复用系统 WebView2；注入登录页脚本、读 Cookie |
| 游戏运行时 | **fork Ruffle**（固定一个可构建的 git 版本） | 唯一现实地复用成熟 SWF/AVM2/渲染能力的路线 |
| Windows 集成 | `windows` crate | 窗口定位、置顶、托盘、输入转发、DWM/截图排除等 |
| 外部 HTTP | `reqwest` + `rustls` | 启动器已大量使用 HTTPS 客户端 |
| 更新/安装 | 自解压包或 `zip` + 签名校验 | 原版也是独立安装器 + 清单校验 |

不建议：

- 用 Tauri/WebView2 重写整个游戏界面：WebView2 不能直接跑 AS3/Flash，原版之所以上 Ruffle 就是因为这个。
- 从零实现 SWF/AVM2：工作量远超业务部分，且没有必要。
- 把旧版 VMProtect 壳硬逆成源码再翻译：成本高、维护差。

### 5.2 建议的工程布局

```text
aoqi-rust/
├── Cargo.toml                 # workspace
├── crates/
│   ├── protocol/              # Command/Event/Plan/Config 类型，UI 与 engine 共用
│   ├── host-core/             # 任务状态机、队列、策略、去重、错误分类
│   ├── session-http/          # 127.0.0.1 服务，鉴权 token，command/next 等
│   ├── ui/                    # egui SidePanel、各功能页、事件订阅
│   ├── launcher/              # main、engine 子进程、环境、托盘、更新
│   └── engine-host/           # Ruffle fork 外的轻量启动壳，或直接改 vendor/ruffle
├── vendor/ruffle/             # fork，不提交上游全量历史
├── patches/                   # ABC 兼容模块、生成脚本、源哈希清单
└── docs/
```

协议先定义清楚，UI 与 AVM 补丁都只依赖协议：

```rust
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Command {
    TaskStart { id: String, tasks: Vec<TaskSpec> },
    TaskCancel { id: Option<String> },
    QueueSet { stages: Vec<StageSpec> },
    Control { action: ControlAction },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GameEvent {
    Ready { player: PlayerSnapshot },
    TaskProgress { id: String, step: String, done: u32, total: u32 },
    TaskDone { id: String, code: i32, message: String },
    BattleObserved { result: BattleResult },
    InventoryChanged,
}
```

宿主维护待办队列，侧栏按钮只发消息：

```rust
// UI 线程（eframe update 内）
egui::SidePanel::left("functions").show(ctx, |ui| {
    if ui.button("一键日常").clicked() {
        let _ = cmd_tx.send(Command::TaskStart {
            id: next_id(),
            tasks: build_daily_tasks(&settings.daily_preset),
        });
    }
});
```

本机服务用一次性随机令牌认证，避免同机其它页面伪造命令。核心路由可先做成普通轮询，稳定后再改长轮询：

```text
GET  /command/next        -> 200 {命令} 或 204
POST /command/done        <- {id, ok, reason}
POST /event/task_progress <- {id, step, done, total}
POST /event/task_done     <- {id, code, message}
```

执行器放在游戏内兼容层，建议每个任务实现为显式状态机，而不是一条超长脚本：

```text
Idle -> LocatePanel -> OpenPanel -> DoStep -> WaitServer -> Verify ->
        (完成? ReportDone : 重试/回退/报错)
```

### 5.3 Ruffle fork 的改造清单（按依赖顺序）

1. **可构建基线**：固定 Ruffle 提交，确认 Windows x64、wgpu、音频、AVM2、`wry` 均能构建；先跑通现有 SWF。
2. **宿主外壳**：启动器拉起 Ruffle 进程；窗口嵌入或并排停靠；将缩放、帧率、置顶等配置映射到引擎参数。
3. **登录与持久化**：WebView2 打开官网登录页，处理弹窗/验证码回跳，保存 Cookie 并交给 SWF 网络栈；不要把用户 Cookie 当命令行明文传出。
4. **网络观察层**：在 `URLLoader/URLStream/Socket/XMLSocket` 或等价 Rust 网络入口加只读 tap，先把游戏包解码为事件；这是自动战斗、材料读取、掉线恢复的基础。
5. **游戏内兼容模块**：增加自有注入脚本/ABC 补丁，把“打开某面板、调用某服务、读取某字段”封装成少数稳定方法。原版用 `.abcpatch` 和源哈希；新项目也应做**模块版本/哈希校验 + 不匹配时禁用功能**。
6. **本地会话桥**：让游戏内兼容层轮询 `command/next`，上报进度；先只实现 `Ping`、`ReadIdentity`、一个只读日常查询，再接写操作。
7. **任务规划与 UI**：实现设置、队列、每个日常任务的 `TaskSpec`、取消、重试、日志脱敏；再逐个接战斗、刷关、策略上传。
8. **性能与附加功能**：AOT/缓存、简化特效、桌宠、托盘、自动更新、回放。它们可以后置，不应阻塞核心闭环。

### 5.4 分阶段里程碑

| 阶段 | 可验收结果 |
|---|---|
| M0 侦察夹具 | 可启动 Ruffle 打开原始 SWF；能记录游戏 URL、登录流程、SWF 模块清单和网络包样本 |
| M1 可玩壳 | Rust 启动器 + Ruffle 子进程 + WebView2 登录；配置能持久化；能正常进入游戏 |
| M2 总线 | UI 按钮 → 宿主队列 → 本机服务 → 一个自造测试 SWF/测试脚本 → 进度/完成事件回到 UI；进程重启可恢复队列 |
| M3 只读能力 | 玩家身份、背包/材料、日常可用状态、战斗结果 tap；日志与 UI 正确显示 |
| M4 日常自动化 | 先做 1–2 个最稳定的只读/简单任务（如签到、领奖），再做消耗型、战斗型任务；全程可取消、可去重 |
| M5 对战与挂机 | 策略模型、自动挑战、失败恢复、重连、回放；再扩展排队刷关和批量账号 |
| M6 产品化 | 安装/更新/回滚、签名与哈希校验、错误上报脱敏、性能开关、桌宠/托盘 |

难度不在侧栏：侧栏和本地总线 1–2 天可出原型；真正的大头是 **AVM2 兼容层、每个游戏玩法状态的逆向与回归**。官方 SWF 一更新，类名/字节码/协议都可能变，因此补丁校验和自动降级要一开始就设计。

## 6. 关键风险与边界

- **不要把静态字符串当完整协议**：日志对 `name/result/kind` 等字段做了 `[redacted]`。本方案给的是可证实的消息名与架构推断；精确字段需自己抓包/读 ABC。
- **不要依赖旧版壳**：VMProtect 虚拟化后的代码不可维护；新版 Ruffle 路线更接近长期可维护方案。
- **不要把“调用游戏自身对象”降级成屏幕点击**：后者分辨率/延迟/弹窗一变化就失效，也无法可靠读战斗状态。
- **补丁源哈希是双刃剑**：它防止乱打补丁，但官方模块更新时需重新生成补丁；必须为每个补丁记录目标模块 SHA/版本并准备禁用回退。
- **隐私**：`%LOCALAPPDATA%\MyPuraRuffle\engine\cookies.json`、账号配置和日志可能含登录态；复刻版必须加密/权限保护 Cookie，日志默认脱敏。
- **服务端依赖**：即使客户端完全重写，能做什么仍取决于官方游戏服务器接口与规则；本报告只说明客户端架构，不保证外部接口长期稳定。

## 7. 参考证据索引

| 结论 | 位置 |
|---|---|
| 已安装版本与文件 | `%LOCALAPPDATA%\Programs\MyPura\README.txt`、`release-manifest.json` |
| Rust/egui/wry/Ruffle | 两个 exe 的字符串与 PDB 名、`Ruffle/0.7.1`、`desktop client (Ruffle + egui + wry)` |
| 运行日志事件 | `%LOCALAPPDATA%\MyPuraRuffle\logs\launcher-*.jsonl` |
| 当前设置/任务项 | `%LOCALAPPDATA%\MyPuraRuffle\settings.json` |
| 本地会话 API 名 | `aoqi-launcher.exe` 字符串：`command/next`、`event/task_done`、`event/task_progress`、`command/done`、`package/session`、`blob/bootstrap`、`control/login`、`control/reload` |
| AVM2 补丁 | `aoqi_ruffle.exe` 字符串：`<mypura-patch-v1>`、`aoqi.my.compat`、`GameURLLoader`、`BattleService` 等 |
| 旧版依赖与壳 | `MyPro 3.5.0.exe` 导入表、节表 `.svmp*`，以及同目录 CEF/Qt/Flash DLL |
| 战斗数据 | `222.json`、`233.json` 顶层 `_cmd:"1019_1_0"` 与 `br/ir/or/win` 字段 |
