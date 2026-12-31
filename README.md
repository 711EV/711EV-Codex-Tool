# ChatGPT中转工具

ChatGPT中转工具在本机发现 ChatGPT Desktop 使用的 `CODEX_HOME`，管理和切换官方账号与中转供应商，配置生图功能，并以只读方式统计 Codex 会话。

项目基于 Tauri 2、Vue 3、TypeScript 和 Rust，支持 Windows 10、Windows 11 与 macOS。仓库和可执行文件继续使用 `711EV-Codex-Tool` 名称，以保持安装、升级和发布兼容。

## 主要功能

### 配置目录

- 自动识别运行中的 ChatGPT 所使用的 `CODEX_HOME`、环境变量、默认 `~/.codex`、已登记位置和常见托管工具目录。
- 检查配置根目录及其父目录的路径安全性，结合配置文件、索引或状态数据识别 Codex 目录。单个目录不可用时，其他目录仍可使用，已保存的草稿和官方认证备份会保留。
- 已安装 ChatGPT 但还没有配置目录时，工具会显示待创建的位置。先后检查运行中的 ChatGPT 指定的目录、`CODEX_HOME` 环境变量和默认 `~/.codex`。多个运行实例指定不同目录时，需要先关闭多余实例再检测。
- 支持在多个已发现配置目录之间切换，并重新扫描当前目录。
- 只把可重启的 ChatGPT 主程序路径保存到配置目录记录中，不把 CLI 或 Chromium 辅助进程当作桌面客户端。

### 供应商管理

- 列表只显示官方账号、当前目录 `config.toml` 声明或选用的供应商，以及本工具为该目录保存的供应商。仅在历史会话中出现的供应商不会生成卡片。
- 供应商卡片展示主会话、归档会话、子会话和会话总大小。
- 添加或编辑中转供应商的名称、API 地址和 API 密钥。
- 提供“使用711EV配置”预填，也可以在预填后继续修改。
- 在官方账号与已配置的中转供应商之间切换。
- 单独刷新某个供应商，或刷新当前配置目录下的全部供应商。
- API 地址和 API 密钥可点击复制；界面空间不足时会截断显示，悬停可查看完整内容。

每个配置目录的第一张卡片都是“官方账号”，即使从未登录或没有备份也会显示。官方账号不可编辑，卡片不显示 API 地址或 API 密钥。

### 会话统计与恢复教程

- 先展示供应商卡片，再异步更新统计。某张卡片显示“读取失败”时，可以单独刷新该卡片，其他供应商仍可使用。
- 当前供应商卡片上的“会话恢复”会用系统默认浏览器打开[恢复会话教程](https://docs.711ev.com/chatgpt-faq/faq/restore-chats.html)。链接不会携带用户数据，点击时不会访问本地会话或关闭 ChatGPT。

### 使用生图

- 生图功能仅支持 711EV 供应商，可在 ChatGPT 中生成或修改图片。
- 切换到 711EV 供应商后，点击底部“使用生图”，按提示重启 ChatGPT 即可使用。
- 显示“生图正常”时无需重复配置；出现“修复生图”时，点击并按提示完成修复。
- 从其他供应商切回 711EV 后，如显示“使用生图”，请重新启用。
- 切换需要停用生图时，工具会移除主配置中的 `generate_image` 注册。如果 `AGENTS.md` 被占用、链接到其他位置或规则标记损坏，工具会保留原文件并提示“供应商已切换，部分生图规则未能清理”。

### 桌面体验

- 三段式竖屏界面，可视内容根据显示器工作区和 DPI 在 `320×605` 至 `420×794` 逻辑像素之间保持 `9:17` 比例，外窗另留透明阴影空间。
- 无边框圆角窗口、desk 暗色三层阴影、隐藏滚动条和内容区初始化状态。
- 关闭窗口时隐藏到系统托盘；托盘菜单支持显示主窗口、检查更新和退出。
- 应用内检查、下载和安装更新；“检查更新”悬停提示当前版本。
- 内置 QQ 交流群、GitHub、推荐梯子和 711EV 中转站入口。
- Message 通知支持队列、自动消失、同类消息更新和悬停暂停计时。

## 快速使用

1. 启动应用并等待检测结果。已安装或正在运行的 ChatGPT 可以直接配置。没有可用目录且未检测到客户端时，点击“下载 ChatGPT”打开[官方下载页面](https://openai.com/zh-Hans-CN/codex/)，安装后点击“重新检测”。
2. 在顶部“配置目录”中确认当前 `CODEX_HOME`；有多个目录时可展开切换。
3. 点击“添加配置”并保存，再点击“立即使用”。首次使用时会创建所选目录和所需文件。修改当前中转的地址或密钥后，点击“应用更改”即可生效。
4. 切换供应商后，根据弹窗选择是否立即重启 ChatGPT，使新配置生效。
5. 需要找回会话时，在当前供应商卡片中点击“会话恢复”，按浏览器打开的教程操作。
6. 若会话统计显示“—”，可在检查会话路径或文件后点击“刷新”。顶部刷新会重新检测配置目录，并更新当前目录的全部供应商。卡片刷新只更新该供应商。

## 供应商配置

中转供应商需要填写：

- 供应商名称：对应 `model_provider` 与 `[model_providers.<名称>]` 的 ID，只能使用 ASCII 字母、数字、点、短横线和下划线。
- API 地址：必须是 HTTPS 地址。
- API 密钥：保存在本工具的本地 SQLite 数据库中。

新建配置时，开启“使用711EV配置”会预填供应商 `711EV` 和大陆直连地址 `https://ai-cn.711ev.com/v1`。直连域名仅开放 `/v1` 下的 API，访问其他路径会显示 451 页面。访问网站请点击底部“中转站”。

升级后已保存的地址保持不变。如需从原线路 `https://ai.711ev.com/v1` 切换到直连线路，请在“修改配置”中更新 API 地址并保存，再点击“应用更改”或“立即使用”。两条线路均支持生图和改图，互相切换时会保留已启用的生图配置。

保存配置只更新本地数据库。在已确认安全的目录中，即使 `config.toml` 或 `auth.json` 暂时不可访问，也可以编辑本地草稿。应用前会重新检查供应商 ID、目标路径和官方认证备份。无法安全备份现有官方登录时，工具会保留登录并阻止覆盖。

工具按目录恢复或回滚中断的切换。若检测到外部修改或无法安全回滚，会保留事务并限制该目录的相关写入。排除异常后可刷新重试。

当前中转的文件缺失、密钥不一致或有改动待应用时，可点击“应用更改”。点击“立即使用”或“应用更改”后，工具会执行以下操作。

1. 从本地数据库读取该供应商的地址与密钥。
2. 读取主 `config.toml`，保留可解析的自定义设置、注释和其他供应商，更新目标供应商的普通表或内联表。文件缺失或为空时新建。
3. 将顶层 `model_provider` 设置为目标供应商。
4. 将中转密钥写入 `config.toml` 的 `experimental_bearer_token`，并将 `auth.json` 完整替换为只含 `OPENAI_API_KEY` 的对象。
5. 原子提交并重新读取校验两个文件；失败时尝试回滚。

**如果整份 `config.toml` 编码无效或无法解析，点击使用时会直接重建。** 原文件中的自定义设置会丢失，成功后不保留损坏文件。权限不足、读取失败、遇到符号链接或异常文件类型时会停止写入。

切换供应商时只修改所选 `CODEX_HOME` 的主 `config.toml`、`auth.json` 和需要移除的托管生图规则。工具将 `cli_auth_credentials_store` 设为 `"file"`，保留 `*.config.toml` Profile 和项目级覆盖配置。

仅在字段缺失时补齐 `disable_response_storage = true` 和 `service_tier = "fast"`，已有值保持原样。

### 切换回官方账号

点击“官方账号”卡片上的“立即使用”即可切回官方账号。当前已经使用 `openai` 但本地缺少官方 OAuth 凭据时，卡片显示“未认证”，可点击“重新应用”。已登录且配置正常时显示“正在使用”。

工具为每个配置目录单独保存最近一次通过校验的官方 OAuth 备份。切换或重新应用时，工具将主 `config.toml` 的 `model_provider` 设置为 `openai`，保留已有中转配置，并按以下情况处理认证文件。

- 有有效备份时，用备份原子替换 `auth.json`。
- 没有备份时，删除已有的 `auth.json`。文件不存在也可以完成切换。重启 ChatGPT 后请手动登录。
- 备份完整性校验失败时，中止切换并保留原来的两个文件。

## 只读会话统计

工具只遍历 `sessions` 和 `archived_sessions` 下的 `rollout-*.jsonl`，读取到首条有效 `session_meta` 即停止，文件大小取自文件元数据。统计不依赖标题索引或状态数据库，不复制、迁移、改写或删除会话。

- 相同会话 ID 只统计一次，取修改时间较新的文件。时间一致时优先使用未归档文件。
- 归档文件只计入归档数。未归档的 CLI 和 VS Code 用户会话计入主会话，其余沿用子会话口径。总大小按去重后的有效文件计算。
- 确认没有记录时显示 `0` 或 `0 B`。加载中或无法确认完整结果时显示“—”。单个文件损坏、缺少标识或无法安全读取时，只隐藏受影响的指标与总大小。
- 任一会话根目录是链接、Windows 目录联接或无法完整扫描时，该配置目录的四项统计均显示“—”。仍可管理和切换供应商、配置生图。

## ChatGPT 探测与重启

Windows 支持 Microsoft Store 的 `OpenAI.Codex*`、`OpenAI.ChatGPT*` 包以及常见独立安装路径；macOS 支持系统和用户 Applications 目录中的 ChatGPT `.app`。

进程识别只接受 ChatGPT 主进程，并排除 Codex CLI、`app-server`、renderer、crashpad 等辅助进程。自定义 `CODEX_HOME` 必须由目标进程显式提供；默认 `~/.codex` 才允许安全回退。

重启时工具会结束目标进程树，按原应用类型和目标 `CODEX_HOME` 启动，并等待确认主进程已经运行。若未找到可重启的 ChatGPT 安装路径，会提示用户手动启动。

## 本地数据与隐私

正式版在主程序或 macOS App 所在目录旁创建 `CodexLocalSync.data`。本地开发时，该目录位于项目根目录：

```text
CodexLocalSync.data/
├─ app.sqlite
├─ app.sqlite-wal
├─ app.sqlite-shm
├─ auth-snapshots/
├─ transactions/
└─ locks/
```

- `app.sqlite` 保存配置目录、供应商配置、用户录入的中转 API 密钥和事务元数据。旧版副本关联记录原样保留，刷新和统计不再读写这些记录。
- API 密钥目前以本地数据形式保存，数据库本身不加密；供应商生效时，同一密钥还会写入对应 `CODEX_HOME`。请妥善保护这两个目录。
- `auth-snapshots` 包含官方 OAuth 登录凭据，只保存在本机，不进入 SQLite、日志、更新文件或 Git。
- `transactions` 保存供应商切换期间的临时候选文件和备份，正常完成后会删除；异常中断时用于下次启动恢复或回滚。
- 统计仅在本机进行，内存缓存按目录隔离。工具不会把会话正文写入数据库。打开恢复教程会访问文档网站。

## 已知限制

- 当前只支持自动发现配置目录，界面不提供任意路径的手动添加入口。
- 只能统计本地可读取的 Codex 会话。工具不提供会话删除、迁移、同步或本地恢复操作。
- 不处理 ChatGPT 云端聊天记录，也不会复制 Skills、Plugins、MCP 配置或其他扩展文件。
- Profile 配置或项目级覆盖可能覆盖主 `config.toml` 的最终行为，本工具不会修改这些覆盖项。
- 工具不会主动关闭 Codex CLI；已经运行的 CLI 不会自动重新加载新配置。

## 安装与运行

正式构建产物在 [GitHub Releases](https://github.com/711EV/711EV-Codex-Tool/releases) 发布：

- Windows 安装后桌面快捷方式为“ChatGPT中转工具”，主程序仍为 `711EV-Codex-Tool.exe`。
- Windows 同时提供便携版可执行文件。
- macOS 提供 Intel 与 Apple Silicon 通用 DMG。
- 已内置生图所需组件，无需单独安装。

首次启动需要对 `CodexLocalSync.data` 具有写权限。程序目录不可写时，应用可能请求提升权限以初始化数据目录。

## 本地开发

需要 Node.js 24、Rust stable、Go 1.23 或更高版本，以及对应平台的 Tauri 2 构建环境。可通过 `GO_BINARY` 指定 Go 路径；GitHub Actions 的正式构建与发布同样使用 Node.js 24。

```text
npm install --no-package-lock
npm test
node node_modules/vue-tsc/bin/vue-tsc.js --noEmit
npm run build:mcp
cargo fmt --check --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml
cargo check --manifest-path src-tauri/Cargo.toml
```

仅构建前端预览：

```text
npm exec vite -- build
```

完整桌面测试包：

```text
npm run build
```

`npm run build` 会在打包前按与 711EV-Codex 桌面客户端相同的规则递增版本，并同步版本文件：补丁位逐次加 1，到 10 后下次向次版本进位、补丁位重置为 1（如 `1.1.9 → 1.1.10 → 1.2.1`）；次版本也到 10 时向主版本进位（如 `1.10.10 → 2.1.1`）。版本格式必须为 `major.minor.patch`，次版本和补丁位仅允许 0–10。构建失败时恢复原版本。它还要求 Tauri 更新签名私钥，并在结束后清理 `src-tauri/target`。普通检查不要执行该命令。

本地打包输出：

- 前端静态资源：`build/`
- 本地预览程序：`dist/`
- 便携数据目录：`dist/CodexLocalSync.data/`

GitHub 发布构建的维护说明见 [发布流程](.github/RELEASING.md)。

## 项目结构

```text
src/                       Vue 界面、状态管理和 IPC 封装
src-tauri/src/             Rust 业务逻辑与桌面生命周期
src-tauri/icons/           应用、托盘和安装器图标
mcp/                      与账号工具一致的 Go 生图 MCP 源码和测试
scripts/build-mcp.mjs      按系统生成两种架构的 MCP 资源
scripts/build.mjs          本地版本递增与桌面测试包脚本
.github/workflows/         Windows/macOS 正式发布流程
```

## 许可证

项目代码采用 [MIT License](LICENSE)，版权归 `711EV` 所有。项目名称、`711EV` 品牌和 Logo 不因 MIT License 自动获得商标或品牌授权。

## 关于我们

- [711EV导航](https://www.711ev.com)
- [711EV文档](https://docs.711ev.com)
- [711EV中转](https://ai.711ev.com)
- [711EV商店](https://store.711ev.com)
- [QQ 交流群](https://qm.qq.com/q/e9xHZxgN4Q)
