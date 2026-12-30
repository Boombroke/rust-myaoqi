# rust-myaoqi · 奥奇传说纯 Rust 引擎与超轻量客户端

> **100% 纯 Rust 重写（深度定制低配优化 Flash 引擎 + 单 GPU 1080P60 原生星蓝鎏金控制中心 + MyPura 2.0.1 全功能/文案对齐 + Win32 DPAPI 加密会话与 JobObject 内存守护）**，单文件绿色发布（`~29 MB`），彻底告别重型 Qt/CEF/Chromium 多进程，让 2-CU 低配核显轻薄本与高配独显主机都能稳定锁定 **1080P 60 FPS**。

---

## 核心特性

### 1. 深度定制纯 Rust Flash 引擎（基于 Ruffle `61a5b11b` 自研优化分支）
- **1080P60 丝滑渲染与低配兼容**：单 GPU 共享合成（`wgpu` + `egui` 零跨进程复制）、WGSL 1080P Catmull-Rom/CAS 锐化超分、Vulkan 优先自动回退 DX12/OpenGL/软件渲染，以及 4 档硬件自适应方案（`省电 / 流畅 / 高清 / 熄屏 0-FPS`）。
- **流式离屏混合 + 99.5% 硬件内联 + 真 LRU 纹理池**：广场与精灵背包内单叶 `Multiply / Add / Screen / HardLight / Overlay` 全部硬件内联零离屏，`CabTexturePool` 真 LRU 复用率达 `99.7%–100%`。
- **多核并发加载与三级持久化磁盘缓存**：解除上游 `10 KB/帧` 预加载限速（400× 提速），8 核后台并发解压 SWF（`.swfd`）+ 预解析 `DoABC` + Lyon 矢量预三角化（`.mshc`）+ 预解码位图（`.txc`），热缓存登录/切背包渲染峰值提速 **13×–19.5×**。
- **AVM2 热解释器内联与零延迟输入直显**：高频无错字节码内联、`desired_maximum_frame_latency = 1`、250 Hz 鼠标采样 + 点击/滚轮立即渲染直显（点击反馈 `< 6 ms`）。
- **原生 Win11 与安全架构**：`mimalloc` 按需提交全局分配器、Win11 `SegmentHeap + PerMonitorV2` Manifest、Windows **DPAPI** 账号级隔离加密会话（登完即毁临时浏览器进程，零明文凭据落盘）。

### 2. 原版 MyPura 2.0.1 自动化与智能功能全对齐（星蓝鎏金零 AI 味 UI）
- **一键日常（19 项完整覆盖）**：
  - 10 项日常资源与福利：`领取每日奖励`、`缤纷金豆树`、`星神猎取`、`化石场-获取化石`、`化石场-出售化石`、`购买大星元礼包`、`源兽之门`、`星轮探险`、`红钻-夺宝五连`、`全民斗技-随机积分`。
  - 9 项联盟日常：`联盟-签到`、`联盟-吉星高照`、`联盟-万兽堂扫荡`、`联盟-购买5钻石`、`联盟-购买金豆`、`联盟-提取无敌`、`联盟-捐赠无敌`、`联盟-捐赠10W经验果`、`联盟-训练营助力`。
  - 支持 `[全选 / 未完 / 清空]` 及原版参数：`农场最低期望`、`联盟-训练营`、`源兽之门`、`传说宝矿`、四色比例 `红:绿:黄:紫`。
- **全自动智能刷关队列**：
  - `全自动开始 / 重置进度 / 恢复断点`（支持崩溃检查点断点续跑）。
  - **零开销原生 AVM2 明文协议录制（`录制常规` / `录制重置`）**：在 `SocketClient.sendXtMessage` 层绕过 FlasCC 滚码加密直接捕获游戏内真实点击指令（未录制时零性能损耗）。
  - `一键送死`（内置原版「自动回血开启时防呆拦截」）、`挂机（无窗口 0-FPS）`、`系统提示`、`语音提示`、`自动补充灵骑`、`医院回血`。
  - **6 种智能停机条件**：`刷满次数`、`不限次数`、`胜利即停`、`存活条件（全活/全死）`、`特征条件（如 damage>=1000000 && crit>=3 && rounds<=3）`、`获得物品`。
- **战斗 · 进化 · 改模与外观**：
  - 战斗模式三档直切（`完整动画 / 精简加速 / 极速跳过`）+ `1x–10x` 引擎变速。
  - 原版进化与辅助开关：`自动回血`、`完整战斗特效`、`自动回溯原位`、`自动设置精英`、`继承同步背包码`、`稀有源兽提醒`、`背包 H5 模型`、`滚轮调整控件`、`战斗改模`、`背包改模`（支持改模规则编辑与导入/分享改模码）。
  - 10 款荣誉卡面预设、7 款形象卡预设、11 款官方阵型与加成说明、`读当前阵`（实时解析 `PJXExtension/2_2_10`）与 `一键布阵`（`PJXExtension/2_2_11`）。
  - 官方 `1019_1_0` 战斗战报分析器（回合行动明细、双阵营伤害、暴击/格挡/Buff 池统计）。
- **顶栏实用工具**：原生 AVM2 `消卡圈`（调用 `mmo.common.Loading.reset()/close()`）、一键截图、置顶、静音、全屏影院（`F11`）、三套主题配色（`星蓝鎏金 / 晴空琉璃 / 深海星夜`）与 `MyPura settings.json` 非敏感配置导入。

---

## 实测压测成绩（双 GPU 1080P60 实网长跑）

| 压测项目 | 显卡 / 配置 | 时长 | 帧率 (`disp_fps`) | 单帧耗时 (`Avg / P95 / P99`) | 内存稳态 | 结果 |
|---|---|---:|---:|---|---|---|
| **RTX 5070 实网多场景 + 自动化长跑** | HighQuality · 1080P60 · Vulkan | **300s (5 分钟)** | **`59.9 FPS`** | **`2.88 / 7.93 / 9.11 ms`** | 末分钟仅 `+15.7 MB`；VRAM 自动回落 `26.6 MB`；245 实时包 | **PASS** |
| **AMD 610M 2-CU 低配核显实网长跑** | Balanced · 1080P60 · Vulkan | **180s (3 分钟)** | **`60.0 FPS`** | **`2.62 / 7.47 / 8.32 ms`** | 末分钟 WS 反降 `-7.8 MB`（斜率 `+3.78 MB/min`）；VRAM `15.5 MB` | **PASS** |
| **`aoqi-cli soak-stress` 土豆机稳态压测** | Potato · 1080P60 · AMD 610M | **30s** | **`59.97 FPS`** | **`0.20 / 0.38 / 0.50 ms`** | `174.2 → 174.5 MB`（斜率 **`+0.05 MB/min`**）；1,801 解码包 / 23 轮日常 | **PASS** |

---

## 项目结构（13-Crate 模块化 Workspace）

```text
rust-myaoqi/
├── Cargo.toml                  # 根 Workspace（统一锁定依赖版本，薄 LTO 发布优化）
├── scripts/
│   ├── test.ps1                # 全 Workspace 单元与集成测试
│   └── build.ps1               # Release 单文件打包（含图标/Win11 Manifest/PE CheckSum/快捷方式）
├── vendor/ruffle/              # 深度定制的纯 Rust Flash 引擎源码（基于上游 61a5b11b，已剔除 170MB 测试 SWF）
├── h5/bridge.js                # 可选官方 H5 备用兼容桥
└── crates/
    ├── aoqi-protocol           # 强类型共享协议契约、19 项日常、6 种刷关停机条件、改模码与 Xt 编解码
    ├── aoqi-config             # settings.toml、硬件自适应调优、MyPura settings.json 非敏感配置迁移
    ├── aoqi-telemetry          # 敏感信息脱敏滚动日志、环形遥测曲线、有界 memory.csv
    ├── aoqi-win32              # JobObject、进程树清理、工作集整理、DWM 暗色圆角、DPAPI、通知与语音
    ├── aoqi-ipc                # 256-bit 随机令牌认证回环高速双向 IPC
    ├── aoqi-cache              # 无锁并发有界 LRU 磁盘资源缓存（替换浏览器慢速 IndexedDB）
    ├── aoqi-auth               # Windows DPAPI 加密会话与一次性官方登录器（登完 0 浏览器残留）
    ├── aoqi-compat             # 30+ ExternalInterface 宿主桥、AMF3/Xt PacketTap、SHA-256 补丁校验
    ├── aoqi-automation         # 19 项日常状态机、崩溃断点刷关队列、实网阵型解析、战报分析器
    ├── aoqi-supervisor         # MemoryGuard 状态机、滑动窗口熔断、多账号隔离启动管理
    ├── aoqi-ui                 # 星蓝鎏金 / 晴空琉璃 / 深海星夜原生控制中心（零 AI 味紧凑布局）
    ├── aoqi-engine             # 定制纯 Rust 1080P60 低配优化 Flash 引擎（wgpu + CAS + 0-FPS + AVM2 Hook）
    └── aoqi-app                # 主程序与工具（aoqi-client / aoqi-launcher / aoqi-cli / aoqi-mock-engine）
```

---

## 本地构建与测试（Windows 10 / 11）

前置依赖：Rust stable 工具链（GNU 或 MSVC target）。

```powershell
# 运行全部 13-Crate 单元测试与集成测试
.\scripts\test.ps1

# 或直接使用 cargo
cargo test --workspace

# 编译发布版并打包至 dist\aoqi-client.exe
.\scripts\build.ps1
```

---

## 隐私与合规声明

- 本项目**不内置任何账号密码或明文 Cookie**；登录走官方页面，会话由当前 Windows 用户的 **DPAPI** 加密隔离保存于本地 `dist/data/profiles/<account>/session.dpapi`（已被 `.gitignore` 严格忽略）。
- 仓库内不含任何游戏版权二进制或第三方闭源程序，所有游戏资源均由用户在运行时从官方服务器自行加载缓存。
