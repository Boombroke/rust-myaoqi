# rust-myaoqi

Windows 桌面客户端，使用 Rust、仓库内的 Ruffle 分支、wgpu 和 egui。游戏主窗口负责播放 SWF，F2 打开独立辅助窗口，F11 切换全屏。播放器兼容性仍依赖具体 SWF 版本、登录流程和服务器返回的数据。

## 当前状态

八个模块的实现、已验证行为和未闭环项目见 [逐项验收表](PURA_PARITY.md)。原版对照材料包括 MyPura 2.0.1、MyPro 发布目录和两份本地战报。没有原版源码，也没有覆盖全流程的实服回执。仓库中的旧方案、命令名称和静态商品表均不能单独证明当前版本可用。

- 收到游戏登录请求后，在主窗口内使用 WebView2 加载百田官方页面。可选“完整页面”查看整个官方页面，取消后可在标题画面重新登录。登录组件不保存密码，客户端按账号用 Windows DPAPI 保存会话。影片请求打开外部页面时，先检查地址并显示来源域，等待用户确认。
- 主窗口维护账号列表。每个账号单独保存任务、队列断点、阵型、回放和缓存。同一账号已有实例运行时，第二个实例会提示冲突。
- 日常、剧情和刷关互斥。确认消耗前核对数量与对象。若显示“超时”或“结果未知”，先在游戏内核对，避免重复提交。
- 本地预览、导入、CSV 导出与回放分析均能独立使用。进化支持同步本地背包码和回位预览。普通背包按服务器返回的精灵实例顺序保存，应用或清空后会再次读取核对。

## 本轮功能入口

| 功能 | 操作与限制 |
| --- | --- |
| 设置 → 领取或进化后自动设置精英 | 打开开关后开始监听，等背包及仓库读取完成。每次只监听 15 分钟内的一次标准领取或进化，记录实例并回读精英标志。未识别的活动不自动处理 |
| 设置 → 背包 H5 高清立绘 | 保存后重新加载精灵。优先使用官方 H5 清单内能匹配的背景层，缺少版本时尝试同编号的官方图片，保留原 Flash 动画。缺图时沿用原素材 |
| 其它 → 战斗场景与背包高清立绘 | 选择本机 PNG 或 JPEG，保存后重新加载游戏。只改变兼容的背景图层，点击还原并保存后重新加载即可撤销 |
| 活动 → 特殊活动 → 排位赛 | 先在游戏中打开排位主面板并设置守阵。默认周活跃 100 停止，可选 150，两种模式最多 10 场。仅按场数模式最多 2 场。保留主面板，按提示关闭额外奖励窗口。平局按双方存活数和周活跃核对。停止自动操作后须自行接管进行中的比赛 |
| 刷关 → 检查灵骑次数 | 在游戏中打开灵骑面板并刷新，选定目标。勾选耗尽时自动充能并设置本轮上限。开始前核对消耗，按份扣除经验和未培养卡牌，不使用钻石。断线后授权失效 |

## 实服检查

登录前若看到“游戏暂未开放”，表示加载器收到了官方休息画面。用“重新检查”重新载入。没有进入服务器时无法判断战斗、领奖或兑换是否可用。

需要记录帧间隔时，可在启动客户端前设置环境变量 `AOQI_FRAME_PACING=1`。用 scripts/export-frame-pacing.ps1 指定 -Log 和 -Output，从日志提取帧率、帧间隔和停顿计数。导出的每行是最近 5 秒的滚动窗口，不能累加。主窗口提交与 SWF 真实重绘分别计数。connected 与 login_ui 分别表示连接状态与登录界面，不能单凭 Ready 判断已进服。悬停主窗口标题也可查看统计。

## 构建与验证

需要 Rust 稳定工具链、Windows GNU 目标及 MinGW-w64，源码依赖位于 `vendor/ruffle`。本机脚本使用仓库旁的 `.cargo`、`.rustup` 和 `tools/winlibs`。离线构建须事先准备依赖缓存。使用全局工具链时，从仓库根目录执行以下命令。

```powershell
$loader = .\scripts\webview-loader.ps1
$env:PATH = "$loader;$env:PATH"
cargo test --workspace --locked --offline --target x86_64-pc-windows-gnu
cargo build --release --locked --offline --target x86_64-pc-windows-gnu -p aoqi-app --bin aoqi-client --bin aoqi-cli
.\scripts\webview-loader.ps1 -Destination .\target\x86_64-pc-windows-gnu\release
.\scripts\check-ui.ps1 -Profile release -Theme dark
```

系统需安装 Microsoft Edge WebView2 运行时。GNU 发行包中请将 `WebView2Loader.dll` 与 `aoqi-client.exe` 放在同一目录。可执行文件位于 `target/x86_64-pc-windows-gnu/release/`。可传入 `--root <目录>` 指定独立运行目录。使用 `scripts/build.ps1` 前请检查其打包清理和快捷方式逻辑。

## 数据和升级

安装根目录的 `settings.toml` 记录主实例的账号列表和当前配置。账号数据在 `data/profiles/<账号标识>/`。日志在 `logs/`，资源导出按账号分目录。升级前备份原有配置和数据。旧版共享目录中的阵型、战报和断点可能属于不同账号，不会自动分配到新账号。可通过“阵容”导入已确认归属的阵型 JSON，在“刷关 → 战斗回放”中打开旧战报。请勿直接沿用来源不明的队列断点。

实服验证需要由账号所有者登录，使用有权限的测试环境。请勿提交个人战报、会话、运行日志或含账号信息的截图。

## 源码入口

| 目录 | 主要职责 |
| --- | --- |
| [aoqi-app](crates/aoqi-app/src/bin) | 主程序、窗口生命周期、账号切换、命令调度、CLI |
| [aoqi-ui](crates/aoqi-ui/src) | 顶栏、舞台、八个模块和交互测试 |
| [aoqi-engine](crates/aoqi-engine/src) 与 [aoqi-cache](crates/aoqi-cache/src) | SWF 运行、渲染、加载与缓存 |
| [aoqi-automation](crates/aoqi-automation/src) 与 [aoqi-protocol](crates/aoqi-protocol/src) | 状态机、回包归类、战报与数据定义 |
| [aoqi-win32](crates/aoqi-win32/src) | Windows 对话框、通知与窗口能力 |
