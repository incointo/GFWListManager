# 规则导入与导出功能开发规划

**目标**　为应用补齐对称的**多格式规则导出与自动识别导入**能力：支持将个人代理名单导出为标准名单 JSON、纯文本规则清单、sing-box 规则集源格式及 v2rayN 路由规则 JSON，并允许在导入时自动探测格式、支持「合并到草稿」与「替换当前草稿」两种模式，所有变更仍先进入草稿预览再同步落盘。

**基线版本**　基于 `v0.4.0`（已完成 `TARGET_RULE_CRUD_PLAN.md` 与 [DOMAIN_AND_RELOAD_PLAN.md](DOMAIN_AND_RELOAD_PLAN.md)），目标演进版本为 `v0.5.0`。

---

## 一、现状与目标

### 当前状态（`v0.4.0`）

- **仅有单向、单一格式导入**：顶栏的「导入路由 JSON」（`select_v2rayn_import`）仅支持读取 v2rayN 导出的路由规则数组 JSON；「从其他规则导入」（`list_profile_import_rules`）仅限同方案内部复制；「批量粘贴」只支持单一匹配方式且不涉及文件读写。
- **缺少导出能力**：无法将当前个人代理名单备份为独立文件、跨设备迁移、分享，或直接导出给 v2rayN / sing-box 使用。
- **导入策略受限**：仅支持「合并追加」，缺少「替换当前草稿」（例如从备份文件完整还原名单时）。

### 设计目标

1. **对称多格式支持**：支持 4 种实用格式导出，且**所有导出的格式都能自动识别并无损再导入**。
2. **统一安全边界**：所有导入操作只进入草稿并经差异预览，绝不直接改库；文件路径仅通过系统原生打开/保存对话框获取，后端不接受前端传入任意本地路径。
3. **兼容双同步模式**：在离线模式、直写规则数据库模式（方案 1）和 sing-box 热重载模式下体验完全一致。

---

## 二、支持的文件格式与自动识别规范

| 格式标识 | 扩展名 | 适用场景 | 导出内容规范 | 导入识别与解析规则 |
| --- | --- | --- | --- | --- |
| **标准名单 JSON**（默认推荐） | `.json` | 跨设备备份、分享、无损还原 | `{"format":"gfw-list-manager","schemaVersion":1,"entries":[{"host":"...","matchKind":"exact"\|"suffix"}]}`，按 `host` + `matchKind` 确定性排序 | JSON 对象且 `format == "gfw-list-manager"`、`schemaVersion == 1`；严格校验每个 `host` 规范化合法 |
| **纯文本规则清单** | `.txt` | 人工阅读、编辑器编辑、脚本处理 | UTF-8 文本，头部简短 `#` 注释，每行一条 `full:<host>` 或 `domain:<host>`，确定性排序 | `.txt` 或非 JSON 文本；忽略空行与 `#` / `//` 注释；同时识别 `full:`、`domain:` 及无前缀域名 / HTTP(S) 网址（无前缀行按弹窗内所选默认匹配方式与 `strip_www` 规则解析，复用 PSL 安全校验） |
| **sing-box 规则集源格式** | `.json` | 直接供 sing-box 或兼容客户端使用 | 复用 [ruleset.rs](src-tauri/src/ruleset.rs) 的 `render_ruleset`（`version: 3`，输出 `domain` 与 `domain_suffix`，空名单为 `{"version":3,"rules":[]}`） | JSON 对象且含 `version: 3` 与 `rules` 数组；直接复用 `ruleset::parse_ruleset` |
| **v2rayN 路由规则 JSON** | `.json` | 与 v2rayN「导入/导出所选规则」直接互通 | 导出为单条规则数组 `[{"Type":"field","OutboundTag":"proxy","Domain":["full:...","domain:..."],"Enabled":true,"Remarks":"GFW 名单管理器","RuleType":0}]`；**空名单时导出 `[]`**（防空 `Domain` 被误作全局代理） | JSON 数组；复用现有 [domain.rs](src-tauri/src/domain.rs) 的 `list_v2rayn_rules`，进入规则行勾选界面 |

> **自动识别逻辑**：用户点击「导入规则」选择任意 `.json` 或 `.txt` 文件后，后端自动去除 UTF-8 BOM 并探测格式，无需用户提前手动区分 JSON 子类型。

---

## 三、核心交互流程设计

### 1. 导出流程

1. 顶栏提供**「导出规则」**按钮（仅当已成功加载名单且非「待选择目标规则」状态时可用）。
2. 点击后打开「导出规则」对话框（`export-dialog`）：
   - **格式选择**：4 种格式单选（标注用途与扩展名），默认选中「标准名单 JSON」。
   - **导出范围**（仅当当前草稿存在未同步变更时显示）：
     - `当前草稿（共 X 条，含未保存变更）`（默认）
     - `已同步名单（共 Y 条）`
   - **摘要预览**：显示总条数（精确匹配 M 条、包含子域 N 条）；若为 0 条，明确提示将导出空名单。
3. 点击「选择保存位置并导出」→ 弹出系统原生保存对话框（按所选格式自动提供默认文件名如 `gfw-list.json` / `gfw-list.txt` 与扩展名过滤器）。
4. 后端校验并渲染字节，使用**同目录临时文件 + `sync_all` + 原子替换**写盘，完成后在底部状态栏提示「已导出 N 条域名到 `<文件名>`」。

### 2. 导入流程

1. 将顶栏现有的「导入路由 JSON」升级为**「导入规则」**（同时保留页面内针对已连接方案的「从其他规则导入」按钮）。
2. 点击「导入规则」→ 弹出系统原生文件选择框（过滤器：`支持的文件 (*.json;*.txt)`、`JSON 文件 (*.json)`、`文本清单 (*.txt)`）。
3. 后端读取文件（维持 `4 MB` 体积上限、常规文件校验、UTF-8 去 BOM），自动识别格式并返回预览数据：
   - **v2rayN 路由规则数组**：沿用现有规则行勾选列表 → 「预览所选」→ 确认导入。
   - **标准名单 JSON / sing-box 规则集 / 纯文本清单**：直接打开导入预览面板，顶部显示识别出的格式徽章与文件名。
   - **纯文本且包含无前缀行时**：在弹窗内提供「无前缀行的默认匹配方式」（精确匹配 / 包含子域）及「自动去掉 `www.` 前缀」（勾选包含子域时显示），切换后通过后端内存缓存重算预览，**无需重新弹文件选择框**。
4. **导入模式切换**（预览面板内提供单选，实时刷新预览）：
   - **合并到当前草稿（默认）**：保留现有草稿条目，仅追加新条目；展示「将加入草稿」「重复项」「覆盖关系」「已自动去掉 `www.`」「格式错误/跳过项」。
   - **替换当前草稿**：用导入结果完整覆盖草稿；预览区明确展示与当前草稿的「将新增 X 条 / 将移除 Y 条」（复用 `diffEntries`），避免误清现有名单。
5. 确认后仅更新前端草稿并刷新右侧「变更预览」，仍需用户点击底部「同步到 v2rayN」或「保存离线名单」才会落盘，且保留完整「恢复上一版」回退能力。

---

## 四、模块与文件改动清单

| 文件路径 | 核心职责与具体改动 |
| --- | --- |
| `src-tauri/src/exchange.rs`（新增） | 封装多格式导出渲染与导入解析：`ExportFormat`、`ImportFormat`、`ImportInspection`、`ExchangeError`、`inspect_import_bytes`、`render_export`、`write_export_file`；实现 JSON 自动格式探测、纯文本混合前缀/注释/无前缀行解析（复用 `domain.rs` 规范化与 PSL `strip_www`）、sing-box 格式复用 `ruleset::parse_ruleset` / `render_ruleset`、以及 v2rayN 导出空名单输出 `[]` 保护。 |
| `src-tauri/src/domain.rs` | 抽出单行规范化 + `strip_www` 辅助函数供 `exchange.rs` 复用，避免与 `preview_inputs` 逻辑分叉。 |
| `src-tauri/src/lib.rs` | 在 `AppState` 中增加受互斥锁保护的临时导入文本缓存（仅存最近一次打开的纯文本导入原文，用于切换匹配选项时安全重预览，不暴露任意文件路径参数）；新增命令 `select_import_file`、`repreview_import_text`、`export_entries`（兼容保留或替换 `select_v2rayn_import`）。 |
| `src-tauri/capabilities/main.json` | 注册新命令权限：`allow-select-import-file`、`allow-repreview-import-text`、`allow-export-entries`。 |
| [index.html](index.html) | 顶栏按钮更新为「导入规则」「导出规则」；扩展 `import-dialog`（格式徽章、合并/替换单选、纯文本无前缀行选项区）；新增 `export-dialog`（格式选择、草稿/已同步范围选择、摘要展示）。 |
| [src/main.ts](src/main.ts) & [src/styles.css](src/styles.css) | 导出纯函数 `stageImportEntries(draft, incoming, mode: 'merge' \| 'replace')` 统一处理合并/替换差异；实现导出弹窗与升级版导入弹窗交互；在 `syncControls` 中同步按钮启用条件（如加载中、待选目标规则时禁用导出）。 |
| `src-tauri/tests/` & [src/test/draft.test.mjs](src/test/draft.test.mjs) | 补充 Rust 往返（导出→再导入）单测与边界用例，补充前端合并/替换模式差异计算单测。 |

---

## 五、分阶段实施计划与验收清单

### 阶段 1：后端多格式编解码引擎（`exchange.rs`）

- [x] 在 [domain.rs](src-tauri/src/domain.rs) 抽出可供 `exchange.rs` 复用的单行解析与 `strip_www` 辅助逻辑。
- [x] 新增 `src-tauri/src/exchange.rs`，实现 4 种格式的渲染与自动探测解析，以及同目录临时文件原子写盘。
- [x] 编写全面单元测试：
  - 4 种格式的导出 → 再导入 Round-trip 一致性（精确项 + 子域项 + IDN Punycode）。
  - 纯文本支持 `#` / `//` 注释、空行、`\r\n`、`UTF-8 BOM`、混合 `full:` / `domain:` / URL / `www.` 自动剥离与公共后缀防护（如 `www.co.uk` 不剥离）。
  - 空名单导出验证（v2rayN 格式必须输出 `[]`；sing-box 格式输出 `{"version":3,"rules":[]}`）。
  - 异常输入防护（畸形 JSON、未知 `schemaVersion`、不支持的字段、超过 4 MB、含本地域名/IP/通配符逐行报错）。

### 阶段 2：Tauri IPC 命令与权限接线

- [x] 在 [lib.rs](src-tauri/src/lib.rs) 实现 `select_import_file`、`repreview_import_text`、`export_entries` 命令（导出与导入对话框均在 `spawn_blocking` 中调用，防止阻塞主线程）。
- [x] 更新 [capabilities/main.json](src-tauri/capabilities/main.json) 权限声明，确认前端无法直接传入任意磁盘读写路径。

### 阶段 3：前端导入 / 导出界面与交互

- [x] 更新 [index.html](index.html) 与 [src/styles.css](src/styles.css)，增加「导出规则」弹窗并升级「导入规则」弹窗。
- [x] 在 [src/main.ts](src/main.ts) 实现导出逻辑（含草稿 vs 已同步范围选择）、自动识别导入预览、纯文本重预览，以及「合并 / 替换」两种模式切换。
- [x] 在 [src/test/draft.test.mjs](src/test/draft.test.mjs) 新增合并模式、替换模式与空名单替换的前端单元测试。

### 阶段 4：全量测试与实机验收

- [x] 运行 `cargo test --manifest-path src-tauri/Cargo.toml`、`npm test`、`npm run build` 全部通过。
- [x] 生成四种格式的实际文件，逐一回读并检查内容。确认精确匹配、子域匹配和 Punycode 保留，且文件不含本机路径。
- [x] 使用隔离数据库和本地规则文件验证离线、直写与热重载的导入、同步及回退。使用模拟 IPC 的浏览器验收覆盖格式选择、导出范围、合并、替换和空名单。
- [x] 使用 v2rayN 7.25.6 原版文件解析器读取实际路由导出产物及空数组，并用本机 sing-box 校验导出的规则集命中行为。
- [ ] 通过 Windows 原生对话框完成实际桌面录入闭环，包含在 v2rayN 路由设置中选择并确认导入。
- [x] 将 [package.json](package.json)、[Cargo.toml](src-tauri/Cargo.toml) 和 [tauri.conf.json](src-tauri/tauri.conf.json) 版本号更新为 `0.5.0`，构建 Windows x64 直运行 EXE 与 NSIS 安装包。

---

## 六、边界条件与风险防控

| 风险 / 边界场景 | 潜在问题 | 防控策略 |
| --- | --- | --- |
| **导出空名单为 v2rayN JSON** | 若导出含 `"Domain": []` 且 `"Enabled": true` 的规则，导入 v2rayN 后会变成无条件全局代理。 | 空名单导出为 v2rayN JSON 时严格输出空数组 `[]`。 |
| **纯文本导入切选项重新解析** | 若让前端把文件路径回传给后端重读，会引入任意文件读取风险。 | 仅由后端在内存中缓存最近一次通过系统对话框读取的文本字节（受 4 MB 限制），关闭弹窗时清理，绝不接受前端传入文件路径。 |
| **替换模式误清空重要名单** | 用户误点「替换」可能没意识到旧域名会被移除。 | 默认选中「合并到当前草稿」；切换为「替换」时高亮显示「将移除 Y 条」明细，且仍需再经底部「同步」确认才落盘。 |
| **导出目标文件被占用或路径无权限** | 直接覆盖写盘可能损坏已有备份文件。 | 采用同目录临时文件写入 + `sync_all` + 原子替换；失败时保留原文件并在弹窗显示明确中文错误。 |
| **导出内容隐私安全** | 避免把本地安装路径、数据库路径、方案备注等敏感信息写入导出文件。 | 导出文件仅包含规范化后的域名与匹配类型（及标准格式必需字段），不写入任何本地路径或设备标识。 |


## 七、v0.5.0 实施记录

- 导入和导出使用系统文件对话框。文本匹配选项通过一次性标识从内存重新解析，关闭预览即清理。导出只写域名与匹配方式等格式所需字段。
- 合并默认保留草稿。替换预览列出新增和移除项。结构有效的空备份可用于清空草稿。没有有效域名且含错误的文本，以及仅选中不可导入的 v2rayN 规则，不能清空草稿。
- 在 Windows 通过 100 项 Rust 测试和 11 项前端测试，构建通过。当前运行中的 v2rayN 只做只读检查。原版解析器和实际导出文件已验证兼容性，原生窗口点击验收仍待完成。
- 已构建 Windows x64 免安装 EXE 和 NSIS 安装包。原文件名的名单管理器正在运行，新版免安装文件名为 GFW 名单管理器 0.5.0.exe。
