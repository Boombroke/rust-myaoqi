# rust-myaoqi · 奥奇传说纯 Rust 引擎与超轻量客户端

> **100% 纯 Rust 重写（深度定制多显卡自适应 Flash 引擎 + 720P–4K / 30–120 FPS 智能调优 + MyPura 2.0.1 八大主模块与全部子功能/文案 100% 对齐 + Win32 原生零高危调用与 DPAPI 加密会话）**，单文件绿色发布（`~29.7 MB`），彻底告别重型 Qt/CEF/Chromium 多进程，无论 Intel/AMD 核显轻薄本还是 NVIDIA/AMD 高配独显主机都能稳定丝滑畅玩。

---

## 核心特性

### 1. 多显卡自适应 & 720P–4K / 30–120 FPS 纯 Rust Flash 引擎（Wave 14–20 深度重构）
- **全品牌显卡自动适配（Intel / AMD / NVIDIA / 软件回退）**：
  - 自动识别 **Intel HD/UHD/Iris Xe/Arc**、**AMD Radeon 610M/680M/780M/Vega/RX**、**NVIDIA GTX/RTX** 及软件渲染（WARP），并结合 Win32 `EnumDisplaySettingsW` 自动读取当前显示器分辨率与刷新率；
  - 非回退阶段严格跳过软件模拟设备，优先选用真实硬件 GPU（Vulkan 优先自动回退 DX12/OpenGL/软件），Intel/AMD 统一内存核显强制启用紧凑型 4–12 MB GPU 内存块，防旧版驱动爆显存/超额颜色附件崩溃。
- **五档分辨率 × 五档帧率自适应引擎**：
  - 分辨率：`自动 / 720P (1280×720) / 1080P (1920×1080) / 2K (1440P) / 4K (2160P)`；
  - 帧率：`自动 / 30 帧 (省电) / 60 帧 (流畅) / 90 帧 (高刷) / 120 帧 (电竞)`；
  - **三模式 WGSL 后处理管线**：1:1 CAS 锐化 / 5-tap Catmull-Rom 双三次超分（720P→1080P）/ **4-tap SSAA 超采样降采样**（2K/4K→1080P 抗锯齿）；4K 下按 GPU 档位自动保护 MSAA 显存，高刷自动切 `Mailbox/Immediate` + `400 µs` 亚毫秒帧同步；
  - **自动化智能省电降频（`automation_eco_throttle`）**：日常/刷关/活动后台挂机失焦自动降至 15 FPS（低配机前台自动 30 FPS，高配机满速 60–120 FPS），丝毫不影响 Xt 协议与自动化吞吐。
- **次世代 wgpu Vulkan 渲染管线 + AVM2 超频 + 微秒增量 GC**：
  - 4× MSAA & 1× 零拷贝直解、Storage-Buffer 8,192 变换 12× 单块合批（`ch=1.0`）、GPU `MeshBufferArena` 共享页（Vulkan 分配数 `-69% ~ -87%`）、2,048-Quad 静态图集/文本合批、100% 硬件内联混合（`off0`）、人群 CAB 轮询限流；
  - AVM2 双层分层编译 + 16 条融合超指令 + 4 条单态内联缓存（IC）；墙钟微步时间片 GC（最大停顿 `63.1ms → 1.8–4.5ms`，`-93.7%`）；惰性 `DefineShape` 解码省内存 **`-242 ~ -352 MB`**；多核并发 `.swfd/.mshc/.txc` 三级磁盘热缓存。
- **原生 Win11 与零高危安全架构**：
  - `mimalloc` 按需提交全局分配器、链接期原生嵌入单份 Win11 `SegmentHeap + PerMonitorV2 + asInvoker` Manifest（零编译/链接警告、零链接后 PE 篡改、合法 PE CheckSum）；
  - 系统通知与语音播报 100% 改用原生 Win32 `Shell_NotifyIconW` 与 COM SAPI `ISpVoice`（**彻底清除 `powershell.exe -WindowStyle Hidden` 进程调用**，Windows Defender 静态扫描 `0 threats`）；
  - Windows **DPAPI** 账号级隔离加密会话，登完即毁临时浏览器进程，零明文凭据落盘。

### 2. 沉浸无描边游戏主窗 + 独立分离原生辅助控制窗（MyPura 2.0.1 八大模块 100% 对齐）
- **沉浸无边框游戏主窗（`1152×710`，精准 `960:560` + 38px 极简顶栏）**：游戏画面左右下三边 0 像素边距、**零 UI 描边**、纯黑无边框无缝铺满（同时通过 Windows 11 `DWMWA_COLOR_NONE` 隐藏系统外框描边），仅保留顶部精简工具栏（`刷新 / 声音 / 消卡圈 / 置顶 / 无窗口(0-FPS) / 截图 / 主题 / 辅助工具(F2) / 全屏(F11)`），带来原生桌面游戏般的沉浸体验。
- **独立分离原生自动化控制窗（`奥奇传说 · 辅助控制台`）**：同进程共享 GPU 设备（零额外进程与 IPC 延迟），点击顶栏「辅助工具」或按 `F2` 自动吸附在游戏右侧展开（支持自由拖拽至副屏；关闭辅助窗仅隐藏不退出游戏，隐藏时 0 GPU 占用）。采用固定实体滚动条轨道与严格 4×2 网格宽度锁定，**八大功能页任意切换 `0.0 px` 零变形、零抖动**：
1. **设置**：画面与帧率（硬件识别、一键按配置自动优化、720P–4K、30–120 FPS、MSAA、渲染后端、CAS/帧插值/轻量化/动态防掉帧/自动化降频）+ 战斗设置（三档战斗模式、`1x–10x` 变速、热键）+ 进化设置 + 外观与其它设置（10 款荣誉卡面 / 7 款形象卡）+ 缓存与账号管理（多账号切换、MyPura `settings.json` 一键导入）。
2. **资源**：`资源面板`（6 大分类：装备/星神/皮肤/道具/精灵/称号，实时过滤检索）+ `变动日志`（实时增减追踪与 CSV 导出）+ `养成与兑换`（养成缺口检查 + 11 大商店 42 项官方商品直兑）。
3. **日常**：
   - `活跃`：完整 19 项官方日常 + 联盟日常，`预选 / 全选 / 全不选 / 设为预选`、`进服自动项目`、`联盟-捐赠无敌` 二次确认防误操作 + 全部原版参数（农场最低期望、训练营、源兽之门、传说宝矿、四色比例 `红:绿:黄:紫`）；
   - `宝库`：超能宝库 14 种探索模式一键执行；
   - `熔炉`：19 种传说石三槽位合成及原版配方严格校验。
4. **刷关**：
   - `单关刷关`：原生 AVM2 明文协议 `录制常规 / 录制重置`、`发送重置`、`医院回血`、`时空龙尊 1–3 组重置`、`回到上次挑战`、`一键送死`（含原版自动回血开启防呆拦截）、`无窗口(0-FPS)`、`系统提示`、`语音提示`、`自动补充灵骑` 及 6 种停机条件；
   - `刷关队列`：首次使用风险提示 + 多关队列崩溃断点续跑；
   - `战斗回放`：官方 `1019_1_0` 战报解析器（回合明细、双阵营伤害、暴击/格挡/Buff 统计）。
5. **活动**：`精灵`（精灵专属挑战目录）+ `周活`（本周热门活动直达）+ `特殊活动`（砸金蛋 / 访客福袋 / 排位脚本含传说段位公平竞技拦截 / 星神猎取 / 聊天红包监听）。
6. **阵容**：`阵型解析`（3×3 九宫格可视化预览、11 款官方阵型、读当前阵 `PJXExtension/2_2_10`、一键布阵 `2_2_11`、连战布阵）+ `阵型管理 & 背包码管理` + `攻略封印`。
7. **剧情**：实时同步服务器 `TaskExtension 6_0` 剧情任务（实测同步 463 项）、关键词检索、5 种状态筛选（`全部 / 未完成 / 进行中 / 已完成 / 已放弃`）、`勾选未完成 / 取消全部勾选 / 执行已选剧情 / 单条推进`。
8. **其它**：改模系统（`战斗改模 / 背包改模 / 同步改模通灵兽 / MYMODEL 合并或全覆盖导入 / 分享改模码`）、灵骑充能（`1 / 10 / MAX`）、源兽转换、往期活动与绝版服饰（钻石消费二次确认）、联盟成员战力排行、多多号查询及高级诊断开关。

---

## 实测压测成绩（多显卡 · 720P–4K · 30–120 FPS · 实网长跑）

| 压测项目 | 显卡 / 配置 | 分辨率 / 帧率目标 | 实测帧率 (`disp_fps`) | 单帧工作耗时 (`Avg / P95 / P99`) | 内存稳态与核心指标 | 结果 |
|---|---|---|---:|---|---|---|
| **Wave 21 八大模块全功能实网验收** | AMD Radeon 610M 2-CU 核显 (`Auto`) | `1080P` · `60 FPS` | **`59.9–60.1 FPS`** | **`1.28–1.85 / P95 3.39–5.10 ms`** | 实网 463 条剧情、135 包、活跃 30、奇迹阵解析；GPU 纹理仅 `6.8 MB` | **PASS** |
| **低配核显省电实网全屏** | AMD Radeon 610M 2-CU (`Potato`) | `720P` · `30 FPS` | **`30.1 FPS`** | **`2.29 / P95 3.77 ms`** | 内部 `1235×720` 双三次超分；斜率 **`+0.00 MB/min`** | **PASS** |
| **独显 2K 高刷实网全屏** | RTX 5070 (`HighQuality`) | `1440P (2K)` · `90 FPS` | **`90.0 FPS`** | **`1.79 / P95 8.14 ms`** | 原生 `2468×1440` `eff_q=high`；斜率 **`+0.00 MB/min`** | **PASS** |
| **独显 4K 电竞实网全屏** | RTX 5070 (`HighQuality`) | `4K (2160P)` · `120 FPS` | **`119.3 FPS`** | **`2.03 / P95 11.02 ms`** | `3704×2160` 4-tap SSAA 降采样；斜率 **`+0.00 MB/min`** | **PASS** |
| **RTX 5070 实网 5 分钟长跑** | HighQuality · 4× MSAA · Vulkan | `1080P` · `60 FPS` | **`59.9 FPS`** | **`2.88 / 7.93 / 9.11 ms`** | 末分钟 `+15.7 MB`；VRAM 回落 `26.6 MB`；`off0` 零离屏 | **PASS** |
| **AMD 610M 实网 3 分钟长跑** | Balanced · 1080P60 · Vulkan | `1080P` · `60 FPS` | **`60.0 FPS`** | **`2.62 / 7.47 / 8.32 ms`** | 末分钟 WS 反降 `-7.8 MB`；单帧单 Pass (`ch=1.0`) | **PASS** |
| **`aoqi-cli soak-stress` 土豆机 30s** | Potato · AMD 610M | `1080P` · `60 FPS` | **`59.97 FPS`** | **`0.13 / 0.21 / 0.29 ms`** (`Max 0.70ms`) | `166.1 → 166.5 MB`（斜率 **`-0.03 MB/min`**）；1,801 解码包 / 27 轮日常 | **PASS** |

---

## 项目结构（13-Crate 模块化 Workspace）

```text
rust-myaoqi/
├── Cargo.toml                  # 根 Workspace（统一锁定依赖版本，薄 LTO 发布优化）
├── scripts/
│   ├── test.ps1                # 全 Workspace 13-Crate 单元与集成测试
│   ├── build.ps1               # Release 单文件打包（链接期原生资源 + 可选 Authenticode 签名 + 快捷方式）
│   └── sign-local.ps1          # Authenticode 代码签名脚本（支持 PFX 正式证书或本机自签证书）
├── vendor/ruffle/              # 深度定制的纯 Rust Flash 引擎源码（基于上游 61a5b11b，已剔除 170MB 测试 SWF）
├── h5/bridge.js                # 可选官方 H5 备用兼容桥
└── crates/
    ├── aoqi-protocol           # 共享协议契约、MyPura 8 模块目录（42 商店/19 传说石/14 宝库/活动/服饰/阵型/改模码）
    ├── aoqi-config             # settings.toml、Intel/AMD/NVIDIA 硬件分级、显示器检测、MyPura settings.json 迁移
    ├── aoqi-telemetry          # 敏感信息脱敏滚动日志、环形遥测曲线、有界 memory.csv
    ├── aoqi-win32              # JobObject、DWM 暗色圆角、DPAPI、原生 Shell_NotifyIconW 通知与 COM SAPI 语音
    ├── aoqi-ipc                # 256-bit 随机令牌认证回环高速双向 IPC
    ├── aoqi-cache              # 无锁并发有界 LRU 磁盘资源缓存（替换浏览器慢速 IndexedDB）
    ├── aoqi-auth               # Windows DPAPI 加密会话与一次性官方登录器（登完 0 浏览器残留）
    ├── aoqi-compat             # 30+ ExternalInterface 宿主桥、AMF3/Xt PacketTap、SHA-256 补丁校验
    ├── aoqi-automation         # 19 项日常、实时资源变动与 CSV、联盟战力排行、刷关断点队列、战报分析器
    ├── aoqi-supervisor         # MemoryGuard 状态机、滑动窗口熔断、多账号隔离启动管理
    ├── aoqi-ui                 # 星蓝鎏金 / 晴空琉璃 / 深海星夜原生控制中心（MyPura 8 模块 100% 对齐）
    ├── aoqi-engine             # 多显卡自适应纯 Rust 720P–4K / 30–120 FPS Flash 引擎（wgpu + SSAA/CAS + AVM2 Hook）
    └── aoqi-app                # 主程序与工具（aoqi-client / aoqi-launcher / aoqi-cli / aoqi-mock-engine）
```

---

## 本地构建、测试与消除 Windows「危险提醒 / SmartScreen」指南

前置依赖：Rust stable 工具链（GNU 或 MSVC target）。

```powershell
# 运行全部 13-Crate 单元测试与集成测试
.\scripts\test.ps1

# 编译发布版并打包至 dist\aoqi-client.exe（零编译/链接警告，无高危调用）
.\scripts\build.ps1
```

### 如何彻底消除 Windows SmartScreen「未知发布者 / 危险提醒」？
程序本身已彻底清理所有杀软启发式高危行为（已移除所有隐藏 PowerShell 调用，改用纯 Win32 API；PE CheckSum 合法；Windows Defender 扫描 `0 threats`）。Windows 11 双击新编译的未签名 `.exe` 时弹出「Windows 已保护你的电脑」属于系统对**未签名二进制的云端信誉拦截（SmartScreen）**，可按场景规范消除：

1. **个人电脑自用（免费、立即可用）**：
   ```powershell
   # 生成本机代码签名证书并对 dist\aoqi-client.exe 签名，同时导出公钥证书
   .\scripts\sign-local.ps1 -CreateLocalDevCert
   ```
   随后双击导出的 `dist\AoqiRustPura-LocalCert.cer`，通过 Windows 证书导入向导安装到当前用户的「受信任的根证书颁发机构」与「受信任的发布者」即可消除本机提示。
2. **面向所有用户公开发布（任何 Windows 10/11 电脑零提醒）**：
   - 使用 **Microsoft Azure Trusted Signing（微软官方可信签名，即刻获得 SmartScreen 信誉）** 或 **EV/OV 代码签名证书**，构建时传入 PFX 即可自动完成 SHA-256 签名与 RFC3161 时间戳：
     ```powershell
     .\scripts\build.ps1 -SignPfxPath "C:\path\to\codesign.pfx" -SignPfxPassword "<密码>"
     ```
   - 或打包为 **MSIX 上架 Microsoft Store**；同时可将正式版提交至 Microsoft Security Intelligence、360、火绒软件白名单以消除国内安全软件误报。

---

## 隐私与合规声明

- 本项目**不内置任何账号密码或明文 Cookie**；登录走官方页面，会话由当前 Windows 用户的 **DPAPI** 加密隔离保存于本地 `dist/data/profiles/<account>/session.dpapi`（已被 `.gitignore` 严格忽略）。
- 仓库内不含任何游戏版权二进制或第三方闭源程序，所有游戏资源均由用户在运行时从官方服务器自行加载缓存。
