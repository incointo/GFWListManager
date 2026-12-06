# 系统托盘、全局快捷键与 uTools 风格快速添加浮窗开发规划

**目标**　在 `v0.7.1` 基础上新增**系统托盘常驻、全局快捷键与 uTools 风格独立悬浮快速添加栏（Quick-Add Bar）**。用户浏览网页遇到需要代理的网址时，只需按下全局快捷键（默认 `Alt+Shift+G`）或右键系统托盘，即可在当前屏幕顶部中央瞬间唤出轻量化无边框搜索式浮窗，粘贴网址/域名实时解析预览（支持自动去 `www.` 与匹配方式切换），按下 `Enter` 一步写入并同步，无需切出当前工作窗口。

**基线版本**　基于 `v0.7.1`（已完成跨 Xray / sing-box 内核直写路由数据库与统一导入导出），目标演进版本为 `v0.8.0`。

---

## 一、项目基线（`v0.7.1`）与功能目标

### 当前 `v0.7.1` 架构现状

- **窗口模型**：仅有一个主窗口 `main`（`1100x760`，见 [tauri.conf.json](src-tauri/tauri.conf.json)），关闭主窗口即退出进程；[lib.rs](src-tauri/src/lib.rs) 启用了 `tauri_plugin_single_instance` 与 `tauri_plugin_dialog`，尚无系统托盘与全局快捷键支持。
- **规则同步架构**：`v0.7.1` 已移除旧版 sing-box 本地规则集热重载双轨复杂度，统一由 [v2rayn_profile.rs](src-tauri/src/v2rayn_profile.rs) 在 SQLite `BEGIN IMMEDIATE` 事务中将个人域名直写 Xray / sing-box 共用的 `guiConfigs/guiNDB.db`（支持在开启 `auto_restart` 时自动重启 v2rayN，否则提示按 `F5` 重载），离线模式则写入 [store.rs](src-tauri/src/store.rs)。
- **已有域名引擎**：[domain.rs](src-tauri/src/domain.rs) 已具备 URL/主机名规范化、Punycode 转换、基于离线 `psl` 的安全去 `www.`、主域建议（`suggestedRoot`）与逐行错误提示。

### `v0.8.0` 演进目标

1. **后台静默驻留**：支持关闭主窗口最小化到 Windows 系统托盘，随时待命，不占用任务栏。
2. **双触发入口**：支持**托盘右键菜单**与**全局快捷键**随时呼出快速添加浮窗。
3. **uTools 级极速体验**：启动时预创建隐藏的独立透明悬浮窗口，呼出零冷启动延迟；支持粘贴即预览、`Tab` / `Alt+W` 键盘切换、`Enter` 原子写入并联动刷新主窗口、`Esc` 或失焦自动收起。

---

## 二、系统托盘与后台驻留设计

### 1. Tauri 2 托盘配置

- 在 [Cargo.toml](src-tauri/Cargo.toml) 中为 `tauri` 启用 `tray-icon` 特性：`tauri = { version = "2", features = ["tray-icon"] }`。
- 复用 [tauri.conf.json](src-tauri/tauri.conf.json) 中配置的默认应用图标 `app.default_window_icon()`（[icon.ico](src-tauri/icons/icon.ico)），设置悬停提示 `GFW 名单管理器`。

### 2. 托盘右键菜单与左键交互

- **右键菜单项**：
  1. `快速添加代理（Alt+Shift+G）`（菜单文案随当前已启用快捷键动态更新，禁用快捷键时显示 `快速添加代理`）→ 呼出并聚焦 `quick-add` 浮窗。
  2. `打开主窗口` → 显示、取消最小化并聚焦 `main` 主窗口。
  3. 分隔线。
  4. `退出` → 执行真正退出（调用 `app.exit(0)`，不再被关闭拦截）。
- **左键单击托盘图标**：显示、取消最小化并置顶聚焦 `main` 主窗口（若已在前台可见则重新聚焦）。

### 3. 关闭到托盘（Close-to-Tray）与单实例唤醒

- **关闭拦截**：在 `main` 窗口的 `WindowEvent::CloseRequested` 事件中，若设置开启「关闭主窗口时最小化到托盘」（默认开启），则调用 `api.prevent_close()` 并执行 `window.hide()`；仅点击托盘菜单「退出」或关闭该偏好后才退出进程。
- **单实例激活修复**：当前 [lib.rs](src-tauri/src/lib.rs#L855-L860) 的 `tauri_plugin_single_instance` 回调仅调用了 `unminimize()` 与 `set_focus()`，若主窗口正隐藏在托盘中将无法重新出现；需补齐 `let _ = window.show();`，确保隐藏状态双击安装包/EXE 时稳定拉起主窗口。

---

## 三、全局快捷键设计

### 1. 插件与后端统一注册

- 在 [Cargo.toml](src-tauri/Cargo.toml) 引入 `tauri-plugin-global-shortcut = "2"`，并在 `Builder` 中初始化插件。
- 由 Rust 后端统一管理快捷键生命周期，**仅处理 `ShortcutState::Pressed` 事件**，防止按键弹起（`Released`）导致一次按键触发两次开关。

### 2. 默认热键与 Toggle 行为

- **默认快捷键**：**`Alt+Shift+G`**（避开 `Alt+Space` 系统窗口菜单、`Ctrl+Space` 输入法切换、`Win+*` 系统保留键等高频冲突组合）。
- **Toggle 开关逻辑**：
  - 浮窗当前不可见 → 定位到当前鼠标所在屏幕顶部居中位置，执行 `show()` + `set_focus()` 并下发打开事件；
  - 浮窗当前可见且处于聚焦状态 → 执行 `hide()` 收起；
  - 浮窗当前可见但已失焦被其他窗口遮挡 → 重新定位/置顶并 `set_focus()`。

### 3. 偏好持久化与冲突容错

- 在 [connection.rs](src-tauri/src/connection.rs) 扩展持久化字段（使用 `#[serde(default)]` 向后兼容现有 `v2rayn-folder.json`）：
  - `close_to_tray: bool`（默认 `true`）
  - `quick_add_shortcut_enabled: bool`（默认 `true`）
  - `quick_add_shortcut: String`（默认 `"Alt+Shift+G"`）
  - `quick_add_default_match_kind: MatchKind`（默认 `MatchKind::Suffix`）
  - `quick_add_strip_www: bool`（默认 `true`）
- **冲突容错**：若默认或用户设置的全局快捷键被其他软件占用导致 `register()` 返回错误，**绝不阻塞应用启动**，而是记录冲突状态并在主界面设置区明确提示「全局快捷键已被占用，请更换或点击托盘右键使用」。
- 修改快捷键时先验证新热键可成功注册后再注销旧热键（或校验失败时自动回滚恢复旧热键），并同步刷新托盘右键菜单文案。

---

## 四、uTools 风格「快速添加浮窗」多窗口与交互设计

### 1. 独立预创建隐藏窗口（`label: "quick-add"`）

- **Vite 多页构建**：在 [vite.config.ts](vite.config.ts) 配置 `build.rollupOptions.input` 包含 `index.html` 与 `quick-add.html`，让 `quick-add` 窗口只加载极轻量的 `src/quick-add.ts` + `src/quick-add.css`，严格遵守 [tauri.conf.json](src-tauri/tauri.conf.json) 的严格 CSP 策略（无内联脚本与内联样式）。
- **窗口配置（`tauri.conf.json`）**：
  - `label`: `"quick-add"`
  - `visible`: `false`（随应用启动预创建在后台隐藏，呼出时毫秒级显示）
  - `width`: `620`、`height`: `96`（初始紧凑高度，随预览内容动态调节）
  - `decorations`: `false`、`transparent`: `true`、`shadow`: `false`（配合外层透明内边距 + CSS 圆角与柔和阴影，避免 Windows WebView2 透明窗口出现系统方形白边或黑角）
  - `alwaysOnTop`: `true`、`skipTaskbar`: `true`、`resizable`: `false`、`center`: `false`
- **多屏与高 DPI 精准定位**：
  - 每次呼出前通过 Tauri API 查询当前鼠标指针位置及所属显示器（回退主显示器）的 `work_area()` 与 `scale_factor()`；
  - 将浮窗水平居中，垂直放置在工作区顶部向下约 **18%–22%** 处（符合 uTools / Spotlight 视觉习惯）。
- **自适应高度与防遮挡**：
  - 窗口总高度随预览状态变化，前端通过受控后端命令 `resize_quick_add(height)` 将高度限制在 `[88, 360]` 逻辑像素区间内动态伸缩，保证透明区域不会过大遮挡下方窗口鼠标点击。
- **最小权限隔离（Capability Isolation）**：
  - 新增 [quick-add.json](src-tauri/capabilities/quick-add.json)，仅绑定 `"windows": ["quick-add"]`，只授予 `quick-add` 必需的命令权限（如读取上下文、预览输入、快速添加提交、隐藏/调整高度、打开主窗口）与事件接收权限，**完全隔离文件导入导出、路由组写入、目录切换等高危操作**。

### 2. 极速交互流程与细节

1. **呼出即输入**：
   - 后端每次显窗时向 `quick-add` 发送 `quick-add:open` 事件（携带轻量目标摘要：如连接模式、方案名、目标规则名、是否可写及原因）。
   - 前端收到事件后立即清空上次输入、聚焦到顶部超大搜索式输入框（支持单行输入与多行粘贴，单行时高度紧凑，粘贴含换行文本自动转为多行输入域并扩展高度），**不主动读取系统剪贴板**（保护隐私且避免无端覆盖用户预期）。
2. **实时解析预览（~80ms 防抖）**：
   - 调用后端 `preview_inputs` 复用完整的 URL/域名解析、IDN Punycode、离线 PSL 安全去 `www.`、`suggestedRoot` 主域建议及逐行错误报告。
   - **目标比对去重**：前端/后端比对当前已同步名单，在预览列表中明确标注每条域名的状态：
     - `+ asmr.one · 包含子域`（绿色，将新增）；
     - `已自动去掉 www.：www.asmr.one → asmr.one`（绿色小标签提示）；
     - `已在名单中`（灰色/警告，跳过不重复写入）或 `已由 xxx.com 覆盖`；
     - `第 N 行格式错误`（红色逐行原因）。
   - **全键盘快捷键操作**：
     - `Enter`（单行输入，或批量时 `Ctrl+Enter` / 预览后按 `Enter`）：立即提交新增有效条目并同步；若存在非法行与有效行混合，或无新增有效项时给出清晰提示不盲目静默提交；
     - `Tab`：切换「包含子域 / 精确匹配」（默认「包含子域」，可在设置中记忆默认偏好）；
     - `Alt+W`：开关「自动去掉 `www.` 前缀」（仅在包含子域时生效）；
     - 主域建议胶囊（如 `api.asmr.one` → 建议改为主域 `asmr.one`）：支持点击或快捷键采纳；
     - `Esc`：立即隐藏浮窗。
3. **目标上下文展示与不可写降级**：
   - 浮窗底部状态栏精简显示目标路径：`目标：GFW名单代理 · #1 各种需要代理的网站`（或 `目标：离线个人名单`）。
   - 若当前处于「待选择目标规则（`needsTargetSelection`）」、「仅管理路由组（`RoutingOnly`）」或数据库只读，浮窗明确提示不可写原因，并将主按钮切换为「打开主窗口选择规则」。
4. **`Enter` 原子写入与主窗口事件联动**：
   - 新增后端原子命令 `quick_add_entries(entries)`：
     - 在 `AppState.connection_lock` 锁内重新读取最新已同步名单（不依赖前端缓存防竞态）；
     - 过滤掉已存在的重复条目后合并排序；若确实有新增条目，调用现有 `profile.apply()`（直写数据库模式，自动落盘备份以支持主窗口「恢复上一版」）或 `offline.apply_list()`（离线模式）；
     - 若处于已连接活动方案且用户开启了 `auto_restart`，自动复用现有的 `restart_and_verify()` 完成 v2rayN 重启与运行态核验；
     - 写入成功后通过 `app.emit_to("main", "list-updated", ...)` 通知主窗口。
   - **主窗口草稿保护联动**：
     - 主窗口监听 `list-updated`：若当前**没有**未保存草稿（`!hasChanges()`），直接静默更新 `base` 与列表视图；若当前**有**未保存草稿，绝不覆盖用户草稿，而是标记或提示来源已更新，让用户自由选择「读取并合并」。
5. **反馈与自动收起**：
   - 写入成功后在浮窗展示简短绿色回执（如 `✓ 已添加 1 条到「各种需要代理的网站」`；若未开启自动重启且处于活动方案，附带 `请按 F5 重载 v2rayN` 文案及一个轻量「重启 v2rayN」快捷按钮）。
   - 未开启自动重启且无后续按键时，约 `900ms` 后自动隐藏浮窗（若用户在倒计时期间重新聚焦输入框或点击按钮，立即取消自动隐藏）；若窗口失焦（`WindowEvent::Focused(false)`）且当前不在写入/重启请求中，自动 `hide()` 收起。

---

## 五、模块与文件改动清单

| 文件路径 | 核心职责与具体改动 |
| --- | --- |
| [src-tauri/Cargo.toml](src-tauri/Cargo.toml) | 为 `tauri` 添加 `tray-icon` 特性；新增 `tauri-plugin-global-shortcut = "2"` 依赖。 |
| [src-tauri/tauri.conf.json](src-tauri/tauri.conf.json) | 在 `app.windows` 中新增 `quick-add` 窗口定义（`visible: false`、`decorations: false`、`transparent: true`、`shadow: false`、`alwaysOnTop: true`、`skipTaskbar: true`）；在 `app.security.capabilities` 注册 `"quick-add"` 能力配置。 |
| [vite.config.ts](vite.config.ts) | 配置多页面打包入口 `rollupOptions.input`：`main: 'index.html'`、`quickAdd: 'quick-add.html'`。 |
| `src-tauri/capabilities/quick-add.json`（新增） | 为 `quick-add` 窗口配置最小权限集（仅允许快速添加相关命令与窗口隐藏/重设高度，不允许文件对话框与路由组操作）。 |
| [src-tauri/capabilities/main.json](src-tauri/capabilities/main.json) | 注册主窗口新增的托盘与快捷键偏好读写命令权限（如 `get_tray_shortcut_settings`、`update_tray_shortcut_settings`、`open_quick_add` 等）。 |
| [src-tauri/src/connection.rs](src-tauri/src/connection.rs) | 扩展 `Settings` 结构持久化 `close_to_tray`、`quick_add_shortcut_enabled`、`quick_add_shortcut`、`quick_add_default_match_kind`、`quick_add_strip_www`（全部带安全默认值，兼容旧配置）并补充单元测试。 |
| `src-tauri/src/tray.rs`（新增） | 封装托盘构建与右键菜单更新逻辑（`快速添加代理`、`打开主窗口`、`退出`）、托盘左键单击唤醒主窗口、动态更新快捷键提示文案。 |
| `src-tauri/src/quick_add.rs`（新增） | 封装 `quick-add` 窗口控制与定位（多屏/高 DPI 工作区顶部居中定位、Toggle 显隐、安全高度夹紧 `resize_quick_add`）、全局快捷键注册/热切换/冲突检测，以及快速添加原子读取合并写入逻辑。 |
| [src-tauri/src/lib.rs](src-tauri/src/lib.rs) | 初始化 `tauri-plugin-global-shortcut`、`tray` 与 `quick_add`；拦截 `main` 窗口 `CloseRequested` 实现关闭到托盘、拦截 `quick-add` 失焦自动隐藏；修复单实例唤醒增加 `window.show()`；暴露快速添加与设置命令。 |
| `quick-add.html`、`src/quick-add.ts`、`src/quick-add.css`（新增） | uTools 风格独立悬浮搜索式界面：透明外框+圆角磨砂卡片、输入即预览、精确/包含子域与去 `www.` 快捷键切换、重复/覆盖/建议/错误提示、`Enter` 一键写入与状态回执。 |
| [index.html](index.html)、[src/main.ts](src/main.ts)、[src/styles.css](src/styles.css) | 主界面顶栏或状态区增加轻量「快速添加 / 快捷设置」弹窗（配置全局快捷键开关与按键录制、关闭到托盘开关、浮窗默认匹配方式、显示热键冲突状态）；监听后端 `list-updated` 事件安全刷新或标记冲突。 |
| [src/test/draft.test.mjs](src/test/draft.test.mjs) & [README.md](README.md) | 补充快速添加预览去重/合并及主窗口联动逻辑的单元测试；更新 `README.md` 托盘与快捷键使用说明。 |

---

## 六、分阶段实施计划与验收清单

### 阶段 1：托盘驻留、窗口生命周期与全局快捷键骨架

- [x] 在 [Cargo.toml](src-tauri/Cargo.toml) 与 [tauri.conf.json](src-tauri/tauri.conf.json) 添加 `tray-icon`、`tauri-plugin-global-shortcut` 与隐藏的 `quick-add` 窗口定义。
- [x] 在 [connection.rs](src-tauri/src/connection.rs) 扩展托盘与快捷键偏好持久化，并验证旧版 `v2rayn-folder.json` 平滑升级无破坏。
- [x] 新增 `src-tauri/src/tray.rs` 与窗口事件监听，完成右键菜单、左键显示主窗口、关闭最小化到托盘、单实例激活修复与全局快捷键（默认 `Alt+Shift+G`）Toggle 与冲突容错。

### 阶段 2：后端快速添加原子命令与主窗口联动

- [x] 在 `src-tauri/src/quick_add.rs` 实现多显示器/高 DPI 定位计算、`resize_quick_add`、快速添加上下文读取（目标规则、已同步条目快照、可写状态）与 `quick_add_entries` 原子合并写入。
- [x] 实现写入后向 `main` 窗口发送 `list-updated` 事件，以及在开启 `auto_restart` 时的重启核验兼容；若出现只读/待选目标/外部改库冲突返回明确中文提示。
- [x] 配置 [quick-add.json](src-tauri/capabilities/quick-add.json) 最小权限并更新 [capabilities/main.json](src-tauri/capabilities/main.json)。

### 阶段 3：uTools 风格浮窗前端与主窗快捷设置

- [x] 配置 [vite.config.ts](vite.config.ts) 多页入口，编写 `quick-add.html`、`src/quick-add.ts`、`src/quick-add.css`，实现 80ms 防抖预览、重复/覆盖提示、`Tab` 切匹配方式、`Alt+W` 切去 `www.`、主域建议采纳、`Enter` 提交、`Esc`/失焦自动隐藏与动态高度适配。
- [x] 在主界面增加「快捷设置」弹窗（配置全局快捷键录制/重置、关闭到托盘、浮窗默认匹配方式、热键占用状态提示）与快捷呼出测试入口，并在 [src/main.ts](src/main.ts) 监听 `list-updated` 安全刷新。
- [x] 为纯前端筛选/合并/校验逻辑和 Rust `quick_add` 原子合并逻辑补充单元测试。

### 阶段 4：全量测试、多场景实机验收与 `v0.8.0` 构建

- [x] 运行 `cargo test --manifest-path src-tauri/Cargo.toml`、`npm test`、`npm run build`，确保编译与全部自动化测试通过。
- [ ] 在 Windows 桌面实机完成以下全链路验收：
  1. 关闭主窗口后最小化到托盘，任务栏不残留图标；双击桌面 EXE 与左键托盘均能正常唤醒主窗口。
  2. 分别通过「托盘右键 → 快速添加代理」与全局快捷键 `Alt+Shift+G` 呼出浮窗，验证主屏与副屏（不同 DPI 缩放）顶部居中无白角/黑边、透明区域不挡底层点击。
  3. 在浮窗粘贴 `https://www.asmr.one/works`，确认实时预览为 `asmr.one · 包含子域`（且标注 `www.` 已去掉），按 `Enter` 写入数据库，主窗口无草稿时自动刷新、有草稿时保留草稿提示合并；再次输入同一网址提示「已在名单中」不重复写入。
  4. 测试多行批量粘贴、主域建议采纳、`Esc` 隐藏、失焦隐藏、热键被占用时提示更换，以及在主窗口通过「恢复上一版」撤销浮窗刚刚添加的条目。
  5. 点击托盘右键「退出」，确认进程与托盘图标干净退出。
- [x] 更新 [README.md](README.md)，将版本号更新为 `0.8.0`，构建 Windows x64 直运行 EXE 与 NSIS 安装包。

---

### v0.8.0 验收记录（2026-12-05）

- 自动化通过 128 项 Rust 测试及 20 项前端测试，另单独通过本机 Xray 校验。Vite 双入口和 Windows x64 免安装 EXE、NSIS 包均完成构建。按既有保留偏好，项目仅留下新版免安装 EXE。
- Windows 隔离实测通过关闭驻留、再次运行 EXE 唤醒原进程、主窗按钮和全局热键呼出、同键收起、换键即时生效、冲突保留原键、Esc 和失焦收起。关闭驻留偏好后，关闭主窗口会结束进程。
- 在临时 SQLite 验证网址解析、去 www.、Tab、Alt+W、批量粘贴、主域建议、错误行二次确认、草稿保留和合并、主窗刷新以及恢复上一版。浮窗在唤出后读取最新目标，写入时再次校验目标和名单。
- 当前为单显示器。不同 DPI 的副屏定位经过计算单测，副屏外观与系统托盘图标的左键、右键菜单和菜单退出仍待桌面实测。

## 七、边界条件与风险防控

| 风险 / 边界场景 | 潜在问题 | 防控策略 |
| --- | --- | --- |
| **Windows 透明无边框窗口白角或挡点击** | WebView2 开启 `transparent: true` 时若保留原生阴影会有白边/黑角；若固定大窗口高度，透明底会挡住下方其他软件鼠标点击。 | 在 `tauri.conf.json` 设置 `shadow: false` 由 CSS 绘制圆角和阴影，同时前端按预览内容实时调用 `resize_quick_add` 紧贴卡片高度动态调整窗口尺寸。 |
| **全局快捷键被其他软件占用或按键弹起误触发** | 快捷键注册失败导致整程序崩溃退出；或按下+松开触发两次导致浮窗刚弹出又消失。 | 仅响应 `ShortcutState::Pressed`；`register()` 失败仅返回状态供界面提示，绝不 `panic`；更换快捷键时采用「先试注册新键，失败则保留旧键」。 |
| **主窗口关闭到托盘后双击 EXE 无反应** | 现有单实例回调未调用 `window.show()`，窗口隐藏后无法被再次拉起。 | 在 `tauri_plugin_single_instance` 回调与托盘左键事件中按顺序执行 `show()` → `unminimize()` → `set_focus()`。 |
| **快速添加写入期间窗口失焦导致提前隐藏** | 用户按 `Enter` 后（尤其开启 `auto_restart` 等待 v2rayN 重启时）若鼠标点到别处触发 `Focused(false)`，会看不到成功/失败回执。 | 后端/前端记录 `busy` 写入状态，写入或重启执行中暂停失焦自动隐藏，待展示结果后再启动自动收起倒计时。 |
| **快速添加与主窗口存在未保存草稿产生竞态** | 浮窗直接修改了底层名单，若主窗口静默全量覆盖会丢失用户正在编辑的草稿；若不通知则主窗口保存旧 `revision` 会冲突。 | 浮窗提交严格在 `connection_lock` 内读取最新基线执行合并；完成后向 `main` 发送 `list-updated`，主窗口仅在无未保存变更时静默刷新，有草稿时保留草稿并进入可控合并提示。 |
| **未绑定目标规则、`RoutingOnly` 或数据库只读** | 浮窗无法猜测要写入哪条规则，强行写入会破坏用户路由表。 | 呼出时检测不可写状态，禁用提交按钮并明确显示中文原因与「打开主窗口选择规则」按钮。 |
| **跨多显示器与不同 DPI 缩放定位偏移** | 把副屏坐标直接当逻辑像素或物理像素换算错误，导致浮窗跑出屏幕外。 | 统一通过 Tauri 显示器的物理 `work_area()` 与 `scale_factor()` 换算后再设置逻辑/物理坐标并做屏幕边界夹紧。 |
| **浮窗添加后想撤回与剪贴板隐私** | 浮窗直接写盘会不会无法撤销；自动读剪贴板会不会带来隐私顾虑或乱填旧内容。 | 浮窗写入复用 `profile.apply()` / `offline.apply_list()`，自动写入完整回退快照，主窗口可一键「恢复上一版」；浮窗仅自动聚焦输入框由用户按 `Ctrl+V` 粘贴，不主动窃读剪贴板。 |
