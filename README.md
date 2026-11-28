# GFW 名单管理器

一个 Windows 桌面工具，用于编辑 v2rayN 的 GFW 路由方案中选定的一条域名规则。支持精确域名与包含子域，可从同方案的其他规则复制域名，并在同步前预览变更。

## 使用

1. 打开应用，选择 v2rayN 的安装或解压目录。
2. 绑定要管理的目标规则。更改域名后，预览并点击「同步到 v2rayN」。
3. 回到 v2rayN 主窗口按 F5 或点击「重启服务」，让内核加载新的路由。
4. 如需撤销最近一次同步，使用「恢复上一版」后再刷新内核。

## 开发

在 Windows 上准备 WebView2、Visual Studio C++ Build Tools、Rust MSVC 工具链和 Node.js 20.19+ 或 22.12+。

```powershell
npm ci
npm run tauri dev
```

运行测试与构建 Windows x64 版本。

```powershell
npm test
cargo test --manifest-path src-tauri/Cargo.toml
npm run tauri build -- --bundles nsis
```

构建产物位于 `src-tauri/target/release`，安装包位于其中的 `bundle/nsis`。
