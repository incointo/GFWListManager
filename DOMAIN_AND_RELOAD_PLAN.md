# 域名自动去除 www. 与规则自动生效开发规划

**目标**　针对用户反馈的两项核心体验问题——① 勾选「包含子域」时未自动去除 `www.` 前缀导致根域与兄弟子域无法命中；② 同步规则到 v2rayN 后服务不会自动重启导致规则无法即时生效——完成代码与机制层面的核实分析，并制定系统化、安全且与 `TARGET_RULE_CRUD_PLAN.md` 兼容的演进规划。

**基线版本**　基于 `v0.2.0`（`V2RAYN_SYNC_PLAN.md`），可与 `TARGET_RULE_CRUD_PLAN.md` 协同实施。

---

## 一、问题核实与根因分析

### 问题 1：勾选「包含子域」时未去除 `www.`（已确认存在）

- **现状表现**：在「添加域名」或「批量粘贴」中输入 `https://www.asmr.one/works` 并勾选「包含子域」时，输入预览与保存结果为 `www.asmr.one · 包含子域`（写入 `domain:www.asmr.one`），导致根域名 `asmr.one` 以及 `api.asmr.one`、`cdn.asmr.one` 等兄弟子域均无法命中该规则。
- **代码根因**：
  1. [domain.rs](src-tauri/src/domain.rs#L62-L133) 中的 `normalize_domain` 仅提取 URL 的主机名并执行去尾点、小写化、Punycode 归一化与合法性校验，不会判断或剥离 `www.` 前缀。
  2. [domain.rs](src-tauri/src/domain.rs#L135-L154) 中的 `preview_inputs` 直接将 `normalize_domain` 返回的主机名与 `MatchKind::Suffix` 组合成 `Entry`，缺少基于公共后缀列表（Public Suffix List）的安全主域判断。

### 问题 2：同步后服务不会自动重启导致规则不生效（已确认存在）

- **现状表现**：点击「同步到 v2rayN」后，虽然数据已成功写入数据库，但正在运行的代理流量不会立即切换，必须手动切回 v2rayN 界面点击「重启服务」或按 `F5` 后才能生效。
- **代码根因**：
  1. [v2rayn_profile.rs](src-tauri/src/v2rayn_profile.rs#L175-L222) 仅通过 SQLite 事务更新 `guiConfigs/guiNDB.db` 的 `RoutingItem` 表，随后在构造快照时固定返回 `RuntimeStatus::Pending`。
  2. [main.ts](src/main.ts#L355-L362) 仅将 `RuntimeStatus::Pending` 渲染为「请在 v2rayN 点击『重启服务』或按 F5，重新生成内核配置」的提示文案，既没有自动触发服务重载，也没有读取运行配置进行验证。
- **上游机制约束（已核实）**：
  - **v2rayN 7.25.6 约束**：v2rayN 不会主动监听 `guiNDB.db` 的外部修改；公开 CLI 参数及本地接口均不提供重载内核配置的能力；全局热键 `EGlobalHotkey` 也仅包含显示窗口与系统代理切换，不含「重启服务」。
  - **sing-box 1.14.4 约束与能力**：在 Windows 上，sing-box 的 Clash API 不支持动态重载整份 `config.json`，也没有 POSIX `SIGHUP` 热加载机制；但 **sing-box 原生支持监听本地 `rule_set` 文件变更并自动热重载**（本机 1.14.4 已在 `PLAN.md` 记录验证通过）。
  - **Windows 权限约束**：当 v2rayN 启用 TUN 模式时，主程序及内核常以管理员权限运行；普通权限的本应用受 Windows UIPI 与进程权限隔离限制，无法直接强关或向高权限 v2rayN 窗口发送按键。

---

## 二、问题 1 开发方案：包含子域时安全去除 `www.` 与主域识别

### 1. 引入离线 Public Suffix List 安全校验

- 在 `src-tauri/Cargo.toml` 引入纯离线公共后缀库（如 `psl` crate，内置 Mozilla Public Suffix List，零网络请求）。
- 严格区分「有效可注册域名（eTLD+1 及其子域）」与「公共后缀（Public Suffix）」：
  - 示例：`www.asmr.one` 去掉 `www.` 后为 `asmr.one`，其可注册根域存在且本身不是公共后缀 → **允许自动去除 `www.`**。
  - 反例：`www.co.uk`、`www.com.cn`、`www.github.io` 去掉 `www.` 后会变成公共后缀（`co.uk`、`com.cn`、`github.io`） → **严禁剥离 `www.`**，防止误将整个公共后缀纳入代理。

### 2. 规范化与预览交互设计

- **精确匹配模式（未勾选「包含子域」）**：
  - 始终保持原始主机名不变（例如 `https://www.asmr.one/works` → `www.asmr.one · 精确匹配`），不去除 `www.`。
- **包含子域模式（勾选「包含子域」）**：
  - 在添加/批量粘贴弹窗中，「包含子域」复选框下方新增子选项：**「自动去掉 `www.` 前缀」（默认勾选）**。
  - 当该子选项开启且主机名以 `www.` 开头时，若剥离 `www.` 后仍为 PSL 认可的有效可注册域名，则自动转为去 `www.` 的域名（`www.asmr.one` → `asmr.one`）。
  - **透明预览反馈**：在 `BatchPreview` 返回结构中增加调整提示列表 `adjustments: Vec<DomainAdjustment>`（包含 `line`、`original_host`、`normalized_host`、`reason`）。前端输入预览区明确展示「已自动去掉 `www.`：`www.asmr.one` → `asmr.one`」，避免用户误以为输入丢失；若用户确实只想代理 `www.` 及其下级子域，取消勾选「自动去掉 `www.` 前缀」重新预览即可。
- **非 `www.` 子域（如 `api.asmr.one`）的可选建议**：
  - 不做静默截断，仍按用户输入保留 `api.asmr.one`。
  - 后端可基于 PSL 计算安全的 `suggested_root`（如对 `api.asmr.one` 给出 `asmr.one`；对 `user.github.io` 给出 `user.github.io` 或不提示跨根截断），前端在预览区提供一键「改为主域 `asmr.one`」按钮供用户自愿切换。

### 3. 涉及改动

- `src-tauri/Cargo.toml`：新增离线 PSL 依赖（如 `psl`）。
- `src-tauri/src/domain.rs`：新增 `PreviewOptions { match_kind, strip_www }`、`DomainAdjustment` 与 `suggested_root` 计算函数，扩展 `BatchPreview` 结构，补充 `www.asmr.one`、`www.co.uk`、`www.github.io`、精确模式保留 `www.` 等单元测试。
- `src-tauri/src/lib.rs`：扩展 `preview_inputs` 命令接收 `strip_www: Option<bool>`（默认 `true`）。
- `index.html`、`src/main.ts`、`src/styles.css`：增加「自动去掉 `www.` 前缀」复选框（仅在勾选「包含子域」时启用/展示），在预览区渲染调整说明与可选主域建议按钮。

---

## 三、问题 2 开发方案：规则自动生效与运行态验证（双轨方案）

针对 v2rayN 7.25.6 与 sing-box 1.14.4 的真实运行机制，设计**「免重启热重载（首选） + 可控重启 v2rayN（通用兜底） + 运行态只读闭环校验（必备）」**三层方案。

### 方案 A（推荐首选，零重启真热重载，面向 sing-box 内核）

结合直连 SQLite 与 sing-box 原生 `rule_set` 文件监听能力，彻底避免每次改域名都重启代理服务：

1. **一键开启自动热重载**：
   - 在已连接 v2rayN 面板提供「启用免重启热重载（sing-box）」引导与一键配置动作。
   - 后端在 SQLite `BEGIN IMMEDIATE` 事务中操作当前 GFW 方案：
     - 将本地 `personal-proxy.json` 与映射文件 `v2rayn-rulesets.json` 写入应用数据目录（若方案原有的 `CustomRulesetPath4Singbox` 已指向其他映射文件，先读取并无损合并、检查 `tag` 冲突后再写回，绝不覆盖用户已有自定义映射）。
     - 在当前 GFW 方案的 `CustomRulesetPath4Singbox` 列写入映射文件路径。
     - 在 `RuleSet` 的第一条生效 `geosite:gfw` 规则之前，自动插入或复用一条引用 `geosite:personal-proxy`（`OutboundTag: "proxy"`、`RuleType: 0`、`Enabled: true`）的规则行，同时将当前个人域名同步写出到 `personal-proxy.json`。
2. **仅首次绑定需重启一次 v2rayN**：
   - 首次开启后，用户只需在 v2rayN 重启一次服务（或通过方案 B 辅助重启），使 `binConfigs/config.json` 挂载该本地 `rule_set`。
3. **此后每次增删改毫秒级热生效**：
   - 后续所有添加、编辑、删除与恢复操作，通过同目录原子替换更新 `personal-proxy.json`。运行中的 `sing-box` 自动监听文件变更完成热重载：**不断开现有连接、无窗口闪烁、完全绕开 TUN 管理员权限（UIPI/UAC）隔离限制**。

### 方案 B（通用 / 兜底方案：安全重启 v2rayN 服务）

适用于直接修改 `RuleSet`（即 `TARGET_RULE_CRUD_PLAN.md` 的原地 CRUD 模式）、使用 Xray 内核、或方案 A 首次开启热重载后的初始化挂载：

1. **精准进程定位**：
   - 新增进程管理模块，通过 Windows API 枚举运行中的进程并校验完整可执行文件路径，仅匹配当前已连接目录的 `<folder>\v2rayN.exe`（绝不误杀其他路径或同名无关进程）。
2. **同权限优雅重启**：
   - 发送标准窗口关闭消息（`WM_CLOSE`）通知目标 `v2rayN.exe` 优雅退出，让其自行清理系统代理、关闭内核子进程并落盘配置；轮询等待进程退出与文件锁释放（带超时上限，例如 8s）。
   - 确认完全退出后，以原工作目录启动 `<folder>\v2rayN.exe`，由 v2rayN 自行读取最新 `guiNDB.db`、重新生成 `binConfigs/config.json` 并拉起内核。
3. **管理员权限（TUN 模式）受限处理**：
   - 若检测到目标 `v2rayN.exe` 运行在更高权限（普通进程调用关闭返回 `ERROR_ACCESS_DENIED`），**不尝试任何绕过**，而是向用户清晰展示原因与三个选项：
     1. 切换启用方案 A（免重启热重载，无需关闭高权限 v2rayN）；
     2. 由用户确认后通过系统标准 UAC 提权执行一次受控重启；
     3. 保持现状并在 v2rayN 窗口手动按 `F5`。
4. **同步后重启控制策略**：
   - 默认提供「同步后立即重启 v2rayN」操作按钮及可选偏好开关「同步到数据库后自动重启 v2rayN」（首次默认关闭或需明确开启），避免用户在连续多步编辑或高权限 TUN 模式下遭遇意外断网与弹窗打断。
5. **明确禁止的反模式**：
   - 严禁直接强杀 `sing-box.exe` / `xray.exe` 子进程，也不直接改写 `binConfigs/config.json`，以免破坏 v2rayN 的进程守护、系统代理状态或被下次操作覆盖。

### 方案 C（必备闭环：只读校验 `binConfigs/config.json` 运行态）

无论采用方案 A 还是方案 B，都必须用真实运行配置取代「盲猜待验证」：

1. **只读解析当前配置**：
   - 新增 `src-tauri/src/v2rayn_runtime.rs`，只读读取 `<folder>\guiConfigs\guiNConfig.json`（识别当前核心类型，如 sing-box / Xray）和 `<folder>\binConfigs\config.json`（解析实际下发给 sing-box 的路由规则与 `rule_set` 声明）。
2. **准确映射 `RuntimeStatus`**：
   - **方案 A（热重载模式）**：检查 `binConfigs/config.json` 的 `route.rule_set` 是否已注册 `geosite-personal-proxy` 且 `path` 指向当前 `personal-proxy.json`，同时路由/DNS 规则确实引用了该 `tag`；满足则状态显示为 **`current`（已热重载生效）**，不满足则显示 **`pending`（等待首次重启 v2rayN 挂载规则集）**。
   - **方案 B（直写 `RuleSet` 模式）**：从 `binConfigs/config.json` 提取实际生效的代理域名规则集合，与当前数据库中的目标规则及期望名单比对；一致则状态直接更新为 **`current`（运行配置已同步生效）**，不一致则为 **`pending`（待重启 v2rayN 刷新）**；对于无法识别的内核（如非 sing-box）或未生成配置时，准确标注 **`unverified`**。
3. **重启后自动轮询验证**：
   - 通过方案 B 触发 v2rayN 重启后，前端/后端进行短时只读轮询（例如每 500ms 检查一次 `binConfigs/config.json` 修改时间与内容，最多 10s），一旦检测到配置刷新匹配当前规则，自动将顶部状态点切换为绿色 `current`（「规则已生效」）。

---

## 四、与 `TARGET_RULE_CRUD_PLAN.md` 的整合关系

| 能力项 | 与方案 1（原地 CRUD）的关系 | 推荐组合方式 |
| --- | --- | --- |
| **包含子域自动去 `www.`（问题 1）** | 完全正交，作用于输入解析与预览层 | 直接合并实施，同时惠及离线模式、原地 CRUD 与热重载模式。 |
| **只读校验 `binConfigs/config.json`（方案 C）** | 完全正交，作用于运行态只读状态判定 | 直接合并实施，消除同步后的状态盲区。 |
| **可控重启 v2rayN（方案 B）** | 方案 1 原地 CRUD 的直接生效闭环 | 与方案 1 配套提供「同步并重启 v2rayN」或同步后一键重启。 |
| **本地 `rule_set` 热重载（方案 A）** | 免重启生效引擎，在 `RuleSet` 中体现为单条 `geosite:personal-proxy` 规则 | 与方案 1 作为直连模式的两种可选同步策略共存：追求零重启、常开 TUN 管理员模式的 sing-box 用户首选方案 A；希望在 v2rayN 规则表内直接看到每条域名文本的用户使用方案 1 + 方案 B。 |

---

## 五、模块与文件改动清单

| 文件路径 | 核心职责与具体改动 |
| --- | --- |
| `src-tauri/Cargo.toml` | 新增离线 `psl` crate 依赖；按需在 `[target.'cfg(windows)'.dependencies]` 补充窗口/进程查询所需的 `windows-sys` 特性（如 `Win32_System_Threading`、`Win32_UI_WindowsAndMessaging`、`Win32_System_ProcessStatus`）。 |
| `src-tauri/src/domain.rs` | 新增 `PreviewOptions`、`DomainAdjustment`，在 `preview_inputs` 实现基于 PSL 的安全 `www.` 自动剥离与根域建议，确保 `www.co.uk`/`www.github.io` 不被误剥离。 |
| `src-tauri/src/v2rayn_runtime.rs`（新增） | 只读解析 `guiNConfig.json` 与 `binConfigs/config.json`，校验热重载挂载状态与直写 `RuleSet` 同步一致性，输出精准 `RuntimeStatus`。 |
| `src-tauri/src/v2rayn_process.rs`（新增） | Windows 下按安装目录精确查找 `<folder>\v2rayN.exe`、检测是否提权运行、发送优雅关闭并重启、提供重启后运行态轮询等待。 |
| `src-tauri/src/v2rayn_profile.rs` | 接入 `v2rayn_runtime` 实时校验替代盲目返回 `Unverified`/`Pending`；支持方案 A 自动热重载模式（配置 `CustomRulesetPath4Singbox`、合并已有映射文件、同步更新 `personal-proxy.json` 与备份恢复协调）。 |
| `src-tauri/src/connection.rs` | 扩展配置持久化：记住用户的同步模式偏好（直写规则 / 热重载模式）及「同步后是否自动重启 v2rayN」开关。 |
| `src-tauri/src/lib.rs` & `src-tauri/capabilities/main.json` | 扩展 `preview_inputs`；新增 `enable_hot_reload`、`restart_v2rayn`、`check_runtime_status` 命令及对应权限配置。 |
| `index.html`、`src/main.ts`、`src/styles.css` | 添加/批量弹窗增加「自动去掉 `www.` 前缀」选项与调整提示展示；连接面板展示实时生效状态（`current` / `pending` / `unverified`）、提供「启用免重启热重载」或「重启 v2rayN 使生效」按钮、权限受限（TUN 管理员）提示与确认弹窗。 |
| `src-tauri/tests/` & `src/test/draft.test.mjs` | 补充 PSL 去 `www.` 边界测试、`binConfigs/config.json` 运行态校验测试、自定义规则集映射合并测试及前端交互逻辑测试。 |

---

## 六、分阶段实施计划与验收清单

### 阶段 1：域名安全去 `www.` 与输入预览增强

- [x] 在 [Cargo.toml](src-tauri/Cargo.toml) 引入离线 `psl` 库，在 [domain.rs](src-tauri/src/domain.rs) 实现 `strip_www` 与安全根域建议。
- [x] 更新 `preview_inputs` 返回结构化的 `adjustments` 调整提示，并在 [domain.rs](src-tauri/src/domain.rs) 编写 `www.asmr.one`、`www.co.uk`、`www.com.cn`、`www.github.io` 及精确模式对照测试。
- [x] 更新 [index.html](index.html) 与 [src/main.ts](src/main.ts)，默认勾选「自动去掉 `www.` 前缀」，清晰渲染自动调整原因，并允许用户手动取消勾选。

### 阶段 2：`binConfigs/config.json` 只读运行态校验（方案 C）

- [x] 新增 `src-tauri/src/v2rayn_runtime.rs`，只读解析 `guiNConfig.json` 与 `binConfigs/config.json`，区分 sing-box 热重载挂载状态、规则文本匹配状态与非 sing-box 内核状态。
- [x] 在 [v2rayn_profile.rs](src-tauri/src/v2rayn_profile.rs) 中集成运行态检查，使 `load()` 与状态刷新能准确返回 `current` / `pending` / `inactive` / `unverified`。
- [x] 使用本机或脱敏的 `config.json` 测试夹具验证匹配、未同步、未挂载及格式异常等场景。

### 阶段 3：自动生效双轨实现（方案 A 热重载 + 方案 B 可控重启）

- [x] 实现方案 A：支持将当前 GFW 方案无缝切换为本地 `rule_set` 热重载（安全合并已有 `CustomRulesetPath4Singbox`、检查 `tag` 冲突、插入 `geosite:personal-proxy`、同步写入 `personal-proxy.json` 与回退兼容）。
- [x] 新增 `src-tauri/src/v2rayn_process.rs` 实现方案 B：按目录精确匹配 `v2rayN.exe`，支持同权限优雅重启与重启后 `config.json` 轮询验证；对管理员权限进程检测并返回结构化权限提示（不绕过权限边界）。
- [x] 在 [lib.rs](src-tauri/src/lib.rs)、[capabilities/main.json](src-tauri/capabilities/main.json) 与前端完成命令接线及界面交互（状态指示、一键开启热重载、一键重启 v2rayN 与自动重启开关）。

### 阶段 4：全量测试、隔离与实机端到端验收

- [x] 运行 `cargo test --manifest-path src-tauri/Cargo.toml`、`npm test` 与 `npm run build` 全部通过。
- [x] 在 Windows 桌面版验证预览，并在隔离数据库验证同步结果：输入 `https://www.asmr.one/works` 并勾选「包含子域」，确认预览与同步结果为 `asmr.one · 包含子域` 且显示去 `www.` 提示；输入 `www.co.uk` 确认不误剥离。
- [ ] 实机验证问题 2（方案 A 与方案 B）：
  - 方案 A 下修改域名并保存后，不重启 v2rayN 即通过 `127.0.0.1:10808` / Clash API `/connections` 验证新域名即时命中 `proxy`，删除后即时恢复直连。
  - 方案 B 下修改域名后执行受控重启，确认 `binConfigs/config.json` 自动更新、界面状态自动变为 `current`、新连接即时按新规则路由；在 TUN 管理员权限下确认能正确给出降级指引。

---

## 七、边界条件与风险防控

| 风险 / 边界场景 | 潜在问题 | 防控策略 |
| --- | --- | --- |
| **类似 `www.co.uk`、`www.github.io` 的域名** | 简单按前缀 `starts_with("www.")` 截断会把二级公共后缀当作可注册主域，导致整个后缀下所有网站都被代理。 | 必须经离线 PSL 校验：仅当去掉 `www.` 后的结果仍包含完整可注册主域（非公共后缀）时才允许自动去除。 |
| **用户确实只想代理 `www.` 子域** | 强制剥离会导致无法单独配置 `domain:www.example.com`。 | 精确模式不剥离；包含子域模式下提供可取消勾选的「自动去掉 `www.` 前缀」复选框，且仅在输入阶段生效，已存在列表不被强行改写。 |
| **TUN 模式导致 v2rayN 以管理员身份运行** | 普通权限应用向高权限 `v2rayN.exe` 发送关闭消息会被 Windows UIPI 拦截（`ERROR_ACCESS_DENIED`）。 | 优先引导用户启用方案 A（免重启热重载 `personal-proxy.json`，与 v2rayN 权限无关）；若使用方案 B，则清晰提示原因并提供标准 UAC 提权重启或按 `F5` 的选择。 |
| **用户本机运行了多份不同目录的 v2rayN** | 仅按进程名 `v2rayN.exe` 查杀会误关其他目录正在运行的服务。 | 必须比对进程可执行文件完整路径（规范化路径后判断是否位于当前已连接 `<folder>\v2rayN.exe`）。 |
| **v2rayN 方案已有自定义 `CustomRulesetPath4Singbox`** | 直接覆写映射路径会丢失用户原有的自定义 sing-box 规则集。 | 先读取原有自定义映射 JSON，检查是否存在非本工具管理的 `geosite-personal-proxy` 同名 `tag` 冲突；无冲突时无损合并后写回或生成合并映射文件。 |
| **用户当前在 v2rayN 使用 Xray 内核而非 sing-box** | Xray 内核不支持 sing-box 的本地 `rule_set` 热重载。 | 通过 `guiNConfig.json` 识别内核类型；非 sing-box 内核时界面隐藏/禁用方案 A 热重载选项，默认引导走方案 B（重启 v2rayN）。 |


## 八、v0.4.0 实施记录

- 包含子域模式支持用离线公共后缀列表判断是否去掉开头的 www.。桌面窗口实测 www.asmr.one 预览为 asmr.one，www.co.uk 完整保留。同步写入在临时 v2rayN 数据库验证。
- 已有目标规则保留其位置。目标规则同时含个人域名与正则、geosite 等其他条件时，热重载引用放在原规则的相邻一行。这样清空个人名单时，原规则保留的条件仍可匹配。切回直写会将当前名单写回目标规则并恢复原映射路径。
- 运行状态基于 v2rayN 生成的配置。首次启用热重载后在 v2rayN 按 F5 挂载，再在名单管理器核验内核配置。后续同步和恢复通过 sing-box 本地规则集完成。
- 受控重启在两个不同目录的同名 Windows 测试进程中验证了路径匹配、等待退出和锁释放后重启。v2rayN 7.25.6 的关闭事件会把窗口隐藏到托盘。这种情况及 TUN 权限受限时界面会引导按 F5，当前版本未加入自动请求 UAC 的重启入口。
- Windows 全量 Rust 测试通过 87 项，包含以本机 sing-box 运行的隔离流量验证及本机 v2rayN 数据库只读校验。前端 8 项测试和构建通过。实际 GFW 方案只用于读取和预览，使用正在运行的 TUN 和 Clash API 验证真实流量仍待执行。
